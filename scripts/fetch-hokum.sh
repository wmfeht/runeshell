#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
channel="${HOKUM_CHANNEL:-dev}"
cache_dir="$repo_root/.cache/hokum"
dest="$cache_dir/hokum"

arch="$(uname -m)"
case "$arch" in
  x86_64) target="linux-x64" ;;
  aarch64|arm64) target="linux-arm64" ;;
  *)
    echo "Unsupported architecture for prebuilt Hokum binary: $arch" >&2
    exit 1
    ;;
esac

if [[ -x "$dest" ]] && [[ "${1:-}" != "--force" ]]; then
  echo "Hokum already cached at $dest ($("$dest" --version 2>/dev/null || echo unknown))"
  exit 0
fi

if ! command -v curl >/dev/null 2>&1; then
  echo "curl is required to fetch Hokum from anoma.ly." >&2
  exit 1
fi

manifest_url="https://anoma.ly/release/hokum/desktop/${channel}.json"
manifest_json="$(curl -fsSL "$manifest_url")"

read -r version rel_url expected_sha < <(
  python3 -c '
import json, sys
data = json.load(sys.stdin)
rel = data["release"]
t = rel["targets"][sys.argv[1]]
print(rel["version"], t["url"], t["sha256"])
' "$target" <<<"$manifest_json"
)

if [[ "$rel_url" == /* ]]; then
  download_url="https://anoma.ly${rel_url}"
else
  download_url="$rel_url"
fi

mkdir -p "$cache_dir"
tmp="$(mktemp "$cache_dir/hokum.tmp.XXXXXX")"
trap 'rm -f "$tmp"' EXIT

echo "Downloading Hokum ${version} (${channel}/${target})..."
curl -fsSL "$download_url" -o "$tmp"

if command -v sha256sum >/dev/null 2>&1; then
  actual_sha="$(sha256sum "$tmp" | awk '{print $1}')"
  if [[ "$actual_sha" != "$expected_sha" ]]; then
    echo "SHA-256 mismatch for Hokum binary: expected $expected_sha, got $actual_sha" >&2
    exit 1
  fi
fi

chmod +x "$tmp"
mv "$tmp" "$dest"
echo "Installed Hokum at $dest ($("$dest" --version))"
