#!/usr/bin/env bash
# Builds and packages the Linux x86_64 archive and its SHA-256 checksum, and
# prints the archive's path:
#
#   scripts/package-linux.sh     dist/attune-<version>-linux-x86_64.tar.gz
#                                dist/attune-<version>-linux-x86_64.tar.gz.sha256
#
# Runnable on Debian 12 x86_64 outside any workflow. Stops at local files in
# dist/: it publishes nothing.
#
# ATTUNE_RELEASES_REPO is intentionally unset during the build so the Linux
# binary never runs the macOS-only DMG update check.
set -euo pipefail

if [[ "$(uname -s)-$(uname -m)" != Linux-x86_64 ]]; then
    echo "scripts/package-linux.sh runs on Linux x86_64 only (got $(uname -s)-$(uname -m))" >&2
    exit 1
fi

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

pkgid=$(cargo pkgid --locked --manifest-path "$root/Cargo.toml" -p attune-app)
version="${pkgid##*[#@]}"
if [[ -z "$version" ]]; then
    echo "Could not read attune-app's version from Cargo.toml" >&2
    exit 1
fi

# Never stamp an update repository into the Linux binary: the in-app updater
# only handles macOS DMG releases.
unset ATTUNE_RELEASES_REPO

target_root="${CARGO_TARGET_DIR:-$root/target}"
cargo build --locked --profile release -p attune-app --bin attune-app \
    --manifest-path "$root/Cargo.toml" >&2

work=$(mktemp -d "${TMPDIR:-/tmp}/attune-package-linux.XXXXXX")
trap 'rm -rf "$work"' EXIT

stage="$work/attune"
mkdir -p "$stage/bin" "$stage/Helpers/llama"

cp "$target_root/release/attune-app" "$stage/bin/attune-app"
chmod 0755 "$stage/bin/attune-app"

"$root/scripts/bundle-llama-server.sh" \
    "$stage/Helpers/llama" \
    "$stage/llama.cpp-LICENSE" >/dev/null

cp "$root/app/Attune.png" "$stage/attune.png"
if [[ ! -s "$root/LICENSE" ]]; then
    echo "LICENSE is missing or empty" >&2
    exit 1
fi
cp "$root/LICENSE" "$stage/LICENSE"
if [[ ! -s "$root/THIRD_PARTY_NOTICES.md" ]]; then
    echo "THIRD_PARTY_NOTICES.md is missing or empty" >&2
    exit 1
fi
cp "$root/THIRD_PARTY_NOTICES.md" "$stage/THIRD_PARTY_NOTICES.md"

cat > "$stage/attune.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Attune
Comment=Meeting recorder with live transcription (experimental)
Exec=attune-app
Icon=attune
Terminal=false
Categories=AudioVideo;Audio;Office;
EOF

cat > "$stage/README.md" <<EOF
# Attune $version (Linux x86_64 — Experimental)

**Status:** Experimental, tested headless only (not yet verified on a Linux desktop).

## Runtime packages (Debian 12 / Ubuntu)

Install the shared libraries Attune and its bundled Vulkan \`llama-server\` need:

\`\`\`sh
sudo apt-get update
sudo apt-get install -y --no-install-recommends \\
  ca-certificates libasound2 libfontconfig1 libgomp1 libssl3 libvulkan1 \\
  libwayland-client0 libxkbcommon0 mesa-vulkan-drivers
\`\`\`

\`mesa-vulkan-drivers\` provides Vulkan drivers for AMD/Intel GPUs and the software
renderer (lavapipe) used when no hardware Vulkan GPU is present. On machines
without a Vulkan GPU, \`llama-server\` falls back to CPU automatically.

## Running

Unpack this archive and launch:

\`\`\`sh
./attune/bin/attune-app
\`\`\`

Keep \`bin/attune-app\` and \`Helpers/llama/\` in the same relative layout so
Attune finds its bundled \`llama-server\`.

To add a desktop launcher, copy \`attune.png\` to
\`~/.local/share/icons/hicolor/256x256/apps/attune.png\`, copy \`attune.desktop\` to
\`~/.local/share/applications/attune.desktop\`, and update \`Exec=\` in the copied
\`.desktop\` file to the full path of \`attune/bin/attune-app\`.

## Limits on Linux

- **Microphone capture only:** system-audio capture is not supported on Linux.
- **No tray icon, desktop notifications, or in-app updates.**
- **Data locations:** settings, single-instance lock, and downloaded models live
  under \`\${XDG_DATA_HOME:-\$HOME/.local/share}/Attune\`; saved meetings live in
  \`~/Documents/Attune/Meetings\` (override with \`ATTUNE_MEETINGS_DIR\`).
EOF

dist="$root/dist"
mkdir -p "$dist"
archive_name="attune-$version-linux-x86_64.tar.gz"
archive="$dist/$archive_name"
checksum_file="$archive.sha256"

rm -f "$archive" "$checksum_file"
tar -C "$work" -czf "$archive" attune
listing=$(tar -tzf "$archive")
if ! grep -qx "attune/LICENSE" <<<"$listing"; then
    echo "LICENSE is missing from $archive" >&2
    exit 1
fi
if ! grep -qx "attune/THIRD_PARTY_NOTICES.md" <<<"$listing"; then
    echo "THIRD_PARTY_NOTICES.md is missing from $archive" >&2
    exit 1
fi
(cd "$dist" && sha256sum "$archive_name" > "$archive_name.sha256")

echo "$archive"
