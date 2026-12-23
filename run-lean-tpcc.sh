#!/usr/bin/env bash
set -euo pipefail
repo=$(cd -- "$(dirname -- "$0")" && pwd -P)
exec python3 "$repo/lipah/scripts/run-lean-tpcc.py" "$@"
