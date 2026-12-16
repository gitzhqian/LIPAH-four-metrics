#!/usr/bin/env python3
"""Regenerate TPC-C time-series figures from a validated suite (PNG, SVG, CSV)."""
import argparse
import csv
import json
import math
import statistics
from collections import defaultdict
from pathlib import Path

import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt

COLORS = {"hash": "#416d96", "calico": "#d57b31", "lipah": "#38806b",
          "predicache": "#8a608b", "vmcache": "#be5555"}
LABELS = {"hash": "Hash", "calico": "Calico", "lipah": "LIPAH",
          "predicache": "PrediCache", "vmcache": "vmcache (virtual slots)"}
TYPES = ("NewOrderTxn", "PaymentTxn", "OrderStatusTxn", "DeliveryTxn", "StockLevelTxn")


def table(path):
    with path.open(encoding="utf-8", newline="") as stream:
        return list(csv.DictReader(stream))


def n(row, column):
    return float(row[column]) if row.get(column) else None


def div(row, a, b, scale=1):
    return float(row[a]) / float(row[b]) * scale if row.get(a) and n(row, b) else None


def fields(filename, *names, filters=None, kind="interval"):
    return [(name, filename, name, kind, filters or {}) for name in names]


def specifications():
    return {
        "throughput": fields("throughput", "throughput_ops_s", "new_order_tps"),
        "abort": fields("throughput", "abort_rate", "sys_aborts_per_commit") + [
            (f"{t}_abort_rate", "transaction_mix", "abort_rate", "interval", {"txn_type": t}) for t in TYPES],
        "latency": fields("latency", "avg_latency_us", "p50_latency_us", "p95_latency_us", "p99_latency_us",
                          filters={"txn_type": "all"}),
        "frame_capacity": fields("frame_use", "occupancy_fraction", "occupied_frames", kind="snapshot")
            + fields("frame_use", "frame_reassignments", "reused_frames_interval"),
        "page_residency": fields("page_residency_and_position", "resident_pids", "ever_resident_pids",
                                filters={"role": "database"}, kind="snapshot")
            + fields("lifecycle", "page_loads_s", "page_evictions_s", "page_reloads_s", "created_pages",
                     "reload_ratio", filters={"role": "database"}),
        "access_path": fields("access_path", "direct_fraction", "any_wait_fraction",
                              filters={"role": "database"})
            + [("wait_ns_io_per_fix", "access_path",
                lambda row: (float(row["wait_ns_read_io"]) + float(row["wait_ns_inflight"]))
                / float(row["fixes"]) if n(row, "fixes") else None,
                "interval", {"role": "database"})],
        "page_position": fields("page_residency_and_position", "moved_pids_fraction",
                                filters={"role": "database"}, kind="snapshot")
            + fields("lifecycle", "reload_same_frame", "reload_different_frame", filters={"role": "database"})
            + [("resident_relocations_per_million_fixes", "lifecycle",
                lambda row: 1_000_000 * float(row["resident_relocations_per_fix"])
                if row["resident_relocations_per_fix"] else None, "interval", {"role": "database"})],
        "association": fields("association", "avg_page_fixes_per_txn", "avg_unique_pages_per_txn",
                              "repeat_fraction", "mean_frame_distance", "next_request_page_overlap",
                              filters={"worker": "all"}),
        "io": fields("io_stats", "read_iops", "write_iops", "total_iops", "read_mib_s", "write_mib_s"),
        "memory": fields("memory_stats", "process_rss_mib", "process_pss_mib", "system_available_mib",
                         "swap_used_mib", "database_file_bytes", "database_allocated_bytes", kind="snapshot"),
    }


def stacks():
    frame = fields("frame_use", "unused_fraction", "used_once_fraction", "reused_fraction", kind="snapshot")
    residency = fields("page_residency_and_position", "never_resident_fraction", "continuous_fraction",
                       "single_cycle_fraction", "multiple_episodes_fraction",
                       kind="snapshot", filters={"role": "database"})
    names = ("direct_no_wait", "direct_wait", "jump_no_wait", "jump_wait", "neither_no_wait", "neither_wait")
    path = [(x, "access_path", lambda row, col=f"path_{x}": div(row, col, "fixes"),
            "interval", {"role": "database"}) for x in names]
    distance = [
        ("0", 0, 0), ("1–255", 1, 8), ("256–4,095", 9, 12),
        ("4,096–65,535", 13, 16), ("≥65,536", 17, 32),
    ]
    dists = [(name, "distance_groups", name, "interval", {}) for name, _, _ in distance]
    return {"frame_use_composition": frame, "page_residency_composition": residency,
            "access_path_composition": path, "frame_distance_distribution": dists}, distance


def read_distances(path, groups):
    data, sums = {}, defaultdict(int)
    for row in table(path):
        if row["worker"] != "all" or row["aggregation_type"] != "interval":
            continue
        w = row["window_id"]
        entry = data.setdefault(w, {"window_id": w, "aggregation_type": "interval",
                                    **{name: 0 for name, _, _ in groups}})
        bucket, count = int(row["bucket"]), int(row["pairs"])
        for name, lo, hi in groups:
            if lo <= bucket <= hi:
                entry[name] += count
        sums[w] += count
    return [{k: value if k in ("window_id", "aggregation_type") else value / sums[w] if sums[w] else None
             for k, value in entry.items()} for w, entry in data.items()]


def collect(cases, groups, specs):
    out = []
    for backend, rep, root in cases:
        manifest = json.loads((root / "manifest.json").read_text())
        tables = {name: table(root / f"{name}.csv") for _, name, _, _, _ in specs if name != "distance_groups"}
        tables["distance_groups"] = read_distances(root / "frame_distance.csv", groups)
        for label, filename, field, kind, conditions in specs:
            for row in tables[filename]:
                if row.get("aggregation_type", "snapshot") != kind or not all(
                        row.get(k) == v for k, v in conditions.items()):
                    continue
                if filename == "distance_groups":
                    value = row[field]
                else:
                    value = field(row) if callable(field) else n(row, field)
                out.append({"backend": backend, "repetition": rep, "window_end_s": int(row["window_id"]) * manifest["interval_s"],
                            "aggregation_type": kind, "metric": label, "value": value})
    return out


def aggregate(rows):
    groups = defaultdict(list)
    for row in rows:
        key = tuple(row[k] for k in ("backend", "window_end_s", "aggregation_type", "metric"))
        if row["value"] is not None:
            groups[key].append(row["value"])
        else:
            groups.setdefault(key, [])
    return [{"backend": backend, "window_end_s": t, "aggregation_type": kind, "metric": metric,
             "mean": statistics.mean(values) if values else None,
             "sample_sd": statistics.stdev(values) if len(values) > 1 else None, "n": len(values)}
            for (backend, t, kind, metric), values in sorted(groups.items())]


def export_csv(path, data):
    with path.open("w", encoding="utf-8", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=list(data[0]))
        writer.writeheader()
        writer.writerows(data)


def save(fig, out, name):
    for ext in ("png", "svg"):
        fig.savefig(out / f"{name}.{ext}", dpi=160, bbox_inches="tight")
    plt.close(fig)


def plot_lines(name, specs, data, backends, out):
    fig, axes = plt.subplots(math.ceil(len(specs) / 2), 2, figsize=(12, 3.1 * math.ceil(len(specs) / 2)),
                             squeeze=False, layout="constrained")
    for ax, (metric, *_unused) in zip(axes.flat, specs):
        for backend in backends:
            rows = [r for r in data if r["backend"] == backend and r["metric"] == metric]
            if not rows:
                continue
            x = [r["window_end_s"] for r in rows]
            y = [r["mean"] if r["mean"] is not None else float("nan") for r in rows]
            ax.plot(x, y, label=LABELS[backend], marker="o", linewidth=1.6, markersize=3, color=COLORS[backend])
            if any(r["sample_sd"] is not None for r in rows):
                err = [r["sample_sd"] if r["sample_sd"] is not None else float("nan") for r in rows]
                ax.fill_between(x, [v - sd for v, sd in zip(y, err)], [v + sd for v, sd in zip(y, err)],
                                color=COLORS[backend], alpha=.16)
        ax.set(title=metric.replace("_", " "), xlabel="Elapsed time (s)")
        ax.grid(axis="y", alpha=.22)
    for ax in list(axes.flat)[len(specs):]:
        ax.set_visible(False)
    handles, labels = axes.flat[0].get_legend_handles_labels()
    if handles:
        fig.legend(handles, labels, loc="outside upper center", ncol=min(5, len(backends)))
    save(fig, out, name)


def plot_stack(name, specs, data, backends, out):
    fig, axes = plt.subplots(len(backends), 1, figsize=(10, 2.35 * len(backends)), squeeze=False,
                             layout="constrained", sharex=True)
    palette = ["#355985", "#72a4c6", "#efb96b", "#cc7756", "#74a38d", "#9b86a4"]
    for ax, backend in zip(axes.flat, backends):
        times = sorted({r["window_end_s"] for r in data if r["backend"] == backend
                        and any(metric == r["metric"] for metric, *_ in specs)})
        values = {(r["window_end_s"], r["metric"]): r["mean"] for r in data if r["backend"] == backend}
        matrix = [[values.get((t, metric)) for t in times] for metric, *_ in specs]
        width = (times[1] - times[0]) * .83 if len(times) > 1 else 1
        bottom = [0] * len(times)
        for (metric, *_), vals, color in zip(specs, matrix, palette):
            clean = [v if v is not None else float("nan") for v in vals]
            ax.bar(times, clean, width=width, bottom=bottom, label=metric.replace("_", " "), color=color)
            bottom = [a + b for a, b in zip(bottom, clean)]
        ax.set(title=LABELS[backend], ylim=(0, 1), ylabel="Fraction")
        ax.set_yticks([0, .5, 1], ["0%", "50%", "100%"])
    axes[-1, 0].set_xlabel("Elapsed time (s)")
    handles, labels = axes[0, 0].get_legend_handles_labels()
    fig.legend(handles, labels, loc="outside upper center", ncol=min(3, len(specs)))
    save(fig, out, name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("suite", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--smoke-continuous", action="store_true",
                        help="treat SUITE as one continuous directory and label it smoke")
    args = parser.parse_args()
    if args.smoke_continuous:
        cases = [("hash", 1, args.suite)]
    else:
        order = table(args.suite / "run-order.csv")
        cases = [(r["backend"], int(r["repetition"]), args.suite / f"w{r['warehouses']}" / r["backend"]
                  / f"repeat-{r['repetition']}" / "profile" / "continuous") for r in order]
        if len(cases) not in (1, 15) or len({(b, r) for b, r, _ in cases}) != len(cases):
            parser.error("expected one pilot or 15 complete formal runs")
    if any(not root.is_dir() for _, _, root in cases):
        parser.error("incomplete input: one or more run directories are missing")
    args.output.mkdir(parents=True, exist_ok=True)
    definitions = specifications()
    components, dist = stacks()
    specs = [spec for group in (*definitions.values(), *components.values()) for spec in group]
    raw = collect(cases, dist, specs)
    stats = aggregate(raw)
    export_csv(args.output / "plot_data.csv", raw)
    export_csv(args.output / "plot_statistics.csv", stats)
    backends = list(dict.fromkeys(b for b, _, _ in cases))
    for name, panels in definitions.items():
        plot_lines(name, panels, stats, backends, args.output)
    for name, panels in components.items():
        plot_stack(name, panels, stats, backends, args.output)


if __name__ == "__main__":
    main()
