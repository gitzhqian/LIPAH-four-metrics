#!/usr/bin/env bash
set -euo pipefail
run=$(realpath -- "${1:?用法 bash retry-w500-vmcache-4k.sh 原实验目录}")
ssd=${SSD:-/data/tmp/tpcc-scratch}
src="$run/source-4k"
catalogue=$(find "$run/g2-4k/w500" -path '*/native-snapshot/page-catalog.csv' -type f -print)
[[ -f $catalogue ]] || { echo '需要唯一一份已完成的 W500 原始页目录' >&2; exit 1; }
(
  cd "$src"
  sha256sum --quiet -c verified-binaries.sha256
)
job=$(mktemp -d "$run/retry-w500-vmcache-4k.XXXXXXXX")
echo "补跑目录 $job"
rsync -a --exclude='.git' --exclude='target' --exclude='__pycache__' "$src/lipah" "$job/"
mkdir -p "$job/bin/hash" "$job/bin/vmcache"
ln -s -- "$src/bin/hash/tpcc_page_profile" "$job/bin/hash/tpcc_page_profile"
python3 - "$catalogue" "$job/lipah/src/bp/vmcache.rs" <<'PY' | tee "$job/slot-layout.txt"
import csv,re,sys
from pathlib import Path
maximum={}
with open(sys.argv[1],newline='') as f:
    for row in csv.DictReader(f):
        container,pid=int(row["store"]),int(row["pid"])
        if not 0 <= container < 16 or pid < 0:
            raise SystemExit(f"Unexpected vmcache key, store={container}, pid={pid}")
        maximum[container]=max(maximum.get(container,0),pid)
if not maximum:
    raise SystemExit("Empty catalogue")
highest=max(maximum.values())
# Keep 4 container bits and at least 25% PID growth headroom.
bits=max(28, 4+(highest+max(1,highest//4)).bit_length())
if bits>30:
    raise SystemExit(f"Refusing to reserve more than 4 TiB of page address space, highest PID={highest}")
p=Path(sys.argv[2])
s,n=re.subn(r'(const VMCACHE_LARGE_SLOT_BITS: usize = )27;',lambda m:f"{m[1]}{bits};",p.read_text())
if n!=1:
    raise SystemExit("Unexpected Cost73 vmcache layout")
p.write_text(s)
print(f"slot_bits={bits} pid_limit_exclusive={1<<(bits-4)} virtual_bytes={4096*(1<<bits)}")
for container,pid in sorted(maximum.items()):print(f"store={container} max_pid={pid}")
PY
(
  cd "$job/lipah"
  CARGO_TARGET_DIR="$job/target" CARGO_BUILD_JOBS="${JOBS:-8}" \
    cargo +nightly-2026-06-02 build --release --locked \
    --features '4k_page,pt_profile_expand,pt_page_access,vmcache,no_tree_hint' --bin tpcc_page_profile
)
install -m755 "$job/target/release/tpcc_page_profile" "$job/bin/vmcache/tpcc_page_profile"
unset LIPAH_BACKEND COST71_ZERO_TIMERS TPCC_FIXED_WAREHOUSE TPCC_WARMUP_S TPCC_ZERO_SNAPSHOT TPCC_INTERLEAVE
# A persistent initial image allows a later retry to avoid reloading and rescanning.
export TPCC_NATIVE_SNAPSHOT="${TPCC_NATIVE_SNAPSHOT:-$run/retry-native-w500-4k-snapshot}"
export TPCC_BIN_DIR="$job/bin" TPCC_BUFFER_MIB=32768 TPCC_LOAD_BUFFER_MIB=32768
export TPCC_DURATION_S=200 TPCC_THREADS=40 TPCC_REPEATS=1 TPCC_MONITOR_INTERVAL_S=20
export LIPAH_VM_TOUCH=1 LIPAH_VM_PMU=off
cd "$src"
bash lipah/scripts/run-tpcc-page-profile.sh "$job/results" "$ssd" 500 vmcache
