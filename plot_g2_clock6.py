#!/usr/bin/env python3

from pathlib import Path
import sys
import math
import numpy as np
import pandas as pd

import matplotlib
matplotlib.use("Agg")

import matplotlib.pyplot as plt
from matplotlib.backends.backend_pdf import PdfPages

# ============================================================
# 1. Experiment configuration
# ============================================================

ROOT = Path(
    "/media/zhangqian/My Passport/24ubuntu/data/"
    "tpcc-seven/2c82154752bd9edd/g2-on.4ogA0h9J"
)

if len(sys.argv) > 1:
    ROOT = Path(sys.argv[1])

if not ROOT.is_dir():
    raise SystemExit(f"实验目录不存在：{ROOT}")

OUT = ROOT / "figures-clock6"
OUT.mkdir(parents=True, exist_ok=True)

MODES = [
    "hash",
    "calico",
    "lipah",
    "predicache",
    "vmcache",
    "lean-swip"
]

NAMES = {
    "hash": "Hash-slice",
    "calico": "Calico",
    "lipah": "LIPAH",
    "predicache": "PrediCache",
    "vmcache": "vmcache",
    "lean-swip": "Lean-swip"
}

COLORS = {
    "hash": "#0072B2",
    "calico": "#009E73",
    "lipah": "#D55E00",
    "predicache": "#CC79A7",
    "vmcache": "#E69F00",
    "lean-swip": "#333333"
}

MARKERS = {
    "hash": "o",
    "calico": "^",
    "lipah": "D",
    "predicache": "v",
    "vmcache": "P",
    "lean-swip": "X"
}

STACK_COLORS = [
    "#0072B2",
    "#9B584D",
    "#009E73",
    "#D55E00",
    "#CC79A7",
    "#E69F00"
]

PAGE_KIB = 16
DURATION = 200
STEP = 20
NWIN = DURATION // STEP

TIMES = np.arange(STEP, DURATION + 1, STEP)
WIN_IDS = np.arange(1, NWIN + 1)

# 性能折线图增加视觉参考原点
ADD_ORIGIN = True

plt.rcParams.update({
    "font.family": "DejaVu Sans",
    "font.size": 12,
    "axes.titlesize": 16,
    "axes.labelsize": 14,
    "xtick.labelsize": 11,
    "ytick.labelsize": 11,
    "legend.fontsize": 11,
    "axes.linewidth": 1.1,
    "pdf.fonttype": 42,
    "ps.fonttype": 42,
    "savefig.facecolor": "white",
    "figure.facecolor": "white",
    "axes.facecolor": "white",
    "axes.axisbelow": True
})

pdf = PdfPages(OUT / "all-figures.pdf")

print("=" * 75)
print("G2-16K CLOCK6 绘图")
print("实验目录", ROOT)
print("输出目录", OUT)
print("=" * 75)

# ============================================================
# 2. Common functions
# ============================================================

def save(fig, name):
    fig.savefig(
        OUT / (name + ".png"),
        dpi=300,
        bbox_inches="tight"
    )

    fig.savefig(
        OUT / (name + ".pdf"),
        bbox_inches="tight"
    )

    pdf.savefig(fig, bbox_inches="tight")
    plt.close(fig)

    print("[OK]", name)


def load_csv(path):
    if not path.is_file():
        raise FileNotFoundError(f"缺少统计文件：{path}")

    df = pd.read_csv(path)
    df.columns = df.columns.str.strip()

    if df.empty:
        raise ValueError(f"统计文件为空：{path}")

    return df


def divide(a, b):
    a = np.asarray(a, dtype=float)
    b = np.asarray(b, dtype=float)

    return np.divide(
        a, b,
        out=np.full_like(a, np.nan, dtype=float),
        where=b > 0
    )


def ratio(a, b):
    return float(a) / float(b) if b > 0 else np.nan


def check_windows(df, name):
    ids = df["window_id"].astype(int).tolist()

    if sorted(ids) != list(WIN_IDS):
        raise ValueError(
            f"{name} 窗口不完整或重复，实际窗口为 {ids}"
        )


def interval(df, name):
    x = df[df["scope"] == "interval"].copy()
    x = x.sort_values("window_id").reset_index(drop=True)

    check_windows(x, name)

    return x


def snapshot(df, name):
    x = df[df["scope"] == "snapshot"].copy()
    x = x.sort_values("window_id").reset_index(drop=True)

    check_windows(x, name)

    return x


def grid(ax):
    ax.grid(
        True,
        axis="y",
        linestyle="--",
        linewidth=0.65,
        alpha=0.4
    )

    ax.set_ylim(bottom=0)


def line_plot(data, title, ylabel, filename,
              origin=False, reference=None):

    fig, ax = plt.subplots(figsize=(10.5, 5.6))

    for mode in MODES:
        values = np.asarray(data[mode], dtype=float)

        if len(values) != NWIN:
            raise ValueError(
                f"{mode} {filename} 的数据长度错误"
            )

        xx = TIMES.copy()
        yy = values.copy()

        if origin:
            xx = np.insert(xx, 0, 0)
            yy = np.insert(yy, 0, 0.0)

        ax.plot(
            xx, yy,
            color=COLORS[mode],
            marker=MARKERS[mode],
            markersize=7,
            linewidth=2.2,
            markeredgewidth=0.5,
            label=NAMES[mode],
            clip_on=False,
            zorder=3
        )

    if reference is not None:
        value, label = reference

        ax.axhline(
            value,
            color="#777777",
            linestyle="--",
            linewidth=1.2,
            label=label,
            zorder=1
        )

    ax.set_xlim(0, DURATION)
    ax.set_xticks(np.arange(0, DURATION + 1, STEP))

    ax.set_xlabel("Time (s)")
    ax.set_ylabel(ylabel)

    ax.set_title(
        "TPC-C  |  G2-16K  |  " + title,
        pad=12
    )

    ax.grid(
        True,
        linestyle="--",
        linewidth=0.7,
        alpha=0.35
    )

    ax.set_ylim(bottom=0)

    handles, labels = ax.get_legend_handles_labels()

    fig.legend(
        handles, labels,
        loc="upper center",
        bbox_to_anchor=(0.5, 1.02),
        ncol=3 if reference is None else 4,
        frameon=True,
        columnspacing=1.8,
        handlelength=2.4
    )

    fig.subplots_adjust(
        left=0.12,
        right=0.97,
        top=0.78,
        bottom=0.18 if origin else 0.14
    )

    if origin:
        fig.text(
            0.5, 0.015,
            "The origin is a visual reference only.",
            ha="center",
            fontsize=10,
            color="#555555"
        )

    save(fig, filename)


def stacked_windows(data, components, title,
                    ylabel, filename, percent=False,
                    colors=None):

    if colors is None:
        colors = STACK_COLORS

    fig, axes = plt.subplots(
        2, 5,
        figsize=(23, 8.5),
        sharey=True
    )

    axes = axes.ravel()
    x = np.arange(len(MODES))

    maximum = 0.0

    for w, ax in enumerate(axes):

        bottom = np.zeros(len(MODES))

        for j, (key, label) in enumerate(components):

            values = np.array([
                data[m][key][w]
                for m in MODES
            ], dtype=float)

            if not np.isfinite(values).all():
                raise ValueError(
                    f"{filename} 第 {w+1} 个窗口存在无效数据"
                )

            ax.bar(
                x, values,
                bottom=bottom,
                width=0.74,
                color=colors[j],
                edgecolor="none",
                label=label
            )

            bottom += values

        maximum = max(maximum, bottom.max())

        ax.set_title(
            f"{w*STEP}–{(w+1)*STEP} s",
            fontsize=13,
            pad=8
        )

        ax.set_xticks(x)
        ax.set_xticklabels(
            [NAMES[m] for m in MODES],
            rotation=53,
            ha="right",
            fontsize=10
        )

        ax.grid(
            axis="y",
            linestyle="--",
            linewidth=0.6,
            alpha=0.35
        )

        if w % 5 == 0:
            ax.set_ylabel(ylabel, fontsize=12)

    if percent:
        axes[0].set_ylim(0, 100)
        axes[0].set_yticks(np.arange(0, 101, 20))
    else:
        axes[0].set_ylim(
            0, max(1.0, maximum * 1.09)
        )

    handles, labels = axes[0].get_legend_handles_labels()

    fig.suptitle(
        "TPC-C  |  G2-16K  |  " + title,
        fontsize=19,
        y=1.02
    )

    fig.legend(
        handles, labels,
        loc="upper center",
        bbox_to_anchor=(0.5, 0.965),
        ncol=len(components),
        fontsize=12,
        frameon=True
    )

    fig.subplots_adjust(
        top=0.84,
        bottom=0.14,
        left=0.055,
        right=0.99,
        wspace=0.10,
        hspace=0.72
    )

    save(fig, filename)


def normal_bar(values, title, ylabel, filename):

    fig, ax = plt.subplots(figsize=(10, 5.5))

    x = np.arange(len(MODES))
    y = np.array([values[m] for m in MODES])

    bars = ax.bar(
        x, y,
        width=0.64,
        color=[COLORS[m] for m in MODES],
        edgecolor="white",
        linewidth=0.5
    )

    ax.set_xticks(x)
    ax.set_xticklabels(
        [NAMES[m] for m in MODES],
        rotation=20,
        ha="right"
    )

    for bar, value in zip(bars, y):
        if np.isfinite(value):
            ax.annotate(
                f"{value:.2f}",
                (
                    bar.get_x() + bar.get_width()/2,
                    value
                ),
                xytext=(0, 5),
                textcoords="offset points",
                ha="center",
                fontsize=11
            )

    grid(ax)

    ax.set_ylim(
        0, max(1, np.nanmax(y) * 1.18)
    )

    ax.set_title(
        "TPC-C  |  G2-16K  |  " + title
        + "\n20–200 s",
        pad=12
    )

    ax.set_ylabel(ylabel)

    fig.tight_layout()

    save(fig, filename)


def summary_stack(summary, columns, labels,
                  title, ylabel, filename):

    fig, ax = plt.subplots(figsize=(10, 5.8))

    x = np.arange(len(MODES))
    bottom = np.zeros(len(MODES))

    colors = ["#0072B2", "#E69F00"]

    for j, (col, label) in enumerate(
        zip(columns, labels)
    ):
        y = np.array([
            summary[m][col]
            for m in MODES
        ])

        ax.bar(
            x, y,
            width=0.65,
            bottom=bottom,
            color=colors[j],
            label=label
        )

        for i, v in enumerate(y):
            if v > 0:
                ax.text(
                    i,
                    bottom[i] + v/2,
                    f"{v:.2f}",
                    ha="center",
                    va="center",
                    fontsize=10,
                    color="white" if j == 0 else "black",
                    fontweight="bold"
                )

        bottom += y

    for i, v in enumerate(bottom):
        ax.annotate(
            f"{v:.2f}",
            (i, v),
            xytext=(0, 5),
            textcoords="offset points",
            ha="center",
            fontsize=11,
            fontweight="bold"
        )

    ax.set_xticks(x)
    ax.set_xticklabels(
        [NAMES[m] for m in MODES],
        rotation=20,
        ha="right"
    )

    ax.set_ylim(0, max(1, bottom.max()*1.18))

    ax.set_ylabel(ylabel)

    ax.set_title(
        "TPC-C  |  G2-16K  |  " + title
        + "\n20–200 s",
        pad=12
    )

    ax.legend(
        loc="upper center",
        bbox_to_anchor=(0.5, 1.28),
        ncol=2
    )

    grid(ax)
    fig.tight_layout()

    save(fig, filename)


# ============================================================
# 3. Time-weighted resident capacity
# ============================================================

def resident_average(samples, start, end):

    samples = samples.sort_values("elapsed_s")

    t = samples["elapsed_s"].to_numpy(dtype=float)
    y = samples["used_frames"].to_numpy(dtype=float)

    if len(t) < 2:
        raise ValueError("驻留容量采样点不足")

    if t[0] > start + 0.5 or t[-1] < end - 0.5:
        raise ValueError(
            f"驻留采样未覆盖 {start}–{end} s"
        )

    mask = (t > start) & (t < end)

    xx = np.concatenate((
        [start], t[mask], [end]
    ))

    yy = np.interp(xx, t, y)

    area = np.sum(
        np.diff(xx) * (yy[1:] + yy[:-1]) / 2
    )

    return area / (end-start) * PAGE_KIB / 1024


# ============================================================
# 4. Load all six backends
# ============================================================

perf = load_csv(ROOT / "performance-windows.csv")

perf = perf[
    (perf["warehouses"] == 8)
    & (perf["repeat"] == 1)
].copy()

throughput = {}
latency = {}
p99 = {}
abort = {}

frame = {}
residency = {}
access = {}
management = {}

efficiency = {}

internal = {}
leaf = {}
reads = {}
writes = {}

resident = {}
batch_size = {}
batch_rate = {}

summary = {}
window_records = []

FRAME_FIELDS = [
    "unused",
    "used_once",
    "reused"
]

RES_FIELDS = [
    "residency_never_resident_pids",
    "residency_continuous_pids",
    "residency_single_cycle_pids",
    "residency_multiple_episodes_pids"
]

ACCESS_FIELDS = [
    "path_direct_no_wait",
    "path_direct_wait",
    "path_chasing_no_wait",
    "path_chasing_wait"
]

COST_FIELDS = [
    "alloc_cycles",
    "mapping_cycles",
    "reference_cycles",
    "move_cycles",
    "translation_cycles",
    "validate_cycles"
]

for mode in MODES:

    print()
    print("检查机制", NAMES[mode])

    base = (
        ROOT / "w8" / mode /
        "r1" / "profile" / "summary"
    )

    if not base.is_dir():
        raise FileNotFoundError(
            f"找不到机制结果目录：{base}"
        )

    # --------------------------------------------------------
    # Performance
    # --------------------------------------------------------

    p = perf[perf["backend"] == mode].copy()
    p = p.sort_values("end_s").reset_index(drop=True)

    if len(p) != NWIN:
        raise ValueError(
            f"{mode} 性能窗口应为 {NWIN}，实际为 {len(p)}"
        )

    if not np.array_equal(
        p["end_s"].to_numpy(), TIMES
    ):
        raise ValueError(f"{mode} 性能窗口时间错误")

    throughput[mode] = (
        p["throughput_ops_s"].to_numpy() / 1000
    )

    latency[mode] = (
        p["avg_latency_us"].to_numpy() / 1000
    )

    p99[mode] = (
        p["p99_latency_us"].to_numpy() / 1000
    )

    abort[mode] = (
        p["abort_rate"].to_numpy() * 100
    )

    # --------------------------------------------------------
    # Original profile metrics
    # --------------------------------------------------------

    fr = snapshot(
        load_csv(base / "frame_use.csv"),
        mode + " frame_use"
    )

    rs = snapshot(
        load_csv(base / "page_residency.csv"),
        mode + " page_residency"
    )

    ac = interval(
        load_csv(base / "access_method.csv"),
        mode + " access_method"
    )

    mg = interval(
        load_csv(base / "manage_overhead.csv"),
        mode + " manage_overhead"
    )

    se = interval(
        load_csv(base / "space_efficiency.csv"),
        mode + " space_efficiency"
    )

    nd = interval(
        load_csv(base / "node_io.csv"),
        mode + " node_io"
    )

    tx = interval(
        load_csv(base / "transactions.csv"),
        mode + " transactions"
    )

    sp = load_csv(base / "space_samples.csv")

    # --------------------------------------------------------
    # Profile validation
    # --------------------------------------------------------

    fixes = ac[ACCESS_FIELDS].sum(axis=1).to_numpy()

    commits = nd["commits"].to_numpy(dtype=float)

    if not np.array_equal(
        nd["commits"].to_numpy(),
        tx["commits"].to_numpy()
    ):
        raise ValueError(
            f"{mode} node_io 与 transactions 提交数不一致"
        )

    if not np.allclose(
        p["throughput_ops_s"].to_numpy() * STEP,
        commits,
        atol=0.1,
        rtol=0
    ):
        raise ValueError(
            f"{mode} 吞吐量与提交数不一致"
        )

    node_fixes = (
        nd["internal_fixes"] + nd["leaf_fixes"]
    ).to_numpy()

    if not np.array_equal(fixes, node_fixes):
        raise ValueError(
            f"{mode} 内部节点与叶子节点之和不匹配"
        )

    if not np.array_equal(
        fixes,
        se["successful_fixes"].to_numpy()
    ):
        raise ValueError(
            f"{mode} Space Efficiency 分母不一致"
        )

    if (
        nd["clock_freed"] >
        nd["clock_batches"] * 64
    ).any():
        raise ValueError(
            f"{mode} CLOCK 批次超过 64 页"
        )

    if (fixes <= 0).any():
        raise ValueError(
            f"{mode} 存在无成功 fix 的窗口"
        )

    if not np.array_equal(
        fr[FRAME_FIELDS].sum(axis=1).to_numpy(),
        fr["frames_total"].to_numpy()
    ):
        raise ValueError(
            f"{mode} Frame Use 计数不一致"
        )

    print("[PASS] 十个统计窗口完整")
    print("[PASS] 事务提交数一致")
    print("[PASS] 成功 fix 计数一致")
    print("[PASS] CLOCK 批次检查通过")

    # --------------------------------------------------------
    # Frame Use
    # --------------------------------------------------------

    frame[mode] = {
        k: divide(
            fr[k].to_numpy(),
            fr["frames_total"].to_numpy()
        ) * 100
        for k in FRAME_FIELDS
    }

    # --------------------------------------------------------
    # Page Residency
    # --------------------------------------------------------

    rs_total = rs[RES_FIELDS].sum(axis=1).to_numpy()

    residency[mode] = {
        k: divide(
            rs[k].to_numpy(), rs_total
        ) * 100
        for k in RES_FIELDS
    }

    # --------------------------------------------------------
    # Access Method
    # --------------------------------------------------------

    access[mode] = {
        k: divide(
            ac[k].to_numpy(), fixes
        ) * 100
        for k in ACCESS_FIELDS
    }

    # --------------------------------------------------------
    # Management Overhead
    # --------------------------------------------------------

    management[mode] = {
        k: divide(
            mg[k].to_numpy(), fixes
        )
        for k in COST_FIELDS
    }

    # --------------------------------------------------------
    # Node and I/O metrics
    # --------------------------------------------------------

    internal[mode] = divide(
        nd["internal_fixes"], commits
    )

    leaf[mode] = divide(
        nd["leaf_fixes"], commits
    )

    reads[mode] = divide(
        nd["page_reads"], commits
    )

    writes[mode] = divide(
        nd["page_writes"], commits
    )

    batch_size[mode] = divide(
        nd["clock_freed"],
        nd["clock_batches"]
    )

    batch_rate[mode] = (
        nd["clock_batches"].to_numpy(dtype=float)
        / STEP
    )

    resident[mode] = np.array([
        resident_average(sp, t-STEP, t)
        for t in TIMES
    ])

    # --------------------------------------------------------
    # Aggregate 20–200 s
    # --------------------------------------------------------

    keep = np.arange(NWIN) >= 1

    c = commits[keep].sum()
    f = fixes[keep].sum()

    if c <= 0:
        raise ValueError(
            f"{mode} 20–200 s 无成功提交"
        )

    total_byte_seconds = (
        se.loc[keep, "management_byte_seconds"].sum()
    )

    efficiency[mode] = ratio(
        f * 1024 * 1024,
        total_byte_seconds * 1000
    )

    sys_abort = tx.loc[keep, "sys_aborts"].sum()
    usr_abort = tx.loc[keep, "user_aborts"].sum()

    total_aborts = sys_abort + usr_abort

    valid_latency = keep & (commits > 0)

    if not np.isfinite(
        latency[mode][valid_latency]
    ).all():
        raise ValueError(
            f"{mode} 存在无效延迟"
        )

    avg_ms = np.average(
        latency[mode][valid_latency],
        weights=commits[valid_latency]
    )

    resident_mib = resident_average(
        sp, 20, 200
    )

    frame_budget = float(
        sp["frame_budget"].iloc[0]
    )

    summary[mode] = {
        "backend": mode,
        "commits": int(c),
        "throughput_tps": c / 180,
        "avg_latency_ms": avg_ms,
        "abort_rate_pct": ratio(
            total_aborts, c + total_aborts
        ) * 100,
        "successful_fixes": int(f),
        "internal_per_commit": ratio(
            nd.loc[keep, "internal_fixes"].sum(), c
        ),
        "leaf_per_commit": ratio(
            nd.loc[keep, "leaf_fixes"].sum(), c
        ),
        "fixes_per_commit": ratio(f, c),
        "reads_per_commit": ratio(
            nd.loc[keep, "page_reads"].sum(), c
        ),
        "writes_per_commit": ratio(
            nd.loc[keep, "page_writes"].sum(), c
        ),
        "resident_mib": resident_mib,
        "resident_pct": (
            resident_mib /
            (frame_budget * PAGE_KIB / 1024)
            * 100
        ),
        "clock_batches": int(
            nd.loc[keep, "clock_batches"].sum()
        ),
        "clock_freed": int(
            nd.loc[keep, "clock_freed"].sum()
        ),
        "freed_per_batch": ratio(
            nd.loc[keep, "clock_freed"].sum(),
            nd.loc[keep, "clock_batches"].sum()
        ),
        "clock_batches_per_s": ratio(
            nd.loc[keep, "clock_batches"].sum(), 180
        ),
        "management_ticks_per_fix": ratio(
            mg.loc[keep, COST_FIELDS].sum().sum(), f
        ),
        "management_mib": (
            total_byte_seconds / 180 / 1024 / 1024
        ),
        "space_efficiency_kfix_s_mib":
            efficiency[mode]
    }

    for k in COST_FIELDS:
        summary[mode][k + "_per_fix"] = ratio(
            mg.loc[keep, k].sum(), f
        )

    for i in range(NWIN):

        row = {
            "backend": mode,
            "window_id": i+1,
            "start_s": i * STEP,
            "end_s": (i+1) * STEP,
            "commits": int(commits[i]),
            "throughput_ktps": throughput[mode][i],
            "avg_latency_ms": latency[mode][i],
            "p99_latency_ms": p99[mode][i],
            "abort_rate_pct": abort[mode][i],
            "successful_fixes": int(fixes[i]),
            "internal_per_commit": internal[mode][i],
            "leaf_per_commit": leaf[mode][i],
            "reads_per_commit": reads[mode][i],
            "writes_per_commit": writes[mode][i],
            "resident_mib": resident[mode][i],
            "freed_per_batch": batch_size[mode][i],
            "clock_batches_per_s": batch_rate[mode][i],
            "space_efficiency_kfix_s_mib":
                se["kfix_s_mib"].iloc[i]
        }

        for k in COST_FIELDS:
            row[k + "_per_fix"] = management[mode][k][i]

        window_records.append(row)


# ============================================================
# 5. Performance figures
# ============================================================

print()
print("=" * 75)
print("开始绘图")
print("=" * 75)

line_plot(
    throughput,
    "Throughput",
    "Committed throughput (kTPS)",
    "01-throughput",
    origin=ADD_ORIGIN
)

line_plot(
    latency,
    "Average latency",
    "Average latency (ms)",
    "02-avg-latency",
    origin=ADD_ORIGIN
)

line_plot(
    p99,
    "P99 latency",
    "P99 latency (ms)",
    "03-p99-latency",
    origin=ADD_ORIGIN
)

line_plot(
    abort,
    "Abort rate",
    "Abort rate (%)",
    "04-abort-rate",
    origin=ADD_ORIGIN
)

# ============================================================
# 6. Research metrics
# ============================================================

stacked_windows(
    frame,
    [
        ("unused", "Unused"),
        ("used_once", "Used once"),
        ("reused", "Reused")
    ],
    "Frame Use (vmcache uses virtual slots)",
    "Frame or slot share (%)",
    "05-frame-use",
    percent=True,
    colors=["#D9D9D9", "#56B4E9", "#0072B2"]
)

stacked_windows(
    residency,
    [
        ("residency_never_resident_pids",
         "Never resident"),
        ("residency_continuous_pids",
         "Continuously resident"),
        ("residency_single_cycle_pids",
         "Single cycle"),
        ("residency_multiple_episodes_pids",
         "Multiple episodes")
    ],
    "Page Residency",
    "Data pages (%)",
    "06-page-residency",
    percent=True,
    colors=[
        "#D9D9D9",
        "#0072B2",
        "#009E73",
        "#D55E00"
    ]
)

stacked_windows(
    access,
    [
        ("path_direct_no_wait",
         "Direct / no wait"),
        ("path_direct_wait",
         "Direct / wait"),
        ("path_chasing_no_wait",
         "Chasing / no wait"),
        ("path_chasing_wait",
         "Chasing / wait")
    ],
    "Access Method",
    "Successful fixes (%)",
    "07-access-method",
    percent=True,
    colors=[
        "#0072B2",
        "#56B4E9",
        "#E69F00",
        "#D55E00"
    ]
)

stacked_windows(
    management,
    [
        ("alloc_cycles", "Alloc"),
        ("mapping_cycles", "Mapping"),
        ("reference_cycles", "Reference"),
        ("move_cycles", "Move"),
        ("translation_cycles", "Translation"),
        ("validate_cycles", "Validate")
    ],
    "Management Overhead",
    "TSC ticks / successful fix",
    "08-management-overhead"
)

normal_bar(
    efficiency,
    "Space Efficiency",
    "Successful fixes (kfix/s/MiB)",
    "09-space-efficiency"
)

# ============================================================
# 7. New node access and I/O metrics
# ============================================================

line_plot(
    internal,
    "Internal-node accesses",
    "Internal fixes / commit",
    "10-internal-per-commit"
)

line_plot(
    leaf,
    "Leaf-node accesses",
    "Leaf fixes / commit",
    "11-leaf-per-commit"
)

line_plot(
    reads,
    "Page reads",
    "Page reads / commit",
    "12-reads-per-commit"
)

line_plot(
    writes,
    "Page writes",
    "Page writes / commit",
    "13-writes-per-commit"
)

line_plot(
    resident,
    "Resident buffer capacity",
    "Mean resident capacity (MiB)",
    "14-resident-capacity",
    reference=(512 * 0.95, "95% watermark")
)

line_plot(
    batch_size,
    "CLOCK eviction batch size",
    "Pages evicted / batch",
    "15-clock-batch-size",
    reference=(64, "Batch target")
)

summary_stack(
    summary,
    [
        "internal_per_commit",
        "leaf_per_commit"
    ],
    [
        "Internal nodes",
        "Leaf nodes"
    ],
    "Node accesses per committed transaction",
    "Successful fixes / commit",
    "16-node-access-summary"
)

summary_stack(
    summary,
    [
        "reads_per_commit",
        "writes_per_commit"
    ],
    [
        "Page reads",
        "Page writes"
    ],
    "Page I/O per committed transaction",
    "Page I/O / commit",
    "17-page-io-summary"
)

line_plot(
    batch_rate,
    "CLOCK eviction frequency",
    "Eviction batches / s",
    "18-clock-batches"
)

pdf.close()

# ============================================================
# 8. Export CSV
# ============================================================

summary_df = pd.DataFrame(
    [summary[m] for m in MODES]
)

summary_df.to_csv(
    OUT / "summary-20-200s.csv",
    index=False,
    float_format="%.8f"
)

pd.DataFrame(window_records).to_csv(
    OUT / "summary-all-windows.csv",
    index=False,
    float_format="%.8f"
)

# ============================================================
# 9. Terminal summary
# ============================================================

print()
print("=" * 110)
print("G2-16K 实际统计结果 20–200 s")
print("=" * 110)

columns = [
    "backend",
    "throughput_tps",
    "avg_latency_ms",
    "abort_rate_pct",
    "resident_mib",
    "freed_per_batch"
]

print(
    summary_df[columns].round(3).to_string(index=False)
)

print()
print("=" * 110)
print("每提交事务的数据页访问与读写次数")
print("=" * 110)

columns = [
    "backend",
    "internal_per_commit",
    "leaf_per_commit",
    "fixes_per_commit",
    "reads_per_commit",
    "writes_per_commit"
]

print(
    summary_df[columns].round(4).to_string(index=False)
)

print()
print("=" * 110)
print("管理开销与空间效率")
print("=" * 110)

columns = [
    "backend",
    "management_ticks_per_fix",
    "management_mib",
    "space_efficiency_kfix_s_mib"
]

print(
    summary_df[columns].round(4).to_string(index=False)
)

print()
print("=" * 110)
print("绘图完成")
print("PNG 图数量：18")
print("独立 PDF 图数量：18")
print("合并 PDF：", OUT / "all-figures.pdf")
print("汇总数据：", OUT / "summary-20-200s.csv")
print("窗口数据：", OUT / "summary-all-windows.csv")
print("输出目录：", OUT)
print("=" * 110)
