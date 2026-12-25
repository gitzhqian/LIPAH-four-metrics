"""Cross-check native TPC-C outcomes and the denominator of space-overhead."""
import csv
import math
import sys
from pathlib import Path


def check(ok, description):
    if not ok:
        raise ValueError(description)


def records(path):
    with path.open(newline="") as f:
        return list(csv.DictReader(f))


def validate(directory, page_stats):
    summary = directory / "profile/summary"
    lines = (directory / "run.log").read_text().splitlines()

    def fields(marker):
        line, = (line for line in lines if line.startswith(marker + " "))
        return dict(item.split("=", 1) for item in line.split()[1:])

    cfg, metrics = fields("tpcc_config"), fields("tpcc_metrics")
    mode = cfg["backend"]
    check(cfg["cc"] == "lipah_native_nowait_2pl_v1", "wrong transaction engine")
    check(cfg["lipah_hints"] == ("bp+slot" if mode == "lipah" else "off"), "hint policy")
    mix = records(directory / "profile/transaction_mix.csv")
    for key, name in (("commits", "commits"), ("sys_aborts", "system_aborts"), ("user_aborts", "user_aborts")):
        check(sum(int(row[name]) for row in mix) == int(metrics[key]), key)
    rate = int(metrics["commits"]) / float(metrics["elapsed_s"])
    check(math.isclose(rate, float(metrics["throughput_ops_s"]), rel_tol=1e-5, abs_tol=.001), "throughput")
    windows = summary / "transactions.csv"
    if windows.exists():
        tx = records(windows)
        for key in ("commits", "sys_aborts", "user_aborts"):
            check(sum(int(row[key]) for row in tx) == int(metrics[key]), key + " windows")
    if page_stats == "off":
        check((summary / "profile-mode").read_text().strip() == "txn-only", "off mode")
        for name in ("frame_use", "page_residency", "access_method", "manage_overhead",
                     "management_detail", "hint_usage", "frame_space", "space_samples", "lean_space_samples", "space_overhead", "lean_events"):
            check(not (summary / (name + ".csv")).exists(), "unexpected " + name)
        return
    check(page_stats == "on", "expected on or off")
    timed = not (
        summary / "management-timing-disabled"
    ).exists()

    for name in ("manage_overhead", "management_detail"):
        check(
            (summary / (name + ".csv")).is_file() == timed,
            name + " timing switch"
        )
    paths = records(summary / "access_method.csv")
    check(paths and all(r["backend"] == mode for r in paths), "access backend")
    hints = summary / "hint_usage.csv"
    if mode in ("hash", "hash-spin", "lipah"):
        total, = (r for r in records(hints) if r["scope"] == "total")
        if mode != "lipah":
            check(all(int(total[k]) == 0 for k in ("bp_frame_hits","bp_table_fallbacks","slot_hits","slot_misses")), "disabled hint counted")
    if windows.exists() or mode.startswith("lean-"):
        from space_metrics import windows as validate_space
        validate_space(summary)


if __name__ == "__main__":
    validate(Path(sys.argv[1]), sys.argv[2])
