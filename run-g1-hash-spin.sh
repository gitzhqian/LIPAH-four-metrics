#!/usr/bin/env bash
set -euo pipefail
repo=$(git rev-parse --show-toplevel)
job=g1-off
profile=txn
scales=(1 2 3)
mib=1024
seconds=60
warm=30
n=${REPEATS:-3}
[[ $# -eq 0 || ($# -eq 1 && $1 == g1-off) ]] || { echo "usage: bash run-g1-hash-spin.sh [g1-off]" >&2; exit 2; }
[[ $n =~ ^[1-9][0-9]*$ ]]
grep -Fq 'fn page_stats_on(' "$repo/lipah/src/bin/tpcc_page_profile.rs" || { echo '请先应用页级统计开关'; exit 1; }
cd "$repo"
digest=$(git ls-files -co --exclude-standard -z -- lipah build-cost7.sh run-tpcc-unified.sh | sort -zu | xargs -0 -r sha256sum | sha256sum | cut -c1-16)
root=$(realpath -m "${TPCC_SMALL_ROOT:-/media/zhangqian/My Passport/24ubuntu/data/tpcc-seven}/g1-hash-spin/$digest")
mkdir -p "$root"
exec 9>"$root/experiment.lock"
flock -x 9
cd "$root"
export JOBS=2 CARGO_BUILD_JOBS=2 LIPAH_VM_TOUCH=1 LIPAH_VM_PMU=off
unset LIPAH_BACKEND LIPAH_UNIFIED_SELFTEST COST71_ZERO_TIMERS TPCC_IO_STAT_FILE
src=$root/build
if [[ ! -f "$src/ready" ]]; then
 mkdir -p "$src"
 rsync -a --exclude=target --exclude=__pycache__ "$repo/lipah" "$repo/build-cost7.sh" "$src/"
 bash "$repo/run-tpcc-unified.sh" --prepare-lean-source "$src" 16
 cd "$src"
 for entry in hash:bp_clock,no_bp_hint,no_tree_hint hash-spin:hash_spin calico:bp_array,no_bp_hint,no_tree_hint lipah:bp_clock predicache:bp_predicache,no_tree_hint vmcache:vmcache,no_tree_hint; do
   mode=${entry%%:*}
   (cd lipah; CARGO_TARGET_DIR="$src/target" cargo +nightly-2026-06-02 build --release --locked --features "16k_page,pt_profile_expand,pt_page_access,${entry#*:}" --bin tpcc_page_profile)
   mkdir -p "bin/$mode"
   cp target/release/tpcc_page_profile "bin/$mode/"
   "bin/$mode/tpcc_page_profile" --print-profile-config | grep -F "page_size_bytes=16384 backend=$mode cc=lipah_native_nowait_2pl_v1 "
 done
 (cd lipah; CARGO_TARGET_DIR="$src/target" cargo +nightly-2026-06-02 build --release --locked --features lean_backend,16k_page --bin tpcc_page_profile)
 mkdir -p bin/lean
 cp target/release/tpcc_page_profile bin/lean/
 for mode in lean-swip; do
   LIPAH_BACKEND=$mode bin/lean/tpcc_page_profile --print-profile-config | grep -F "page_size_bytes=16384 backend=$mode cc=lipah_native_nowait_2pl_v1 "
 done
 touch ready
fi
cd "$root"
out=$(mktemp -d "$root/$job.XXXXXXXX")
echo "结果目录 $out"
echo 'backend,warehouses,threads,repeat,seed,profile,throughput_ops_s,avg_latency_us,p99_latency_us,abort_rate,cc,commits,sys_aborts,user_aborts,elapsed_s' > "$out/performance.csv"
invoke() {
 local mode=$1 phase=$2 db=$3 buf=$4
 shift 4
 local exe="$src/bin/$mode/tpcc_page_profile"
 local -a envs=()
 case $mode in
   lean-*) exe="$src/bin/lean/tpcc_page_profile"; envs=("LIPAH_BACKEND=$mode");;
 esac
 env "${envs[@]}" "$exe" --phase "$phase" --db-dir "$db" --buffer-mib "$buf" --num-warehouses "$w" "$@"
}
tmp=$(mktemp -d "$root/work.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
for w in "${scales[@]}"; do
 t=$w; args=(--fixed-warehouse-per-thread)
 for ((r=1;r<=n;r++)); do
 modes=(hash hash-spin calico lipah predicache vmcache lean-swip)
 for ((i=0;i<${#modes[@]};i++)); do
   mode=${modes[(i + 3*(r-1) + w-1) % ${#modes[@]}]}
   loader=hash
   case $mode in lean-*) loader=lean-swip;; esac
   snap="$root/base-$loader-w$w"
   if [[ ! -d $snap ]]; then
     mkdir "$tmp/new"
     invoke "$loader" load "$tmp/new/db" 1024 >"$out/load-$loader-w$w.log" 2>&1
     invoke "$loader" catalog "$tmp/new/db" 1024 --page-catalog "$tmp/new/pages.csv" >"$out/catalog-$loader-w$w.log" 2>&1
     mv "$tmp/new" "$snap"
   fi
   pages=$(( $(wc -l < "$snap/pages.csv") - 1 ))
   (( pages > 0 && (warm ? pages < mib*64 : pages > mib*64) )) || { echo "容量检查失败 $snap pages=$pages"; exit 1; }
   case_dir="$out/w$w/$mode/r$r"; mkdir -p "$case_dir"
   cp -a --reflink=auto --sparse=always "$snap/db" "$tmp/db"
   python3 - "$tmp/db" <<'PY'
import os,sys
from pathlib import Path
for p in Path(sys.argv[1]).rglob('*'):
    if p.is_file():
        with p.open('rb') as f:
            os.fsync(f.fileno())
            os.posix_fadvise(f.fileno(),0,0,os.POSIX_FADV_DONTNEED)
PY
   export TPCC_PAGE_STATS=${job##*-}
   export TPCC_WORKER_SEED=$((72+r)) LEAN_PROFILE=$profile
   export TPCC_MANAGEMENT_TIMING=1
   if [[ $profile == txn ]]; then export TPCC_MANAGEMENT_TIMING=0; fi
   echo "$job W$w T$t $mode r$r"
   invoke "$mode" run "$tmp/db" "$mib" --num-threads "$t" --exec-time "$seconds" --warmup-secs "$warm" "${args[@]}" --page-catalog "$snap/pages.csv" --profile-dir "$case_dir/profile" >"$case_dir/run.log" 2>&1
   grep -q "^tpcc_config backend=$mode .*warehouse_selection=fixed-per-worker warmup_s=$warm " "$case_dir/run.log"
   grep -qx txn-only "$case_dir/profile/summary/profile-mode"
   test ! -e "$case_dir/profile/summary/access_method.csv"
   python3 "$src/lipah/scripts/check-native-profile.py" "$case_dir" "$TPCC_PAGE_STATS"
   python3 - "$case_dir/run.log" "$mode" "$w" "$t" "$r" "$TPCC_WORKER_SEED" "$profile" >>"$out/performance.csv" <<'PY'
import csv,sys,re
from pathlib import Path
line,=(s for s in Path(sys.argv[1]).read_text().splitlines() if s.startswith("tpcc_metrics "))
d=dict(x.split("=",1) for x in line.split()[1:])
config, = (s for s in Path(sys.argv[1]).read_text().splitlines() if s.startswith("tpcc_config "))
cc = dict(field.split("=",1) for field in config.split()[1:])["cc"]
assert cc == "lipah_native_nowait_2pl_v1", cc
a=int(d["sys_aborts"])+int(d["user_aborts"])
csv.writer(sys.stdout).writerow([*sys.argv[2:],d["throughput_ops_s"],d["avg_latency_us"],d["p99_latency_us"],a/max(1,a+int(d["commits"])),cc,d["commits"],d["sys_aborts"],d["user_aborts"],d["elapsed_s"]])

PY
   rm -rf -- "$tmp/db"
 done
 done
done
echo "$out/performance.csv"
python3 - "$out/performance.csv" <<'PY'
import csv, statistics, sys
from collections import defaultdict
samples = defaultdict(list)
with open(sys.argv[1], newline="") as f:
    for row in csv.DictReader(f):
        samples[row["backend"], int(row["threads"])].append(float(row["throughput_ops_s"])/1000)
print("Committed throughput (mean kTPS)      1T       2T       3T")
for mode in ("hash", "hash-spin", "calico", "lipah", "predicache", "vmcache", "lean-swip"):
    print(f"{mode:<32}", " ".join(f"{statistics.mean(samples[mode,t]):8.3f}" for t in (1,2,3)))
PY
