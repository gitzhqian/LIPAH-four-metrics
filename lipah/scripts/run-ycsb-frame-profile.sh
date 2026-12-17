#!/usr/bin/env bash
# Cold YCSB-C matrix. Load once per size and reopen the same data for each access pattern.
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage: run-ycsb-frame-profile.sh BACKEND YCSB_BINARY RESULTS_ROOT SSD_SCRATCH_ROOT

BACKEND: hash | lipah | predicache | calico | vmcache | zero-off | zero-on
Supply a pt_profile_expand binary built for the selected page size. Each
invocation runs one page size. Logs and CSV reports identify the primary-only schema.
Retained datasets live under SSD_SCRATCH_ROOT/ycsb-datasets/v2/primary-only.
Extra Large is temporary by default.

Environment overrides, with defaults:
  YCSB_PAGE_KIB=4                page size in KiB (4, 8 or 16)
  YCSB_SIZE=all                 all, small, medium, large or extra-large
  YCSB_KEY_PATTERN=all          all, hot-region (pair), uniform, zipf-contiguous,
                              zipf-scattered, hot-region-sequential or hot-region-random
  YCSB_HOT_REGION_START=0       lowest key in both hot-region patterns
  YCSB_HOT_REGION_KEYS=0        length of that interval (0 selects floor(1% of all keys), at least 1)
  YCSB_SMALL_KEYS=786432          records in the small dataset
  YCSB_MEDIUM_KEYS=1310720        records in the medium dataset
  YCSB_LARGE_KEYS=4194304         records in the large dataset
  YCSB_EXTRA_LARGE_KEYS=56000000  records in the extra-large dataset
  YCSB_VALUE_BYTES=512            bytes per value
  YCSB_BUFFER_MIB=1024            data-buffer capacity in MiB during measurement
  YCSB_LOAD_BUFFER_MIB           load capacity in MiB (defaults to YCSB_BUFFER_MIB)
  YCSB_THREADS=3                 foreground worker threads
  YCSB_DURATION_S=60              seconds per measurement
  YCSB_KEY_SEED=1                 deterministic rank seed
  YCSB_SKEW_FACTOR=0.99           Zipf exponent
  ZERO_LOAD_WAL=1                0 suppresses Zero bulk-load WAL (patched libsm)
  YCSB_KEEP_ZERO_EXTRA_LARGE=0    1 preserves Zero Extra Large before measurement for both modes
  YCSB_ZERO_ISOLATE_SNAPSHOT      1 gives each Zero workload a disposable copy (default for zero-on)
  YCSB_ISOLATE_SNAPSHOT         1 enables disposable snapshot copies for any backend
  YCSB_PAGE_ACCESS=1            collect four metrics with complete catalogue
  YCSB_MONITOR_INTERVAL_S       optional window length
  YCSB_ZERO_EXISTING_DB          use this already-persisted Zero Extra Large directory
  YCSB_ZERO_EXISTING_LOAD_LOG    successful load log for YCSB_ZERO_EXISTING_DB
  YCSB_KEEP_DATASETS=0            1 keeps small, medium and large on the SSD for later runs
  YCSB_SHARE_NATIVE_DATASETS=0    1 shares all four native datasets, initialized by hash on cache misses
  YCSB_SHARE_EXTRA_LARGE=0        1 keeps one Extra Large database for all native backends
USAGE
}

fail() {
  printf 'Error: %s\n' "$*" >&2
  exit 1
}

if [[ ${1:-} == --help || ${1:-} == -h ]]; then
  usage
  exit 0
fi
if (( $# != 4 )); then
  usage >&2
  exit 2
fi
backend=$1
dataset_schema=primary-only
bp_hint=off
tree_hint=off
swizzle=''
case "$backend" in
  hash) translation=clock-hash ;;
  lipah) translation=clock-hash; bp_hint=on; tree_hint=on ;;
  predicache) translation=predicache ;;
  calico) translation=array-clock ;;
  vmcache) translation=vmcache ;;
  zero-off) translation=zero; swizzle=0 ;;
  zero-on) translation=zero; swizzle=1 ;;
  *) fail "Unknown backend: $backend" ;;
esac
[[ -f "$2" && -x "$2" ]] || fail "YCSB binary is not executable: $2"
binary=$(realpath -- "$2")

YCSB_PAGE_KIB=${YCSB_PAGE_KIB:-4}
case "$YCSB_PAGE_KIB" in
  4|8|16) expected_page_size=$(( YCSB_PAGE_KIB * 1024 )) ;;
  *) fail 'YCSB_PAGE_KIB must be 4, 8 or 16' ;;
esac
YCSB_SIZE=${YCSB_SIZE:-all}
YCSB_KEY_PATTERN=${YCSB_KEY_PATTERN:-all}
YCSB_HOT_REGION_START=${YCSB_HOT_REGION_START:-0}
YCSB_HOT_REGION_KEYS=${YCSB_HOT_REGION_KEYS:-0}
YCSB_SMALL_KEYS=${YCSB_SMALL_KEYS:-786432}
YCSB_MEDIUM_KEYS=${YCSB_MEDIUM_KEYS:-1310720}
YCSB_LARGE_KEYS=${YCSB_LARGE_KEYS:-4194304}
YCSB_EXTRA_LARGE_KEYS=${YCSB_EXTRA_LARGE_KEYS:-56000000}
YCSB_VALUE_BYTES=${YCSB_VALUE_BYTES:-512}
YCSB_BUFFER_MIB=${YCSB_BUFFER_MIB:-1024}
YCSB_LOAD_BUFFER_MIB=${YCSB_LOAD_BUFFER_MIB:-$YCSB_BUFFER_MIB}
YCSB_THREADS=${YCSB_THREADS:-3}
YCSB_DURATION_S=${YCSB_DURATION_S:-60}
YCSB_KEY_SEED=${YCSB_KEY_SEED:-1}
YCSB_SKEW_FACTOR=${YCSB_SKEW_FACTOR:-0.99}
YCSB_KEEP_ZERO_EXTRA_LARGE=${YCSB_KEEP_ZERO_EXTRA_LARGE:-0}
[[ "$YCSB_KEEP_ZERO_EXTRA_LARGE" == 0 || "$YCSB_KEEP_ZERO_EXTRA_LARGE" == 1 ]] || fail 'YCSB_KEEP_ZERO_EXTRA_LARGE must be 0 or 1'
default_isolate=0
if [[ "$backend" == zero-on ]]; then default_isolate=1; fi
YCSB_ZERO_ISOLATE_SNAPSHOT=${YCSB_ZERO_ISOLATE_SNAPSHOT:-$default_isolate}
case "$YCSB_ZERO_ISOLATE_SNAPSHOT" in
  0) ;;
  1) [[ -n "$swizzle" ]] || fail 'YCSB_ZERO_ISOLATE_SNAPSHOT requires zero-off or zero-on' ;;
  *) fail 'YCSB_ZERO_ISOLATE_SNAPSHOT must be 0 or 1' ;;
esac

YCSB_PAGE_ACCESS=${YCSB_PAGE_ACCESS:-1}
[[ "$YCSB_PAGE_ACCESS" == 0 || "$YCSB_PAGE_ACCESS" == 1 ]] || fail 'YCSB_PAGE_ACCESS must be 0 or 1'
YCSB_PAGE_ACCESS_CATALOG_MODE=complete
YCSB_KEEP_DATASETS=${YCSB_KEEP_DATASETS:-0}
[[ "$YCSB_KEEP_DATASETS" == 0 || "$YCSB_KEEP_DATASETS" == 1 ]] || fail 'YCSB_KEEP_DATASETS must be 0 or 1'
YCSB_SHARE_EXTRA_LARGE=${YCSB_SHARE_EXTRA_LARGE:-0}
[[ "$YCSB_SHARE_EXTRA_LARGE" == 0 || "$YCSB_SHARE_EXTRA_LARGE" == 1 ]] || fail 'YCSB_SHARE_EXTRA_LARGE must be 0 or 1'
YCSB_SHARE_NATIVE_DATASETS=${YCSB_SHARE_NATIVE_DATASETS:-0}
[[ "$YCSB_SHARE_NATIVE_DATASETS" == 0 || "$YCSB_SHARE_NATIVE_DATASETS" == 1 ]] ||
  fail 'YCSB_SHARE_NATIVE_DATASETS must be 0 or 1'
default_isolate=$YCSB_ZERO_ISOLATE_SNAPSHOT
if [[ "$backend" == predicache ]]; then
  default_isolate=1
fi
YCSB_ISOLATE_SNAPSHOT=${YCSB_ISOLATE_SNAPSHOT:-$default_isolate}
[[ "$YCSB_ISOLATE_SNAPSHOT" == 0 || "$YCSB_ISOLATE_SNAPSHOT" == 1 ]] ||
  fail 'YCSB_ISOLATE_SNAPSHOT must be 0 or 1'
case "$YCSB_SIZE" in
  all) sizes=(small medium large extra-large) ;;
  small|medium|large|extra-large) sizes=("$YCSB_SIZE") ;;
  *) fail 'YCSB_SIZE must be all, small, medium, large or extra-large' ;;
esac
case "$YCSB_KEY_PATTERN" in
  all) patterns=(uniform zipf-contiguous zipf-scattered hot-region-sequential hot-region-random) ;;
  hot-region) patterns=(hot-region-sequential hot-region-random) ;;
  uniform|zipf-contiguous|zipf-scattered|hot-region-sequential|hot-region-random)
    patterns=("$YCSB_KEY_PATTERN") ;;
  *) fail "Unknown YCSB_KEY_PATTERN: $YCSB_KEY_PATTERN" ;;
esac
for setting in YCSB_SMALL_KEYS YCSB_MEDIUM_KEYS YCSB_LARGE_KEYS YCSB_EXTRA_LARGE_KEYS \
  YCSB_VALUE_BYTES YCSB_BUFFER_MIB YCSB_LOAD_BUFFER_MIB YCSB_THREADS YCSB_DURATION_S; do
  [[ ${!setting} =~ ^[1-9][0-9]*$ ]] || fail "$setting must be a positive decimal integer"
done
for setting in YCSB_KEY_SEED YCSB_HOT_REGION_START YCSB_HOT_REGION_KEYS; do
  [[ ${!setting} =~ ^(0|[1-9][0-9]*)$ ]] || fail "$setting must be an unsigned decimal integer"
done
awk -v theta="$YCSB_SKEW_FACTOR" 'BEGIN {exit !(theta + 0 > 0 && theta + 0 < 1)}' \
  || fail 'YCSB_SKEW_FACTOR must be between 0 and 1, exclusive'

declare -A keys_by_size=([small]="$YCSB_SMALL_KEYS" [medium]="$YCSB_MEDIUM_KEYS"
  [large]="$YCSB_LARGE_KEYS" [extra-large]="$YCSB_EXTRA_LARGE_KEYS")
declare -A region_keys_by_size=()
if [[ "$YCSB_KEY_PATTERN" == all || "$YCSB_KEY_PATTERN" == hot-region* ]]; then
  for size in "${sizes[@]}"; do
    if (( YCSB_HOT_REGION_START >= keys_by_size[$size] )); then
      fail "Hot-region start $YCSB_HOT_REGION_START is outside the $size dataset (${keys_by_size[$size]} keys)."
    fi
    remaining=$(( keys_by_size[$size] - YCSB_HOT_REGION_START ))
    region_keys=$YCSB_HOT_REGION_KEYS
    if (( region_keys == 0 )); then
      region_keys=$(( keys_by_size[$size] / 100 ))
      if (( region_keys < 1 )); then region_keys=1; fi
    fi
    if (( region_keys > remaining )); then
      fail "Hot-region length $region_keys exceeds $remaining available keys in the $size dataset."
    fi
    region_keys_by_size[$size]=$region_keys
  done
fi

expected_config() {
  printf 'ycsb_config page_size_bytes=%s translation=%s bp_hint=%s tree_hint=%s frame_profile=on zero_swizzle=%s data_io=direct schema=%s\n' \
    "$expected_page_size" "$translation" "$bp_hint" "$tree_hint" "$1" "$dataset_schema"
}

measure_config=$(expected_config "${swizzle:-na}")
load_config=$measure_config
if [[ -n "$swizzle" ]]; then
  load_config=$(expected_config 0)
  reported_config=$(env LIPAH_BACKEND=zero "ZERO_SWIZZLE=$swizzle" "$binary" --print-profile-config) \
    || fail "Cannot read linked Zero profile configuration from $binary"
else
  reported_config=$(env -u LIPAH_BACKEND "$binary" --print-profile-config) \
    || fail "Cannot read profile configuration from $binary"
fi
[[ "$reported_config" == "$measure_config" ]] \
  || fail "Unexpected configuration for $backend. Expected [$measure_config], binary reported [$reported_config]."

mkdir -p -- "$3" "$4"
results_dir=$(mktemp -d "$(realpath -- "$3")/$backend-${YCSB_PAGE_KIB}k.XXXXXX")
ssd_root=$(realpath -- "$4")
exec 9>"$ssd_root/.ycsb-frame-profile.lock"
printf 'Acquiring SSD experiment lock: %s\n' "$ssd_root/.ycsb-frame-profile.lock"
flock -x 9
scratch_dir=$(mktemp -d "$ssd_root/ycsb-frame-profile-${YCSB_PAGE_KIB}k.XXXXXX")
trap 'rm -rf -- "$scratch_dir"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
printf 'Page size: %s KiB\nResults: %s\nScratch: %s\n' "$YCSB_PAGE_KIB" "$results_dir" "$scratch_dir"
df -h -- "$scratch_dir"

load_wal=na
if [[ -n "$swizzle" ]]; then
  load_wal=${ZERO_LOAD_WAL:-1}
  [[ "$load_wal" == 0 || "$load_wal" == 1 ]] || fail 'ZERO_LOAD_WAL must be 0 or 1'
fi

existing_zero_db=${YCSB_ZERO_EXISTING_DB:-}
existing_zero_load_log=${YCSB_ZERO_EXISTING_LOAD_LOG:-}
verify_dataset_manifest() {
  local db_dir=$1 keys=$2 manifest="$1/lipah-ycsb.dataset"
  [[ -s "$manifest" ]] || fail "Missing YCSB dataset manifest: $manifest"
  [[ "$(<"$manifest")" == "$keys 8 $YCSB_VALUE_BYTES $expected_page_size $dataset_schema" ]] ||
    fail "Dataset must match the primary-only schema, record count, key/value sizes and page size: $db_dir"
}

if [[ -n "$existing_zero_db" || -n "$existing_zero_load_log" ]]; then
  [[ -n "$swizzle" && "$YCSB_SIZE" == extra-large &&
     -f "$existing_zero_db/db" && -s "$existing_zero_load_log" ]] ||
    fail 'Existing Zero reuse requires an Extra Large database and its successful load log'
  [[ -s "$existing_zero_db/lipah-zero.catalog" ]] || fail 'Existing Zero database catalog is missing'
  verify_dataset_manifest "$existing_zero_db" "${keys_by_size[extra-large]}"
fi

summary="$results_dir/summary.csv"
printf '%s\n' 'backend,translation,bp_hint,tree_hint,zero_swizzle,page_size_bytes,size,key_pattern,key_seed,skew_factor,hot_region_start,hot_region_keys,records,value_bytes,data_allocated_bytes,data_file_bytes,load_buffer_mib,buffer_mib,threads,duration_s,elapsed_s,throughput_ops_s,avg_latency_us,p95_latency_us,p99_latency_us,requests,frame_space,frames_total,resident_at_start,unused,used_once,reused,load_log,run_log,data_io,data_file_span_pages,data_to_pool_ratio,reused_dataset,read_maintenance,dataset_load_translation,dataset_load_bp_hint,zero_load_wal,dataset_schema' > "$summary"

run_engine() {
  local phase=$1 db_dir=$2
  shift 2
  local buffer_mib=$YCSB_BUFFER_MIB create=0 run_swizzle=$swizzle
  if [[ "$phase" == load ]]; then
    buffer_mib=$YCSB_LOAD_BUFFER_MIB
    create=1
    # Both Zero variants start from a database built with swizzling disabled.
    run_swizzle=0
  fi
  if [[ -n "$swizzle" ]]; then
    env LIPAH_BACKEND=zero "ZERO_CREATE=$create" "ZERO_SWIZZLE=$run_swizzle" \
      "ZERO_DB_DIR=$db_dir" "ZERO_BUFFER_MIB=$buffer_mib" "ZERO_LOAD_WAL=$load_wal" \
      "$binary" --phase "$phase" "$@"
  else
    local -a vm_prefix=()
    if [[ $backend == vmcache && $phase == run && -n ${YCSB_PAGE_ACCESS_DIR:-} ]]; then
      vm_prefix=(bash "$(dirname "$(realpath "${BASH_SOURCE[0]}")")/vm-pmu.sh" "$run_log.pmu")
    fi
    env -u LIPAH_BACKEND "LIPAH_YCSB_BUFFER_MIB=$buffer_mib" \
      "${vm_prefix[@]}" "$binary" --phase "$phase" --db-dir "$db_dir" "$@"
  fi
}

read_fields() {
  local prefix=$1 log=$2
  local -n fields=$3
  local -a matches=() words=()
  local word
  mapfile -t matches < <(grep "^$prefix " "$log" || :)
  [[ ${#matches[@]} == 1 ]] || fail "Expected one $prefix line in $log"
  IFS=' ' read -r -a words <<< "${matches[0]}"
  for word in "${words[@]:1}"; do
    [[ $word =~ ^[a-zA-Z0-9_]+=.+$ ]] || fail "Malformed $prefix field in $log: $word"
    fields["${word%%=*}"]=${word#*=}
  done
}

verify_page_size() {
  local actual=$1 log=$2
  [[ "$actual" == "$expected_page_size" ]] ||
    fail "Expected page_size_bytes=$expected_page_size, got ${actual:-missing} in $log. Check the supplied binary and YCSB_PAGE_KIB."
}

verify_logged_config() {
  local log=$1 expected=$2 actual
  actual=$(grep '^ycsb_config ' "$log") || fail "Missing ycsb_config in $log"
  [[ "$actual" == "$expected" ]] || fail "Unexpected runtime configuration in $log: $actual"
}

write_result() {
  local size=$1 keys=$2 dataset_bytes=$3 file_bytes=$4 pattern=$5 skew=$6 load_log=$7 run_log=$8
  local pages=$(( file_bytes / expected_page_size )) ratio
  ratio=$(awk -v bytes="$dataset_bytes" -v mib="$YCSB_BUFFER_MIB" 'BEGIN {printf "%.6f", bytes / (mib * 1048576)}')
  local -A start=() histogram=() metrics=() reuse=()
  local hot_start='' hot_keys=''
  if [[ "$pattern" == hot-region-* ]]; then
    local -A region=()
    read_fields ycsb_hot_region "$run_log" region
    hot_start=${region[start]:-}
    hot_keys=${region[keys]:-}
    [[ "$hot_start" == "$YCSB_HOT_REGION_START" && "$hot_keys" == "${region_keys_by_size[$size]}" ]] \
      || fail "Unexpected hot region in $run_log"
  fi
  verify_logged_config "$run_log" "$measure_config"
  read_fields ycsb_dataset_reuse "$run_log" reuse
  [[ ${reuse[schema]:-} == "$dataset_schema" ]] || fail "Expected a primary-only dataset in $run_log"
  local read_maintenance=memory-only
  if [[ -n "$swizzle" ]]; then read_maintenance=engine-default; fi
  [[ ${reuse[read_maintenance]:-} == "$read_maintenance" ]] || fail "Unexpected read maintenance mode in $run_log"
  read_fields pt_profile_expand_start "$run_log" start
  read_fields pt_profile_expand "$run_log" histogram
  read_fields ycsb_metrics "$run_log" metrics
  [[ ${start[mode]:-} == cold ]] || fail "Cold-start audit missing in $run_log"
  verify_page_size "${start[page_size_bytes]:-}" "$run_log"
  verify_page_size "${histogram[page_size_bytes]:-}" "$run_log"

  local frame_space=buffer_frames
  if [[ "$backend" == vmcache ]]; then frame_space=vmcache_virtual_slots; fi
  [[ ${start[frame_space]:-} == "$frame_space" && ${histogram[frame_space]:-} == "$frame_space" ]] \
    || fail "Unexpected page-frame space in $run_log"
  local field
  for field in frames_total unused used_once reused; do
    [[ ${histogram[$field]:-} =~ ^(0|[1-9][0-9]*)$ ]] || fail "Invalid histogram field $field in $run_log"
  done
  [[ ${start[frames_total]:-} == "${histogram[frames_total]}" ]] || fail "Frame total changed in $run_log"
  local resident=${start[resident_at_start]:-}
  [[ $resident =~ ^(0|[1-9][0-9]*)$ ]] || fail "Invalid start residency in $run_log"
  if [[ -z "$swizzle" && $resident != 0 ]]; then
    fail "Expected zero start residency in $run_log"
  fi
  if (( histogram[frames_total] == 0 ||
        histogram[unused] + histogram[used_once] + histogram[reused] != histogram[frames_total] ||
        resident > histogram[frames_total] )); then
    fail "Inconsistent frame counts in $run_log"
  fi

  [[ ${metrics[requests]:-} =~ ^[1-9][0-9]*$ ]] || fail "No measured requests in $run_log"
  for field in elapsed_s throughput_ops_s avg_latency_us p95_latency_us p99_latency_us; do
    [[ ${metrics[$field]:-} =~ ^[0-9]+(\.[0-9]+)?([eE][+-]?[0-9]+)?$ ]] \
      || fail "Invalid metrics field $field in $run_log"
  done
  local -a row=("$backend" "$translation" "$bp_hint" "$tree_hint" "${swizzle:-na}"
    "${start[page_size_bytes]}" "$size" "$pattern" "$YCSB_KEY_SEED" "$skew" "$hot_start" "$hot_keys" "$keys"
    "$YCSB_VALUE_BYTES" "$dataset_bytes" "$file_bytes" "$YCSB_LOAD_BUFFER_MIB" "$YCSB_BUFFER_MIB"
    "$YCSB_THREADS" "$YCSB_DURATION_S" "${metrics[elapsed_s]}"
    "${metrics[throughput_ops_s]}" "${metrics[avg_latency_us]}" "${metrics[p95_latency_us]}"
    "${metrics[p99_latency_us]}" "${metrics[requests]}" "$frame_space" "${histogram[frames_total]}"
    "$resident" "${histogram[unused]}" "${histogram[used_once]}" "${histogram[reused]}"
    "${load_log##*/}" "${run_log##*/}" direct "$pages" "$ratio" "$reused_dataset" "$read_maintenance"
    "${loader[translation]}" "${loader[bp_hint]}" "$load_wal" "$dataset_schema")
  local IFS=,
  printf '%s\n' "${row[*]}" >> "$summary"
}

data_file_stamp() (
  cd -- "$1"
  local -a files=(db)
  if [[ -z "$swizzle" ]]; then files=(0/*); fi
  LC_ALL=C TZ=UTC stat --printf='%n %i %s %b %y %z\n' -- "${files[@]}"
)

native_data_sizes() (
  cd -- "$1"
  stat --printf='%b %s\n' -- 0/* |
    awk '{ blocks += $1; length_bytes += $2 } END { printf "%.0f %.0f\n", blocks * 512, length_bytes }'
)

for size in "${sizes[@]}"; do
  keys=${keys_by_size[$size]}
  staging="$scratch_dir/$size"
  db_dir="$staging/db"
  load_log="$results_dir/$size-load.log"
  cache_entry=''
  reused_dataset=0
  shared_dataset=0
  keep_before_measurement=0
  cache_backend=''
  if [[ -z "$swizzle" && ( "$YCSB_SHARE_NATIVE_DATASETS" == 1 ||
      ( "$size" == extra-large && "$YCSB_SHARE_EXTRA_LARGE" == 1 ) ) ]]; then
    shared_dataset=1
    keep_before_measurement=1
    cache_backend=shared-native
  elif [[ "$size" == extra-large && "$YCSB_KEEP_ZERO_EXTRA_LARGE" == 1 && -n "$swizzle" ]]; then
    keep_before_measurement=1
    cache_backend="zero-shared-load-wal-$load_wal"
  elif [[ "$YCSB_KEEP_DATASETS" == 1 && "$size" != extra-large ]]; then
    cache_backend=$backend
    if [[ "$load_wal" == 0 ]]; then cache_backend="$backend-no-load-wal"; fi
  fi
  if [[ -n "$cache_backend" ]]; then
    cache_root="$ssd_root/ycsb-datasets/v2/$dataset_schema/$cache_backend/${YCSB_PAGE_KIB}k"
    mkdir -p -- "$cache_root"
    cache_entry="$cache_root/$size-${keys}keys-${YCSB_VALUE_BYTES}value-${YCSB_LOAD_BUFFER_MIB}loadmib"
  fi
  common=(-w C -n "$keys" -k 8 -v "$YCSB_VALUE_BYTES" -t "$YCSB_THREADS")
  if [[ -n "$existing_zero_db" ]]; then
    db_dir="$existing_zero_db"
    db_stamp=$(data_file_stamp "$db_dir") || fail "Cannot inspect data files in $db_dir"
    cp -- "$existing_zero_load_log" "$load_log"
    reused_dataset=1
    printf 'Reusing existing Zero Extra Large database: %s\n' "$db_dir"
  elif [[ -n "$cache_entry" && -d "$cache_entry" ]]; then
    db_dir="$cache_entry/db"
    db_stamp=$(data_file_stamp "$db_dir") || fail "Cannot inspect dataset in $cache_entry"
    [[ "$db_stamp" == "$(<"$cache_entry/data-files.stat")" ]] \
      || fail "Cached data files have changed: $cache_entry"
    cp -- "$cache_entry/load.log" "$load_log"
    reused_dataset=1
    printf 'Reusing %s from %s\n' "$size" "$cache_entry"
  else
    if [[ "$shared_dataset" == 1 && "$YCSB_SHARE_NATIVE_DATASETS" == 1 && "$backend" != hash ]]; then
      fail "Shared $size dataset is missing. Run hash first with the same dataset settings: $cache_entry"
    fi
    mkdir -- "$staging"
    printf 'Loading %s with %s keys. Log: %s\n' "$size" "$keys" "$load_log"
    df -h -- "$scratch_dir"
    run_engine load "$db_dir" "${common[@]}" > "$load_log" 2>&1 \
      || fail "Load failed. See $load_log"
    db_stamp=$(data_file_stamp "$db_dir") || fail "Cannot inspect loaded data files in $db_dir"
  fi
  verify_dataset_manifest "$db_dir" "$keys"
  declare -A loader=()
  read_fields ycsb_config "$load_log" loader
  [[ ${loader[schema]:-} == "$dataset_schema" ]] || fail "Expected a primary-only loader in $load_log"
  if [[ "$shared_dataset" == 1 && "$reused_dataset" == 1 ]]; then
    case "${loader[translation]:-}" in
      clock-hash|vmcache|predicache|array-clock) ;;
      *) fail "Expected a native loader in $load_log" ;;
    esac
    [[ ${loader[data_io]:-} == direct && ${loader[zero_swizzle]:-} == na &&
       ${loader[bp_hint]:-} =~ ^(on|off)$ ]] || fail "Unexpected shared dataset configuration in $load_log"
    verify_page_size "${loader[page_size_bytes]:-}" "$load_log"
  else
    verify_logged_config "$load_log" "$load_config"
  fi
  if [[ "$load_wal" == 0 ]]; then
    grep -qx 'zero_load_wal enabled=0' "$load_log" || fail "Zero did not confirm WAL-off load in $load_log"
  fi
  declare -A dataset=()
  read_fields ycsb_dataset "$load_log" dataset
  [[ ${dataset[schema]:-} == "$dataset_schema" ]] || fail "Expected a primary-only load completion in $load_log"
  verify_page_size "${dataset[page_size_bytes]:-}" "$load_log"
  dataset_bytes=${dataset[bytes]:-}
  file_bytes=${dataset[file_bytes]:-}
  if [[ "$shared_dataset" == 1 ]]; then
    sizes_on_disk=$(native_data_sizes "$db_dir") || fail "Cannot read native database sizes in $db_dir"
    read -r dataset_bytes file_bytes <<< "$sizes_on_disk"
  fi
  if [[ ! $dataset_bytes =~ ^[1-9][0-9]*$ || ! $file_bytes =~ ^[1-9][0-9]*$ || ${dataset[records]:-} != "$keys" ]]; then
    fail "Invalid ycsb_dataset line in $load_log"
  fi
  (( file_bytes % expected_page_size == 0 )) || fail "Data file size is not page aligned in $load_log"
  if [[ "$keep_before_measurement" == 1 && "$reused_dataset" == 0 ]]; then
    cp -- "$load_log" "$staging/load.log"
    printf '%s\n' "$db_stamp" > "$staging/data-files.stat"
    mv -T -- "$staging" "$cache_entry"
    db_dir="$cache_entry/db"
    printf 'Kept %s dataset: %s\n' "$size" "$cache_entry"
  fi

  page_catalog=''
  if [[ "$YCSB_PAGE_ACCESS" == 1 && "$YCSB_PAGE_ACCESS_CATALOG_MODE" == complete ]]; then
    page_catalog="$results_dir/$size-page-catalog.csv"
    if [[ "$shared_dataset" == 1 && -s "$cache_entry/page-catalog.csv" ]]; then
      cp -- "$cache_entry/page-catalog.csv" "$page_catalog" || fail "Cannot reuse $size page catalogue"
      printf 'Reusing %s page catalogue from %s\n' "$size" "$cache_entry"
    else
      catalog_db="$db_dir"
      if [[ -n "$swizzle" || "$YCSB_ISOLATE_SNAPSHOT" == 1 ]]; then
        catalog_db=$(mktemp -d "$scratch_dir/catalog.XXXXXX")
        cp -aL --reflink=auto -- "$db_dir/." "$catalog_db/" || fail "Cannot copy catalog snapshot"
        sync -f -- "$catalog_db" || fail "Cannot sync $catalog_db"
      fi
      printf 'Enumerating reachable pages for %s.\n' "$size"
      catalog_output="$page_catalog"
      if [[ "$shared_dataset" == 1 ]]; then
        catalog_output="$scratch_dir/$size-page-catalog.csv"
      fi
      YCSB_PAGE_ACCESS_DIR= run_engine run "$catalog_db" "${common[@]}" \
        --cold-start --reuse-read-only-dataset -d 0 -D "$YCSB_DURATION_S" \
        --page-access-catalog "$catalog_output" > "$results_dir/$size-page-catalog.log" 2>&1 \
        || fail "Page catalog failed. See $results_dir/$size-page-catalog.log"
      if [[ "$catalog_db" != "$db_dir" ]]; then rm -rf -- "$catalog_db"; fi
      after_catalog=$(data_file_stamp "$db_dir") || fail "Cannot inspect data files after catalog"
      [[ "$db_stamp" == "$after_catalog" ]] || fail "Data files changed during catalog export"
      if [[ "$shared_dataset" == 1 ]]; then
        mv -T -- "$catalog_output" "$cache_entry/page-catalog.csv"
        cp -- "$cache_entry/page-catalog.csv" "$page_catalog" || fail "Cannot copy $size page catalogue"
      fi
    fi
  fi

  for pattern in "${patterns[@]}"; do
    run_log="$results_dir/$size-$pattern.log"
    page_profile=''
    if [[ "$YCSB_PAGE_ACCESS" == 1 ]]; then
      page_profile="$results_dir/$size-$pattern-page-access"
    fi
    skew=0
    region_args=()
    case "$pattern" in
      zipf-*) skew=$YCSB_SKEW_FACTOR ;;
      hot-region-*) region_args=(--hot-region-start "$YCSB_HOT_REGION_START"
                                 --hot-region-keys "${region_keys_by_size[$size]}") ;;
    esac
    run_db_dir="$db_dir"
    if [[ "$YCSB_ISOLATE_SNAPSHOT" == 1 ]]; then
      run_db_dir=$(mktemp -d "$scratch_dir/work-db.XXXXXX")
      printf 'Copying snapshot for %s/%s.\n' "$size" "$pattern"
      cp -aL --reflink=never -- "$db_dir/." "$run_db_dir/" \
        || fail "Cannot copy snapshot for $size/$pattern"
      sync -f -- "$run_db_dir" || fail "Cannot sync $run_db_dir"
      work_before=$(data_file_stamp "$run_db_dir") || fail "Cannot inspect $run_db_dir"
    fi
    printf 'Measuring %s/%s. Log: %s\n' "$size" "$pattern" "$run_log"
    YCSB_PAGE_ACCESS_DIR="$page_profile" YCSB_PAGE_ACCESS_CATALOG="$page_catalog" \
    run_engine run "$run_db_dir" "${common[@]}" --cold-start --reuse-read-only-dataset -d 0 -D "$YCSB_DURATION_S" \
      --key-pattern "$pattern" --key-seed "$YCSB_KEY_SEED" -s "$skew" "${region_args[@]}" > "$run_log" 2>&1 \
      || fail "Measurement failed. See $run_log"
    after_stamp=$(data_file_stamp "$db_dir") || fail "Cannot inspect data files after $run_log"
    [[ "$db_stamp" == "$after_stamp" ]] || fail "Data files changed during $run_log. Stop reusing $db_dir."
    if [[ "$YCSB_ISOLATE_SNAPSHOT" == 1 ]]; then
      work_after=$(data_file_stamp "$run_db_dir") || fail "Cannot inspect $run_db_dir"
      changed=0
      if [[ "$work_before" != "$work_after" ]]; then changed=1; fi
      snapshot_record=ycsb_snapshot
      if [[ -n "$swizzle" ]]; then snapshot_record=ycsb_zero_snapshot; fi
      printf '\n%s mode=isolated data_file_metadata_changed=%s\n' "$snapshot_record" "$changed" >> "$run_log"
      printf 'Working data file before: %s\nWorking data file after: %s\n' \
        "$work_before" "$work_after" >> "$run_log"
      rm -rf -- "$run_db_dir"
    fi
    if [[ -n "$page_profile" ]]; then
      python3 "$(dirname -- "${BASH_SOURCE[0]}")/check-four.py" "$page_profile" \
        || fail "Page access audit failed. See $page_profile"
    fi
    write_result "$size" "$keys" "$dataset_bytes" "$file_bytes" "$pattern" "$skew" "$load_log" "$run_log"
  done

  if [[ "$reused_dataset" == 0 && "$keep_before_measurement" == 0 ]]; then
    if [[ -n "$cache_entry" ]]; then
      cp -- "$load_log" "$staging/load.log"
      printf '%s\n' "$db_stamp" > "$staging/data-files.stat"
      mv -T -- "$staging" "$cache_entry"
      printf 'Kept %s\n' "$cache_entry"
    else
      rm -rf -- "$staging"
    fi
  fi
done
printf 'Summary CSV: %s\n' "$summary"
