//! Temporary measurement harness: trains the built-in byte-level MLP on this
//! repository's own sources and prints the measured epoch curve and timings.

use atom_micro::{ByteMlp, TrainConfig};
use std::path::Path;

fn collect(dir: &Path, out: &mut Vec<u8>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "target" || name == "node_modules" || name.starts_with('.') {
                continue;
            }
            collect(&path, out);
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("rs") | Some("md") | Some("ts") | Some("tsx")
        ) {
            if let Ok(bytes) = std::fs::read(&path) {
                out.extend_from_slice(&bytes);
                out.push(b'\n');
            }
        }
    }
}

fn main() {
    let mut corpus = Vec::new();
    collect(Path::new("."), &mut corpus);
    let split = (corpus.len() as f64 * 0.9) as usize;
    let (train, val) = corpus.split_at(split);
    println!(
        "corpus bytes: {} (train {}, val {})",
        corpus.len(),
        train.len(),
        val.len()
    );

    let mut model = ByteMlp::new(8, 48, 1337);
    let cfg = TrainConfig {
        epochs: 4,
        learning_rate: 0.04,
        batch: 16,
        seed: 1337,
        windows_per_epoch: 10_000,
    };
    let report = model
        .train(train, val, &cfg, |_msg, _p| {}, || false)
        .expect("training runs");

    println!("params: {}", report.params);
    println!("windows trained: {}", report.windows);
    println!("total duration_ms: {}", report.duration_ms);
    for point in &report.curve {
        println!(
            "epoch {:>2}  train_loss {:.4}  val_loss {:.4}  perplexity {:.3}  top1 {:.3}  seconds {:.2}",
            point.epoch, point.train_loss, point.val_loss, point.val_perplexity, point.top1, point.seconds
        );
    }
    println!(
        "first_loss {:.4}  final train {:.4}  val {:.4}  ppl {:.3}  top1 {:.3}  top5 {:.3}",
        report.first_loss,
        report.train_loss,
        report.val_loss,
        report.perplexity,
        report.top1,
        report.top5
    );

    println!(
        "weight bytes (f32): {}",
        model.w1.len() * 4 + model.w2.len() * 4 + model.b1.len() * 4 + model.b2.len() * 4
    );
}
