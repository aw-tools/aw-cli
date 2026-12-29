#!/usr/bin/env bash
# check-release-archive — refuse a release archive that cannot ship
#
# Invoked by the build job in .github/workflows/release.yml on the finished
# archive. Fails when the archive holds an entry for its own top folder (`.` or
# `./`), or when `aw` in it is missing, empty or not executable. Given a
# version, also runs the unpacked binary and requires `--version` to report it,
# so pass one only where the host can execute that binary.
#
# Usage: check-release-archive.sh ARCHIVE [VERSION]

set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ] || [ -z "$1" ]; then
  echo "Usage: check-release-archive.sh ARCHIVE [VERSION]" >&2
  exit 2
fi

archive="$1"
version="${2:-}"

fail() {
  echo "${archive}: $1" >&2
  exit 1
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

listing="$(tar -tzf "$archive")" || fail "cannot unpack the archive."
if grep -qxE '\./?' <<<"$listing"; then
  fail "the archive has an entry for its own top folder."
fi

tar -xzf "$archive" -C "$work" || fail "cannot unpack the archive."

binary="$work/aw"
[ -f "$binary" ] || fail "aw is missing."
[ -s "$binary" ] || fail "aw is empty."
[ -x "$binary" ] || fail "aw is not executable."

if [ -n "$version" ]; then
  reported="$("$binary" --version)" || fail "aw --version failed."
  if [ "$reported" != "aw ${version}" ]; then
    fail "expected 'aw ${version}', got '${reported}'."
  fi
fi
