#!/usr/bin/env bash
# Link ./packages/hya-tui-sdk to an unpacked signed TUI SDK and install its
# locked dependencies so the bundle TUI tests resolve @hya/tui-sdk.
# HYA_TUI_SDK may point at the package directory or a directory containing
# hya-tui-sdk; the default is packages/hya-tui-sdk populated by setup-abi-sdk.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
sdk="${HYA_TUI_SDK:-$PWD/packages/hya-tui-sdk}"
if [ -f "$sdk/package.json" ]; then
  target="$sdk"
elif [ -f "$sdk/hya-tui-sdk/package.json" ]; then
  target="$sdk/hya-tui-sdk"
else
  echo "link-hya: unpack the signed TUI SDK first (scripts/setup-abi-sdk.sh --components tui)" >&2
  exit 1
fi
target=$(cd "$target" && pwd)
mkdir -p packages
if [ "$target" != "$PWD/packages/hya-tui-sdk" ]; then
  ln -sfn "$target" packages/hya-tui-sdk
fi
if [ ! -d packages/hya-tui-sdk/node_modules ]; then
  bun install --cwd packages/hya-tui-sdk --frozen-lockfile
fi
echo "tui sdk -> $(readlink packages/hya-tui-sdk 2>/dev/null || echo "$PWD/packages/hya-tui-sdk")"
