#!/usr/bin/env bash
# Release checks require the pinned bus SDK. The Loop fixture can also be
# built on its own for compatibility testing with an older host.
set -euo pipefail
if [[ $# -ne 2 ]]; then
    echo "usage: tests/hya-bus/build.sh <xtask> <package-dir>" >&2
    exit 2
fi
xtask=$(realpath "$1")
mkdir -p "$2"
out=$(realpath "$2")
cd "$(dirname "$0")/../.."
python3 scripts/prepare-bus-sdk.py --require-release
bash tests/hya-bus/loop-evaluator/build.sh "$xtask" "$out"
cargo test --locked -p hya-goal
