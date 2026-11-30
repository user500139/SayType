#!/bin/sh
set -eu

cd "$(dirname "$0")"
exec ./say-type --config config.json
