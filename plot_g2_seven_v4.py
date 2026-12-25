#!/usr/bin/env python3
# -*- coding: utf-8 -*-

from pathlib import Path
from collections import defaultdict
import csv
import math
import sys
import re

import matplotlib
matplotlib.use("Agg")

import matplotlib.pyplot as plt
import numpy as np


# ============================================================
# 1. Configuration
# ============================================================

ROOT = Path(
    "/media/zhangqian/My Passport/24ubuntu/data/"
    "tpcc-seven/bcd8a50ccb254ce2/g2-on.XJWoXRku"
)

if len(sys.argv) > 1:
    ROOT = Path(sys.argv[1]).expanduser()

OUT = ROOT / "figures-g2-v4"

PNG = OUT / "png"
PDF = OUT / "pdf"
CSV = OUT / "csv"

WINDOW = 20
DURATION = 200

TIMES = list(range(WINDOW, DURATION + 1, WINDOW))
IDS = list(range(1, len(TIMES) + 1))

MODES = [
    "hash",
    "hash-spin",
    "calico",
    "lipah",
    "predicache",
    "vmcache",
    "lean-swip",
]

LABEL = {
    "hash": "Hash-slice",
    "hash-spin": "Hash-spin",
    "calico": "Calico",
    "lipah": "LIPAH",
    "predicache": "PrediCache",
    "vmcache": "vmcache",
    "lean-swip": "Lean-swip",
}

COLORS = {
    "hash": "#0072B2",
    "hash-spin": "#92564B",
    "calico": "#009E73",
    "lipah": "#D55E00",
    "predicache": "#CC79A7",
    "vmcache": "#E69F00",
    "lean-swip": "#333333",
}

MARKERS = {
    "hash": "o",
    "hash-spin": "s",
    "calico": "^",
    "lipah": "D",
    "predicache": "v",
    "vmcache": "P",
    "lean-swip": "X",
}

STACK_COLORS = [
    "#0072B2",
    "#92564B",
    "#009E73",
    "#D55E00",
    "#CC79A7",
    "#E69F00",
    "#6653A5",
    "#606060",
]

plt.rcParams.update({
    "font.family": "DejaVu Sans",
    "font.size": 11,
    "axes.titlesize": 13,
    "axes.labelsize": 12,
    "axes.linewidth": 1.0,
    "xtick.labelsize": 10,
    "ytick.labelsize": 10,
    "legend.fontsize": 10,
    "pdf.fonttype": 42,
    "ps.fonttype": 42,
    "savefig.facecolor": "white",
    "figure.facecolor": "white",
    "axes.unicode_minus": False,
})

if not ROOT.is_dir():
    raise SystemExit(f"结果目录不存在：{ROOT}")

for directory in (PNG, PDF, CSV):
    directory.mkdir(parents=True, exist_ok=True)


# ============================================================
# 2. Utility functions
# ============================================================

def read_csv(path):
    path = Path(path)

    if not path.is_file():
        raise FileNotFoundError(path)

    with path.open(
        "r",
        encoding="utf-8-sig",
        newline=""
    ) as f:
        return list(csv.DictReader(f))


def write_csv(path, rows):
    if not rows:
        return

    with Path(path).open(
        "w",
        encoding="utf-8-sig",
        newline=""
    ) as f:
        writer = csv.DictWriter(
            f,
            fieldnames=list(rows[0])
        )
        writer.writeheader()
        writer.writerows(rows)


def fields(line):
    return dict(
        re.findall(r"(\w+)=([^\s]+)", line)
    )


def num(row, key):
    if key not in row:
        raise KeyError(
            f"缺少字段 {key}，已有字段 {list(row)}"
        )

    return float(row[key])


def ratio(a, b):
    if b == 0:
        return math.nan

    return a / b


def mean(values):
    values = [
        float(v) for v in values
        if math.isfinite(float(v))
    ]

    return float(np.mean(values)) if values else math.nan


def percentage(values):
    total = sum(values)

    if total <= 0:
        return [math.nan] * len(values)

    return [
        x * 100.0 / total
        for x in values
    ]


def save_figure(fig, name):
    png = PNG / f"{name}.png"
    pdf = PDF / f"{name}.pdf"

    fig.savefig(
        png,
        dpi=300,
        bbox_inches="tight",
        pad_inches=0.12
    )

    fig.savefig(
        pdf,
        bbox_inches="tight",
        pad_inches=0.12
    )

    plt.close(fig)

    print(f"[FIGURE] {name}")


def window_rows(path, scope, mode):
    rows = read_csv(path)
    result = {}

    for row in rows:

        if row.get("scope") != scope:
            continue

        if row.get("backend", mode) != mode:
            raise ValueError(
                f"机制不匹配 {path}"
            )

        i = int(row["window_id"])

        if i in result:
            raise ValueError(
                f"重复时间窗口 {path} window={i}"
            )

        if row.get("end_s"):
            end = float(row["end_s"])

            if abs(end - i * WINDOW) > 0.001:
                raise ValueError(
                    f"窗口时间不匹配 {path} window={i}"
                )

        result[i] = row

    if sorted(result) != IDS:
        raise ValueError(
            f"时间窗口不完整 {path}\n"
            f"实际 {sorted(result)}\n"
            f"预期 {IDS}"
        )

    return result


# ============================================================
# 3. Locate native profile directories
# ============================================================

CASES = defaultdict(list)

for file in sorted(
    ROOT.rglob("profile/summary/access_method.csv")
):
    summary = file.parent
    case = summary.parent.parent

    rows = read_csv(file)

    if not rows:
        continue

    backend = rows[0]["backend"]

    if backend not in MODES:
        continue

    if not (case / "run.log").is_file():
        print("[WARN] 缺少 run.log", case)
        continue

    CASES[backend].append(case)


print()
print("=" * 72)
print("TPC-C G2-16K figures")
print("Input :", ROOT)
print("Output:", OUT)
print("=" * 72)

for mode in MODES:
    print(
        f"{LABEL[mode]:14s}"
        f" cases = {len(CASES[mode])}"
    )

missing = [
    mode for mode in MODES
    if not CASES[mode]
]

if missing:
    raise SystemExit(
        f"没有找到以下机制的统计目录：{missing}"
    )


# ============================================================
# 4. Performance metrics
# ============================================================

performance = defaultdict(list)

perf_file = ROOT / "performance-windows.csv"

if perf_file.is_file():

    print()
    print("[INFO] 使用 performance-windows.csv")

    rows = read_csv(perf_file)

    for row in rows:

        backend = row["backend"]

        if backend not in MODES:
            continue

        end = int(float(row["end_s"]))

        if end not in TIMES:
            continue

        throughput = num(row, "throughput_ops_s") / 1000

        avg_latency = num(row, "avg_latency_us") / 1000

        p99_latency = num(row, "p99_latency_us") / 1000

        abort_rate = num(row, "abort_rate") * 100

        values = {
            "throughput": throughput,
            "avg_latency": avg_latency,
            "p99_latency": p99_latency,
            "abort_rate": abort_rate,
        }

        for metric, value in values.items():

            performance[
                metric, backend, end
            ].append(value)

else:

    print()
    print("[INFO] 从 transactions.csv 和 run.log 计算性能")

    for backend in MODES:

        for case in CASES[backend]:

            summary = case / "profile" / "summary"

            tx = window_rows(
                summary / "transactions.csv",
                "interval",
                backend
            )

            log = (
                case / "run.log"
            ).read_text(
                encoding="utf-8",
                errors="replace"
            ).splitlines()

            latency = {}

            for line in log:

                if line.startswith("tpcc_window_latency "):

                    info = fields(line)

                    i = int(info["window_id"])

                    latency[i] = info

            for i in IDS:

                row = tx[i]

                commits = int(row["commits"])

                aborted = (
                    int(row["sys_aborts"])
                    + int(row["user_aborts"])
                )

                end = i * WINDOW

                if i not in latency:
                    raise ValueError(
                        f"{backend} 缺少第 {i} 窗口延迟"
                    )

                values = {
                    "throughput":
                        commits / WINDOW / 1000,

                    "avg_latency":
                        float(
                            latency[i]["avg_latency_us"]
                        ) / 1000,

                    "p99_latency":
                        float(
                            latency[i]["p99_latency_us"]
                        ) / 1000,

                    "abort_rate":
                        ratio(
                            aborted * 100,
                            commits + aborted
                        ),
                }

                for metric, value in values.items():

                    performance[
                        metric, backend, end
                    ].append(value)


PERF_NAMES = [
    "throughput",
    "avg_latency",
    "p99_latency",
    "abort_rate",
]

for metric in PERF_NAMES:

    for backend in MODES:

        for end in TIMES:

            if not performance[metric, backend, end]:

                raise ValueError(
                    f"缺少性能数据 "
                    f"{metric} {backend} {end}s"
                )


perf_export = []

for backend in MODES:

    for end in TIMES:

        perf_export.append({
            "backend": backend,
            "window_start_s": end - WINDOW,
            "window_end_s": end,

            "throughput_ktps":
                mean(performance[
                    "throughput", backend, end
                ]),

            "avg_latency_ms":
                mean(performance[
                    "avg_latency", backend, end
                ]),

            "p99_latency_ms":
                mean(performance[
                    "p99_latency", backend, end
                ]),

            "abort_rate_percent":
                mean(performance[
                    "abort_rate", backend, end
                ]),
        })


write_csv(
    CSV / "performance.csv",
    perf_export
)


# ============================================================
# 5. Performance line charts
# ============================================================

def plot_performance(metric, title, ylabel):

    fig, ax = plt.subplots(figsize=(11.2, 6.4))

    for backend in MODES:

        y = [
            mean(performance[metric, backend, t])
            for t in TIMES
        ]

        x = list(TIMES)

        # The origin is a plotting reference only.
        if metric == "throughput":
            x = [0] + x
            y = [0.0] + y

        ax.plot(
            x,
            y,
            label=LABEL[backend],
            color=COLORS[backend],
            marker=MARKERS[backend],
            markersize=5.8,
            linewidth=2.1,
            markeredgewidth=0.5,
            clip_on=False,
        )

    ax.set_xlim(0, DURATION)
    ax.set_ylim(bottom=0)

    ax.set_xticks(
        list(range(0, DURATION + 1, WINDOW))
    )

    ax.set_xlabel(
        "Time (s)",
        fontsize=13
    )

    ax.set_ylabel(
        ylabel,
        fontsize=13
    )

    ax.set_title(
        f"TPC-C   |   G2-16K   |   {title}",
        fontsize=15,
        pad=12
    )

    ax.grid(
        True,
        linestyle="--",
        linewidth=0.7,
        alpha=0.30
    )

    ax.set_axisbelow(True)

    handles, labels = ax.get_legend_handles_labels()

    fig.legend(
        handles,
        labels,
        loc="upper center",
        bbox_to_anchor=(0.5, 0.99),
        ncol=4,
        frameon=True,
        fontsize=11,
        columnspacing=1.8,
        handlelength=2.4,
    )

    fig.subplots_adjust(
        left=0.115,
        right=0.975,
        top=0.79,
        bottom=0.14,
    )

    save_figure(fig, metric)


plot_performance(
    "throughput",
    "Throughput",
    "Committed throughput (kTPS)"
)

plot_performance(
    "avg_latency",
    "Average latency",
    "Average latency (ms)"
)

plot_performance(
    "p99_latency",
    "P99 latency",
    "P99 latency (ms)"
)

plot_performance(
    "abort_rate",
    "Abort rate",
    "Abort rate (%)"
)


# ============================================================
# 6. Management cost definitions
# ============================================================

COST_KEYS = [
    "alloc",
    "mapping",
    "reference",
    "move",
    "translation",
    "validate",
]

ALLOWED = {
    "hash": {
        "mapping",
        "translation",
    },

    "hash-spin": {
        "mapping",
        "translation",
    },

    "calico": {
        "alloc",
        "mapping",
        "translation",
    },

    "lipah": {
        "alloc",
        "mapping",
        "reference",
        "translation",
        "validate",
    },

    "lean-swip": {
        "alloc",
        "reference",
        "validate",
    },

    "vmcache": {
        "alloc",
        "move",
    },

    "predicache": {
        "alloc",
        "mapping",
        "move",
        "validate",
    },
}

DETAIL_KEYS = [
    "common_frame",
    "direct_address",
    "io",
    "page_latch",
    "flight_wait",
    "retry",
]

LOCK_KEYS = [
    "mapping_contention",
    "reference_contention",
]

SPACE_KEYS = [
    "mapping_byte_seconds",
    "descriptor_byte_seconds",
    "aux_byte_seconds",
]

PATH_KEYS = [
    "path_direct_no_wait",
    "path_direct_wait",
    "path_chasing_no_wait",
    "path_chasing_wait",
]

RESIDENCY_KEYS = [
    "residency_never_resident_pids",
    "residency_continuous_pids",
    "residency_single_cycle_pids",
    "residency_multiple_episodes_pids",
]

FRAME_KEYS = [
    "unused",
    "used_once",
    "reused",
]


# ============================================================
# 7. Read all profile metrics
# ============================================================

data = defaultdict(list)
audit = []

has_detail = True


def record(metric, backend, i, values):

    data[
        metric, backend, i
    ].append(
        np.asarray(values, dtype=float)
    )


for backend in MODES:

    for case in CASES[backend]:

        summary = case / "profile" / "summary"

        print()
        print("[READ]", backend)
        print(summary)

        frames = window_rows(
            summary / "frame_use.csv",
            "snapshot",
            backend
        )

        residency = window_rows(
            summary / "page_residency.csv",
            "snapshot",
            backend
        )

        access = window_rows(
            summary / "access_method.csv",
            "interval",
            backend
        )

        costs = window_rows(
            summary / "manage_overhead.csv",
            "interval",
            backend
        )

        space = window_rows(
            summary / "space_overhead.csv",
            "interval",
            backend
        )

        detail_path = summary / "management_detail.csv"

        model_path = summary / "management-model"

        details = None

        if detail_path.is_file():

            details = window_rows(
                detail_path,
                "interval",
                backend
            )

            if model_path.is_file():
                print(
                    "[MODEL]",
                    model_path.read_text().strip()
                )

        else:

            has_detail = False

            print(
                "[WARN] 未找到 management_detail.csv",
                backend
            )

        for i in IDS:

            # -----------------------------------------------
            # Frame use
            # -----------------------------------------------

            f = frames[i]

            frame_values = [
                num(f, k) for k in FRAME_KEYS
            ]

            total_frames = num(f, "frames_total")

            if sum(frame_values) != total_frames:
                raise ValueError(
                    f"{backend} frame_use 第{i}窗口计数不一致"
                )

            record(
                "frame_use",
                backend,
                i,
                percentage(frame_values)
            )

            # -----------------------------------------------
            # Page residency
            # -----------------------------------------------

            r = residency[i]

            residency_values = [
                num(r, k)
                for k in RESIDENCY_KEYS
            ]

            record(
                "page_residency",
                backend,
                i,
                percentage(residency_values)
            )

            # -----------------------------------------------
            # Page access
            # -----------------------------------------------

            a = access[i]

            access_values = [
                num(a, k)
                for k in PATH_KEYS
            ]

            fixes = sum(access_values)

            if fixes <= 0:
                raise ValueError(
                    f"{backend} 第{i}窗口成功 fix 数为0"
                )

            record(
                "access_method",
                backend,
                i,
                percentage(access_values)
            )

            # -----------------------------------------------
            # Six management costs
            # -----------------------------------------------

            c = costs[i]

            cost_values = [
                num(c, k + "_cycles")
                for k in COST_KEYS
            ]

            for name, value in zip(
                COST_KEYS,
                cost_values
            ):

                if value < 0:
                    raise ValueError(
                        f"{backend} {name} 出现负值"
                    )

                if (
                    details is not None
                    and name not in ALLOWED[backend]
                    and value != 0
                ):
                    raise ValueError(
                        f"检测到不符合统计口径的非零项："
                        f"{backend}, window={i}, "
                        f"{name}={value}"
                    )

            normalized_cost = [
                value / fixes
                for value in cost_values
            ]

            record(
                "manage_overhead",
                backend,
                i,
                normalized_cost
            )

            # -----------------------------------------------
            # Management space and space overhead
            # -----------------------------------------------

            s = space[i]

            duration = num(s, "duration_s")
            space_fixes = num(s, "successful_fixes")

            if duration <= 0:
                raise ValueError(
                    f"{backend} 空间统计窗口长度异常"
                )

            if space_fixes != fixes:
                raise ValueError(
                    f"{backend} 第{i}窗口 fix 分母不一致 "
                    f"{space_fixes} != {fixes}"
                )

            space_area = [
                num(s, k)
                for k in SPACE_KEYS
            ]

            measured_area = num(
                s,
                "management_byte_seconds"
            )

            if not math.isclose(
                sum(space_area),
                measured_area,
                rel_tol=1e-7,
                abs_tol=1e-5
            ):
                raise ValueError(
                    f"{backend} 第{i}窗口管理空间分项不一致"
                )

            # Average management metadata footprint in MiB.
            management_space = [
                value / duration / (1024 ** 2)
                for value in space_area
            ]

            # Byte-seconds per successful fix.
            space_overhead = [
                value / fixes
                for value in space_area
            ]

            record(
                "management_space",
                backend,
                i,
                management_space
            )

            record(
                "space_overhead",
                backend,
                i,
                space_overhead
            )

            # -----------------------------------------------
            # Optional diagnostic costs
            # -----------------------------------------------

            if details is not None:

                d = details[i]

                diagnostic_values = [
                    num(d, k + "_cycles") / fixes
                    for k in DETAIL_KEYS
                ]

                lock_values = [
                    num(d, k + "_cycles") / fixes
                    for k in LOCK_KEYS
                ]

                if lock_values[0] > normalized_cost[1] + 1e-8:
                    raise ValueError(
                        f"{backend} Mapping 争用超过 Mapping 总量"
                    )

                if lock_values[1] > normalized_cost[2] + 1e-8:
                    raise ValueError(
                        f"{backend} Reference 争用超过 Reference 总量"
                    )

                record(
                    "management_detail",
                    backend,
                    i,
                    diagnostic_values
                )

                record(
                    "lock_contention",
                    backend,
                    i,
                    lock_values
                )

            # -----------------------------------------------
            # Export audit results
            # -----------------------------------------------

            audit_row = {
                "backend": backend,
                "case": str(case),
                "window_id": i,
                "start_s": (i - 1) * WINDOW,
                "end_s": i * WINDOW,
                "successful_fixes": int(fixes),
                "frames_total": int(total_frames),
                "frames_used_percent":
                    100 * (
                        total_frames - frame_values[0]
                    ) / total_frames,
                "management_space_mib":
                    sum(management_space),
                "space_overhead":
                    sum(space_overhead),
                "management_cycles_per_fix":
                    sum(normalized_cost),
            }

            for k, value in zip(
                COST_KEYS,
                normalized_cost
            ):
                audit_row[k + "_cycles_per_fix"] = value

            if details is not None:

                for k, value in zip(
                    DETAIL_KEYS,
                    diagnostic_values
                ):
                    audit_row[k + "_cycles_per_fix"] = value

                for k, value in zip(
                    LOCK_KEYS,
                    lock_values
                ):
                    audit_row[k + "_cycles_per_fix"] = value

            audit.append(audit_row)


# ============================================================
# 8. Aggregate replicated runs if present
# ============================================================

def get_values(metric, backend, window_id):

    samples = data[
        metric, backend, window_id
    ]

    if not samples:
        raise ValueError(
            f"缺少数据 {metric} {backend} {window_id}"
        )

    return np.mean(
        np.stack(samples),
        axis=0
    )


# ============================================================
# 9. Stacked bar chart
# ============================================================

def plot_stacked(
    metric,
    title,
    categories,
    ylabel,
    colors,
    percent=False,
    snapshot=False,
    footnote=None,
):

    fig, axes = plt.subplots(
        2,
        5,
        figsize=(22, 9.3),
        sharey=True
    )

    axes = axes.flatten()

    x = np.arange(len(MODES))

    max_total = 0.0
    export_rows = []

    for idx, i in enumerate(IDS):

        ax = axes[idx]

        matrix = np.stack([
            get_values(
                metric,
                backend,
                i
            )
            for backend in MODES
        ])

        if matrix.shape[1] != len(categories):

            raise ValueError(
                f"{metric} 分类数量不匹配"
            )

        bottom = np.zeros(len(MODES))

        for j, category in enumerate(categories):

            values = matrix[:, j]

            ax.bar(
                x,
                values,
                bottom=bottom,
                width=0.76,
                color=colors[j],
                label=category,
                edgecolor="white",
                linewidth=0.15,
                zorder=3,
            )

            bottom += values

        if np.any(np.isfinite(bottom)):
            max_total = max(
                max_total,
                float(np.nanmax(bottom))
            )

        for k, backend in enumerate(MODES):

            row = {
                "backend": backend,
                "window_id": i,
                "start_s": (i - 1) * WINDOW,
                "end_s": i * WINDOW,
            }

            for j, category in enumerate(categories):

                row[category] = matrix[k, j]

            row["total"] = bottom[k]

            export_rows.append(row)

        if snapshot:

            subtitle = f"t = {i * WINDOW} s"

        else:

            subtitle = (
                f"{(i-1) * WINDOW}"
                f"–{i * WINDOW} s"
            )

        ax.set_title(
            subtitle,
            fontsize=12,
            pad=7
        )

        ax.set_xticks(x)

        ax.set_xticklabels(
            [LABEL[m] for m in MODES],
            rotation=49,
            ha="right",
            fontsize=9
        )

        ax.set_xlim(
            -0.60,
            len(MODES) - 0.40
        )

        ax.grid(
            axis="y",
            linestyle="--",
            linewidth=0.7,
            alpha=0.35,
            zorder=0
        )

        ax.set_axisbelow(True)

        if idx % 5 == 0:
            ax.set_ylabel(
                ylabel,
                fontsize=11
            )

        if percent:

            ax.set_ylim(0, 100)

            ax.set_yticks([
                0, 20, 40, 60, 80, 100
            ])

            ax.set_yticklabels([
                "0%",
                "20%",
                "40%",
                "60%",
                "80%",
                "100%",
            ])

    if not percent:

        ymax = (
            max_total * 1.12
            if max_total > 0
            else 1.0
        )

        for ax in axes:
            ax.set_ylim(0, ymax)

    handles, labels = axes[0].get_legend_handles_labels()

    fig.suptitle(
        f"TPC-C   |   G2-16K   |   {title}",
        fontsize=18,
        y=0.995
    )

    fig.legend(
        handles,
        labels,
        loc="upper center",
        bbox_to_anchor=(0.5, 0.947),
        ncol=min(len(categories), 6),
        frameon=False,
        fontsize=12,
        handlelength=2.0,
        columnspacing=1.7,
    )

    fig.subplots_adjust(
        left=0.055,
        right=0.99,
        top=0.84,
        bottom=0.125,
        hspace=0.62,
        wspace=0.105,
    )

    if footnote:

        fig.text(
            0.5,
            0.013,
            footnote,
            ha="center",
            fontsize=10
        )

    save_figure(fig, metric)

    write_csv(
        CSV / f"{metric}.csv",
        export_rows
    )


# ============================================================
# 10. Frame use
# ============================================================

plot_stacked(
    metric="frame_use",
    title="Frame use",
    categories=[
        "Unused",
        "Used once",
        "Reused",
    ],
    ylabel="Share of frames or virtual slots (%)",
    colors=[
        "#B8BEC6",
        "#0072B2",
        "#009E73",
    ],
    percent=True,
    snapshot=True,
    footnote=(
        "vmcache reports virtual slots; "
        "the other mechanisms report physical frames."
    ),
)


# ============================================================
# 11. Page residency
# ============================================================

plot_stacked(
    metric="page_residency",
    title="Page residency",
    categories=[
        "Never resident",
        "Continuous",
        "Single cycle",
        "Multiple episodes",
    ],
    ylabel="Share of pages (%)",
    colors=[
        "#0072B2",
        "#009E73",
        "#D55E00",
        "#CC79A7",
    ],
    percent=True,
    snapshot=True,
)


# ============================================================
# 12. Access method
# ============================================================

plot_stacked(
    metric="access_method",
    title="Page access paths",
    categories=[
        "Direct / no wait",
        "Direct / wait",
        "Chasing / no wait",
        "Chasing / wait",
    ],
    ylabel="Share of successful fixes (%)",
    colors=[
        "#0072B2",
        "#009E73",
        "#D55E00",
        "#CC79A7",
    ],
    percent=True,
)


# ============================================================
# 13. Six management overhead categories
# ============================================================

plot_stacked(
    metric="manage_overhead",
    title="Management overhead",
    categories=[
        "Alloc",
        "Mapping",
        "Reference",
        "Move",
        "Translation",
        "Validate",
    ],
    ylabel="CPU cycles / successful fix",
    colors=[
        "#0072B2",
        "#92564B",
        "#009E73",
        "#D55E00",
        "#CC79A7",
        "#E69F00",
    ],
)


# ============================================================
# 14. Management metadata footprint
# ============================================================

SPACE_LABELS = [
    "Mapping / resident directory",
    "Frame descriptors",
    "Auxiliary structures",
]

SPACE_COLORS = [
    "#0072B2",
    "#009E73",
    "#D55E00",
]

plot_stacked(
    metric="management_space",
    title="Management space",
    categories=SPACE_LABELS,
    ylabel="Average management space (MiB)",
    colors=SPACE_COLORS,
)


# ============================================================
# 15. Amortized space overhead
# ============================================================

plot_stacked(
    metric="space_overhead",
    title="Space overhead",
    categories=SPACE_LABELS,
    ylabel="Byte-seconds / successful fix",
    colors=SPACE_COLORS,
)


# ============================================================
# 16. Additional management diagnostics
# ============================================================

if has_detail:

    plot_stacked(
        metric="management_detail",
        title="Frame management and wait time",
        categories=[
            "Common frame",
            "Direct address",
            "I/O",
            "Page latch",
            "In-flight wait",
            "Retry",
        ],
        ylabel="TSC ticks / successful fix",
        colors=[
            "#0072B2",
            "#009E73",
            "#D55E00",
            "#CC79A7",
            "#E69F00",
            "#6653A5",
        ],
    )

    plot_stacked(
        metric="lock_contention",
        title="Lock contention",
        categories=[
            "Mapping contention",
            "Reference contention",
        ],
        ylabel="TSC ticks / successful fix",
        colors=[
            "#92564B",
            "#009E73",
        ],
        footnote=(
            "Contention is already included in "
            "Mapping and Reference."
        ),
    )

else:

    print()
    print(
        "[WARN] 部分机制缺少 management_detail.csv，"
        "跳过两张辅助诊断图。"
    )


# ============================================================
# 17. Export combined audit CSV
# ============================================================

if audit:

    keys = list(
        dict.fromkeys(
            key
            for row in audit
            for key in row
        )
    )

    with (
        CSV / "g2-all-metrics-audit.csv"
    ).open(
        "w",
        encoding="utf-8-sig",
        newline=""
    ) as f:

        writer = csv.DictWriter(
            f,
            fieldnames=keys
        )

        writer.writeheader()
        writer.writerows(audit)


# ============================================================
# 18. Print management overhead summary
# ============================================================

print()
print("=" * 112)
print("Management overhead — weighted cycles / successful fix")
print("=" * 112)

header = (
    f"{'Backend':14s}"
    f"{'Alloc':>12s}"
    f"{'Mapping':>12s}"
    f"{'Reference':>12s}"
    f"{'Move':>12s}"
    f"{'Translation':>14s}"
    f"{'Validate':>12s}"
    f"{'Total':>12s}"
)

print(header)
print("-" * 112)

summary_export = []

for backend in MODES:

    rows = [
        row for row in audit
        if row["backend"] == backend
    ]

    total_fixes = sum(
        r["successful_fixes"]
        for r in rows
    )

    values = []

    for key in COST_KEYS:

        weighted = sum(
            r[key + "_cycles_per_fix"]
            * r["successful_fixes"]
            for r in rows
        )

        values.append(
            weighted / total_fixes
        )

    print(
        f"{LABEL[backend]:14s}"
        f"{values[0]:12.2f}"
        f"{values[1]:12.2f}"
        f"{values[2]:12.2f}"
        f"{values[3]:12.2f}"
        f"{values[4]:14.2f}"
        f"{values[5]:12.2f}"
        f"{sum(values):12.2f}"
    )

    summary_export.append({
        "backend": backend,
        "successful_fixes": total_fixes,
        **dict(zip(COST_KEYS, values)),
        "total_cycles_per_fix": sum(values),
    })


write_csv(
    CSV / "management-overhead-summary.csv",
    summary_export
)


print("=" * 112)

print()
print("绘图完成")
print("PNG目录：", PNG)
print("PDF目录：", PDF)
print("CSV目录：", CSV)
print()

print("PNG图片数量：", len(list(PNG.glob("*.png"))))
print("PDF图片数量：", len(list(PDF.glob("*.pdf"))))

