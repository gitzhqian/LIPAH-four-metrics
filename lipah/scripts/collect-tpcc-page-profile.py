#!/usr/bin/env python3
"""Append one audited TPC-C case to the suite's flat CSV."""

import argparse
import csv
import json
from pathlib import Path


def read_metrics(log, prefix):
    with log.open(encoding="utf-8", errors="replace") as stream:
        lines = [line for line in stream if line.startswith(f"{prefix} ")]
    if len(lines) != 1:
        raise ValueError(f"{log}: expected exactly one {prefix} line")
    return dict(field.split("=", 1) for field in lines[0].split()[1:])


def one_csv_row(path):
    with path.open(newline="", encoding="utf-8") as stream:
        rows = list(csv.DictReader(stream))
    if len(rows) != 1:
        raise ValueError(f"{path}: expected exactly one row")
    return rows[0]


def summarize(args):
    log = args.case_dir / "run.log"
    config = read_metrics(log, "tpcc_config")
    metrics = read_metrics(log, "tpcc_metrics")
    data = read_metrics(args.load_log, "tpcc_dataset")
    start = read_metrics(log, "pt_profile_expand_start")
    frames = read_metrics(log, "pt_profile_expand")
    expected = {
        "backend": args.backend, "cc": args.cc, "warehouses": str(args.warehouses),
        "seed": "os", "threads": str(args.threads), "duration_s": str(args.duration),
        "buffer_mib": str(args.buffer_mib), "page_size_bytes": "4096", "schema": "baseline",
        "key_bytes": "table-specific", "value_bytes": "table-specific",
        "warehouse_selection": "random-per-attempt",
    }
    for name, value in expected.items():
        if config.get(name) != value:
            raise ValueError(f"{log}: expected {name}={value}, got {config.get(name)!r}")
    frame_columns = ("unused", "used_once", "reused")
    frames_total = int(frames["frames_total"])
    if frames_total <= 0 or sum(int(frames[name]) for name in frame_columns) != frames_total:
        raise ValueError(f"{log}: frame-use counts do not sum to frames_total")
    if start["mode"] != "cold" or any(
        start[name] != frames[name] for name in ("frame_space", "frames_total", "page_size_bytes")
    ):
        raise ValueError(f"{log}: frame-use window is inconsistent with cold start")
    for name in ("throughput_ops_s", "avg_latency_us", "p95_latency_us", "p99_latency_us", "commits", "elapsed_s"):
        if name not in metrics:
            raise ValueError(f"{log}: missing {name}")

    profile = args.case_dir / "profile" / "summary"
    page_metrics = one_csv_row(profile / "evaluation_summary.csv")
    quality = json.loads((profile / "quality.json").read_text(encoding="utf-8"))
    row = {
        "backend": args.backend,
        "cc": args.cc,
        "wal": config["wal"],
        "undo": read_metrics(log, "zero_tpcc")["undo"] if args.backend == "zero-on" else "before_image",
        "warehouses": args.warehouses,
        "repetition": args.repetition,
        "worker_seed": config["seed"],
        "duration_s": args.duration,
        "threads": args.threads,
        "buffer_mib": args.buffer_mib,
        "load_buffer_mib": 1024,
        "schema": config["schema"],
        "key_bytes": config["key_bytes"],
        "value_bytes": config["value_bytes"],
        "warehouse_selection": config["warehouse_selection"],
        "snapshot_allocated_bytes": args.allocated,
        "snapshot_apparent_bytes": args.apparent,
        "data_allocated_bytes": int(data["data_allocated_bytes"]),
        "data_file_bytes": int(data["data_file_bytes"]),
        "data_to_pool_ratio": int(data["data_file_bytes"]) / (args.buffer_mib * 1024**2),
        **metrics,
        **frames,
        **{f"{name}_fraction": int(frames[name]) / frames_total for name in frame_columns},
        "resident_at_start": start["resident_at_start"],
        "catalog_scope": quality["catalog_scope"],
        "residency_exact": quality["residency_exact"],
        "unknown_fix_routes": quality["unknown_fix_routes"],
    }
    for name, value in page_metrics.items():
        if name not in {"backend", "frame_space"} and not name.startswith("worker_"):
            row[name.removeprefix("association_")] = value
    row["source"] = str(args.case_dir)
    return row


def append_csv(destination, row):
    exists = destination.is_file()
    with destination.open("a+", newline="", encoding="utf-8") as stream:
        writer = csv.DictWriter(stream, fieldnames=tuple(row))
        if exists:
            stream.seek(0)
            if next(csv.reader(stream), []) != list(row):
                raise ValueError(f"{destination}: incompatible CSV header")
            stream.seek(0, 2)
        else:
            writer.writeheader()
        writer.writerow(row)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    parser.add_argument("case_dir", type=Path)
    parser.add_argument("load_log", type=Path)
    parser.add_argument("backend")
    parser.add_argument("cc")
    for name in ("warehouses", "repetition", "duration", "allocated", "apparent"):
        parser.add_argument(name, type=int)
    parser.add_argument("--buffer-mib", type=int, default=1024)
    parser.add_argument("--threads", type=int, default=3)
    args = parser.parse_args()
    if args.buffer_mib <= 0:
        parser.error("--buffer-mib must be a positive integer")
    if args.threads <= 0:
        parser.error("--threads must be a positive integer")
    try:
        append_csv(args.destination, summarize(args))
    except (KeyError, OSError, ValueError) as error:
        parser.exit(1, f"{parser.prog}: {error}\n")


if __name__ == "__main__":
    main()
