#!/usr/bin/env bash
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/../../.." && pwd)"

real_binary="${ARIES_REAL_BINARY:-$repo_root/target/release/aries-engine}"
heaptrack_output="${HEAPTRACK_OUT:-/tmp/heaptrack-aries-engine.%p.gz}"

exec heaptrack --output "$heaptrack_output" -- "$real_binary" "$@"
