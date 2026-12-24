#!/usr/bin/env python3
"""Validate half-open windows, cumulative counters, and legacy/drain totals."""
import argparse
import csv
import json
import math
import sys
from collections import defaultdict
from pathlib import Path

BACKENDS = ("hash", "calico", "lipah", "predicache", "vmcache")
PATHS = ("path_direct_no_wait", "path_direct_wait", "path_jump_no_wait",
         "path_jump_wait", "path_neither_no_wait", "path_neither_wait")
RESIDENCY = tuple(f"residency_{kind}_pids" for kind in (
    "never_resident", "continuous", "single_cycle", "multiple_episodes"))
TX = ("selected", "logical_finished", "commits", "sys_aborts", "user_aborts",
      "other_outcomes", "attempts")
ASSOC = ("requests", "request_fixes", "request_unique_pages", "distance_pairs", "distance_sum",
         "repeats", "repeat_opportunities", "transitions", "consecutive_fixes", "same_page_fixes")
LIFE = ("page_loads", "page_evictions", "page_reloads", "created_pages", "retired_pages", "removes",
        "resident_relocations", "reload_same_frame", "reload_different_frame", "reload_unknown_frame")
CONFIG = {"schema": "baseline", "cc": "lipah_unified_nowait_2pl_v1", "threads": "3", "warehouses": "40",
          "buffer_mib": "2048", "page_size_bytes": "4096", "duration_s": "90",
          "warehouse_selection": "random-per-attempt"}


def require(check, message):
    if not check:
        raise ValueError(message)


def rows(path):
    with path.open(encoding="utf-8", newline="") as stream:
        reader = csv.DictReader(stream)
        data = list(reader)
        for idx, row in enumerate(data, 2):
            require(None not in row and None not in row.values(), f"{path}:{idx} malformed CSV row")
        return data


def numbers(row, columns):
    return [int(row[col]) for col in columns]


def ratio(row, field, numerator, denominator):
    expected = numerator / denominator if denominator else None
    val = row[field]
    require((expected is None and not val) or (val and expected is not None
            and math.isclose(float(val), expected)), f"incorrect {field}: {row}")


def key(row):
    return int(row["window_id"]), row["aggregation_type"]


def cumulative(data, dimension, columns, n):
    by_dimension = defaultdict(dict)
    for row in data:
        if row["aggregation_type"] == "snapshot":
            continue
        name = row.get(dimension, "all")
        require(key(row) not in by_dimension[name], f"duplicate window in {dimension}: {row}")
        by_dimension[name][key(row)] = row
    target = {(i, kind) for i in range(1, n + 1) for kind in ("interval", "cumulative")}
    target.add((n + 1, "drain"))
    require(bool(by_dimension), f"empty table for {columns}")
    for name, group in by_dimension.items():
        require(group.keys() == target, f"{name}: incomplete windows for {columns}")
        running = [0] * len(columns)
        for i in range(1, n + 1):
            running = [a + b for a, b in zip(running, numbers(group[(i, "interval")], columns))]
            require(running == numbers(group[(i, "cumulative")], columns),
                    f"{name}: counters do not sum at window {i} ({columns})")
    return by_dimension


def log_record(path, prefix):
    matching = [line for line in path.read_text(encoding="utf-8", errors="replace").splitlines()
                if line.startswith(prefix + " ")]
    require(len(matching) == 1, f"{path}: expected one {prefix}")
    return dict(word.split("=", 1) for word in matching[0].split()[1:])


def validate_run(case, strict):
    log = case / "run.log"
    cfg, legacy = log_record(log, "tpcc_config"), log_record(log, "tpcc_metrics")
    zero = cfg.get("backend") == "zero-on"
    expected = dict(CONFIG, cc="lipah_unified_nowait_2pl_v1" if zero else "lipah_native_nowait_2pl_v1")
    if strict:
        require(all(cfg.get(k) == v for k, v in expected.items()), f"{case}: unexpected config {cfg}")
        require("pt_profile_expand_start mode=cold " in log.read_text(errors="replace"),
                f"{case}: no cold start confirmation")
    root = case / "profile" / "continuous"
    meta = json.loads((root / "manifest.json").read_text())
    n, step = meta["windows"], meta["interval_s"]
    if strict:
        require((n, step) == (9, 10), f"{case}: expected nine 10-second intervals")
    require(meta["end_bindings"] == meta["tracked_bindings_after_drain"]
            and meta["end_binding_disagreements"] == 0, f"{case}: final residency mismatch {meta}")
    bounds = {key(r): r for r in rows(root / "windows.csv")}
    for i in range(1, n + 1):
        r = bounds[(i, "interval")]
        require(numbers(r, ("window_start_s", "window_end_s", "actual_window_duration_s"))
                == [(i - 1) * step, i * step, step], f"{case}: wrong interval bounds")
    throughput = cumulative(rows(root / "throughput.csv"), None, TX, n)["all"]
    mix = cumulative(rows(root / "transaction_mix.csv"), "txn_type", TX, n)
    latency_rows = rows(root / "latency.csv")
    latency = cumulative(latency_rows, "txn_type", ("latency_count", "latency_sum_ns", "overflow"), n)
    assoc = cumulative(rows(root / "association.csv"), "worker", ASSOC, n)
    paths = cumulative(rows(root / "access_path.csv"), "role", ("fixes", "direct", "any_wait", *PATHS), n)
    life = cumulative(rows(root / "lifecycle.csv"), "role", LIFE, n)
    cumulative(rows(root / "io_stats.csv"), None,
               ("read_io_count", "write_io_count", "read_bytes", "write_bytes"), n)
    frames = rows(root / "frame_use.csv")
    cumulative(frames, None, ("frame_reassignments",), n)
    samples = {int(r["window_id"]): r for r in frames if r["aggregation_type"] == "snapshot"}
    mem = rows(root / "memory_stats.csv")
    require(set(samples) == set(range(n + 1)) and [int(r["window_id"]) for r in mem] == list(range(n + 1)),
            f"{case}: incomplete resource or frame snapshots")
    require(all(float(r["actual_sample_elapsed_s"]) >= float(r["target_elapsed_s"]) for r in mem),
            f"{case}: resource sample precedes its deadline")
    for row in samples.values():
        require(sum(numbers(row, ("unused", "used_once", "reused"))) == int(row["frames_total"]),
                f"{case}: frame use does not close")
        require(int(row["occupied_frames"]) <= int(row["resident_budget"]), f"{case}: over budget")
    if zero:
        cold = log_record(log, "pt_profile_expand_start")
        usable = int(cfg["buffer_mib"]) * 256 - 1
        require(cold["mode"] == "cold" and int(cold["frames_total"]) == usable
                and all(int(s["frames_total"]) == int(s["resident_budget"]) == usable
                        for s in samples.values())
                and int(samples[0]["occupied_frames"]) == int(cold["resident_at_start"]),
                f"{case}: wrong Zero usable budget or restart footprint")
        require(meta["io_scope"] == "zero_db_volume_completed_pages_excl_wal_archive",
                f"{case}: invalid Zero I/O source")
        for r in rows(root / "io_stats.csv"):
            reads, writes = numbers(r, ("read_io_count", "write_io_count"))
            require(4096 * reads == int(r["read_bytes"]) and 4096 * writes == int(r["write_bytes"]),
                    f"{case}: inconsistent volume bytes")
            if r["aggregation_type"] != "drain":
                ratio(r, "total_iops", reads + writes, int(bounds[key(r)]["actual_window_duration_s"]))
        require(any(int(r["read_io_count"]) > 0 and r["aggregation_type"] == "interval"
                    for r in rows(root / "io_stats.csv")), f"{case}: missing Zero volume reads")
    else:
        require(int(samples[0]["occupied_frames"]) == 0, f"{case}: non-cold t=0 frame state")
    resid = rows(root / "page_residency_and_position.csv")
    for row in resid:
        classes = numbers(row, RESIDENCY)
        require(sum(classes) == int(row["pages"]) and sum(classes[1:]) == int(row["ever_resident_pids"])
                and int(row["resident_pids"]) <= int(row["ever_resident_pids"]), f"{case}: B1 classes do not close")
    occupancy = {int(r["window_id"]): int(r["resident_pids"]) for r in resid if r["role"] == "database"}
    require(set(occupancy) == set(samples), f"{case}: incorrect B1 boundaries")
    for i in range(1, n + 1):
        r = life["database"][(i, "interval")]
        loads, creates, evicts, removes = numbers(r, ("page_loads", "created_pages", "page_evictions", "removes"))
        require(occupancy[i] - occupancy[i - 1] == loads + creates - evicts - removes,
                f"{case}: window {i} page residency balance")
    bins = defaultdict(int)
    for r in rows(root / "frame_distance.csv"):
        bins[(r["worker"], key(r))] += int(r["pairs"])
    hist = defaultdict(int)
    for r in rows(root / "latency_histogram.csv"):
        hist[(r["txn_type"], key(r))] += int(r["count"])
    neither = 0
    for k, t in throughput.items():
        ar = assoc["all"][k]
        ap = paths["all"][k]
        require(numbers(t, TX) == numbers(mix["all"][k], TX), f"{case}: throughput/mix mismatch")
        require(numbers(t, TX) == [sum(int(mix[name][k][f]) for name in mix if name != "all") for f in TX],
                f"{case}: transaction types do not sum")
        commits, system, user, bugs, attempts = numbers(t, ("commits", "sys_aborts", "user_aborts", "other_outcomes", "attempts"))
        require(commits + system + user == attempts and int(ar["requests"]) == attempts + bugs,
                f"{case}: attempts do not close")
        ratio(t, "abort_rate", system + user, attempts)
        if k[1] != "drain":
            ratio(t, "throughput_ops_s", commits, int(bounds[k]["actual_window_duration_s"]))
            ratio(t, "new_order_tps", int(mix["NewOrderTxn"][k]["commits"]), int(bounds[k]["actual_window_duration_s"]))
        for name, group in latency.items():
            lr = group[k]
            require(int(lr["latency_count"]) == int(mix[name][k]["commits"])
                    == hist[(name, k)] + int(lr["overflow"]), f"{case}: latency histogram does not close")
        require(numbers(ar, ASSOC) == [sum(int(assoc[w][k][f]) for w in assoc if w != "all") for f in ASSOC],
                f"{case}: B3 workers do not sum")
        for w, group in assoc.items():
            r = group[k]
            require(int(r["request_unique_pages"]) <= int(r["request_fixes"])
                    and int(r["repeats"]) <= int(r["repeat_opportunities"])
                    and bins[(w, k)] == int(r["distance_pairs"]), f"{case}: B3 invariant")
        for scope in paths.values():
            row = scope[k]
            a, b, c, d, e, f = numbers(row, PATHS)
            require(a + b + c + d + e + f == int(row["fixes"]) and int(row["direct"]) == a + b
                    and int(row["any_wait"]) == b + d + f, f"{case}: A2 closure")
        if k[1] == "interval":
            neither += sum(numbers(ap, PATHS[-2:]))
        le = life["all"][k]
        require(int(le["lifecycle_issues"]) == 0, f"{case}: lifecycle events disagree with tracked state")
        require(sum(numbers(le, ("reload_same_frame", "reload_different_frame", "reload_unknown_frame")))
                == int(le["page_reloads"]), f"{case}: reload classification does not close")
    end, drain = (n, "cumulative"), (n + 1, "drain")
    require(int(throughput[drain]["selected"]) == 0, f"{case}: new selection in drain")
    require(int(throughput[end]["logical_pending"]) == int(throughput[drain]["logical_finished"]),
            f"{case}: pending logical txns did not drain")
    for f in ("commits", "sys_aborts", "user_aborts"):
        require(sum(int(throughput[k][f]) for k in (end, drain)) == int(legacy[f]),
                f"{case}: window plus drain differs from old {f}")
    require(sum(int(paths["database"][k]["fixes"]) for k in (end, drain))
            == sum(int(assoc["all"][k]["request_fixes"]) for k in (end, drain)),
            f"{case}: catalog A2/B3 fixes do not close across all events")
    require(not any(int(r["other_outcomes"]) for r in throughput.values()), f"{case}: unexpected bug outcomes")
    require(not any(int(r["overflow"]) for r in latency_rows), f"{case}: latency histogram overflow")
    sustained = [i for i in range(1, n + 1) if all(
        int(life["database"][(i, "interval")][f]) > 0 for f in ("page_evictions", "page_reloads"))]
    near_capacity = [i for i in sustained if float(samples[i]["occupancy_fraction"]) >= .90]
    return {"backend": cfg["backend"], "windows": n, "commits": int(throughput[end]["commits"]),
            "neither_fixes": neither, "sustained_windows": sustained, "sustained_windows_near_capacity": near_capacity, "final_occupancy": float(samples[n]["occupancy_fraction"]),
            "physical_frame_position_unobserved": meta["frame_space"] == "vmcache_virtual_slots",
            "terminal_pending_logical": int(throughput[end]["logical_pending"]),
            "first_eviction_elapsed_ns": meta["first_eviction_elapsed_ns"],
            "max_rss_mib_sampled": max((float(r["process_rss_mib"]) for r in mem if r["process_rss_mib"]), default=None),
            "max_sample_ns": max(int(r["sample_ns"]) for r in mem),
            "max_sampler_delay_s": max(float(r["actual_sample_elapsed_s"]) - float(r["target_elapsed_s"]) for r in mem),
            "case": str(case)}


def validate_suite(suite, mode):
    expected = [(b, r) for r in range(1, 4) for b in BACKENDS] if mode == "formal" else [("hash", 1)]
    if mode == "smoke":
        return [validate_run(suite, False)]
    order = rows(suite / "run-order.csv")
    require([(r["backend"], int(r["repetition"])) for r in order] == expected, "run order differs from plan")
    results = []
    for backend, repetition in expected:
        case = suite / "w40" / backend / f"repeat-{repetition}"
        results.append(validate_run(case, True))
    require(len(rows(suite / "summary.csv")) == len(expected), "legacy suite summary is incomplete")
    if mode == "pilot":
        pilot = results[0]
        require(set(pilot["sustained_windows_near_capacity"]) >= {7, 8, 9},
                f"Pilot did not reach sustained eviction + reload at near-capacity occupancy: {pilot}")
    return results


def compare(pilot, suite):
    runs = [pilot / "w40/hash/repeat-1/run.log", suite / "w40/hash/repeat-1/run.log"]
    configs = [log_record(run, "tpcc_config") for run in runs]
    require(configs[0] == configs[1], "pilot/compare workload configuration differs")
    snapshots = [(s / "native-snapshot-path.txt").read_text() for s in (pilot, suite)]
    require(snapshots[0] == snapshots[1], "pilot/compare snapshot differs")
    metrics = [log_record(run, "tpcc_metrics") for run in runs]
    peaks = [int(log_record(run, "tpcc_resources")["peak_rss_kib"])
             if "tpcc_resources " in run.read_text(errors="replace") else None for run in runs]
    penalty = 1 - float(metrics[0]["throughput_ops_s"]) / float(metrics[1]["throughput_ops_s"])
    return {"monitor_on": metrics[0], "monitor_off": metrics[1], "throughput_penalty_fraction": penalty,
            "within_five_percent_goal": penalty <= .05, "process_peak_rss_kib_on_off": peaks,
            "seed_pairing": "baseline_os_entropy; independent workload realizations, not deterministic",
            "sampling": validate_suite(pilot, "pilot")[0]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("path", type=Path)
    parser.add_argument("--mode", choices=("smoke", "pilot", "formal"), default="smoke")
    parser.add_argument("--compare", type=Path)
    args = parser.parse_args()
    try:
        result = compare(args.path, args.compare) if args.compare else validate_suite(args.path, args.mode)
    except (ValueError, KeyError, OSError, ZeroDivisionError) as error:
        sys.exit(str(error))
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
