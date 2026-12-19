#!/usr/bin/env bash
# Link ./packages/hya-tui-sdk to an unpacked signed TUI SDK and install its
# locked dependencies so the bundle TUI tests resolve @hya/tui-sdk.
# HYA_TUI_SDK may point at the package directory or a directory containing
# hya-tui-sdk; the default is packages/hya-tui-sdk populated by setup-abi-sdk.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
# The old script linked packages to a host checkout, which would pass as the SDK.
if [ -L packages ]; then
  echo "link-hya: run setup-abi-sdk.sh --components tui to migrate the legacy packages link" >&2
  exit 1
fi
sdk="${HYA_TUI_SDK:-$PWD/packages/hya-tui-sdk}"
if [ -f "$sdk/package.json" ]; then
  target="$sdk"
elif [ -f "$sdk/hya-tui-sdk/package.json" ]; then
  target="$sdk/hya-tui-sdk"
else
  echo "link-hya: unpack the signed TUI SDK first (scripts/setup-abi-sdk.sh --components tui)" >&2
  exit 1
fi
target=$(cd "$target" && pwd -P)
if [ ! -d "$target/node_modules" ]; then
  bun install --cwd "$target" --frozen-lockfile
fi
if [ ! "$target" -ef packages/hya-tui-sdk ]; then
  python3 - "$target" <<'PYTHON'
from pathlib import Path
import runpy
import sys
import tempfile

target = Path(sys.argv[1])
destination = Path("packages/hya-tui-sdk")
if destination.resolve() in target.parents:
    sys.exit("The override cannot live inside the SDK it would replace")
destination.parent.mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(dir=destination.parent) as scratch:
    # Stage the link next to the destination to keep the previous SDK on disk.
    link = Path(scratch).with_suffix(".link")
    try:
        link.symlink_to(target)
        runpy.run_path("scripts/sdk-release.py")["replace_directory"](link, destination)
    finally:
        link.unlink(missing_ok=True)
PYTHON
fi
echo "tui sdk -> $(readlink packages/hya-tui-sdk 2>/dev/null || echo "$PWD/packages/hya-tui-sdk")"
