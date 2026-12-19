#!/usr/bin/env bash
# Download, verify and unpack the independently released Hya SDK.
# Every downloaded archive and SHA256SUMS is checked with cosign against the
# SDK release workflow identity before any file is extracted.
set -euo pipefail
cd "$(dirname "$0")/.."
exec python3 scripts/sdk-release.py "$@"
