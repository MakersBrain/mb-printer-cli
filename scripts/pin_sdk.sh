#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Usage: pin_sdk.sh [printer|studio [commit]]
# Writes .github/<name>-sdk-ref from the mb-<name>-sdk checkout beside this
# repository. The commit defaults to main and must be on that SDK's
# origin/main. With no name, pins both SDKs to their main, and writes
# neither pin unless both resolve.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
usage="usage: pin_sdk.sh [printer|studio [commit]]"

# Prints the full commit of $2 in mb-$1-sdk after checking it is on origin/main.
resolve() {
    repo=mb-$1-sdk
    sdk=$root/../$repo
    pin=$(git -C "$sdk" rev-parse --verify "$2^{commit}" 2>/dev/null) || {
        echo "cannot resolve $repo commit $2 in $sdk" >&2
        return 1
    }
    git -C "$sdk" rev-parse --verify origin/main^{commit} >/dev/null 2>&1 || {
        echo "$repo origin/main is unavailable; fetch it before pinning" >&2
        return 1
    }
    git -C "$sdk" merge-base --is-ancestor "$pin" origin/main || {
        echo "$pin is not on $repo origin/main; merge the SDK change first" >&2
        return 1
    }
    printf '%s\n' "$pin"
}

write() {
    printf '%s\n' "$2" >"$root/.github/$1-sdk-ref"
    echo "Pinned mb-$1-sdk to $2"
}

case $# in
    0)
        printer=$(resolve printer main)
        studio=$(resolve studio main)
        write printer "$printer"
        write studio "$studio"
        ;;
    1 | 2)
        case $1 in
            printer | studio)
                pin=$(resolve "$1" "${2:-main}")
                write "$1" "$pin"
                ;;
            *)
                echo "$usage" >&2
                exit 2
                ;;
        esac
        ;;
    *)
        echo "$usage" >&2
        exit 2
        ;;
esac
