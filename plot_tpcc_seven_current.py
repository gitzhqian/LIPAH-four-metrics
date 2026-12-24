#!/usr/bin/env python3
import argparse
import csv
import math
import re
from collections import defaultdict
from pathlib import Path

import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np

MODES = [
    "hash", "hash-spin", "calico", "lipah", "predicache",
    "vmcache", "lean-swip",
]
NAMES = [
    "Hash", "Hash-spin", "Calico", "LIPAH", "PrediCache",
    "vmcache", "lean-swip",
]
COLORS = [
    "#0072B2", "#8C564B", "#009E73", "#D55E00", "#CC79A7",
    "#E69F00", "#333333",
]
PATHS = [
    "path_direct_no_wait", "path_direct_wait",
    "path_chasing_no_wait", "path_chasing_wait",
]


def read(path):
    with path.open(newline="", encoding="utf-8-sig") as f:
        return list(csv.DictReader(f))


def fields(line):
    return dict(re.findall(r"(\w+)=(\S+)", line))


def average(values):
    return float(np.mean(values)) if values else math.nan


def save(fig, dest):
    fig.savefig(dest.with_suffix(".png"), dpi=200, bbox_inches="tight")
    fig.savefig(dest.with_suffix(".pdf"), bbox_inches="tight")
    plt.close(fig)


def choose(root, group, explicit):
    if explicit:
        return Path(explicit).expanduser().resolve()

    candidates = []
    for p in root.glob(group + ".*"):
        perf = p / "performance.csv"
        if not perf.exists():
            continue
        rows = read(perf)
        scales = [1, 2, 3] if group == "g1-off" else [8]
        expected = {(b, w) for b in MODES for w in scales}
        present = {(r["backend"], int(r["warehouses"])) for r in rows}
        if expected <= present:
            candidates.append(p)

    if not candidates:
        raise ValueError(f"找不到完成七种机制测试的 {group} 目录")

    candidates.sort(key=lambda p: (p / "performance.csv").stat().st_mtime)
    if len(candidates) > 1:
        print(f"{group} 有 {len(candidates)} 轮，选择最近完整目录 {candidates[-1]}")
    return candidates[-1]


def performance(source, dest, group):
    buckets = defaultdict(list)
    is_g1 = group == "g1-off"

    for case in sorted(source.glob("w*/*/r*")):
        backend = case.parent.name
        if backend not in MODES or not (case / "run.log").exists():
            continue

        lines = (case / "run.log").read_text(errors="replace").splitlines()
        total = fields(next(
            s for s in lines if s.startswith("tpcc_metrics ")
        ))

        if is_g1:
            records = [(int(case.parents[1].name[1:]), total)]
        else:
            tx = read(case / "profile/summary/transactions.csv")
            latency = {
                fields(s)["window_id"]: fields(s)
                for s in lines if s.startswith("tpcc_window_latency ")
            }
            records = []
            for r in tx:
                if r["scope"] == "interval":
                    combined = dict(r)
                    for k in ["avg_latency_us", "p99_latency_us"]:
                        combined[k] = latency[r["window_id"]][k]
                    records.append((int(r["window_id"]) * 20, combined))

            for k in ["commits", "sys_aborts", "user_aborts"]:
                if sum(int(r[k]) for r in tx) != int(total[k]):
                    raise ValueError(f"事务窗口与总量不一致 {case} {k}")

        for x, r in records:
            commits = int(r["commits"])
            aborts = int(r["sys_aborts"]) + int(r["user_aborts"])
            seconds = float(r["elapsed_s"]) if is_g1 else 20
            values = [
                commits / seconds / 1000,
                float(r["avg_latency_us"]) / 1000,
                float(r["p99_latency_us"]) / 1000,
                100 * aborts / max(1, commits + aborts),
            ]
            keys = ["throughput", "avg_latency", "p99_latency", "abort_rate"]
            for key, value in zip(keys, values):
                if not commits and key != "abort_rate":
                    value = math.nan
                buckets[key, backend, x].append(value)

    with (dest / "performance-plotted.csv").open("w", newline="") as f:
        writer = csv.writer(f)
        writer.writerow(["metric", "backend", "x", "mean", "repeats"])
        for (key, backend, x), values in sorted(buckets.items()):
            writer.writerow([key, backend, x, average(values), len(values)])

    metrics = [
        ("throughput", "Committed throughput (kTPS)"),
        ("avg_latency", "Mean committed latency (ms)"),
        ("p99_latency", "P99 committed latency (ms)"),
        ("abort_rate", "Abort rate (%)"),
    ]
    for key, unit in metrics:
        fig, ax = plt.subplots(figsize=(9, 4.8))
        for backend, label, color in zip(MODES, NAMES, COLORS):
            xs = sorted(
                x for k, b, x in buckets if k == key and b == backend
            )
            ys = [average(buckets[key, backend, x]) for x in xs]
            plot_xs = xs
            # G1 throughput origin reference
            if key == "throughput" and xs and xs[0] > 0:
                plot_xs = [0] + list(plot_xs)
                ys = [0.0] + list(ys)
            ax.plot(
                plot_xs, ys, marker="o", markersize=4,
                color=color, label=label,
            )

        ax.set(
            xlabel="Worker threads (= warehouses)" if is_g1 else "Window end (s), 20 s averages",
            ylabel=unit,
            title=f"{group} | {key}",
            ylim=(0, None),
        )
        ax.set_xlim(0, 3 if is_g1 else 200)
        ax.set_ylim(bottom=0)
        ax.set_xticks([0, 1, 2, 3] if is_g1 else range(0, 201, 20))
        ax.grid(alpha=.25)
        ax.legend(
            ncol=4, fontsize=9,
            loc="upper center", bbox_to_anchor=(.5, 1.25),
        )
        if key == "throughput":
            ax.text(
                0.5, -0.20,
                "(0, 0) is an added plotting reference point.",
                transform=ax.transAxes, ha="center", fontsize=9,
            )
        fig.tight_layout()
        save(fig, dest / key)


def stacked(source, dest):
    specs = {
        "frame_use": (
            ["unused", "used_once", "reused"],
            ["Unused", "Used once", "Reused"],
            True,
        ),
        "page_residency": (
            [
                "residency_never_resident_pids",
                "residency_continuous_pids",
                "residency_single_cycle_pids",
                "residency_multiple_episodes_pids",
            ],
            ["Never resident", "Continuous", "Single cycle", "Multiple episodes"],
            True,
        ),
        "access_method": (
            PATHS,
            ["Direct / no wait", "Direct / wait",
             "Chasing / no wait", "Chasing / wait"],
            True,
        ),
        "manage_overhead": (
            [
                name + "_cycles"
                for name in [
                    "alloc", "mapping", "reference",
                    "move", "translation", "validate",
                ]
            ],
            ["Alloc", "Mapping", "Reference", "Move", "Translation", "Validate"],
            False,
        ),
        "space_overhead": (
            [],
            ["Mapping / resident directory",
             "Frame descriptors", "Auxiliary structures"],
            False,
        ),
    }

    for metric, (columns, labels, percent) in specs.items():
        if metric == "space_overhead":
            continue
        buckets = defaultdict(list)

        for case in sorted(source.glob("w8/*/r*")):
            backend = case.parent.name
            if backend not in MODES:
                continue
            summary = case / "profile/summary"
            access = {
                int(r["window_id"]): r
                for r in read(summary / "access_method.csv")
                if r["scope"] == "interval"
            }
            if sorted(access) != list(range(1, 11)):
                raise ValueError(f"缺少完整的十个时间窗 {case}")

            if metric != "space_overhead":
                rows = [
                    r for r in read(summary / (metric + ".csv"))
                    if r["scope"] in ("interval", "snapshot")
                ]
                for r in rows:
                    i = int(r["window_id"])
                    values = np.array([float(r[k]) for k in columns])
                    denominator = (
                        sum(values) if percent
                        else sum(float(access[i][k]) for k in PATHS)
                    )
                    if denominator:
                        values = values * (100 if percent else 1) / denominator
                    else:
                        values = values * math.nan
                    buckets[backend, i].append(values)

            elif backend.startswith("lean-"):
                samples = read(summary / "lean_space_samples.csv")
                for i in range(1, 11):
                    area = np.zeros(3)
                    for a, b in zip(samples, samples[1:]):
                        dt = max(
                            0,
                            min(float(b["elapsed_s"]), i * 20)
                            - max(float(a["elapsed_s"]), (i - 1) * 20),
                        )
                        parts = np.array([
                            float(a["resident_directory_bytes"]),
                            float(a["frame_descriptors_bytes"]),
                            float(a["roots_replacement_bytes"])
                            + float(a["inflight_bytes"]),
                        ])
                        area += dt * parts
                    fixes = sum(float(access[i][k]) for k in PATHS)
                    buckets[backend, i].append(
                        area / fixes if fixes else area * math.nan
                    )

            else:
                rows = read(summary / "frame_space.csv")
                by_time = {
                    int(float(r["end_s"])): r for r in rows
                }
                for i in range(1, 11):
                    a, b = by_time[(i - 1) * 20], by_time[i * 20]
                    # 20 秒窗口，两端值取平均后乘以时间。
                    area = 10 * np.array([
                        float(a[k]) + float(b[k])
                        for k in [
                            "mapping_bytes", "descriptor_bytes", "aux_bytes"
                        ]
                    ])
                    fixes = sum(float(access[i][k]) for k in PATHS)
                    buckets[backend, i].append(
                        area / fixes if fixes else area * math.nan
                    )

        with (dest / (metric + "-plotted.csv")).open("w", newline="") as f:
            writer = csv.writer(f)
            writer.writerow(["backend", "window_end_s", *labels, "repeats"])
            for (backend, i), values in sorted(buckets.items()):
                writer.writerow([
                    backend, i * 20,
                    *np.mean(values, axis=0), len(values),
                ])

        fig, axes = plt.subplots(2, 5, figsize=(20, 8), sharey=True)
        for i, ax in enumerate(axes.flat, 1):
            bottoms = np.zeros(len(MODES))
            for k, label in enumerate(labels):
                values = [
                    np.mean(buckets[b, i], axis=0)[k]
                    if buckets[b, i] else math.nan
                    for b in MODES
                ]
                ax.bar(
                    np.arange(len(MODES)), values,
                    bottom=bottoms, color=COLORS[k], label=label,
                )
                bottoms += values

            title = (
                f"t = {i * 20} s"
                if metric in ("frame_use", "page_residency")
                else f"{(i - 1) * 20}–{i * 20} s"
            )
            ax.set_title(title)
            ax.set_xticks(range(len(MODES)), NAMES, rotation=55, ha="right")
            ax.grid(axis="y", alpha=.2)
            ax.set_axisbelow(True)
            if percent:
                ax.set_ylim(0, 100)

        unit = (
            "Share (%)" if percent
            else "CPU cycles / successful fix"
            if metric == "manage_overhead"
            else "Byte·seconds / successful fix"
        )
        axes[0, 0].set_ylabel(unit)
        axes[1, 0].set_ylabel(unit)
        fig.legend(
            *axes[0, 0].get_legend_handles_labels(),
            loc="upper center", ncol=len(labels), fontsize=10,
        )

        note = ""
        if metric == "frame_use":
            note = (
                "vmcache uses virtual slots; "
                "other mechanisms use physical frames."
            )
        elif metric == "space_overhead":
            note = (
                "Native space estimates use endpoint averages; "
                "Lean uses 250 ms samples."
            )

        fig.suptitle(f"g2-on | {metric}", y=.94)
        fig.text(.5, .01, note, ha="center", fontsize=10)
        fig.tight_layout(rect=(0, .045, 1, .9))
        save(fig, dest / metric)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "root", nargs="?",
        default="/media/zhangqian/My Passport/24ubuntu/data/tpcc-seven",
    )
    parser.add_argument("-o", "--output")
    for name in ["g2-on", "g2-off", "g1-off"]:
        parser.add_argument("--" + name)
    args = parser.parse_args()

    root = Path(args.root).expanduser().resolve()
    output = (
        Path(args.output).expanduser().resolve()
        if args.output else root / "figures"
    )


    source = root
    if not (source / "performance.csv").is_file():
        raise ValueError(
            f"请传入包含 performance.csv 的 G2-on 结果目录 {source}"
        )

    rows = read(source / "performance.csv")
    modes = {r["backend"] for r in rows}

    if modes != set(MODES):
        raise ValueError(f"七种机制不匹配 {sorted(modes)}")

    if not all(
        r.get("cc") == "lipah_native_nowait_2pl_v1"
        for r in rows
    ):
        raise ValueError("结果中的事务引擎与本次 Native 测试不一致")

    dest = output / "g2-on"
    dest.mkdir(parents=True, exist_ok=True)
    (dest / "source.txt").write_text(str(source) + "\n")

    print("读取实验目录", source)
    performance(source, dest, "g2-on")
    stacked(source, dest)

    import runpy
    import sys

    helpers = Path(__file__).resolve().parent / "lipah/scripts"
    sys.path.insert(0, str(helpers))

    # 两张空间图共用 Space v3 的采样积分和校验逻辑
    space_plot = runpy.run_path(str(helpers / "plot-space.py"))
    space_plot["plot"](source, dest)

    print(f"图像和绘图数据已保存到 {output}")


if __name__ == "__main__":
    main()
