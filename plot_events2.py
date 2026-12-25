#!/usr/bin/env python3

import csv
import sys

from pathlib import Path

import matplotlib
matplotlib.use("Agg")

import matplotlib.pyplot as plt


# ============================================================
# LIGHT2 Management Events
# ============================================================

M = [
    "hash",
    "calico",
    "lipah",
    "predicache",
    "vmcache",
    "lean-swip"
]

names = [
    "Hash-slice",
    "Calico",
    "LIPAH",
    "PrediCache",
    "vmcache",
    "Lean-swip"
]

colors = [
    "#0072B2",
    "#009E73",
    "#D55E00",
    "#CC79A7",
    "#E69F00",
    "#333333"
]

keys = [
    "alloc",
    "mapping",
    "reference",
    "move",
    "translation",
    "validate"
]

allowed = [
    "14",
    "014",
    "01245",
    "01345",
    "03",
    "025"
]


def check(ok, msg):
    if not ok:
        raise ValueError(str(msg))


def rows(d, name):

    p = d / (name + ".csv")

    with p.open(
        encoding="utf-8-sig",
        newline=""
    ) as f:

        a = [
            r for r in csv.DictReader(f)
            if r["scope"] == "interval"
        ]

    b = {
        int(x["window_id"]): x
        for x in a
    }

    check(
        len(b) == len(a)
        and set(range(1, 11)) <= set(b),
        p
    )

    for i in range(1, 11):

        if "end_s" in b[i]:

            check(
                float(b[i]["end_s"]) == 20 * i,
                (p, i)
            )

    return b


def chart(root, out):

    root = Path(root)
    out = Path(out)

    out.mkdir(exist_ok=True)

    data = []
    models = set()
    report = []

    print("=" * 100)
    print("TPC-C G2 Management Events")
    print("20-200 s, pooled across two runs")
    print("=" * 100)

    print(
        "%-14s %12s %10s %10s %10s %10s %12s %12s"
        % (
            "Backend",
            "Fixes",
            "Alloc",
            "Mapping",
            "Reference",
            "Move",
            "Translation",
            "Validate"
        )
    )

    for m in M:

        nums = dict.fromkeys(keys, 0)
        fixes = 0

        for r in (1, 2):

            d = (
                root
                / f"{m}-r{r}-LIGHT"
                / "profile"
                / "summary"
            )

            e = rows(d, "light")

            a = rows(d, "access_method")

            n = rows(d, "node_io")

            model = (
                "light2"
                if "lean_epoch_reads" in e[1]
                else "light1"
            )

            tag = d / "light-model"

            if tag.exists():

                check(
                    tag.read_text().strip() == model,
                    tag
                )

            models.add(model)

            old = model == "light1"

            if m == "predicache":
                p = rows(d, "pre_counts")

            if m == "lean-swip" and old:
                l = rows(d, "lean_events")

            # Exclude 0-20 s and drain.

            for i in range(2, 11):

                x = e[i]

                check(
                    x["backend"] == m,
                    (d, i)
                )

                f = (
                    int(n[i]["internal_fixes"])
                    + int(n[i]["leaf_fixes"])
                )

                check(
                    f == sum(
                        int(v)
                        for k, v in a[i].items()
                        if k.startswith("path_")
                    ),
                    (d, i, "fix mismatch")
                )

                fixes += f

                v = {
                    k: int(x[k])
                    for k in keys
                }

                # --------------------------------------------
                # Calico
                # --------------------------------------------

                if m == "calico":

                    if old:

                        v["mapping"] += int(
                            x["dir_probe"]
                        )

                    else:

                        check(
                            v["mapping"]
                            == int(x["calico_slot_ops"])
                            + int(x["dir_probe"]),
                            (d, i, "Calico mapping mismatch")
                        )

                # --------------------------------------------
                # PrediCache
                # --------------------------------------------

                if m == "predicache":

                    q = p[i]

                    pred = int(q["predict"])

                    check(
                        v["validate"]
                        == pred + (
                            int(q["versions"])
                            if old else 0
                        ),
                        (d, i, "PrediCache validate mismatch")
                    )

                    check(
                        v["translation"] == int(q["opm"])
                        and v["move"] == int(q["moved"]),
                        (d, i, "PrediCache diagnostics mismatch")
                    )

                    v["validate"] = pred

                # --------------------------------------------
                # Lean-swip legacy data
                # --------------------------------------------

                if m == "lean-swip" and old:

                    v["validate"] = int(
                        l[i]["hot_or_reheated_direct"]
                    )

                for k in keys:
                    nums[k] += v[k]

        check(
            fixes > 0 and len(models) == 1,
            "Missing fixes or mixed LIGHT versions"
        )

        vv = []

        for j, k in enumerate(keys):

            valid = str(j) in allowed[M.index(m)]

            check(
                valid or nums[k] == 0,
                (m, k, nums[k])
            )

            proxy = (
                old
                and m == "lean-swip"
                and k == "validate"
            )

            value = (
                1000 * nums[k] / fixes
                if valid else None
            )

            note = (
                "direct_success_only"
                if proxy
                else ("count" if valid else "NA")
            )

            report.append([
                model,
                m,
                k,
                nums[k] if valid else "",
                fixes,
                value if valid else "",
                note
            ])

            vv.append(value)

        data.append(vv)

        print(
            "%-14s %12d" % (m, fixes),
            *[
                "%10s" % (
                    "NA"
                    if v is None
                    else f"{v:.4f}"
                )
                for v in vv
            ]
        )

    # ========================================================
    # Export weighted results
    # ========================================================

    with (
        out / "management-events.csv"
    ).open("w", newline="") as f:

        w = csv.writer(f)

        w.writerow([
            "model",
            "backend",
            "event",
            "events",
            "successful_fixes",
            "per_1000",
            "basis"
        ])

        w.writerows(report)

    # ========================================================
    # 2 x 3 independent panels
    # ========================================================

    fig, axs = plt.subplots(
        2,
        3,
        figsize=(15.6, 8.4)
    )

    fig.subplots_adjust(
        left=.06,
        right=.985,
        bottom=.18,
        top=.86,
        wspace=.23,
        hspace=.54
    )

    fig.suptitle(
        "TPC-C G2   |   Management Events",
        fontsize=19,
        y=.98
    )

    fig.text(
        .5,
        .919,
        f"{model.upper()}    /    20–200 s"
        "    /    Two runs pooled"
        "    /    Events per 1,000 successful fixes",
        ha="center",
        fontsize=12
    )

    for j, ax in enumerate(axs.flat):

        vals = [
            v[j] for v in data
        ]

        top = max(
            [v for v in vals if v is not None]
            + [.001]
        )

        ax.set_ylim(
            0,
            top * 1.22
        )

        ax.set_xlim(-.6, 5.6)

        ax.set_title(
            keys[j].title(),
            fontsize=14,
            fontweight="bold"
        )

        ax.set_axisbelow(True)

        ax.grid(
            axis="y",
            alpha=.2
        )

        ax.spines["top"].set_visible(False)
        ax.spines["right"].set_visible(False)

        ax.set_xticks(range(6))

        ax.set_xticklabels(
            names,
            rotation=29,
            ha="right",
            fontsize=10
        )

        for h, v in enumerate(vals):

            proxy = (
                old
                and j == 5
                and h == 5
            )

            if v is None:

                ax.text(
                    h,
                    .04 * top,
                    "N/A",
                    ha="center",
                    color=".52",
                    fontsize=9
                )

                continue

            ax.bar(
                h,
                v,
                .67,
                color=colors[h],
                edgecolor="white" if proxy else "none",
                hatch="////" if proxy else None
            )

            label = (
                f"{v:.4f}"
                if 0 < v < .1
                else f"{v:.2f}"
            )

            ax.text(
                h,
                v + .033 * top,
                label + ("*" if proxy else ""),
                ha="center",
                fontsize=10
            )

    note = (
        "Independent y-scales. "
        "N/A = not applicable. "
        "Zero = no recorded event."
    )

    if old:

        note += (
            "\n* Lean-swip Validate shows successful "
            "direct checks only. LIGHT1 did not isolate "
            "failed pointer checks."
        )

    fig.text(
        .5,
        .032,
        note,
        ha="center",
        fontsize=10,
        color=".3"
    )

    fig.savefig(
        out / "management-events.pdf",
        bbox_inches="tight"
    )

    print("=" * 100)

    print("[PASS] Statistical model:", model)

    if old:
        print(
            "[NOTE] Lean-swip legacy data uses "
            "successful direct checks only."
        )

    return fig


if __name__ == "__main__":

    root = Path(sys.argv[1])

    out = root / "figures-light2"

    fig = chart(root, out)

    fig.savefig(
        out / "management-events.png",
        dpi=300,
        bbox_inches="tight"
    )

    plt.close(fig)

    print("[PASS] Management Events generated")
    print("Output:", out)

