# How ATOM Micro training works

ATOM Micro trains two kinds of model, both **inside the ATOM process**, with no
Python, no PyTorch and no external training service:

| | Generative specialist | Tabular classifier |
| --- | --- | --- |
| Code | `crates/atom-micro/src/model.rs` | `crates/atom-micro/src/classify.rs` |
| Input | raw bytes of a text/JSON/JSONL/CSV corpus | CSV column selected as target + features |
| Model | byte-level one-hidden-layer MLP language model | multinomial logistic regression |
| Loss | softmax cross-entropy over 256 next-byte classes | softmax cross-entropy over the label set |
| Optimizer | mini-batch SGD, linear learning-rate decay | mini-batch SGD, linear decay, L2 penalty |
| Output | `ATOMLM1` checkpoint → `ATOMQ1` int8/int4 → C | `ATOMCL1` JSON checkpoint → C header |
| Needs PyTorch | no (the transformer catalogue entries do) | no |

Both trainers take a progress callback and a cancellation callback, so the API
can stream an `epoch n/N` fraction over SSE and kill the job between batches.
Both are driven by a seed, so the same data and settings reproduce the same
numbers.

## The built-in generative model

The model is deliberately small enough to fit a microcontroller:

```
context C bytes ──► one-hot over 256 byte values (C × 256 floats, sparse)
                     │
                     ▼
              W1  (H × 256C)  + b1 (H)      ReLU
                     │
                     ▼
              W2  (256 × H)   + b2 (256)    softmax
                     │
                     ▼
              distribution over the next byte
```

* Vocabulary is fixed at 256 bytes, so every token is exactly one input byte —
  no tokenizer, no vocabulary file to ship.
* Parameter count is `H·256·C + 256·H + H + 256`. The catalogue's three built-in
  MLPs come out at **43,288** (C=6, H=24), **110,896** (C=8, H=48) and
  **319,840** (C=12, H=96) parameters — 169 KiB to 1.2 MiB at f32, roughly a
  quarter of that as int8.
* Because the input is one-hot, the forward and backward passes only touch
  `H` weights per byte instead of `H·256`, which is what makes an in-process
  trainer fast enough to use interactively.
* Weights are stored as f32 in an `ATOMLM1` file with a magic header, and the
  quantizer produces `ATOMQ1` with symmetric per-row f16/int8/int4 scales. The
  reported quantization loss delta comes from re-scoring the validation split
  with the dequantized weights, not from the nominal bit width.

### The training loop

For each epoch:

1. Draw up to `windows_per_epoch` windows of `context` bytes from the training
   split (a budget, not a score — it is what makes an epoch cost predictable).
2. Accumulate gradients over `batch` windows, then apply the average step with a
   learning rate of `lr · (1 − 0.65 · epoch/epochs)`, so the last epoch runs at
   35 % of the configured rate.
3. Evaluate on the held-out split: mean cross-entropy loss, perplexity, top-1 and
   top-5 next-byte accuracy.
4. Report `epoch` progress and append the point to the curve shown in the UI.

There is no gradient clipping and no momentum; the optimizer is plain SGD on
batch-averaged gradients. That is a deliberate choice for an in-process trainer
on tiny models — it keeps the code auditable and the behaviour predictable.

## The tabular classifier

`Classify CSV` profiles the CSV, then trains a softmax regression on a design
matrix built from numeric columns passed through as-is and categorical columns
one-hot encoded (≤ 48 columns, ≤ 256 design features).

The split is the part worth understanding: rows are grouped by a content
signature and **whole groups** are assigned to train/validation/test, so an exact
duplicate can never appear in two splits. The encoder is fitted on the training
split only, and the training loop never sees the test split. Metrics (accuracy,
macro precision/recall/F1, weighted F1, log loss, per-class table, confusion
matrix) are computed from predictions of the saved weights on the requested
split.

Export is validated before it is reported: the JSON checkpoint is reloaded,
re-scored against the held-out split, and the accuracy must match the report. If
a host C compiler exists, the generated self-test is compiled and run too.

## How it performs

Measured on this repository's own sources (1,115,410 bytes of `.rs`, `.md`,
`.ts`, `.tsx`; 90/10 train/validation split) with the `atom-mlp-small` shape
(C=8, H=48, seed 1337, batch 16, 10,000 windows per epoch, lr 0.04), release
build, 4 vCPU Linux container, rustc 1.100.1:

| Epoch | Train loss | Validation loss | Perplexity | Top-1 | Seconds |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 3.8752 | 3.1516 | 23.37 | 0.334 | 0.17 |
| 2 | 3.1346 | 2.9543 | 19.19 | 0.316 | 0.17 |
| 3 | 3.0173 | 2.8807 | 17.83 | 0.334 | 0.17 |
| 4 | 2.9098 | 2.8534 | 17.35 | 0.328 | 0.17 |

Totals: **110,896 parameters**, 40,000 windows trained, **699 ms** wall clock,
443,584 bytes of f32 weights. After the last epoch, the full evaluation pass of
up to 1,600 validation windows reports loss 2.9775, perplexity 19.64, top-1
0.339 and top-5 0.544 — higher than the per-epoch column because that column is
a cheap fixed sample (`evaluate_quick`) used to draw the curve, while the final
pass scans a larger window set.

The corpus is whatever `.rs`/`.md`/`.ts`/`.tsx` files the repository holds, so
these numbers shift slightly as the repository changes. Read them as a speed and
plumbing measurement, not as a quality claim: four epochs on a mixed-language
corpus is nowhere near converged, and the point is that a run of this shape
costs under a second and can be cancelled mid-epoch.

The classifier is similar in cost. The smoke run documented in the
[README](../README.md#atom-micro-classification) (600 rows, 5 features,
3 classes, 80 epochs on the synthetic fixture from
`scripts/make_classification_fixture.py`) reaches **87.8 % test accuracy** and
finishes in seconds; it exists to exercise the pipeline, not to say anything
about a real dataset.

### Reproducing the numbers

```bash
# The generative run above: trains on this repo's own sources and prints the curve.
cargo run --release -p atom-micro --example train_measure

# The test suites that gate the same code paths.
cargo test -p atom-micro
```

## Where training sits in the application

```
React UI ── POST /api/micro/projects/{id}/train ──► atom-api
                              │  returns a job id
                              ▼
                        atom-engine ── tokio task + spawn_blocking
                              │            (JobKind::Train, cancellable)
                              ▼
                        atom-micro::ByteMlp::train / train_classifier
                              │
                              ├─ progress closure ──► JobStore ──► SSE
                              └─ cancel closure   ──► checked per batch
```

The project record keeps the architecture, dataset path, training summary and
the export variants, so a stored project can be reopened and its measured curve
inspected without retraining. `docs/ARCHITECTURE.md` covers the surrounding
crates and the job system.

## What this does not do

- No GPU training, no distributed training, no data-parallel workers.
- No tokenizer: the byte vocabulary is fixed, which is why the model is a
  specialist for small, well-scoped corpora rather than a general assistant.
- Transformer catalogue entries are listed but disabled unless a PyTorch
  toolchain is present; ATOM never simulates a transformer run.
- The classifier is linear. It underfits strongly non-linear problems.
- Feature importance is a permutation test on the validation split, not a
  coefficient ranking: correlated columns share their importance, and a column
  the model ignores can still matter to the label. It describes what this model
  used, not what causes the label.
- Probabilities are calibrated with one softmax temperature fitted on the
  validation split. The report shows test Brier score and expected calibration
  error before and after calibration. This corrects overall confidence, not
  per-class bias, and a small validation split can fit a temperature that does
  not improve the test scores — both values stay visible.
- `windows_per_epoch` is a training budget, not a quality guarantee; more epochs
  do not necessarily help a corpus that is too small for the context length.

## Screenshots

| A measured training run | CSV classification |
| :---: | :---: |
| ![Micro Studio training step with the measured loss curve and evaluation metrics](screenshots/micro-training.png) | ![Classification workspace with class distribution, measured metrics and confusion matrix](screenshots/classifier.png) |

Both are captured from the running build; the numbers inside them are the
recorded output of real runs, not mock-ups.
