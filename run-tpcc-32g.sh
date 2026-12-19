#!/usr/bin/env bash
set -euo pipefail
root=$(realpath -- "${COST73_REPO:-$PWD}")
duration=${TPCC_DURATION_S:-200}
interval=${TPCC_MONITOR_INTERVAL_S:-10}
repeats=${TPCC_REPEATS:-1}
scratch=${SSD:-$HOME/lipah-ssd-scratch}
out_parent=${RESULTS:-$root/results-tpcc-32g}
cd -- "$root"
runner=lipah/scripts/run-tpcc-page-profile.sh
for required in "$runner" build-cost7.sh collect-four.py lipah/scripts/check-four.py; do
  [[ -f $required ]] || { echo "缺少 $required，请令 COST73_REPO 指向 Cost73 根目录" >&2; exit 1; }
done
for value in "$duration" "$interval" "$repeats"; do
  [[ $value =~ ^[1-9][0-9]*$ ]] || { echo '时长、间隔和重复次数须为正整数' >&2; exit 2; }
done
(( duration % interval == 0 && duration / interval <= 10000 )) ||
  { echo '时长须为采样间隔的整数倍，且窗口数不能超过 10000' >&2; exit 2; }
(( $(nproc) >= 41 )) ||
  { echo 'W40 的 Cost73 绑核配置需要至少 41 个可用逻辑 CPU' >&2; exit 2; }

mkdir -p -- "$scratch" "$out_parent"
scratch=$(realpath -- "$scratch")
out=$(mktemp -d -- "$(realpath -- "$out_parent")/tpcc-32g-XXXXXXXX")
echo "结果目录 $out"
exec > >(tee -a "$out/runner.log") 2>&1
patched=$(mktemp -- lipah/scripts/.run-tpcc-32g.XXXXXXXX)
trap 'rm -f -- "$patched"' EXIT
python3 - "$runner" "$patched" <<'PY'
import re, sys
from pathlib import Path
source, target = map(Path, sys.argv[1:])
text = source.read_text()
if not re.search(r'(?m)^  3\|10\|(?:20\|30\|)?38\|40\|100\|200\)', text):
    raise SystemExit('Cost73 runner 的仓库选择接口不同，无法自动启用 W20/W30')
text = text.replace('  3|10|38|40|100|200)', '  3|10|20|30|38|40|100|200)')
target.write_text(text)
PY
bash -n "$patched"
unset TPCC_NATIVE_SNAPSHOT TPCC_ZERO_SNAPSHOT TPCC_INTERLEAVE LIPAH_BACKEND LIPAH_UNIFIED_SELFTEST COST71_ZERO_TIMERS
export TPCC_BIN_DIR="$root/bin" TPCC_BUFFER_MIB=32768
export TPCC_DURATION_S=$duration TPCC_MONITOR_INTERVAL_S=$interval TPCC_REPEATS=$repeats
export LIPAH_VM_TOUCH=1 LIPAH_VM_PMU=off
if [[ -n ${ZERO_BOOST_LIB_DIR:-} ]]; then
  export LD_LIBRARY_PATH="$ZERO_BOOST_LIB_DIR:${LD_LIBRARY_PATH:-}"
fi
printf 'buffer_mib=32768\npage_bytes=4096\nduration_s=%s\ninterval_s=%s\nrepeats=%s\n' \
  "$duration" "$interval" "$repeats" > "$out/config.txt"
bash build-cost7.sh
sha256sum --quiet -c verified-binaries.sha256
cp -- verified-binaries.sha256 "$out/"
for scale in 10 20 30 40; do
  TPCC_THREADS=$scale bash "$patched" "$out/w$scale" "$scratch" "$scale" all
done

python3 collect-four.py "$out"
python3 - "$out" "$duration" "$interval" "$repeats" <<'PY'
import csv, sys
from collections import defaultdict
from pathlib import Path

root = Path(sys.argv[1])
duration, step, repeats = map(int, sys.argv[2:])
backends = ['hash','calico','lipah','predicache','vmcache','zero-on']
costs = ['alloc_cycles','mapping_cycles','reference_cycles','move_cycles','translation_cycles','validate_cycles']
paths = ['path_direct_no_wait','path_direct_wait','path_chasing_no_wait','path_chasing_wait']
window_count = duration // step

def read(path):
    with path.open(newline='') as stream:
        return list(csv.DictReader(stream))

def write(path, rows):
    with path.open('w', newline='') as stream:
        writer = csv.DictWriter(stream, fieldnames=list(rows[0]))
        writer.writeheader()
        writer.writerows(rows)

def read_windows(name, metrics):
    cases = defaultdict(dict)
    for row in read(root / 'four-tables' / name):
        if row['scope'] != 'interval':
            continue
        window = int(row['window_id'])
        case = row['case']
        if window in cases[case] or float(row['end_s']) != window * step:
            raise SystemExit(f'{name} 窗口重复或时间不符 {case}')
        cases[case][window] = {key: int(row[key]) for key in metrics}
    return cases

access = read_windows('access_method.csv', paths)
management = read_windows('manage_overhead.csv', costs)
performance, costs_per_fix = [], []
done = set()
for scale in (10, 20, 30, 40):
    suites = list((root / f'w{scale}').glob('tpcc-page-profile-4k.*/summary.csv'))
    if len(suites) != 1:
        raise SystemExit(f'W{scale} 汇总目录缺失或重复')
    summary, = suites
    expected = {(b, i) for b in backends for i in range(1, repeats + 1)}
    for row in read(summary):
        backend = row['backend']
        repetition = int(row['repetition'])
        expected.remove((backend, repetition))
        if [int(row[k]) for k in ('warehouses','threads','duration_s','buffer_mib')] != [scale,scale,duration,32768]:
            raise SystemExit(f'运行参数不一致 W{scale} {backend}')
        case = str(summary.parent.relative_to(root) / f'w{scale}/{backend}/repeat-{repetition}/profile')
        done.add(case)
        windows = set(range(1, window_count + 1))
        if set(access[case]) != windows or set(management[case]) != windows:
            raise SystemExit(f'测量窗口缺失 {case}')
        fix_count = sum(sum(window.values()) for window in access[case].values())
        if fix_count <= 0:
            raise SystemExit(f'没有成功 Fix {case}')
        ticks = {k: sum(window[k] for window in management[case].values()) for k in costs}
        commits, system, user = (int(row[k]) for k in ('commits','sys_aborts','user_aborts'))
        attempts = commits + system + user
        if attempts <= 0:
            raise SystemExit(f'没有事务尝试 {case}')
        info = dict(warehouses=scale, threads=scale, backend=backend, repetition=repetition,
                    duration_s=duration, buffer_mib=32768, page_bytes=4096)
        performance.append(dict(**info, throughput_tps=row['throughput_ops_s'],
                                avg_latency_us=row['avg_latency_us'], p99_latency_us=row['p99_latency_us'],
                                abort_rate_pct=100*(system+user)/attempts,
                                commits=commits, sys_aborts=system, user_aborts=user, elapsed_s=row['elapsed_s']))
        costs_per_fix.append(dict(**info, successful_fixes=fix_count, **ticks,
                                  **{k+'_per_fix': value/fix_count for k,value in ticks.items()},
                                  total_ticks_per_fix=sum(ticks.values())/fix_count))
    if expected:
        raise SystemExit(f'缺少运行 W{scale} {sorted(expected)}')
if done != set(access) or done != set(management):
    raise SystemExit('各统计表的运行范围不一致')
write(root/'performance.csv', performance)
write(root/'manage-overhead-per-fix.csv', costs_per_fix)
print(f'已核对 {len(done)} 组测试，每组 {window_count} 个正式窗口。结果目录 {root}')
PY
