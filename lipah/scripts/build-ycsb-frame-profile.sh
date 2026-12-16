#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage: build-ycsb-frame-profile.sh BACKEND [4|8|16]
BACKEND: hash | lipah | predicache | calico | vmcache | zero-off | zero-on
Page size defaults to 4 KiB. For Zero, point ZERO_SOURCE_DIR and ZERO_BUILD_DIR
at the patched source and libsm build for the selected size before running.
USAGE
}

if [[ ${1:-} == --help || ${1:-} == -h ]]; then
  usage
  exit 0
fi
if (( $# < 1 || $# > 2 )); then
  usage >&2
  exit 2
fi

backend=$1
page_kib=${2:-4}
case "$page_kib" in
  4|8|16) page_feature="${page_kib}k_page" ;;
  *) printf 'Unsupported page size: %s KiB\n' "$page_kib" >&2; exit 2 ;;
esac
case "$backend" in
  hash) features=bp_clock,no_bp_hint,no_tree_hint ;;
  lipah) features=bp_clock ;;
  predicache) features=bp_predicache,no_tree_hint ;;
  calico) features=bp_array,no_bp_hint,no_tree_hint ;;
  vmcache) features=vmcache,no_tree_hint ;;
  zero-off|zero-on) features=bp_clock,zero_backend,no_bp_hint,no_tree_hint ;;
  *) printf 'Unknown backend: %s\n' "$backend" >&2; exit 2 ;;
esac

case "${YCSB_PAGE_ACCESS:-0}" in
  0) ;;
  1) features="$features,pt_page_access" ;;
  *) printf 'YCSB_PAGE_ACCESS must be 0 or 1\n' >&2; exit 2 ;;
esac

repo_root=$(cd -- "$(dirname -- "$0")/.." && pwd)
cd -- "$repo_root"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repo_root/target/frame-profile/${page_kib}k/$backend}"
cargo +nightly-2026-06-02 build --locked --release \
  --features "$page_feature,pt_profile_expand,$features" --bin ycsb

binary="$CARGO_TARGET_DIR/release/ycsb"
if [[ "$backend" == zero-* ]]; then
  reported_size=$(env LIPAH_BACKEND=zero "$binary" --print-page-size)
else
  reported_size=$(env -u LIPAH_BACKEND "$binary" --print-page-size)
fi
expected_page_size=$(( page_kib * 1024 ))
if [[ "$reported_size" != "ycsb_build page_size_bytes=$expected_page_size" ]]; then
  printf 'Expected %d-byte pages, got %s\n' "$expected_page_size" "$reported_size" >&2
  exit 1
fi
printf '%s\nYCSB binary %s\n' "$reported_size" "$binary"
