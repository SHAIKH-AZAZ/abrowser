#!/bin/sh
set -eu

commit=2c83fbf71748ae7fe193e269a6e2eaa3cf5a7384
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
checkout=$here/checkout

if [ -d "$checkout/.git" ] && [ "$(git -C "$checkout" rev-parse HEAD)" = "$commit" ]; then
    exit 0
fi
if [ -e "$checkout" ] || [ -L "$checkout" ]; then
    echo "WPT checkout already exists at $checkout with a different revision" >&2
    exit 1
fi

temporary=$(mktemp -d "$here/.checkout.XXXXXX")
trap 'rm -rf -- "$temporary"' EXIT

git clone --filter=blob:none --sparse --depth 1 https://github.com/web-platform-tests/wpt.git "$temporary"
git -C "$temporary" fetch --depth 1 origin "$commit"
git -C "$temporary" checkout --detach "$commit"
git -C "$temporary" sparse-checkout set resources common dom/nodes dom/events html/webappapis/timers
mv -- "$temporary" "$checkout"
