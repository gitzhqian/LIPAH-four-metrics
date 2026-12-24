#!/usr/bin/env bash
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

runner=tpcc-small-seven-native.sh

test -f "$runner" && test -s lipah/src/space_sampler.rs || {
    echo "错误：请检查 Native NoWait v2 和 Space v3 是否已经安装"
    exit 1
}

# ============================================================
# 实验数据目录
# ============================================================

export TPCC_SMALL_ROOT="/media/zhangqian/My Passport/24ubuntu/data/tpcc-seven"

test -d "$TPCC_SMALL_ROOT" || {
    echo "错误：请检查移动硬盘是否已经挂载及数据目录是否存在"
    exit 1
}

export PYTHONDONTWRITEBYTECODE=1

# 两个实验均执行一轮
export REPEATS=1

# 为本次测试单独建立日志目录
logs=$(mktemp -d "$TPCC_SMALL_ROOT/pair.XXXXXXXX")

echo "=================================================="
echo "TPC-C SMALL SERVER TEST"
echo "=================================================="
echo "开始时间：$(date)"
echo "日志目录：$logs"
echo "数据目录：$TPCC_SMALL_ROOT"
echo "重复次数：$REPEATS"
echo "=================================================="

df -h "$TPCC_SMALL_ROOT"

# ============================================================
# 依次执行 G1-off 和 G2-on
# ============================================================

for job in g1-off g2-on; do

    echo
    echo "=================================================="
    echo "开始执行：$job"
    echo "时间：$(date)"
    echo "=================================================="

    if [[ "$job" == "g1-off" ]]; then

        echo "Page size       : 16 KiB"
        echo "Buffer pool     : 1024 MiB"
        echo "Warehouses      : 1 / 2 / 3"
        echo "Threads         : 1 / 2 / 3"
        echo "Warmup          : 30 s"
        echo "Execution       : 60 s"
        echo "Page statistics : OFF"
        echo "Repeats         : 1"

    else

        echo "Page size       : 16 KiB"
        echo "Buffer pool     : 512 MiB"
        echo "Warehouses      : 8"
        echo "Threads         : 3"
        echo "Warmup          : 0 s"
        echo "Execution       : 200 s"
        echo "Page statistics : ON"
        echo "Window          : 20 s"
        echo "Space sampling  : 250 ms"
        echo "Repeats         : 1"

    fi

    log="$logs/$job.log"

    # 调用原有 Native NoWait 测试程序
    REPEATS=1 bash "$runner" "$job" 2>&1 | tee "$log"

    # 获取当前实验实际输出目录
    csv=$(tail -n 1 "$log")

    if [[ ! -s "$csv" ]]; then
        echo "错误：未找到性能结果文件"
        echo "请检查日志：$log"
        exit 1
    fi

    # ========================================================
    # 校验实验结果
    # ========================================================

    python3 - "$job" "$csv" <<'PY'
import csv
import sys

from pathlib import Path

job, name = sys.argv[1:]
p = Path(name)

modes = [
    "hash",
    "hash-spin",
    "calico",
    "lipah",
    "predicache",
    "vmcache",
    "lean-swip",
]

def check(path, expected, window=False):
    with path.open(newline="") as f:
        rows = list(csv.DictReader(f))

    got = [
        (
            r["backend"],
            int(r["warehouses"]),
            int(r["threads"]),
            int(r["repeat"]),
            int(r["end_s"]) if window else 0,
        )
        for r in rows
    ]

    if sorted(got) != sorted(expected):
        raise SystemExit(
            f"结果缺失、重复或实验配置不符：{path}"
        )

    print(f"校验通过：{len(rows)} 条记录")
    print(path)


if job == "g1-off":

    # 7 种机制 × 3 个线程规模 × 1 轮
    check(
        p,
        [
            (m, t, t, 1, 0)
            for m in modes
            for t in (1, 2, 3)
        ],
    )

else:

    # 7 种机制 × 1 轮
    check(
        p,
        [
            (m, 8, 3, 1, 0)
            for m in modes
        ],
    )

    # 7 种机制 × 10 个时间窗口
    check(
        p.with_name("performance-windows.csv"),
        [
            (m, 8, 3, 1, s)
            for m in modes
            for s in range(20, 201, 20)
        ],
        True,
    )

    # 检查七种机制的统计文件
    for m in modes:

        d = p.parent / "w8" / m / "r1/profile/summary"

        required = [
            "frame_use.csv",
            "page_residency.csv",
            "access_method.csv",
            "manage_overhead.csv",
            "frame_space.csv",
            "space_samples.csv",
            "space_overhead.csv",
        ]

        for filename in required:

            f = d / filename

            if not f.is_file() or not f.stat().st_size:
                raise SystemExit(
                    f"统计文件缺失或为空：{f}"
                )

        print(f"[PASS] {m} 统计文件完整")

print(f"[PASS] {job} 实验结果检查完成")
PY

    printf '%s\t%s\n' "$job" "$csv" \
        >> "$logs/results.tsv"

    echo
    echo "=================================================="
    echo "完成：$job"
    echo "完成时间：$(date)"
    echo "性能结果：$csv"
    echo "=================================================="

done

echo
echo "=================================================="
echo "全部实验执行完成"
echo "结束时间：$(date)"
echo "=================================================="

cat "$logs/results.tsv"

echo
echo "本次实验结果索引："
echo "$logs/results.tsv"

echo "本次实验日志："
echo "$logs"

