#!/usr/bin/env bash
set -euo pipefail

BASE="/media/zhangqian/My Passport/24ubuntu/data/tpcc-seven/2c82154752bd9edd"

OLD="$BASE/g2-on.4ogA0h9J"
PRE="$BASE/pre-retest.VBVn5ttz"

PLOT="$PWD/plot_g2_clock6.py"

echo "============================================================"
echo "G2-16K 六种地址转换机制重新绘图"
echo "============================================================"

if [[ ! -f "$PLOT" ]]; then
    echo "[ERROR] 未找到原绘图脚本"
    echo "$PLOT"
    exit 1
fi

if [[ ! -d "$OLD/w8" ]]; then
    echo "[ERROR] 原始实验目录不存在"
    echo "$OLD"
    exit 1
fi

if [[ ! -d "$PRE/w8/predicache/r1/profile/summary" ]]; then
    echo "[ERROR] PrediCache 补测目录不存在"
    echo "$PRE"
    echo "当前可用补测目录"
    find "$BASE" -maxdepth 1 -type d -name 'pre-retest.*'
    exit 1
fi

OUT=$(mktemp -d "$BASE/g2-pre-split.XXXXXXXX")

export OLD PRE OUT

echo
echo "原始实验目录"
echo "$OLD"
echo
echo "PrediCache 补测目录"
echo "$PRE"
echo
echo "新绘图数据目录"
echo "$OUT"
echo

python3 <<'PY'
import csv
import os
import shutil
from pathlib import Path

old = Path(os.environ["OLD"])
pre = Path(os.environ["PRE"])
out = Path(os.environ["OUT"])

modes = [
    "hash",
    "calico",
    "lipah",
    "predicache",
    "vmcache",
    "lean-swip",
]

def require(condition, message):
    if not condition:
        raise RuntimeError(message)

def read_csv(path):
    with path.open(encoding="utf-8-sig", newline="") as f:
        return list(csv.DictReader(f))

def parse_line(line):
    return dict(
        x.split("=", 1)
        for x in line.split()[1:]
        if "=" in x
    )

def single_record(lines, prefix):
    records = [
        parse_line(x)
        for x in lines
        if x.startswith(prefix + " ")
    ]
    require(
        len(records) == 1,
        f"{prefix} 记录数量异常 {len(records)}"
    )
    return records[0]

print("=" * 78)
print("一、合并六种机制的原始统计数据")
print("=" * 78)

sources = {}

for mode in modes:
    source = pre if mode == "predicache" else old
    src = source / "w8" / mode / "r1"
    dst = out / "w8" / mode / "r1"

    summary = src / "profile" / "summary"

    require(src.is_dir(), f"目录不存在 {src}")
    require((src / "run.log").is_file(), f"缺少 run.log {mode}")

    for name in [
        "frame_use.csv",
        "page_residency.csv",
        "access_method.csv",
        "manage_overhead.csv",
        "transactions.csv",
        "node_io.csv",
        "space_efficiency.csv",
    ]:
        require(
            (summary / name).is_file(),
            f"{mode} 缺少 {name}"
        )

    dst.mkdir(parents=True, exist_ok=True)

    shutil.copytree(
        src / "profile",
        dst / "profile"
    )

    shutil.copy2(
        src / "run.log",
        dst / "run.log"
    )

    sources[mode] = str(src)

    label = "新补测" if mode == "predicache" else "原实验"
    print(f"[OK] {mode:<15} {label}")

with (out / "data_sources.csv").open(
    "w", newline="", encoding="utf-8"
) as f:
    writer = csv.writer(f)
    writer.writerow(["backend", "source"])
    writer.writerows(sources.items())

print()
print("=" * 78)
print("二、核查 PrediCache 新版统计插桩")
print("=" * 78)

summary = (
    out / "w8" / "predicache" /
    "r1" / "profile" / "summary"
)

management = read_csv(summary / "manage_overhead.csv")

rows = [
    r for r in management
    if r["scope"] == "interval"
    and 2 <= int(r["window_id"]) <= 10
]

require(
    sorted(int(r["window_id"]) for r in rows) == list(range(2, 11)),
    "PrediCache 的 20–200 s 窗口不完整"
)

fields = [
    "alloc_cycles",
    "mapping_cycles",
    "reference_cycles",
    "move_cycles",
    "translation_cycles",
    "validate_cycles",
]

totals = {
    k: sum(int(r[k]) for r in rows)
    for k in fields
}

total = sum(totals.values())

require(total > 0, "管理开销总计为零")
require(totals["translation_cycles"] > 0, "Translation 为零")
require(totals["validate_cycles"] > 0, "Validate 为零")

for k in fields:
    print(
        f"{k:<24}"
        f"{totals[k]:>20,}"
        f"{100 * totals[k] / total:>12.3f}%"
    )

require(
    totals["translation_cycles"] == 15888111862,
    "Translation 与本次补测截图不一致，请核对目录"
)

require(
    totals["validate_cycles"] == 20213229728,
    "Validate 与本次补测截图不一致，请核对目录"
)

print()
print("[PASS] 已确认使用本次 PrediCache 补测数据")

print()
print("=" * 78)
print("三、重新生成 performance.csv 和 performance-windows.csv")
print("=" * 78)

full_header = [
    "backend",
    "warehouses",
    "threads",
    "repeat",
    "seed",
    "profile",
    "throughput_ops_s",
    "avg_latency_us",
    "p99_latency_us",
    "abort_rate",
    "cc",
    "commits",
    "sys_aborts",
    "user_aborts",
    "elapsed_s",
]

window_header = [
    "backend",
    "warehouses",
    "threads",
    "repeat",
    "seed",
    "profile",
    "end_s",
    "throughput_ops_s",
    "avg_latency_us",
    "p99_latency_us",
    "abort_rate",
    "cc",
]

original = read_csv(old / "performance.csv")

metadata = {}

for r in original:
    if r["backend"] in modes:
        require(
            r["backend"] not in metadata,
            f"原实验存在重复记录 {r['backend']}"
        )
        metadata[r["backend"]] = r

require(
    set(metadata) == set(modes),
    "原实验 performance.csv 缺少机制"
)

full_rows = []
window_rows = []

print(
    f"{'Backend':<16}"
    f"{'TPS':>12}"
    f"{'Avg(ms)':>12}"
    f"{'P99(ms)':>12}"
    f"{'Abort(%)':>12}"
    f"{'Windows':>10}"
)

for mode in modes:

    case = out / "w8" / mode / "r1"

    lines = (case / "run.log").read_text(
        encoding="utf-8",
        errors="replace"
    ).splitlines()

    d = single_record(lines, "tpcc_metrics")
    config = single_record(lines, "tpcc_config")

    cc = config["cc"]

    require(
        cc == "lipah_native_nowait_2pl_v1",
        f"{mode} 事务引擎不一致 {cc}"
    )

    meta = metadata[mode]

    require(
        int(meta["warehouses"]) == 8
        and int(meta["threads"]) == 3
        and int(meta["repeat"]) == 1
        and int(meta["seed"]) == 73
        and meta["profile"] == "full",
        f"{mode} 原实验配置与补测目标不一致"
    )

    base_row = [
        mode,
        meta["warehouses"],
        meta["threads"],
        meta["repeat"],
        meta["seed"],
        meta["profile"],
    ]

    commits = int(d["commits"])
    sys_aborts = int(d["sys_aborts"])
    user_aborts = int(d["user_aborts"])

    aborts = sys_aborts + user_aborts
    abort_rate = aborts / max(1, aborts + commits)

    full_rows.append([
        *base_row,
        d["throughput_ops_s"],
        d["avg_latency_us"],
        d["p99_latency_us"],
        abort_rate,
        cc,
        commits,
        sys_aborts,
        user_aborts,
        d["elapsed_s"],
    ])

    tx = read_csv(
        case / "profile" / "summary" / "transactions.csv"
    )

    for key in ["commits", "sys_aborts", "user_aborts"]:
        require(
            sum(int(r[key]) for r in tx) == int(d[key]),
            f"{mode} {key} 与 run.log 不一致"
        )

    lat = {}

    for line in lines:
        if line.startswith("tpcc_window_latency "):
            rec = parse_line(line)
            idx = int(rec["window_id"])

            require(
                idx not in lat,
                f"{mode} 延迟窗口重复 {idx}"
            )

            lat[idx] = rec

    intervals = sorted(
        [r for r in tx if r["scope"] == "interval"],
        key=lambda r: int(r["window_id"])
    )

    require(
        [int(r["window_id"]) for r in intervals]
        == list(range(1, 11)),
        f"{mode} 200s 性能窗口不完整"
    )

    for r in intervals:

        idx = int(r["window_id"])

        require(
            idx in lat,
            f"{mode} 缺少窗口 {idx} 延迟"
        )

        rec = lat[idx]

        n = int(r["commits"])

        require(
            n == int(rec["commits"]),
            f"{mode} 窗口 {idx} 提交数不一致"
        )

        a = int(r["sys_aborts"]) + int(r["user_aborts"])

        window_rows.append([
            *base_row,
            idx * 20,
            n / 20.0,
            rec["avg_latency_us"],
            rec["p99_latency_us"],
            a / max(1, a + n),
            cc,
        ])

    print(
        f"{mode:<16}"
        f"{float(d['throughput_ops_s']):>12.2f}"
        f"{float(d['avg_latency_us']) / 1000:>12.3f}"
        f"{float(d['p99_latency_us']) / 1000:>12.3f}"
        f"{100 * abort_rate:>12.3f}"
        f"{len(intervals):>10}"
    )

require(len(full_rows) == 6, "性能记录数量错误")
require(len(window_rows) == 60, "性能窗口数量错误")

for name, header, records in [
    ("performance.csv", full_header, full_rows),
    ("performance-windows.csv", window_header, window_rows),
]:
    with (out / name).open(
        "w", newline="", encoding="utf-8"
    ) as f:
        writer = csv.writer(f)
        writer.writerow(header)
        writer.writerows(records)

    print()
    print(f"[PASS] {name} 生成完成，共 {len(records)} 条记录")

print()
print("=" * 78)
print("四、20–200 s 吞吐量汇总")
print("=" * 78)

print(f"{'Backend':<18}{'TPS':>14}{'kTPS':>14}")

for mode in modes:
    selected = [
        r for r in window_rows
        if r[0] == mode and int(r[6]) > 20
    ]

    tps = sum(float(r[7]) for r in selected) / len(selected)

    print(
        f"{mode:<18}"
        f"{tps:>14.3f}"
        f"{tps / 1000:>14.4f}"
    )

print()
print("[PASS] 六种机制数据合并及校验完成")
print(out)
PY

echo
echo "============================================================"
echo "五、重新绘制全部 G2 图表"
echo "============================================================"

export MPLBACKEND=Agg

python3 "$PLOT" "$OUT"

echo
echo "============================================================"
echo "六、检查绘图结果"
echo "============================================================"

FIG="$OUT/figures-clock6"

if [[ ! -s "$FIG/all-figures.pdf" ]]; then
    echo "[ERROR] 未找到合并后的 PDF"
    find "$OUT" -name '*.pdf'
    exit 1
fi

echo
echo "PNG 图片数量"
find "$FIG" -type f -name '*.png' | wc -l

echo
echo "PDF 文件数量"
find "$FIG" -type f -name '*.pdf' | wc -l

echo
echo "============================================================"
echo "[PASS] G2 全部绘图完成"
echo "============================================================"

echo
echo "合并后的实验数据"
echo "$OUT"

echo
echo "所有图片"
echo "$FIG"

echo
echo "合并 PDF"
echo "$FIG/all-figures.pdf"

echo
echo "加权统计汇总"
echo "$FIG/summary-20-200s.csv"

echo
echo "数据来源记录"
echo "$OUT/data_sources.csv"

echo
echo "原始实验和补测实验均未修改"
echo "============================================================"

