#!/usr/bin/env bash

set -Eeuo pipefail

# ============================================================
# TPC-C W40 / 2 GiB / 3 Workers / 90 s / Repeat 1
# Four-metric profiling
# ============================================================

ROOT="$HOME/LIPAH-four-1940b05"
PASSPORT="/media/$USER/My Passport"

export SSD="$HOME/lipah-ssd-scratch"

BASE="$PASSPORT/24ubuntu/tpcc-four-w40-b2g-r1"

cd "$ROOT"

# ---------------- 环境检查 ----------------

if ! mountpoint -q "$PASSPORT"; then
    echo "ERROR: My Passport 未挂载"
    exit 1
fi

for file in \
    run-four.sh \
    collect-four.py \
    verified-binaries.sha256 \
    lipah/scripts/check-four.py \
    lipah/scripts/run-tpcc-page-profile.sh
do
    if [[ ! -f "$file" ]]; then
        echo "ERROR: 缺少文件 $file"
        echo "请检查安装及编译是否完成"
        exit 1
    fi
done

mkdir -p "$SSD" "$BASE"

export RESULTS
RESULTS=$(mktemp -d "$BASE/experiment-$(date +%Y%m%d-%H%M%S)-XXXXXX")

exec > >(tee -a "$RESULTS/experiment.log") 2>&1

trap 'echo "实验失败，行号 $LINENO，结果目录 $RESULTS"' ERR

# ---------------- 实验参数 ----------------

export TPCC_REPEATS=1
export TPCC_THREADS=3
export TPCC_BUFFER_MIB=2048
export TPCC_DURATION_S=90
export TPCC_MONITOR_INTERVAL_S=10

export RUST_BACKTRACE=1

echo "=================================================="
echo " TPC-C Four-Metric Profiling"
echo "=================================================="
echo "Start       $(date)"
echo "Warehouses  40"
echo "Buffer      2048 MiB"
echo "Workers     3"
echo "Duration    90 seconds"
echo "Interval    10 seconds"
echo "Repeats     1"
echo "Backends    hash calico lipah predicache vmcache zero-on"
echo "SSD         $SSD"
echo "Results     $RESULTS"
echo "=================================================="

# ---------------- 保存机器信息 ----------------

{
    date
    uname -a
    lscpu
    free -h
    df -h "$SSD" "$RESULTS"
} > "$RESULTS/system-info.txt"

free -h
df -h "$SSD" "$RESULTS"

# ---------------- 二进制完整性检查 ----------------

echo
echo "检查编译产物..."

sha256sum --quiet -c verified-binaries.sha256

echo "二进制完整性检查通过"

# ---------------- 执行六种机制 ----------------

echo
echo "开始 W40 TPC-C 测试"

bash run-four.sh w40 all

# run-four.sh 正常结束时已经执行 collect-four.py

# ---------------- 提取性能与统计结果 ----------------

echo
echo "汇总性能和四组统计指标"

python3 - "$RESULTS" <<'PY'
import csv
import sys
from pathlib import Path
from collections import defaultdict

root = Path(sys.argv[1])

batches = list(root.glob("w40.*"))

if len(batches) != 1:
    raise SystemExit(f"批次目录数量异常: {batches}")

batch = batches[0]
tables = batch / "four-tables"

analysis = root / "analysis"
analysis.mkdir(exist_ok=True)

expected = {
    "hash",
    "calico",
    "lipah",
    "predicache",
    "vmcache",
    "zero-on"
}

def read_csv(path):
    with path.open(encoding="utf-8-sig", newline="") as f:
        return list(csv.DictReader(f))

def save_csv(path, rows):
    if not rows:
        raise RuntimeError(f"没有数据: {path}")

    fields = list(dict.fromkeys(
        k for row in rows for k in row
    ))

    with path.open("w", newline="", encoding="utf-8-sig") as f:
        writer = csv.DictWriter(f, fieldnames=fields)
        writer.writeheader()
        writer.writerows(rows)

# ============================================================
# 1. Performance
# ============================================================

performance = []

for path in (batch / "tpcc").rglob("summary.csv"):

    for row in read_csv(path):

        if not {
            "backend", "warehouses", "repetition",
            "commits", "sys_aborts", "user_aborts"
        }.issubset(row):
            continue

        if row["backend"] not in expected:
            continue

        if (
            int(row["warehouses"]) != 40 or
            int(row["repetition"]) != 1 or
            int(row["threads"]) != 3 or
            int(row["buffer_mib"]) != 2048 or
            int(row["duration_s"]) != 90
        ):
            raise RuntimeError(f"配置不一致: {path}")

        commits = int(row["commits"])
        system = int(row["sys_aborts"])
        user = int(row["user_aborts"])

        attempts = commits + system + user

        if attempts == 0:
            raise RuntimeError(f"没有事务: {path}")

        row["attempts"] = attempts

        row["system_abort_pct"] = round(
            100 * system / attempts, 6
        )

        row["user_abort_pct"] = round(
            100 * user / attempts, 6
        )

        row["total_abort_pct"] = round(
            100 * (system + user) / attempts, 6
        )

        row["commit_pct"] = round(
            100 * commits / attempts, 6
        )

        performance.append(row)

found = {r["backend"] for r in performance}

if found != expected or len(performance) != 6:
    raise RuntimeError(
        f"实验不完整，已有 {found}，缺少 {expected-found}，"
        f"共 {len(performance)} 条"
    )

save_csv(analysis / "performance.csv", performance)

print()
print("=" * 88)
print("TPC-C Performance")
print("=" * 88)

print(
    f'{"Backend":<14}'
    f'{"TPS":>12}'
    f'{"Avg(us)":>13}'
    f'{"P95(us)":>13}'
    f'{"P99(us)":>13}'
    f'{"Abort(%)":>12}'
)

for r in performance:
    print(
        f'{r["backend"]:<14}'
        f'{r.get("throughput_ops_s","NA"):>12}'
        f'{r.get("avg_latency_us","NA"):>13}'
        f'{r.get("p95_latency_us","NA"):>13}'
        f'{r.get("p99_latency_us","NA"):>13}'
        f'{r["total_abort_pct"]:>12.3f}'
    )

# ============================================================
# 2. Four metrics
# ============================================================

metrics = {
    "frame_use": "snapshot",
    "page_residency": "snapshot",
    "access_method": "interval",
    "manage_overhead": "interval",
}

checks = []

for name, scope in metrics.items():

    path = tables / f"{name}.csv"

    if not path.is_file():
        raise RuntimeError(f"缺少指标文件: {path}")

    rows = read_csv(path)

    total = [
        r for r in rows
        if r.get("scope") == "total"
    ]

    windows = [
        r for r in rows
        if r.get("scope") == scope
    ]

    grouped = defaultdict(list)

    for r in windows:
        grouped[r["case"]].append(r)

    if len(total) != 6:
        raise RuntimeError(
            f"{name}: total 行数异常 {len(total)}"
        )

    if len(grouped) != 6:
        raise RuntimeError(
            f"{name}: 场景数异常 {len(grouped)}"
        )

    for case, data in grouped.items():

        ids = sorted(int(r["window_id"]) for r in data)

        if ids != list(range(1, 10)):
            raise RuntimeError(
                f"{name}: {case} 窗口异常 {ids}"
            )

        checks.append({
            "metric": name,
            "case": case,
            "windows": len(data),
            "status": "PASS"
        })

    save_csv(analysis / f"{name}_total.csv", total)
    save_csv(analysis / f"{name}_windows.csv", windows)

    print()
    print(f"{name}: PASS")
    print(f"  整轮记录 {len(total)}")
    print(f"  窗口记录 {len(windows)}")

    print("  整轮统计")

    for r in total:
        print("   ", r)

# ============================================================
# 3. Audit and transactions
# ============================================================

for name in ["audit", "transactions"]:

    path = tables / f"{name}.csv"

    if path.exists():
        save_csv(
            analysis / f"{name}.csv",
            read_csv(path)
        )
    else:
        print(f"WARNING: 未找到 {name}.csv")

save_csv(analysis / "validation.csv", checks)

print()
print("=" * 70)
print("六种机制的性能记录及四组统计窗口完整性检查通过")
print("原始结果:", batch)
print("分析结果:", analysis)
print("=" * 70)

PY

# ---------------- 压缩主要结果 ----------------

tar -czf "$RESULTS/tpcc-w40-b2g-r1-core.tar.gz" \
    -C "$RESULTS" \
    analysis \
    system-info.txt

echo
echo "=================================================="
echo "测试完成"
echo "结束时间：$(date)"
echo "结果目录：$RESULTS"
echo "统计文件：$RESULTS/analysis"
echo "分析压缩包：$RESULTS/tpcc-w40-b2g-r1-core.tar.gz"
echo "=================================================="

