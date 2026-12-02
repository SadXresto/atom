#!/usr/bin/env python3
"""End-to-end exercise of the ATOM Micro HTTP workflow against a running API.

Build the API, give it a scratch home so nothing in your real library is
touched, and run this against it:

    cargo build --release -p atom-api
    ATOM_HOME=/tmp/atom-e2e ATOM_PORT=8799 ./target/release/atom-api
    ATOM_HOME=/tmp/atom-e2e python3 scripts/e2e_micro.py

`BASE` defaults to http://127.0.0.1:8799/api and `ATOM_HOME` must be the same
directory the API was started with: the script writes a synthetic dataset and
the exported host benchmark report there and hands the API their paths. Every
number it prints is read back from an API response, so the transcript is the
evidence — the script makes no claims of its own.

The workflow it walks is the one `docs/VERIFICATION.md` reports: project →
dataset → train → evaluate → int8 quantize → memory plan → export → host
benchmark → benchmark import → inference, plus the two refusals that must
happen when PlatformIO and a teacher model are absent.
"""
import json
import os
import subprocess
import time
import urllib.error
import urllib.request

BASE = os.environ.get("BASE", "http://127.0.0.1:8799/api")


def call(path, method="GET", body=None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method)
    if data:
        req.add_header("content-type", "application/json")
    with urllib.request.urlopen(req, timeout=120) as res:
        raw = res.read().decode()
        return res.status, (json.loads(raw) if raw else None)


def wait_job(job_id, timeout=180):
    deadline = time.time() + timeout
    while time.time() < deadline:
        _, job = call(f"/jobs/{job_id}")
        job = job["job"]
        if job["status"] in ("succeeded", "failed", "cancelled"):
            return job
        time.sleep(0.5)
    raise TimeoutError(job_id)


def main():
    status, health = call("/health")
    assert status == 200, health
    print("health", health)

    _, caps = call("/micro/capabilities")
    print("capabilities: platformio=%s pytorch=%s cc=%s" % (
        caps["platformio"]["available"], caps["pytorch"]["available"], caps["cc"]["available"]))

    _, catalog = call("/micro/catalog")
    print("catalog: %d targets, %d architectures" % (len(catalog["targets"]), len(catalog["architectures"])))

    _, created = call("/micro/projects", "POST", {
        "name": "Desk command specialist",
        "domain": "home automation",
        "description": "Serial commands for a desk lamp controller",
        "target_id": "esp32s3",
    })
    project_id = created["project"]["id"]
    print("project", project_id, "next step", created["project"]["next_step"])

    home = os.environ["ATOM_HOME"]
    os.makedirs(os.path.join(home, "datasets"), exist_ok=True)
    dataset = os.path.join(home, "datasets", "desk.txt")
    lines = []
    for i in range(120):
        lines.append(
            "set led %d to %s with brightness %d percent; confirm the desk lamp state and report ramp %d\n"
            % (i, "on" if i % 2 == 0 else "off", (i * 7) % 100, i % 5)
        )
    with open(dataset, "w") as fh:
        fh.write("".join(lines))
    _, imported = call(f"/micro/projects/{project_id}/dataset", "POST", {"path": dataset})
    stats = imported["project"]["dataset"]["stats"]
    print("dataset: %d docs, %d chars, entropy %.2f" % (stats["documents"], stats["chars"], stats["entropy_bits_per_byte"]))

    _, started = call(f"/micro/projects/{project_id}/train", "POST", {
        "spec_id": "atom-mlp-tiny",
        "epochs": 6,
        "windows_per_epoch": 3000,
        "learning_rate": 0.06,
    })
    job = wait_job(started["job_id"])
    print("train:", job["status"], job["stage"], "progress", job["progress"])
    assert job["status"] == "succeeded", job
    report = job["result"]["report"]
    print("measured loss: %.4f -> val %.4f, ppl %.2f, top1 %.3f" % (
        report["first_loss"], report["val_loss"], report["perplexity"], report["top1"]))
    assert report["val_loss"] < report["first_loss"], (report["first_loss"], report["val_loss"])

    _, evaluation = call(f"/micro/projects/{project_id}/evaluate", "POST")
    print("evaluation windows", evaluation["evaluation"]["windows"], "ppl", round(evaluation["evaluation"]["perplexity"], 3))

    _, quant = call(f"/micro/projects/{project_id}/quantize", "POST", {"format": "int8"})
    qr = quant["quantization"]["report"]
    print("quantized int8: %.0f bytes (%.2fx), delta loss %+.4f, ppl %.2f" % (
        qr["weight_bytes"], qr["ratio"], qr["delta_loss"], qr["perplexity"]))

    _, memory = call(f"/micro/projects/{project_id}/memory", "POST", {})
    plan = memory["memory"]
    print("memory on", plan["target_id"], ":", plan["verdict"], "ram %.0f%%, flash %.1f%%" % (
        plan["ram_used_percent"], plan["flash_used_percent"]))

    _, exported = call(f"/micro/projects/{project_id}/export", "POST")
    export = exported["export"]
    print("export:", len(export["files"]), "files,", export["total_bytes"], "bytes")
    print("compile check:", export["compile_check"])

    binary = os.path.join(export["dir"], "atom_model")
    bench_report = os.path.join(home, "datasets", "host-bench.json")
    with open(bench_report, "w") as fh:
        fh.write(subprocess.check_output([binary, "--bench", "200"]).decode())
    print("host harness report:", open(bench_report).read().strip()[:160])
    _, bench = call(f"/micro/projects/{project_id}/benchmarks", "POST", {"path": bench_report})
    print("imported device runs:", len(bench["runs"]))

    _, infer = call(f"/micro/projects/{project_id}/infer", "POST", {"prompt": "set led", "max_tokens": 64})
    print("inference:", repr(infer["output"][:80]), "in %d ms" % infer["total_ms"])

    _, detail = call(f"/micro/projects/{project_id}")
    p = detail["project"]
    print("steps complete:", p["completed_steps"], "next:", p["next_step"])

    try:
        call(f"/micro/projects/{project_id}/firmware/build", "POST")
        print("firmware build unexpectedly accepted")
    except urllib.error.HTTPError as err:
        print("firmware build without PlatformIO ->", err.code, json.loads(err.read())["message"][:100])

    try:
        call(f"/micro/projects/{project_id}/distill", "POST", {"spec_id": "atom-mlp-small"})
        print("distillation unexpectedly accepted")
    except urllib.error.HTTPError as err:
        print("distillation without a teacher ->", err.code, json.loads(err.read())["message"][:100])

    _, overview = call("/micro/overview")
    print("overview counts:", overview["counts"], "storage", overview["storage_bytes"])


if __name__ == "__main__":
    main()
