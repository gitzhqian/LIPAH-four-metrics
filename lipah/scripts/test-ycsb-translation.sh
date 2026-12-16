#!/usr/bin/env bash
# Build and run the cold YCSB-C matrix for one translation strategy or all six.
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage: test-ycsb-translation.sh BACKEND RESULTS_ROOT SSD_SCRATCH_ROOT [4|8|16]

BACKEND: hash | lipah | predicache | calico | vmcache | zero-on | zero | all
zero is an alias for zero-on. all runs Hash first, then the other four native
backends and zero-on.

Defaults: 4 KiB pages, 3 workload threads, 1024 MiB pool, 60s per case.
Runs all four dataset sizes and five access patterns. all shares one native
dataset per size by default. Set YCSB_SHARE_NATIVE_DATASETS=1 to share datasets
across individual native runs, starting with hash. Zero uses its own format.
The optional page size overrides YCSB_PAGE_KIB. All other YCSB_* overrides
are forwarded to run-ycsb-frame-profile.sh. Set YCSB_KEY_PATTERN=hot-region
to run the sequential and random pair. Set YCSB_KEEP_DATASETS=1 to keep
small, medium and large under SSD_SCRATCH_ROOT for later runs.
For Zero, configure ZERO_SOURCE_DIR and ZERO_BUILD_DIR for the selected page size.
USAGE
}

if [[ ${1:-} == -h || ${1:-} == --help ]]; then
  usage
  exit 0
fi
if (( $# < 3 || $# > 4 )); then
  usage >&2
  exit 2
fi

case "$1" in
  all)
    backends=(hash lipah predicache calico vmcache zero-on)
    export YCSB_SHARE_NATIVE_DATASETS=${YCSB_SHARE_NATIVE_DATASETS:-1}
    ;;
  zero) backends=(zero-on) ;;
  hash|lipah|predicache|calico|vmcache|zero-off|zero-on) backends=("$1") ;;
  *) printf 'Unknown backend: %s\n' "$1" >&2; exit 2 ;;
esac
page_kib=${4:-${YCSB_PAGE_KIB:-4}}
case "$page_kib" in
  4|8|16) ;;
  *) printf 'Unsupported page size: %s KiB\n' "$page_kib" >&2; exit 2 ;;
esac

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(dirname -- "$script_dir")
mkdir -p -- "$2" "$3"
results_root=$(realpath -- "$2")
scratch_root=$(realpath -- "$3")
suite_dir=$(mktemp -d "$results_root/ycsb-translation-${page_kib}k.XXXXXX")
printf 'Suite results: %s\n' "$suite_dir"

build_backend() {
  local backend=$1
  if (( ${#backends[@]} > 1 )) && [[ -n ${CARGO_TARGET_DIR:-} ]]; then
    CARGO_TARGET_DIR="$CARGO_TARGET_DIR/${page_kib}k/$backend" \
      bash "$script_dir/build-ycsb-frame-profile.sh" "$backend" "$page_kib"
  else
    bash "$script_dir/build-ycsb-frame-profile.sh" "$backend" "$page_kib"
  fi
}

run_backend() {
  local backend=$1
  local build_log="$suite_dir/$backend-build.log"
  local run_log="$suite_dir/$backend-run.log"
  local -a binaries=()
  local -a settings=("YCSB_PAGE_KIB=$page_kib")
  if [[ "$backend" != zero-* ]]; then
    settings+=(YCSB_ZERO_ISOLATE_SNAPSHOT=0)
  fi
  printf '\nBuilding %s, %s KiB\n' "$backend" "$page_kib"
  if ! build_backend "$backend" 2>&1 | tee "$build_log"; then
    printf 'Build failed for %s. See %s\n' "$backend" "$build_log" >&2
    return 1
  fi
  mapfile -t binaries < <(sed -n 's/^YCSB binary //p' "$build_log")
  if (( ${#binaries[@]} != 1 )); then
    printf 'Expected one YCSB binary path in %s\n' "$build_log" >&2
    return 1
  fi
  local binary=${binaries[0]}
  if [[ "$binary" != /* ]]; then binary="$repo_root/$binary"; fi
  if [[ ! -f "$binary" || ! -x "$binary" ]]; then
    printf 'Reported YCSB binary is not executable: %s\n' "$binary" >&2
    return 1
  fi

  printf 'Running %s, %s KiB\n' "$backend" "$page_kib"
  if ! env "${settings[@]}" bash "$script_dir/run-ycsb-frame-profile.sh" \
    "$backend" "$binary" "$suite_dir" "$scratch_root" 2>&1 | tee "$run_log"; then
    if [[ "$backend" == zero-on ]]; then
      local -a workloads=("$suite_dir/zero-on-${page_kib}k".*/*.log)
      if grep -Eiq 'page_evictioner\.cpp:33[67].*assert|assert.*unswizzl|unswizzl.*(assert|failed)' \
        "${workloads[@]}" "$run_log" 2>/dev/null; then
        printf 'Zero with swizzling hit the known unswizzle assertion under eviction pressure.\n' \
          | tee -a "$run_log" >&2
      fi
    fi
    printf 'Measurement failed for %s. See %s\n' "$backend" "$run_log" >&2
    return 1
  fi
}

failed=()
for backend in "${backends[@]}"; do
  if ! run_backend "$backend"; then
    failed+=("$backend")
  fi
done
printf '\nSuite results: %s\n' "$suite_dir"
if (( ${#failed[@]} > 0 )); then
  printf 'Failed backends: %s\n' "${failed[*]}" >&2
  exit 1
fi
