#!/usr/bin/env bash
# Link ./packages to a hya checkout's packages/ so the bundle TUI tests (and
# disk-inspector's tsconfig) resolve @hya/tui-sdk as they do in CI.
# HYA_SRC is the hya checkout (default: ../hya, beside this one).
set -euo pipefail
cd "$(dirname "$0")/.."
src="${HYA_SRC:-../hya}"
if [ ! -d "$src/packages/hya-tui-sdk" ]; then
  echo "link-hya: $src/packages/hya-tui-sdk not found; set HYA_SRC to a hya checkout" >&2
  exit 1
fi
ln -sfn "$(cd "$src" && pwd)/packages" packages
if [ ! -d packages/hya-tui-sdk/node_modules ]; then
  bun install --cwd packages/hya-tui-sdk --frozen-lockfile
fi
echo "packages -> $(readlink packages)"
