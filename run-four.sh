#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")" && pwd)
cd "$root"
mode=${1:-smoke}
backend=${2:-all}
case "$backend" in
 all) list=(hash calico lipah predicache vmcache zero-on);;
 hash|lipah|calico|vmcache|predicache|zero-on) list=("$backend");;
 *) echo '未知机制' >&2;exit 2;;
esac
sha256sum --quiet -c verified-binaries.sha256
export TPCC_BIN_DIR="$root/bin"
if [[ -n ${ZERO_BOOST_LIB_DIR:-} ]]; then export LD_LIBRARY_PATH="$ZERO_BOOST_LIB_DIR:${LD_LIBRARY_PATH:-}";fi
ssd="${SSD:-$HOME/lipah-ssd-scratch}"
out="${RESULTS:-$root/results-four}"
mkdir -p -- "$out" "$ssd"
dst=$(mktemp -d -- "$out/$mode.XXXXXXXX")
echo "本次结果 $dst"
tpcc(){
 bash lipah/scripts/run-tpcc-page-profile.sh "$dst/tpcc" "$ssd" "$1" "$backend"
}
ycsb(){
 for b in "${list[@]}";do
  YCSB_PAGE_ACCESS=1 ZERO_LOAD_WAL=0 YCSB_PAGE_KIB=4 bash lipah/scripts/run-ycsb-frame-profile.sh "$b" "$root/bin/$b/ycsb" "$dst/ycsb" "$ssd"
 done
}
case "$mode" in
 smoke)
  export YCSB_DURATION_S=2 YCSB_MONITOR_INTERVAL_S=1 YCSB_SIZE=small YCSB_SMALL_KEYS=3000 YCSB_THREADS=1 YCSB_BUFFER_MIB=96 YCSB_LOAD_BUFFER_MIB=96 YCSB_KEY_PATTERN=uniform
  export YCSB_KEEP_DATASETS=0 YCSB_SHARE_NATIVE_DATASETS=0 YCSB_SHARE_EXTRA_LARGE=0
  export TPCC_THREADS=1 TPCC_REPEATS=1 TPCC_BUFFER_MIB=96 TPCC_DURATION_S=2 TPCC_MONITOR_INTERVAL_S=1
  unset TPCC_NATIVE_SNAPSHOT TPCC_ZERO_SNAPSHOT
  ycsb
  tpcc 1;;
 ycsb)
  export YCSB_SMALL_KEYS=${YCSB_SMALL_KEYS:-320000} YCSB_EXTRA_LARGE_KEYS=${YCSB_EXTRA_LARGE_KEYS:-36000000}
  ycsb;;
 w40)
  export TPCC_BUFFER_MIB=2048 TPCC_DURATION_S=${TPCC_DURATION_S:-90} TPCC_THREADS=3 TPCC_MONITOR_INTERVAL_S=${TPCC_MONITOR_INTERVAL_S:-10} TPCC_REPEATS=${TPCC_REPEATS:-1}
  tpcc 40;;
 scale)
  export TPCC_BUFFER_MIB=6144 TPCC_DURATION_S=60 TPCC_THREADS=3 TPCC_REPEATS=${TPCC_REPEATS:-3}
  unset TPCC_MONITOR_INTERVAL_S
  tpcc 3,40,100;;
 *) echo '用法 bash run-four.sh smoke|ycsb|w40|scale [all|hash|calico|lipah|vmcache|predicache|zero-on]' >&2;exit 2;;
esac
python3 collect-four.py "$dst"
