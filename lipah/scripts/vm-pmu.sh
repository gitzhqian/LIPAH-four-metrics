#!/usr/bin/env bash
# Invoked only for vmcache --phase run. Never add PMU counts to TSC ticks.
set -euo pipefail
dir=${1:?}; shift
mkdir -p -- "$dir"
mode=${LIPAH_VM_PMU:-off}
export LIPAH_VM_TOUCH=${LIPAH_VM_TOUCH:-1}
[[ $LIPAH_VM_TOUCH == 0 || $LIPAH_VM_TOUCH == 1 ]] || exit 2
printf 'touch=%s\nmode=%s\ncpu=%s\n' "$LIPAH_VM_TOUCH" "$mode" "$(uname -m)" >"$dir/vm-probe.txt"
case $mode in
 off) exec "$@";;
 stat)
  command -v perf >/dev/null || { echo 'missing perf' >&2; exit 2; }
  events=${LIPAH_VM_EVENTS:-cycles:u,dTLB-loads:u,dTLB-load-misses:u,dtlb_load_misses.walk_active:u}
  printf 'events=%s\n' "$events" >>"$dir/vm-probe.txt"
  perf stat -x ';' -o "$dir/vm-stat.csv" -e "$events" -- "$@"
  if grep -Eq 'not supported|not counted|不支持|未计数' "$dir/vm-stat.csv";then
   echo 'Missing events. Check perf list. No valid TLB result.' >&2; exit 2
  fi;;
 mem)
  [[ $LIPAH_VM_TOUCH == 1 ]] || exit 2
  command -v perf >/dev/null || { echo 'missing perf' >&2; exit 2; }
  perf mem -t load record -o "$dir/vm.data" -- "$@"
  perf mem report -i "$dir/vm.data" --stdio -s symbol,tlb,mem >"$dir/vm-mem.txt"
  grep -F lipah_vm_payload_sample "$dir/vm-mem.txt" >"$dir/vm-sample.txt" || {
    echo 'No attributable payload sample. TLB status unknown.' >&2; exit 2; };;
 *) echo 'LIPAH_VM_PMU=off|stat|mem' >&2; exit 2;;
esac
