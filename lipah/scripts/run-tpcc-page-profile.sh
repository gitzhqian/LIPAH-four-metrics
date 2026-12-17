#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage: run-tpcc-page-profile.sh RESULTS_ROOT SSD_SCRATCH_ROOT [3,40,100|3,10|1|3|10|38|40|100|200] [native|hash|calico|lipah|predicache|vmcache|zero-on|all]

Defaults: warehouses 3,10; native backends; three repetitions; 60 seconds each.
Each case uses 4 KiB pages, a 1024 MiB load pool, three workers,
and a cold start. Each run gets a fresh copy of its warehouse-scale snapshot.
The baseline schema includes Customer and Order secondary indexes.
Workers use the baseline random warehouse selection and CPU affinity.
The five native backends share one snapshot. Zero-on uses its own snapshot and
the same LIPAH no-wait transaction manager. Select zero-on or all to include that comparison.
For Zero set ZERO_SOURCE_DIR and ZERO_BUILD_DIR to the patched 4 KiB engine.

TPCC_DURATION_S and TPCC_REPEATS can be reduced for smoke tests.
TPCC_THREADS sets the worker count (default: 3).
TPCC_BUFFER_MIB sets the run buffer pool (default: 1024 MiB).
TPCC_MONITOR_INTERVAL_S enables continuous statistics for native and Zero-on cases.
TPCC_INTERLEAVE=1 runs each repetition across all mechanisms before the next.
TPCC_ZERO_SNAPSHOT optionally retains one Zero-only initial image.
TPCC_NATIVE_SNAPSHOT can point to a persistent native snapshot directory.
TPCC_BIN_DIR can point to prebuilt binaries at BACKEND/tpcc_page_profile.
USAGE
}

fail() { printf 'Error: %s\n' "$*" >&2; exit 1; }

if [[ ${1:-} == --help || ${1:-} == -h ]]; then
  usage
  exit 0
fi
if (( $# < 2 || $# > 4 )); then
  usage >&2
  exit 2
fi

case "${3:-3,10}" in
  1) warehouses=(1) ;; # explicit smoke only
  3,40,100) warehouses=(3 40 100) ;;
  3,10) warehouses=(3 10) ;;
  3|10|38|40|100|200) warehouses=("$3") ;;
  *) fail 'warehouse selection must be 3,40,100 or 3,10 or 1, 3, 10, 38, 40, 100, or 200' ;;
esac
case "${4:-native}" in
  native) backends=(hash calico lipah predicache vmcache) ;;
  all) backends=(hash calico lipah predicache vmcache zero-on) ;;
  hash|calico|lipah|predicache|vmcache|zero-on) backends=("$4") ;;
  *) fail "unknown backend selection $4" ;;
esac

repeats=${TPCC_REPEATS:-3}
duration=${TPCC_DURATION_S:-60}
workers=${TPCC_THREADS:-3}
monitor_interval=${TPCC_MONITOR_INTERVAL_S:-}
interleave=${TPCC_INTERLEAVE:-0}
snapshot=${TPCC_NATIVE_SNAPSHOT:-}
if [[ -n $monitor_interval ]]; then
  [[ $monitor_interval =~ ^[1-9][0-9]*$ ]] || fail 'TPCC_MONITOR_INTERVAL_S must be positive'
fi
if [[ -n $snapshot && ( ${#warehouses[@]} != 1 || ${backends[-1]} == zero-on ) ]]; then
  fail 'TPCC_NATIVE_SNAPSHOT requires one warehouse scale and native mechanisms'
fi
if [[ -n ${TPCC_ZERO_SNAPSHOT:-} ]]; then
  [[ -z $snapshot && ${#warehouses[@]} == 1 && ${#backends[@]} == 1 && ${backends[0]} == zero-on ]] ||
    fail 'TPCC_ZERO_SNAPSHOT needs a single Zero-only scale'
  snapshot=$(realpath -m -- "$TPCC_ZERO_SNAPSHOT")
fi
run_buffer_mib=${TPCC_BUFFER_MIB:-1024}
[[ $repeats =~ ^[1-9][0-9]*$ && $duration =~ ^[1-9][0-9]*$ ]] ||
  fail 'TPCC_REPEATS and TPCC_DURATION_S must be positive integers'
[[ $run_buffer_mib =~ ^[1-9][0-9]*$ ]] || fail 'TPCC_BUFFER_MIB must be a positive integer'
[[ $workers =~ ^[1-9][0-9]*$ ]] || fail 'TPCC_THREADS must be a positive integer'

prebuilt=${TPCC_BIN_DIR:-}
if [[ -n $prebuilt ]]; then prebuilt=$(realpath -e -- "$prebuilt"); fi
if [[ -z $prebuilt && ${backends[-1]} == zero-on ]]; then
  [[ -d ${ZERO_SOURCE_DIR:-} && -f ${ZERO_BUILD_DIR:-}/CMakeCache.txt ]] ||
    fail 'set ZERO_SOURCE_DIR and ZERO_BUILD_DIR for the patched 4 KiB Zero build'
  ZERO_SOURCE_DIR=$(realpath -e -- "$ZERO_SOURCE_DIR")
  ZERO_BUILD_DIR=$(realpath -e -- "$ZERO_BUILD_DIR")
  export ZERO_SOURCE_DIR ZERO_BUILD_DIR
fi

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(dirname -- "$script_dir")
mkdir -p -- "$1" "$2"
results_root=$(realpath -- "$1")
scratch_root=$(realpath -- "$2")
build_root=$(realpath -m -- "${CARGO_TARGET_DIR:-$repo_root/target/tpcc-page-profile}")
suite=$(mktemp -d "$results_root/tpcc-page-profile-4k.XXXXXX")
exec 9>"$scratch_root/.ycsb-frame-profile.lock"
printf 'Results %s\nAcquiring SSD experiment lock %s\n' "$suite" "$scratch_root/.ycsb-frame-profile.lock"
flock -x 9
work=$(mktemp -d "$scratch_root/tpcc-page-profile-4k.XXXXXX")
finish_suite() {
  local status=$?
  python3 - "$suite" "$status" <<'PYTHON'
import csv
import sys
from pathlib import Path

suite, status = Path(sys.argv[1]), sys.argv[2]

def rows(name):
    path = suite / name
    if not path.is_file():
        return []
    with path.open(newline="") as stream:
        return list(csv.DictReader(stream))

def key(row):
    return tuple(row[k] for k in ("warehouses", "backend", "repetition"))

started = {key(row) for row in rows("run-order.csv")}
completed = {key(row) for row in rows("summary.csv")}
with (suite / "coverage.csv").open("w", newline="") as stream:
    out = csv.writer(stream)
    out.writerow(("warehouses", "backend", "repetition", "status", "reason"))
    for plan in rows("planned.csv"):
        case = key(plan)
        if case in completed:
            out.writerow((*case, "completed", "four_metrics_checked"))
        elif case in started and case[1]=="zero-on" and status=="0" and (suite/"timer-control.log").is_file():
            out.writerow((*case,"completed","timer_control_only"))
        elif case in started:
            out.writerow((*case, "failed", f"runner_exit_{status}; see launch/build/load/run logs"))
        else:
            out.writerow((*case, "not_started", f"runner_exit_{status}"))
PYTHON
  rm -rf -- "$work"
}
trap finish_suite EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
df -h -- "$work" "$suite"

cd -- "$repo_root"
declare -A binaries=()

build_backend() {
  local backend=$1 features binary expected reported cc=lipah_unified_nowait_2pl_v1
  if [[ -n ${binaries[$backend]:-} ]]; then return; fi
  case "$backend" in
    hash) features=bp_clock,no_bp_hint,no_tree_hint ;;
    calico) features=bp_array,no_bp_hint,no_tree_hint ;;
    lipah) features=bp_clock ;;
    predicache) features=bp_predicache,no_tree_hint ;;
    vmcache) features=vmcache,no_tree_hint ;;
    zero-on) features=bp_clock,zero_backend,no_bp_hint,no_tree_hint ;;
  esac
  if [[ -n $prebuilt ]]; then
    binary="$prebuilt/$backend/tpcc_page_profile"
  else
    printf 'Building %s\n' "$backend"
    CARGO_TARGET_DIR="$build_root/$backend" cargo +nightly-2026-06-02 build \
      --locked --release --features "4k_page,pt_profile_expand,pt_page_access,$features" \
      --bin tpcc_page_profile > "$suite/$backend-build.log" 2>&1 ||
      fail "build failed, see $suite/$backend-build.log"
    binary="$build_root/$backend/release/tpcc_page_profile"
  fi
  [[ -x $binary ]] || fail "binary is not executable $binary"
  if [[ $backend == zero-on ]]; then
    cc=lipah_unified_nowait_2pl_v1
    reported=$(env LIPAH_BACKEND=zero ZERO_SWIZZLE=1 "$binary" --print-profile-config)
  else
    reported=$(env -u LIPAH_BACKEND "$binary" --print-profile-config)
  fi
  expected="tpcc_build page_size_bytes=4096 backend=$backend cc=$cc schema=baseline"
  [[ $reported == "$expected" ]] || fail "unexpected build configuration for $backend ($reported)"
  binaries[$backend]=$binary
}

engine() {
  local backend=$1 phase=$2 db=$3 count=$4 create=0
  local buffer_mib=1024
  shift 4
  if [[ $phase == run ]]; then buffer_mib=$run_buffer_mib; fi
  local -a args=("${binaries[$backend]}" --phase "$phase" --db-dir "$db" \
    --num-warehouses "$count" --num-threads "$workers" --exec-time "$duration" --buffer-mib "$buffer_mib" \
    "$@")
  if [[ $phase == run && -n $monitor_interval ]]; then
    args+=(--monitor-interval-s "$monitor_interval")
  fi
  if [[ $backend == vmcache && $phase == run ]]; then
    args=(bash "$script_dir/vm-pmu.sh" "$case_dir" "${args[@]}")
  fi
  local -a timing=()
  if [[ $phase == run && -x /usr/bin/time ]]; then
    timing=(/usr/bin/time -v)
  fi
  if [[ $backend == zero-on ]]; then
    if [[ $phase == load ]]; then create=1; fi
    "${timing[@]}" env LIPAH_BACKEND=zero "ZERO_DB_DIR=$db" "ZERO_CREATE=$create" ZERO_SWIZZLE=1 \
      "ZERO_BUFFER_MIB=$buffer_mib" ZERO_LOAD_WAL=0 LIPAH_ZERO_TPCC_DIRTY=1 \
      "${args[@]}"
  else
    "${timing[@]}" env -u LIPAH_BACKEND "${args[@]}"
  fi
}

run_case() {
  local count=$1 backend=$2 repetition=$3 kind=native loader=hash cc=lipah_unified_nowait_2pl_v1
  local base load_results catalogue allocated apparent case_dir free copy
  if [[ $backend == zero-on ]]; then kind=zero; loader=zero-on; cc=lipah_unified_nowait_2pl_v1; fi
  printf '%s,%s,%s\n' "$count" "$backend" "$repetition" >> "$suite/run-order.csv"
  build_backend "$loader"
  build_backend "$backend"
  base="$work/w$count-$kind"
  load_results="$suite/w$count/$kind-snapshot"
  if [[ -n $snapshot ]]; then
    load_results="$snapshot"
    base="$snapshot/db"
  fi
  catalogue="$load_results/page-catalog.csv"
  if [[ ! -d $base ]]; then
    mkdir -p -- "$load_results"
    printf 'Loading %s warehouses with %s\n' "$count" "$loader"
    engine "$loader" load "$base" "$count" > "$load_results/load.log" 2>&1 ||
      fail "loading failed, see $load_results/load.log"
    engine "$loader" catalog "$base" "$count" --page-catalog "$catalogue.pending" \
      > "$load_results/catalog.log" 2>&1 || fail "page census failed, see $load_results/catalog.log"
    if [[ $kind == zero ]]; then
      for index in customer order; do
        grep -Fxq "Scanned $((30000*count)) records in $index secondary index" "$load_results/load.log" ||
          fail "incomplete $index verification"
      done
      grep -Fxq 'zero_load_wal enabled=0' "$load_results/load.log" || fail "Zero WAL-off mode not confirmed"
      grep -q ',secondary_leaf,' "$catalogue.pending" || fail "missing secondary pages"
    fi
    mv -- "$catalogue.pending" "$catalogue"
    if [[ $kind == zero && -n $snapshot ]]; then
      sha256sum < "${binaries[$backend]}" > "$snapshot/zero-binary.sha256"
    fi
  fi
  [[ -s $catalogue && -s $load_results/load.log && -s $base/lipah-tpcc-profile.dataset ]] ||
    fail "incomplete initial image at $load_results"
  if [[ -n $snapshot ]]; then
    [[ $(<"$base/lipah-tpcc-profile.dataset") == "tpcc-profile-v2 ${kind/zero/zero-unified-v1} baseline $count 4096" ]] ||
      fail "incompatible initial image at $snapshot"
    if [[ $kind == zero ]]; then
      [[ -s "$base/db" && -s "$base/lipah-zero.catalog" && -d "$base/log" && -d "$base/archive" &&
         -s "$snapshot/zero-binary.sha256" && $(<"$snapshot/zero-binary.sha256") == "$(sha256sum < "${binaries[$backend]}")" ]] ||
        fail "incomplete or different Zero build at $snapshot; choose a new snapshot path"
      mkdir -p "$suite/w$count/zero-snapshot"
      cp -- "$load_results/load.log" "$load_results/catalog.log" "$suite/w$count/zero-snapshot/"
    fi
    printf '%s\n' "$snapshot" > "$suite/$kind-snapshot-path.txt"
  fi

  read -r allocated _ < <(du -s -B1 -- "$base")
  read -r apparent _ < <(du -s -B1 --apparent-size -- "$base")
  case_dir="$suite/w$count/$backend/repeat-$repetition"
  mkdir -p -- "$case_dir"
  free=$(df -B1 --output=avail -- "$work" | tail -n1)
  (( free >= allocated )) || fail "need at least $allocated bytes to copy the snapshot; $free available in $work"
  copy="$work/run-copy"
  printf 'Running %s warehouse(s), %s, repetition %s\n' "$count" "$backend" "$repetition"
  cp -a --reflink=auto --sparse=always -- "$base" "$copy"
  if ! engine "$backend" run "$copy" "$count" --page-catalog "$catalogue" \
    --profile-dir "$case_dir/profile" > "$case_dir/run.log" 2>&1; then
    fail "measurement failed, see $case_dir/run.log"
  fi
  rm -rf -- "$copy"
  if [[ $backend == zero-on && ${COST71_ZERO_TIMERS:-on} == off ]]; then
    grep -Fxq 'cost71 zero_timers=off diagnostic_only' "$case_dir/run.log" || fail 'counter mode mismatch'
    grep '^tpcc_metrics ' "$case_dir/run.log" >> "$suite/timer-control.log"
    return
  fi
  python3 "$script_dir/check-four.py" "$case_dir/profile" "$suite/summary.csv" "$backend" "$cc" "$count" "$repetition" "$duration" "$run_buffer_mib" "$workers"

}

printf 'warehouses,backend,repetition\n' > "$suite/run-order.csv"
printf 'warehouses,backend,repetition\n' > "$suite/planned.csv"
for count in "${warehouses[@]}"; do
  if [[ $interleave == 1 ]]; then
    for (( repetition=1; repetition<=repeats; repetition++ )); do
      for backend in "${backends[@]}"; do
        printf '%s,%s,%s\n' "$count" "$backend" "$repetition" >> "$suite/planned.csv"
      done
    done
  else
    for backend in "${backends[@]}"; do
      for (( repetition=1; repetition<=repeats; repetition++ )); do
        printf '%s,%s,%s\n' "$count" "$backend" "$repetition" >> "$suite/planned.csv"
      done
    done
  fi
done
previous_count=
while IFS=, read -r count backend repetition; do
  if [[ $count == warehouses ]]; then continue; fi
  if [[ -n $previous_count && $count != "$previous_count" ]]; then
    rm -rf -- "$work/w$previous_count-native" "$work/w$previous_count-zero"
  fi
  run_case "$count" "$backend" "$repetition" </dev/null
  previous_count=$count
done < "$suite/planned.csv"

if [[ -f "$suite/summary.csv" ]]; then echo "Summary $suite/summary.csv"; else echo "Control $suite/timer-control.log"; fi
