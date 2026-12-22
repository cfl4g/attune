#!/usr/bin/env bash
# Builds and signs the app bundle, and prints its path:
#
#   scripts/build-app.sh            target/app/Attune.app
#
# After Hex's scripts/build-app.sh. The bundle's identity is in
# scripts/app-identity.sh,
# its Info.plist and entitlements in app/.
#
# It always signs with the hardened runtime and app/Attune.entitlements, so a
# local build asks for permissions as a release does. The identity comes from
# the environment, never from the repository:
#
#   ATTUNE_CODESIGN_IDENTITY   unset: ad-hoc ("-"), no certificate needed.
#                              Set: a keychain identity, signed with a
#                              secure timestamp, as notarization needs.
#   ATTUNE_SIGNING_KEYCHAIN    optional keychain path passed to `codesign
#                              --keychain` when signing with a keychain identity.
#   ATTUNE_BUILD_PROFILE       release (default), or dev to reuse a debug
#                              build (the bundle check in scripts/check).
#   ATTUNE_BUILD_NUMBER        CFBundleVersion; default the commit count.
#   ATTUNE_RELEASES_REPO       owner/name: the GitHub repository whose
#                              releases the app offers as updates. Unset
#                              (the default): it never checks.
#
# On Apple silicon the bundle carries llama.cpp's llama-server in
# Contents/Helpers/llama for the built-in language models
# (scripts/bundle-llama-server.sh), signed
# inside out with its own entitlements (app/llama-server.entitlements).
#
# It builds with rustup's pinned toolchain and Apple's compilers and SDK
# whatever the caller's shell (Nix, Homebrew) puts first, and needs rustup
# and Xcode's command line tools (attune_build_environment).
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
. "$root/scripts/app-identity.sh"
attune_build_environment "$root"

profile=${ATTUNE_BUILD_PROFILE:-release}
case "$profile" in
    release) target_dir=release ;;
    dev) target_dir=debug ;;
    *) echo "ATTUNE_BUILD_PROFILE must be release or dev, not $profile" >&2; exit 1 ;;
esac
identity=$(attune_identity)
version=$(attune_version "$root")
build_number=$(attune_build_number "$root")

build_only=${ATTUNE_BUILD_ONLY:-0}
sign_only=${ATTUNE_SIGN_ONLY:-0}
if [[ "$build_only" == 1 && "$sign_only" == 1 ]]; then
    echo "ATTUNE_BUILD_ONLY and ATTUNE_SIGN_ONLY cannot both be 1" >&2
    exit 1
fi

bundle="$root/target/app/$ATTUNE_APP_NAME.app"
contents="$bundle/Contents"
plist="$contents/Info.plist"
helpers="$contents/Helpers/llama"

if [[ "$sign_only" != 1 ]]; then
    # A release targets the Info.plist's LSMinimumSystemVersion. A dev build
    # keeps the default, so it reuses the debug build the tests made.
    if [[ "$profile" == release ]]; then
        export MACOSX_DEPLOYMENT_TARGET=15.0
    fi
    # The releases repository goes into the build (`updates::RELEASES_REPO`);
    # unset when empty, so a dev bundle reuses the tests' build.
    if [[ -n "$ATTUNE_RELEASES_REPO" ]]; then
        export ATTUNE_RELEASES_REPO
    else
        unset ATTUNE_RELEASES_REPO
    fi
    cargo build --locked --profile "$profile" -p attune-app --bin "$ATTUNE_EXECUTABLE" \
        --manifest-path "$root/Cargo.toml" >&2

    rm -rf "$bundle"
    mkdir -p "$contents/MacOS" "$contents/Resources"
    cp "$root/target/$target_dir/$ATTUNE_EXECUTABLE" "$contents/MacOS/$ATTUNE_EXECUTABLE"
    # The built-in language models run on llama.cpp's llama-server, which the app
    # starts from here (attune_agents::find_llama_server).
    if [[ "$(uname -m)" == arm64 ]]; then
        "$root/scripts/bundle-llama-server.sh" "$helpers" "$contents/Resources/llama.cpp-LICENSE" >/dev/null
    fi
    cp "$root/app/Info.plist" "$plist"
    # The icon its Info.plist names (CFBundleIconFile): the Dock, the app
    # switcher and Finder show it.
    cp "$root/app/Attune.icns" "$contents/Resources/Attune.icns"
    buddy() { /usr/libexec/PlistBuddy -c "$1" "$plist"; }
    buddy "Add :CFBundleIdentifier string $ATTUNE_BUNDLE_ID"
    buddy "Add :CFBundleName string $ATTUNE_APP_NAME"
    buddy "Add :CFBundleDisplayName string $ATTUNE_APP_NAME"
    buddy "Add :CFBundleExecutable string $ATTUNE_EXECUTABLE"
    buddy "Set :CFBundleShortVersionString $version"
    buddy "Set :CFBundleVersion $build_number"
    plutil -lint -s "$plist"
else
    if [[ ! -x "$contents/MacOS/$ATTUNE_EXECUTABLE" || ! -f "$plist" ]]; then
        echo "ATTUNE_SIGN_ONLY=1 requires an already-built bundle at $bundle" >&2
        exit 1
    fi
fi

if [[ "$build_only" == 1 ]]; then
    echo "Built unsigned bundle: $bundle" >&2
    echo "$bundle"
    exit 0
fi

keychain=${ATTUNE_SIGNING_KEYCHAIN:-}
flags=(--force --options runtime --entitlements "$root/app/Attune.entitlements")
library_flags=(--force --options runtime)
# Developer ID Application signatures share a Team ID across the helper and its
# bundled dylibs, so hardened-runtime library validation succeeds without
# disabling it. Ad-hoc and self-signed builds have no Team ID and need the
# exemption in app/llama-server.entitlements.
helper_flags=(--force --options runtime)
if [[ "$identity" != "Developer ID Application:"* ]]; then
    helper_flags+=(--entitlements "$root/app/llama-server.entitlements")
fi
# An ad-hoc signature can't carry a secure timestamp.
if [[ "$identity" != "-" ]]; then
    flags+=(--timestamp)
    library_flags+=(--timestamp)
    helper_flags+=(--timestamp)
    if [[ -n "$keychain" ]]; then
        flags+=(--keychain "$keychain")
        library_flags+=(--keychain "$keychain")
        helper_flags+=(--keychain "$keychain")
    fi
fi
# Inside out: the helper's libraries, the helper,
# then the app, whose seal covers the helper's own signature. --deep would
# sign the helper with the app's entitlements instead of its own.
if [[ -d "$helpers" ]]; then
    for library in "$helpers"/*.dylib; do
        codesign "${library_flags[@]}" --sign "$identity" "$library" >&2
    done
    codesign "${helper_flags[@]}" --sign "$identity" "$helpers/llama-server" >&2
fi
codesign "${flags[@]}" --sign "$identity" "$bundle" >&2
codesign --verify --strict --verbose=2 "$bundle" >&2
echo "Signed with: $identity" >&2
echo "$bundle"
