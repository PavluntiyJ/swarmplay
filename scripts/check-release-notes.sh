#!/usr/bin/env bash
set -euo pipefail

# Checks that the "What's new" notes for a release exist and are filled in
# (docs/releasing.md). The release workflow puts this file at the top of the
# GitHub Release, above the generated downloads section.
#
# Usage: bash scripts/check-release-notes.sh [VERSION]
# VERSION defaults to the package version in Cargo.toml. On success, prints the
# path of the notes file.

version="${1:-}"
if [[ -z "$version" ]]; then
  # The first `version = "..."` line of Cargo.toml is the [package] version.
  version="$(sed -n 's/^version = "\([^"]*\)"[[:space:]]*$/\1/p' Cargo.toml | head -n 1)"
fi
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "Could not determine a X.Y.Z version (got '${version}')." >&2
  exit 1
fi

notes="docs/release-notes/v${version}.md"
fail() {
  echo "Release notes ${notes}: $1" >&2
  echo "Every release needs a user-facing \"What's new\" section; see docs/releasing.md." >&2
  exit 1
}

[[ -f "$notes" ]] || fail "missing. Add it in the same PR that bumps the version to ${version}."

heading="## What's new in ${version}"
first_line="$(grep -m 1 -v '^[[:space:]]*$' "$notes" | tr -d '\r' || true)"
[[ "$first_line" == "$heading" ]] || fail "must start with the line: ${heading}"

grep -Eq '^[[:space:]]*[-*] +[^[:space:]]' "$notes" \
  || fail "has no list items. Describe at least one change users get from this release."

if grep -Eq '^## +Downloads' "$notes"; then
  fail "must not contain a Downloads section; the release workflow adds it."
fi

echo "$notes"
