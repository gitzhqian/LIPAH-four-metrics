#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
if [[ ${1:-} == --collect && $# == 2 ]]; then
  exec python3 diagnose.py "$2" --w40
fi
duration=${1:-${TPCC_DURATION_S:-90}}
interval=${2:-${TPCC_MONITOR_INTERVAL_S:-10}}
if [[ $# -gt 2 || ! $duration =~ ^[1-9][0-9]*$ || ! $interval =~ ^[1-9][0-9]*$ ]] ||
   (( duration % interval != 0 || duration / interval > 10000 )); then
  echo '用法 bash run-w40-cost73.sh [运行秒数 [采样秒数]]，运行秒数须为采样秒数的整数倍' >&2
  exit 2
fi
export TPCC_DURATION_S=$duration TPCC_MONITOR_INTERVAL_S=$interval TPCC_REPEATS=1
export SSD="${SSD:-$HOME/lipah-ssd-scratch}" LIPAH_VM_TOUCH=1 LIPAH_VM_PMU=off
unset TPCC_NATIVE_SNAPSHOT TPCC_ZERO_SNAPSHOT TPCC_INTERLEAVE LIPAH_BACKEND LIPAH_UNIFIED_SELFTEST COST71_ZERO_TIMERS
bash build-cost7.sh
parent=${COST73_RESULTS:-$PWD/results-cost73}
mkdir -p -- "$parent"
RESULTS=$(mktemp -d -- "$(realpath -- "$parent")/w40-XXXXXXXX")
export RESULTS
printf 'duration_s=%s\ninterval_s=%s\n' "$duration" "$interval" >"$RESULTS/config.txt"
cp verified-binaries.sha256 "$RESULTS/"
echo "结果目录 $RESULTS"
bash run-four.sh w40 all 2>&1 | tee "$RESULTS/runner.log"
python3 diagnose.py "$RESULTS" --w40
