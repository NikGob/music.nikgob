#!/usr/bin/env bash
# Builds nikgobd for Linux on 64-bit ARM (Raspberry Pi 4/5) and packs it into
# releases/nikgobd-<version>-linux-aarch64.tar.gz.
# Thin wrapper around scripts/release-linux-daemon.sh for backwards compatibility.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
[ "$#" -eq 0 ] || { echo "usage: $0" >&2; exit 2; }
exec bash "$root/scripts/release-linux-daemon.sh" aarch64
