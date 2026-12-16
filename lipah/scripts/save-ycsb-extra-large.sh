#!/usr/bin/env bash
# Keep a completed primary-only native Extra Large load from a temporary run.
set -euo pipefail

if (( $# != 3 )); then
  printf 'Usage: bash %s NATIVE_DB_DIR EXTRA_LARGE_LOAD_LOG SSD_SCRATCH_ROOT\n' "$0" >&2
  exit 2
fi
fail() {
  printf 'Error: %s\n' "$*" >&2
  exit 1
}

source_db=$(realpath -e -- "$1")
load_log=$(realpath -e -- "$2")
ssd_root=$(realpath -e -- "$3")
dataset_schema=primary-only
[[ -d "$source_db/0" && -f "$source_db/lipah-ycsb.dataset" ]] ||
  fail 'Source must be a persisted native YCSB database. Wait for Measuring extra-large/...'
manifest=$(<"$source_db/lipah-ycsb.dataset")
read -r keys key_bytes value_bytes page_bytes schema <<< "$manifest"
[[ "$keys" =~ ^[1-9][0-9]*$ && "$key_bytes" == 8 && "$value_bytes" =~ ^[1-9][0-9]*$ ]] ||
  fail 'Invalid native YCSB dataset manifest'
[[ "$schema" == "$dataset_schema" &&
   "$manifest" == "$keys $key_bytes $value_bytes $page_bytes $dataset_schema" ]] ||
  fail 'Source must have a primary-only YCSB dataset manifest'
case "$page_bytes" in
  4096|8192|16384) ;;
  *) fail 'Unsupported page width in the source manifest' ;;
esac
load_mib=$(sed -n 's/^Buffer pool capacity override: \([1-9][0-9]*\) MiB$/\1/p' "$load_log")
[[ "$load_mib" =~ ^[1-9][0-9]*$ ]] || fail 'Missing native load buffer capacity in the load log'
grep -Eq "^ycsb_dataset bytes=[1-9][0-9]* records=$keys file_bytes=[1-9][0-9]* page_size_bytes=$page_bytes schema=$dataset_schema$" "$load_log" ||
  fail 'Load log has no completion record matching the source manifest'

stamp() (
  cd -- "$1"
  LC_ALL=C TZ=UTC stat --printf='%n %i %s %b %y %z\n' -- 0/*
)

page_kib=$(( page_bytes / 1024 ))
cache_root="$ssd_root/ycsb-datasets/v2/$dataset_schema/shared-native/${page_kib}k"
destination="$cache_root/extra-large-${keys}keys-${value_bytes}value-${load_mib}loadmib"
mkdir -p -- "$cache_root"
[[ ! -e "$destination" ]] || fail "Shared database already exists: $destination"
staging=$(mktemp -d "$cache_root/.capture.XXXXXX")
trap 'rm -rf -- "$staging"' EXIT
before=$(stamp "$source_db")
cp -a --reflink=always -- "$source_db" "$staging/db" ||
  fail 'Snapshot could not be cloned. A reflink-capable filesystem and an available source are required.'
after=$(stamp "$source_db") || fail 'Source disappeared during snapshot capture'
[[ "$before" == "$after" ]] || fail 'Source data files changed during snapshot capture'
cp -- "$load_log" "$staging/load.log"
stamp "$staging/db" > "$staging/data-files.stat"
mv -nT -- "$staging" "$destination"
[[ ! -d "$staging" ]] || fail "Shared database already exists: $destination"
printf 'Kept shared Extra Large database: %s\n' "$destination"
