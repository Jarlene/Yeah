#!/bin/sh
set -eu

if [ "$#" -ne 1 ]; then
    printf 'Usage: %s <built xai-grok-pager>\n' "$0" >&2
    exit 2
fi

case "$1" in
    /*) source=$1 ;;
    *) source=$PWD/$1 ;;
esac
if [ ! -f "$source" ] || [ ! -x "$source" ]; then
    printf 'Expected an executable Cargo artifact at %s\n' "$source" >&2
    exit 1
fi

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
target_dir=$repo_root/target/debug
target=$target_dir/xai-grok-pager
mkdir -p -- "$target_dir"
if [ -d "$target" ]; then
    printf 'Cannot publish over a directory at %s\n' "$target" >&2
    exit 1
fi

stage=$(mktemp -d "$target_dir/.pager-publish.XXXXXXXX")
staged=$stage/xai-grok-pager
trap 'rm -f -- "$staged"; rmdir -- "$stage"' EXIT
trap 'exit 1' HUP INT TERM

if [ "$(uname -s)" = Darwin ]; then
    # Clone when available so large debug builds do not need a second copy.
    cp -c -p -- "$source" "$staged" 2>/dev/null || cp -p -- "$source" "$staged"
    codesign --verify --strict "$staged"
else
    cp -p -- "$source" "$staged"
fi

"$staged" --version
# Replacing the directory entry gives macOS a new file to validate.
mv -f -- "$staged" "$target"
printf 'Published %s\n' "$target"
