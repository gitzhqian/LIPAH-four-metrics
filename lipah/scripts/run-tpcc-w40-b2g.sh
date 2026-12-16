#!/usr/bin/env bash
# Pilot, matched legacy comparison, and gated formal matrix.
set -euo pipefail

if (( $# != 3 )); then
  echo 'Usage: bash scripts/run-tpcc-w40-b2g.sh pilot|compare|formal RESULTS_ROOT SSD_SCRATCH_ROOT' >&2
  exit 2
fi
mode=$1
case "$mode" in pilot|compare|formal) ;; *) echo "Unknown mode $mode" >&2; exit 2 ;; esac
script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
results=$(realpath -m -- "$2")
scratch=$(realpath -m -- "$3")
[[ -d $results && -d $scratch ]] || { echo 'Use existing results and SSD scratch directories' >&2; exit 2; }
export TPCC_NATIVE_SNAPSHOT="$scratch/tpcc-w40-4k-baseline-native"
export TPCC_BUFFER_MIB=2048 TPCC_THREADS=3 TPCC_DURATION_S=90 TPCC_INTERLEAVE=1
export TPCC_MONITOR_INTERVAL_S=10 TPCC_REPEATS=1

python3 - "$scratch" "$results" "$mode" <<'PY'
import os
import sys
from pathlib import Path
scratch, results, mode = map(Path, sys.argv[1:])
errors = []
allowed = os.sched_getaffinity(0)
main = os.sysconf("SC_NPROCESSORS_CONF") - 1
if main < 3 or not {0, 1, 2, main}.issubset(allowed):
    errors.append(f"Baseline affinity needs CPUs 0,1,2 and a distinct CPU {main}; allowed={sorted(allowed)}")
same_device = scratch.stat().st_dev == results.stat().st_dev
snapshot = scratch / "tpcc-w40-4k-baseline-native/db"
output_budget = 20 if mode.name == "formal" else 5
need = (10 if snapshot.is_dir() else 17) + (output_budget if same_device else 0)
for path, required in [(scratch, need)] + ([] if same_device else [(results, output_budget)]):
    space = os.statvfs(path)
    gib = space.f_bavail * space.f_frsize / 2**30
    if gib < required:
        errors.append(f"{path}: {gib:.2f} GiB free; need {required} GiB for snapshot/copy/growth/output")
limit_file = Path("/sys/fs/cgroup/memory.max")
limit = limit_file.read_text().strip() if limit_file.exists() else "max"
mem = {line.split(":")[0]: int(line.split()[1]) * 1024
       for line in Path("/proc/meminfo").read_text().splitlines() if ":" in line}
budget = min(mem["MemAvailable"], int(limit)) if limit != "max" else mem["MemAvailable"]
minimum = 6 if mode.name != "formal" else 24
if budget < minimum * 2**30:
    errors.append(f"Available memory ceiling {budget/2**30:.2f} GiB; require {minimum} GiB for this mode")
if errors:
    sys.exit("\n".join(errors))
PY

if [[ $mode != pilot ]]; then
  [[ -s $results/pilot/accepted-suite.txt ]] || {
    echo 'A validated Hash pilot is required first' >&2
    exit 1
  }
  read -r pilot < "$results/pilot/accepted-suite.txt"
  python3 "$script_dir/validate-tpcc-continuous.py" "$pilot" --mode pilot
fi
if [[ $mode == compare ]]; then
  unset TPCC_MONITOR_INTERVAL_S
fi
backend=hash
if [[ $mode == formal ]]; then
  [[ -s $results/compare/comparison.json ]] || { echo 'Run the Hash monitor-off comparison first' >&2; exit 1; }
  backend=native
  export TPCC_REPEATS=3
fi
destination="$results/$mode"
mkdir -p -- "$destination"
launch_log=$(mktemp "$destination/launch.XXXXXX")
bash "$script_dir/run-tpcc-page-profile.sh" "$destination" "$scratch" 40 "$backend" 2>&1 | tee "$launch_log"
suite=$(sed -n 's/^Results //p' "$launch_log")
case "$mode" in
  pilot)
    python3 "$script_dir/validate-tpcc-continuous.py" "$suite" --mode pilot | tee "$suite/validation.json"
    printf '%s\n' "$suite" > "$destination/accepted-suite.txt"
    ;;
  compare)
    python3 "$script_dir/validate-tpcc-continuous.py" "$pilot" --compare "$suite" |
      tee "$destination/comparison.json"
    ;;
  formal) python3 "$script_dir/validate-tpcc-continuous.py" "$suite" --mode formal | tee "$suite/validation.json" ;;
esac
