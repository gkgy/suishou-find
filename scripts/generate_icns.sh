#!/bin/bash
set -euo pipefail

project_dir="$(cd "$(dirname "$0")/.." && pwd)"
source_png="${1:-$project_dir/packaging/app-icon.png}"
output_icns="${2:-$project_dir/packaging/MiaoFind.icns}"

if [ ! -f "$source_png" ]; then
  echo "error: icon source PNG not found: $source_png" >&2
  exit 1
fi

tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT

iconset_dir="$tmp_dir/MiaoFind.iconset"
mkdir -p "$iconset_dir" "$(dirname "$output_icns")"

render_size() {
  local size="$1"
  local filename="$2"
  sips -s format png -z "$size" "$size" "$source_png" --out "$iconset_dir/$filename" >/dev/null
}

render_size 16 icon_16x16.png
render_size 32 icon_16x16@2x.png
render_size 32 icon_32x32.png
render_size 64 icon_32x32@2x.png
render_size 128 icon_128x128.png
render_size 256 icon_128x128@2x.png
render_size 256 icon_256x256.png
render_size 512 icon_256x256@2x.png
render_size 512 icon_512x512.png
render_size 1024 icon_512x512@2x.png

iconutil -c icns "$iconset_dir" -o "$output_icns"
