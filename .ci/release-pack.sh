#!/usr/bin/env bash
# The package file of one cidl library, made by the release run (`cidr release build`; the tests ran on the commit):
#   cargo package of that crate only, named <program>-<version>.crate, left in CIDR_RELEASE_DIR.
# The version and the output directory come from the release run; promotion adds SHA256SUMS.
set -euo pipefail
: "${CIDR_RELEASE_DIR:?run by cidr release build}"
: "${CIDR_RELEASE_VERSION:?run by cidr release build}"
: "${CIDR_RELEASE_PROGRAM:?run by cidr release build}"
# The released programs, as directory:package (every package of the list must say the release's version).
# cidr hands one program per build (`CIDR_RELEASE_PROGRAM` is that program's name in .ci/release.toml); only it is built.
all_programs=(pyjson:pyjson cliargs:cliargs pinfile:pinfile cfrgl:cfrgl)
programs=()
for program in "${all_programs[@]}"; do
  [ "${program%%:*}" = "$CIDR_RELEASE_PROGRAM" ] && programs+=("$program")
done
[ "${#programs[@]}" -eq 1 ] || { echo "CIDR_RELEASE_PROGRAM=$CIDR_RELEASE_PROGRAM names no released program" >&2; exit 1; }
root=$(git rev-parse --show-toplevel)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git -C "$root" archive HEAD | tar -x -C "$work"
export CARGO_TARGET_DIR="$work/target"
# No compiler wrapper of the job's environment may touch the release's bytes.
export RUSTC_WRAPPER='' RUSTC_WORKSPACE_WRAPPER='' CARGO_BUILD_RUSTC_WRAPPER='' CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER=''
for program in "${programs[@]}"; do
  rest=${program#*:}
  crate_version=$(cd "$work" && cargo pkgid -p "$rest" | sed 's/.*#//')
  [ "$crate_version" = "$CIDR_RELEASE_VERSION" ] || { echo "$rest/Cargo.toml does not say version $CIDR_RELEASE_VERSION (says $crate_version)" >&2; exit 1; }
done
# The toolchain is part of what the checksum means: say which one made this file.
rustc -vV >&2
cd "$work"
for program in "${programs[@]}"; do
  rest=${program#*:}
  cargo package --locked --no-verify -p "$rest"
  out="$CIDR_RELEASE_DIR/$rest-${CIDR_RELEASE_VERSION}.crate"
  install -m 0644 "$CARGO_TARGET_DIR/package/$rest-$CIDR_RELEASE_VERSION.crate" "$out"
done
