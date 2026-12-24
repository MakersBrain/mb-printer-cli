#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Usage: check_sdk_pin.sh printer|studio [checkout]
# Checks that .github/<name>-sdk-ref holds one full commit that is on the
# origin/main of the mb-<name>-sdk checkout (default ../mb-<name>-sdk), and
# prints it.
set -eu

root=${RELEASE_ROOT:-$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)}
case ${1:-} in
    printer | studio) name=$1 ;;
    *)
        echo "usage: check_sdk_pin.sh printer|studio [checkout]" >&2
        exit 2
        ;;
esac
repo=mb-$name-sdk
ref_file=.github/$name-sdk-ref
sdk=${2:-$root/../$repo}

pin=$(tr -d '[:space:]' 2>/dev/null <"$root/$ref_file") || {
    echo "$ref_file is missing" >&2
    exit 1
}
if [ "${#pin}" -ne 40 ]; then
    echo "$ref_file must contain exactly one full lowercase commit SHA" >&2
    exit 1
fi
case $pin in
    *[!0-9a-f]*)
        echo "$ref_file must contain exactly one full lowercase commit SHA" >&2
        exit 1
        ;;
esac

[ -e "$sdk/.git" ] || {
    echo "$sdk is not a git checkout; clone https://github.com/MakersBrain/$repo beside the CLI as ../$repo (or run \`git submodule update --init $repo\` in the root)" >&2
    exit 1
}
git -C "$sdk" cat-file -e "$pin^{commit}" 2>/dev/null || {
    echo "pinned $repo commit $pin is unavailable in $sdk; fetch $repo" >&2
    exit 1
}
git -C "$sdk" rev-parse --verify origin/main^{commit} >/dev/null 2>&1 || {
    echo "$repo origin/main is unavailable in $sdk; fetch it before pinning" >&2
    exit 1
}
git -C "$sdk" merge-base --is-ancestor "$pin" origin/main || {
    echo "pinned $repo commit $pin is not on $repo origin/main" >&2
    exit 1
}
printf '%s\n' "$pin"
