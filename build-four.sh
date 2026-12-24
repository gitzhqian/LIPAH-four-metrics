#!/usr/bin/env bash
set -euo pipefail
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
cd "$root"
export ZERO_SOURCE_DIR="$root/zero" ZERO_BUILD_DIR="$root/zero-build" CARGO_TARGET_DIR="$root/target"
export CARGO_BUILD_JOBS=${JOBS:-2} RUST_BACKTRACE=1
if [[ -n ${ZERO_BOOST_LIB_DIR:-} ]]; then export LD_LIBRARY_PATH="$ZERO_BOOST_LIB_DIR:${LD_LIBRARY_PATH:-}";fi
flags='-include memory -include algorithm'
if [[ -n ${ZERO_BOOST_INCLUDE_DIR:-} ]]; then flags+=" -isystem $ZERO_BOOST_INCLUDE_DIR"; fi
(cd lipah; cargo +nightly-2026-06-02 test --locked --lib --features "4k_page,pt_profile_expand,pt_page_access,bp_clock" page_access_profile::)
cmake -S "$ZERO_SOURCE_DIR" -B "$ZERO_BUILD_DIR" -DCMAKE_BUILD_TYPE=RelWithDebInfo \
  -DCMAKE_POSITION_INDEPENDENT_CODE=ON -DCMAKE_CXX_FLAGS="$flags" \
  -DCMAKE_CXX_FLAGS_RELWITHDEBINFO="-O2 -g0 -DNDEBUG -DW_DEBUG_LEVEL=0" -DSM_PAGESIZE=4096
cmake --build "$ZERO_BUILD_DIR" --target sm -j "$CARGO_BUILD_JOBS"
mkdir -p bin build-logs
tmp=$(mktemp -d "$root/test-unified.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
rm -f -- verified-binaries.sha256
for entry in zero-on:bp_clock,zero_backend,no_bp_hint,no_tree_hint hash:bp_clock,no_bp_hint,no_tree_hint lipah:bp_clock calico:bp_array,no_bp_hint,no_tree_hint predicache:bp_predicache,no_tree_hint vmcache:vmcache,no_tree_hint; do
  b=${entry%%:*}
  echo "构建并验证 $b"
  (cd lipah; cargo +nightly-2026-06-02 build --release --locked --features "4k_page,pt_profile_expand,pt_page_access,${entry#*:}" --bin tpcc_page_profile --bin ycsb) >"build-logs/$b.log" 2>&1 || { tail -80 "build-logs/$b.log"; exit 1; }
  mkdir -p "bin/$b"
  exe="bin/$b/tpcc_page_profile"
  install -m755 "$CARGO_TARGET_DIR/release/tpcc_page_profile" "$exe"
  install -m755 "$CARGO_TARGET_DIR/release/ycsb" "bin/$b/ycsb"
  envargs=(-u LIPAH_BACKEND)
  db="$tmp/$b"
  if [[ $b == zero-on ]];then
    envargs+=(LIPAH_BACKEND=zero ZERO_SWIZZLE=1 ZERO_CREATE=1 ZERO_BUFFER_MIB=96 ZERO_LOAD_WAL=0 LIPAH_ZERO_TPCC_DIRTY=1 "ZERO_DB_DIR=$db")
  fi
  cfg=$(env "${envargs[@]}" "$exe" --print-profile-config)
  cc=lipah_native_nowait_2pl_v1
  [[ $b != zero-on ]] || cc=lipah_unified_nowait_2pl_v1
  [[ $cfg == "tpcc_build page_size_bytes=4096 backend=$b cc=$cc schema=baseline" ]] || { echo "配置错误 $cfg" >&2; exit 1; }
  timeout --kill-after=5 120 env "${envargs[@]}" LIPAH_UNIFIED_SELFTEST=1 "$exe" --phase load --db-dir "$db" --buffer-mib 96 --num-warehouses 1 --num-threads 2 >"build-logs/$b-test.log" 2>&1 || { tail -40 "build-logs/$b-test.log";exit 1; }
  marker="native_selftest PASS"
  [[ $b != zero-on ]] || marker="unified_selftest PASS"
  grep -Fx "$marker" "build-logs/$b-test.log"
  sha256sum "$exe" "bin/$b/ycsb" >>"$tmp/hashes"
done
mv -- "$tmp/hashes" verified-binaries.sha256
echo '六种机制构建及并发测试通过。执行 bash run-four.sh smoke 验证 TPC-C。'
