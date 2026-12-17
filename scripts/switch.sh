#!/usr/bin/env bash
set -eu
cd "$(dirname "$0")/.."
mkdir -p recordings
REPLAY_DOMAIN=$(mktemp -d /dev/shm/director.XXXXXXXX)
export REPLAY_DOMAIN
trap 'rm -rf -- "$REPLAY_DOMAIN"' EXIT
echo "MXL domain: $REPLAY_DOMAIN"
target/debug/switcher "recordings/switch-$(date +%Y%m%d-%H%M%S)"
