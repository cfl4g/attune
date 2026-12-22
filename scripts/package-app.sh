#!/usr/bin/env bash
# Builds, checks and packages the app as a DMG, and prints the DMG's path:
#
#   scripts/package-app.sh       dist/attune-<version>-macos-<arch>.dmg
#
# After Hex's scripts/release-app.sh and scripts/notarize-app.sh. It stops at
# a local file: it publishes nothing.
#
# Without credentials (the default) the app is signed ad-hoc and the DMG is
# neither signed nor notarized: it runs on this Mac, and another Mac's
# Gatekeeper refuses it. With credentials from the environment, never from
# the repository, it is a distributable build:
#
#   ATTUNE_CODESIGN_IDENTITY   "Developer ID Application: Name (TEAMID)" in the
#                              keychain: signs the app and the DMG.
#   ATTUNE_NOTARY_PROFILE      a notarytool keychain profile
#                              (`xcrun notarytool store-credentials`): notarizes
#                              and staples the app, then the DMG. Needs the
#                              Developer ID identity and a clean checkout.
#   ATTUNE_SIGNING_KEYCHAIN    optional keychain path passed to `codesign
#                              --keychain` and `notarytool --keychain`.
#
# ATTUNE_BUILD_PROFILE and ATTUNE_BUILD_NUMBER pass through to build-app.sh,
# which builds with Apple's toolchain whatever the caller's shell puts first.
# validate-app.sh refuses a bundle that loads a library from outside the
# system and the bundle, so no such DMG is made.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
. "$root/scripts/app-identity.sh"
attune_build_environment "$root"
identity=$(attune_identity)
keychain=${ATTUNE_SIGNING_KEYCHAIN:-}
notary=${ATTUNE_NOTARY_PROFILE:-}

if [[ -n "$notary" ]]; then
    case "$identity" in
        "Developer ID Application:"*) ;;
        *)
            echo "Notarization needs a Developer ID identity: set ATTUNE_CODESIGN_IDENTITY to" >&2
            echo "\"Developer ID Application: Name (TEAMID)\"." >&2
            exit 1
            ;;
    esac
    if [[ -n "$(git -C "$root" status --porcelain)" ]]; then
        echo "Commit or remove every working-tree change before a notarized build." >&2
        exit 1
    fi
fi

notarize() {
    local notary_args=(--keychain-profile "$notary" --wait)
    if [[ -n "$keychain" ]]; then
        notary_args+=(--keychain "$keychain")
    fi
    xcrun notarytool submit "$1" "${notary_args[@]}" >&2
    # Stapling needs an accepted ticket, so it also confirms Apple accepted it.
    xcrun stapler staple "$2" >&2
    xcrun stapler validate "$2" >&2
}

version=$(attune_version "$root")
bundle=$("$root/scripts/build-app.sh")
"$root/scripts/validate-app.sh" "$bundle" >/dev/null

dist="$root/dist"
dmg="$dist/attune-$version-macos-$(uname -m).dmg"
work=$(mktemp -d "${TMPDIR:-/tmp}/attune-package.XXXXXX")
trap 'rm -rf "$work"' EXIT

if [[ -n "$notary" ]]; then
    # The app first, so its ticket is stapled inside the DMG.
    /usr/bin/ditto -c -k --sequesterRsrc --keepParent "$bundle" "$work/app.zip"
    notarize "$work/app.zip" "$bundle"
fi

mkdir "$work/staging"
/usr/bin/ditto "$bundle" "$work/staging/$(basename "$bundle")"
ln -s /Applications "$work/staging/Applications"
mkdir -p "$dist"
rm -f "$dmg"
hdiutil create -quiet -fs APFS -format ULFO -volname "$ATTUNE_APP_NAME" \
    -srcfolder "$work/staging" "$dmg"

if [[ "$identity" != "-" ]]; then
    dmg_sign_flags=(--force --timestamp --sign "$identity")
    if [[ -n "$keychain" ]]; then
        dmg_sign_flags+=(--keychain "$keychain")
    fi
    codesign "${dmg_sign_flags[@]}" "$dmg" >&2
fi
if [[ -n "$notary" ]]; then
    notarize "$dmg" "$dmg"
    spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg" >&2
else
    echo "Not notarized: set ATTUNE_NOTARY_PROFILE for a build other Macs accept." >&2
fi
echo "$dmg"
