#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
set -eu

release_root=${RELEASE_ROOT:-$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)}
manifest=$release_root/Cargo.toml
changelog=$release_root/CHANGELOG.md
lockfile=$release_root/Cargo.lock
version=$(sed -n '0,/^version = "/s/^version = "\([^"]*\)"/\1/p' "$manifest")
tag=${1:-${GITHUB_REF_NAME:-}}
if [ "$tag" = "--manifest-only" ]; then
  tag=
fi

case "$version" in
  ''|*[!0-9.]*|.*|*.|*..*) echo "invalid package version: $version" >&2; exit 1 ;;
esac
test "$(printf '%s' "$version" | awk -F. '{print NF}')" -eq 3 || {
  echo "release version must be MAJOR.MINOR.PATCH: $version" >&2
  exit 1
}
if [ -n "$tag" ] && [ "$tag" != "v$version" ]; then
  echo "tag $tag does not match package version v$version" >&2
  exit 1
fi
test "$(grep -Fxc "## $version" "$changelog")" -eq 1 || {
  echo "CHANGELOG.md must contain exactly one '## $version' heading" >&2
  exit 1
}
# Unreleased entries are expected between releases; a tagged release must
# have moved them under its version heading.
if [ -n "$tag" ] && awk '/^## Unreleased$/{inside=1;next} /^## /{inside=0} inside && /^- /{found=1} END{exit !found}' "$changelog"; then
  echo "CHANGELOG.md Unreleased still contains release entries" >&2
  exit 1
fi
locked_version=$(awk '
  $0 == "name = \"mb-printer-cli\"" { package=1; next }
  package && /^version = / { gsub(/"/, "", $3); print $3; exit }
' "$lockfile")
test "$locked_version" = "$version" || {
  echo "Cargo.lock mb-printer-cli version $locked_version does not match $version" >&2
  exit 1
}
# The printer crates follow the printer SDK's lockstep version, in VERSION of
# the mb-printer-sdk checkout beside this repository, not the CLI's own
# version. Only they: mb-studio-render is never published to crates.io
# (mb-studio-sdk's docs/studio-sdk-names.md), so its path dependency names no
# version.
sdk_version_file=$release_root/../mb-printer-sdk/VERSION
test -f "$sdk_version_file" || {
  echo "missing $sdk_version_file: check out mb-printer-sdk beside this repository" >&2
  exit 1
}
sdk_version=$(tr -d '[:space:]' <"$sdk_version_file")
case "$sdk_version" in
  ''|*[!0-9.]*|.*|*.|*..*) echo "invalid printer SDK version: $sdk_version" >&2; exit 1 ;;
esac
test "$(printf '%s' "$sdk_version" | awk -F. '{print NF}')" -eq 3 || {
  echo "printer SDK version must be MAJOR.MINOR.PATCH: $sdk_version" >&2
  exit 1
}
# The version is digits and dots (checked above): escape the dots, so that the
# pattern matches them only.
sdk_version_pattern=$(printf '%s' "$sdk_version" | sed 's/\./\\./g')
for dependency in mb-printer-core mb-printer-native; do
  grep -Eq "^$dependency = \\{ version = \"$sdk_version_pattern\", path = \"" "$manifest" || {
    echo "$dependency path dependency must pin the printer SDK version $sdk_version" >&2
    exit 1
  }
done
echo "release gate: v$version is consistent (printer SDK $sdk_version)"
