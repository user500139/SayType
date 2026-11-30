#!/bin/sh
set -eu
umask 077

cd "$(dirname "$0")"
settings_dir="${HOME:?}/Library/Application Support/SayType"
credentials="$settings_dir/xfyun.json"
mkdir -p "$settings_dir"

if [ ! -e "$credentials" ] && [ ! -L "$credentials" ]; then
    # Publish a complete template without replacing another setup's file.
    template_copy=$(mktemp "$settings_dir/.xfyun.XXXXXXXX")
    trap 'rm -f "$template_copy"' EXIT
    cat xfyun.example.json > "$template_copy"
    ln "$template_copy" "$credentials" || [ -f "$credentials" ]
fi

if [ -L "$credentials" ] || [ ! -f "$credentials" ]; then
    echo "请检查凭据路径，xfyun.json 应为普通文件。" >&2
    exit 1
fi
chmod 600 "$credentials"
open -a TextEdit "$credentials"
