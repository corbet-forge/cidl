#!/usr/bin/env bash
# A crate that takes cfrgl with `default-features = false`, for the journal, gets cfrgl and what serde_json brings and
# nothing else, and cfrgl builds and passes its tests that way.
set -euo pipefail
cargo clippy --locked -p cfrgl --no-default-features --all-targets -- -D warnings
cargo test --locked -p cfrgl --no-default-features
# The packages a build needs, one "name version" a line.
needs() { cargo tree --locked --edges normal,build --prefix none --format '{p}' "$@" | awk 'NF >= 2 { print $1, $2 }' | sort -u; }
with=$(needs -p cfrgl --no-default-features)
serde=$(needs -p serde_json)
extra=$(comm -23 <(grep -v '^cfrgl ' <<<"$with") - <<<"$serde")
if [ -n "$extra" ]; then
  echo "cfrgl without its default features brings more than serde_json does:" >&2
  echo "$extra" >&2
  exit 1
fi
