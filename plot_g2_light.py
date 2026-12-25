#!/usr/bin/env python3

import sys
import csv
from pathlib import Path

import numpy as np
import matplotlib
matplotlib.use("Agg")

import matplotlib.pyplot as plt
from matplotlib.backends.backend_pdf import PdfPages


# ============================================================
# Experiment
# ============================================================

root = Path(sys.argv[1])

out = root / "figures-light"
out.mkdir(exist_ok=True)

M = [
    "hash",
    "calico",
    "lipah",
    "predicache",
    "vmcache",
    "lean-swip",
]

names = [
    "Hash-slice",
    "Calico",
    "LIPAH",
    "PrediCache",
    "vmcache",
    "Lean-swip",
]

colors = [
    "#0072B2",
    "#009E73",
    "#D55E00",
    "#CC79A7",
    "#E69F00",
    "#333333",
]

phase_colors = [
    "#0072B2",
    "#8C564B",
    "#009E73",
    "#D55E00",
    "#CC79A7",
    "#E69F00",
]

markers = ["o", "^", "D", "v", "P", "X"]

print("=" * 78)
print("TPC-C G2 LIGHT1 Figures")
print("=" * 78)
print("Input :", root)
print("Output:", out)


# ============================================================
# CSV utilities
# ============================================================

def read(p):
    if not p.is_file():
        raise FileNotFoundError(p)

    with p.open(
        encoding="utf-8-sig",
        newline=""
    ) as f:
        return list(csv.DictReader(f))


rows = read(root / "windows.csv")

W = {
    (
        a["backend"],
        int(a["round"]),
        a["mode"],
        int(a["window"])
    ): a
    for a in rows
}

assert len(W) == len(rows) == 240, (
    "Expected 240 windows",
    len(W)
)

print("[PASS] 240 windows")


def cube(fn):
    return np.array(
        [
            [fn(m, r) for r in (1, 2)]
            for m in M
        ],
        dtype=float
    )


def col(k, mode="LIGHT"):
    return cube(
        lambda m, r: [
            W[m, r, mode, i][k]
            for i in range(1, 11)
        ]
    )


def table(file, mode="LIGHT", scope="interval"):

    def get(m, r):

        p = (
            root
            / f"{m}-r{r}-{mode}"
            / "profile"
            / "summary"
            / (file + ".csv")
        )

        a = {
            int(d["window_id"]): d
            for d in read(p)
            if d["scope"] == scope
        }

        assert set(a) == set(range(1, 11)), (
            "Incomplete windows",
            p
        )

        return [a[i] for i in range(1, 11)]

    data = {
        (m, r): get(m, r)
        for m in M
        for r in (1, 2)
    }

    return lambda k: cube(
        lambda m, r: [
            d[k] for d in data[m, r]
        ]
    )


# ============================================================
# Load raw measurements
# ============================================================

tx = table("transactions", "OFF")

access = table("access_method")

space = table("space_efficiency")

frames = table(
    "frame_use",
    scope="snapshot"
)

pages = table(
    "page_residency",
    scope="snapshot"
)

event = table("light")

C = col("commits")

F = col("fixes")

O = col("commits", "OFF")

assert np.array_equal(
    O,
    tx("commits")
)

assert np.array_equal(
    F,
    space("successful_fixes")
)

print("[PASS] Transaction counts")
print("[PASS] Successful fix counts")


# ============================================================
# Aggregation
# ============================================================

# 20-200 s, excluding the first window and drain.

def pool(x):
    return x[:, :, 1:].sum(axis=(1, 2))


def per(k):
    return pool(col(k) * C) / pool(C)


def paired(x):
    return 100 * (
        np.sqrt(x.prod(axis=1)) - 1
    )


def cpu(mode):
    return (
        col("process_cpu_ns", mode)[:, :, 1:].sum(2)
        / col("commits", mode)[:, :, 1:].sum(2)
        / 1000
    )


# ============================================================
# Plot style
# ============================================================

plt.rcParams.update({
    "font.family": "DejaVu Sans",
    "font.size": 11,
    "axes.labelsize": 12,
    "axes.titlesize": 13,
    "legend.fontsize": 11,
    "pdf.fonttype": 42,
    "ps.fonttype": 42,
    "axes.spines.top": False,
    "axes.spines.right": False,
    "axes.axisbelow": True,
    "figure.facecolor": "white",
    "axes.facecolor": "white",
})

pdf = PdfPages(out / "all-figures.pdf")

generated = []


def save(fig, key):

    fig.savefig(
        out / (key + ".png"),
        dpi=300,
        bbox_inches="tight",
        facecolor="white"
    )

    pdf.savefig(
        fig,
        bbox_inches="tight"
    )

    plt.close(fig)

    generated.append(key)

    print("[OK]", key)


# ============================================================
# Time-series figures
# ============================================================

def curve(key, title, y, unit, mode="OFF"):

    fig, ax = plt.subplots(
        figsize=(10, 5)
    )

    for j, v in enumerate(y.mean(1)):

        t = np.arange(20, 201, 20)

        if key == "throughput":
            t = np.r_[0, t]
            v = np.r_[0, v]

        ax.plot(
            t,
            v,
            color=colors[j],
            marker=markers[j],
            markersize=7,
            linewidth=2.2,
            label=names[j]
        )

    ax.set(
        xlim=(0, 202),
        xticks=np.arange(0, 201, 20),
        ylabel=unit,
        xlabel="Window end (s)"
    )

    ax.set_ylim(bottom=0)

    ax.grid(
        alpha=.22,
        linestyle="--"
    )

    ax.legend(
        ncol=3,
        loc="lower center",
        bbox_to_anchor=(.5, 1.01),
        frameon=True
    )

    fig.suptitle(
        f"TPC-C G2   |   {title}   |   {mode}",
        y=1.09,
        fontsize=16
    )

    if key == "throughput":
        ax.set_xlabel(
            "Window end (s)\n"
            "(0, 0) is a visual reference only."
        )

    save(fig, key)


# ============================================================
# Bar and stacked-bar figures
# ============================================================

def bars(
    key,
    title,
    unit,
    ys,
    labels=(),
    period="LIGHT   |   20-200 s"
):

    fig, ax = plt.subplots(
        figsize=(10, 5)
    )

    x = np.arange(6)

    bot = np.zeros(6)

    palette = colors + ["#7856A4"]

    for j, v in enumerate(ys):

        ax.bar(
            x,
            v,
            .64,
            bottom=bot,
            color=palette[j] if labels else colors,
            label=labels[j] if labels else None
        )

        bot += v

    if labels:

        ax.legend(
            ncol=min(3, len(labels)),
            loc="lower center",
            bbox_to_anchor=(.5, 1),
            frameon=False
        )

    else:

        ax.axhline(
            0,
            color=".4",
            linewidth=.8
        )

        ax.bar_label(
            ax.containers[0],
            fmt="%.2f",
            padding=4,
            fontsize=11
        )

        ax.margins(y=.15)

    ax.set_xticks(x, names)

    ax.set_ylabel(unit)

    ax.grid(
        axis="y",
        alpha=.23,
        linestyle="--"
    )

    fig.suptitle(
        f"TPC-C G2   |   {title}   |   {period}",
        y=1.10,
        fontsize=15
    )

    save(fig, key)


# ============================================================
# 1. Throughput
# ============================================================

curve(
    "throughput",
    "Committed throughput",
    O / 20000,
    "Committed throughput (kTPS)"
)


# ============================================================
# 2. Average latency
# ============================================================

curve(
    "latency",
    "Average latency",
    col("avg_us", "OFF") / 1000,
    "Average latency (ms)"
)


# ============================================================
# 3. P99 latency
# ============================================================

curve(
    "p99",
    "Window P99 latency",
    col("p99_us", "OFF") / 1000,
    "P99 latency (ms)"
)


# ============================================================
# 4. Abort rate
# ============================================================

ab = (
    tx("sys_aborts")
    + tx("user_aborts")
)

curve(
    "abort",
    "Abort rate",
    100 * ab / (O + ab),
    "Abort rate (%)"
)


# ============================================================
# 5. I/O elapsed time
# ============================================================

curve(
    "io-time",
    "Read and write elapsed time",
    (
        col("read_us_request")
        + col("write_us_request")
    ) / 1000,
    "I/O time (ms / commit)",
    "LIGHT"
)


# ============================================================
# 6. CPU cost
# ============================================================

bars(
    "cpu",
    "Process CPU cost",
    "CPU time (us / commit)",
    [cpu("OFF").mean(1)],
    period="OFF   |   20-200 s"
)


# ============================================================
# 7. CPU instrumentation overhead
# ============================================================

bars(
    "cpu-extra",
    "Instrumentation CPU overhead",
    "CPU increase (%)",
    [
        paired(
            cpu("LIGHT") / cpu("OFF")
        )
    ],
    period="LIGHT vs OFF   |   20-200 s"
)


# ============================================================
# 8. Throughput loss
# ============================================================

bars(
    "tps-loss",
    "Instrumentation throughput loss",
    "Throughput loss (%)",
    [
        -paired(
            C[:, :, 1:].sum(2)
            / O[:, :, 1:].sum(2)
        )
    ],
    period="LIGHT vs OFF   |   20-200 s"
)


# ============================================================
# 9. Page access amplification
# ============================================================

bars(
    "fixes",
    "Page access amplification",
    "Successful fixes / commit",
    [
        per("internal_fixes_request"),
        per("leaf_fixes_request")
    ],
    [
        "Internal nodes",
        "Leaf nodes"
    ]
)


# ============================================================
# 10. Page reads and writes
# ============================================================

bars(
    "io-pages",
    "Page reads and writes",
    "Pages / commit",
    [
        per("page_reads_request"),
        per("page_writes_request")
    ],
    [
        "Page reads",
        "Page writes"
    ]
)


# ============================================================
# 11. Read and write time
# ============================================================

bars(
    "waits",
    "Read and write elapsed time",
    "Elapsed time (ms / commit)",
    [
        per("read_us_request") / 1000,
        per("write_us_request") / 1000
    ],
    [
        "Read",
        "Write"
    ]
)


# ============================================================
# 12. Other slow paths
# ============================================================

keys = [
    "lock",
    "flight",
    "free",
    "version",
    "retry",
    "map",
    "txn"
]

bars(
    "other-waits",
    "Other slow paths",
    "Elapsed time (us / commit)",
    [
        per(k + "_us_request")
        for k in keys
    ],
    [
        "Lock",
        "Flight",
        "Free frame",
        "Version",
        "Retry",
        "Mapping",
        "Transaction"
    ]
)


# ============================================================
# 13. Access method
# ============================================================

routes = [
    "direct_no_wait",
    "direct_wait",
    "chasing_no_wait",
    "chasing_wait"
]

a = [
    access("path_" + k)
    for k in routes
]

assert np.array_equal(
    sum(a),
    F
), "Access method counts mismatch"

print("[PASS] Access method counts")

bars(
    "access-method",
    "Access method",
    "Successful fixes (%)",
    [
        100 * pool(v) / pool(F)
        for v in a
    ],
    [
        "Direct without wait",
        "Direct with wait",
        "Chasing without wait",
        "Chasing with wait"
    ]
)


# ============================================================
# 14. Space efficiency
# ============================================================

efficiency = (
    pool(F)
    * 2**20
    / 1000
    / pool(space("management_byte_seconds"))
)

bars(
    "space-efficiency",
    "Space efficiency",
    "Successful kfix / s / MiB",
    [efficiency]
)


# ============================================================
# 15. Frame use
# ============================================================

def share(arr):

    return [
        (100 * v / sum(arr)).mean(1)
        for v in arr
    ]


bars(
    "frame-use",
    "Frame use",
    "Frames or virtual slots (%)",
    share([
        frames(k)[:, :, -1]
        for k in [
            "unused",
            "used_once",
            "reused"
        ]
    ]),
    [
        "Unused",
        "Used once",
        "Reused"
    ],
    period="200 s   |   vmcache uses virtual slots"
)


# ============================================================
# 16. Page residency
# ============================================================

bars(
    "residency",
    "Page residency",
    "Page IDs (%)",
    share([
        pages(
            "residency_" + k + "_pids"
        )[:, :, -1]
        for k in [
            "never_resident",
            "continuous",
            "single_cycle",
            "multiple_episodes"
        ]
    ]),
    [
        "Never resident",
        "Continuous",
        "Single cycle",
        "Multiple episodes"
    ],
    period="LIGHT   |   200 s snapshot"
)


# ============================================================
# 17. Management events
# ============================================================

ph = [
    "alloc",
    "mapping",
    "reference",
    "move",
    "translation",
    "validate"
]

events = [
    1000 * event(k).sum(1) / F.sum(1)
    for k in ph
]

fig, axes = plt.subplots(
    2,
    5,
    figsize=(19, 8),
    sharey=True
)

for i, ax in enumerate(axes.flat):

    b = np.zeros(6)

    for j, v in enumerate(events):

        ax.bar(
            range(6),
            v[:, i],
            width=.72,
            bottom=b,
            color=phase_colors[j],
            label=ph[j].title()
        )

        b += v[:, i]

    ax.set_xticks(
        range(6),
        names,
        rotation=52,
        ha="right",
        fontsize=9
    )

    ax.set_title(
        f"{20*i}-{20*i+20} s",
        fontsize=12
    )

    ax.grid(
        axis="y",
        alpha=.2
    )

    ax.set_ylim(bottom=0)

    if i % 5 == 0:

        ax.set_ylabel(
            "Events / 1,000 successful fixes"
        )

fig.subplots_adjust(
    top=.82,
    hspace=.65,
    wspace=.08
)

fig.suptitle(
    "TPC-C G2   |   Management Events   |   LIGHT",
    fontsize=17
)

fig.legend(
    *axes.flat[0].get_legend_handles_labels(),
    loc="upper center",
    bbox_to_anchor=(.5, .94),
    ncol=6,
    frameon=True
)

save(
    fig,
    "management-events"
)


# ============================================================
# Finalize
# ============================================================

pdf.close()

print()
print("=" * 78)
print("G2 LIGHT1 plotting completed")
print("=" * 78)

print("Figures:", len(generated))
print("Output :", out)
print("PDF    :", out / "all-figures.pdf")

print()
print("20-200 s summary")
print("-" * 78)

print(
    "%-14s %10s %10s %12s %12s"
    % (
        "Backend",
        "OFF TPS",
        "LIGHT TPS",
        "Fix/commit",
        "Efficiency"
    )
)

for i, name in enumerate(names):

    print(
        "%-14s %10.2f %10.2f %12.2f %12.2f"
        % (
            name,
            pool(O)[i] / 360,
            pool(C)[i] / 360,
            pool(F)[i] / pool(C)[i],
            efficiency[i]
        )
    )

print("=" * 78)

