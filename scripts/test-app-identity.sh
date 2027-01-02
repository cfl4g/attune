#!/usr/bin/env bash
# Builds the app bundle ad-hoc and checks it, then checks the checks: each
# defect a release must not ship is planted in a copy and must be refused.
# macOS only; scripts/check runs it there, and so CI does.
#
#   scripts/test-app-identity.sh
#
# ATTUNE_BUILD_PROFILE picks the build (scripts/check passes dev, to reuse
# the tests' debug build); the bundle and the checks are the same either way.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
. "$root/scripts/app-identity.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/attune-app-identity.XXXXXX")
trap 'rm -rf "$work"' EXIT

# No identity from the caller's environment: the check needs no secrets.
unset ATTUNE_CODESIGN_IDENTITY ATTUNE_NOTARY_PROFILE
bundle=$("$root/scripts/build-app.sh")
"$root/scripts/validate-app.sh" "$bundle" >/dev/null
echo "The built bundle passes: $bundle"

# A copy with one defect must be refused with `reason`.
expect_refused() {
    local copy=$1 reason=$2 output
    if output=$("$root/scripts/validate-app.sh" "$copy" 2>&1); then
        echo "The check accepted a bundle that should fail with: $reason" >&2
        exit 1
    fi
    if ! grep -Fq "$reason" <<<"$output"; then
        echo "Expected \"$reason\", got: $output" >&2
        exit 1
    fi
    echo "Refused as expected: $reason"
}
fresh_copy() {
    rm -rf "$work/$1.app"
    /usr/bin/ditto "$bundle" "$work/$1.app"
    printf '%s\n' "$work/$1.app"
}
plist() {
    /usr/libexec/PlistBuddy -c "$2" "$1/Contents/Info.plist"
}

# The identity the app had before it took the name Attune: a build that
# still carries it would ask for its own grants and keep its own settings.
copy=$(fresh_copy old-id)
plist "$copy" "Set :CFBundleIdentifier com.g0nz.attune-rs"
expect_refused "$copy" "wrong bundle identifier com.g0nz.attune-rs"

copy=$(fresh_copy old-name)
plist "$copy" "Set :CFBundleName Attune RS"
expect_refused "$copy" "wrong bundle name"

copy=$(fresh_copy old-display-name)
plist "$copy" "Set :CFBundleDisplayName Attune RS"
expect_refused "$copy" "wrong display name"

copy=$(fresh_copy non-numeric-short-version)
plist "$copy" "Set :CFBundleShortVersionString 0.0.1-rc.1"
expect_refused "$copy" "CFBundleShortVersionString is not strictly numeric"

copy=$(fresh_copy non-numeric-build-number)
plist "$copy" "Set :CFBundleVersion 42-rc.1"
expect_refused "$copy" "CFBundleVersion is not strictly numeric"

copy=$(fresh_copy wrong-attune-version)
plist "$copy" "Set :AttuneVersion 9.9.9"
expect_refused "$copy" "AttuneVersion (9.9.9) differs from Cargo.toml"

copy=$(fresh_copy missing-attune-version)
plist "$copy" "Delete :AttuneVersion"
expect_refused "$copy" "no AttuneVersion"

copy=$(fresh_copy no-microphone-string)
plist "$copy" "Delete :NSMicrophoneUsageDescription"
expect_refused "$copy" "no NSMicrophoneUsageDescription"

copy=$(fresh_copy no-system-audio-string)
plist "$copy" "Delete :NSAudioCaptureUsageDescription"
expect_refused "$copy" "no NSAudioCaptureUsageDescription"

copy=$(fresh_copy no-reminders-string)
plist "$copy" "Delete :NSRemindersFullAccessUsageDescription"
expect_refused "$copy" "no NSRemindersFullAccessUsageDescription"

copy=$(fresh_copy no-calendars-string)
plist "$copy" "Delete :NSCalendarsFullAccessUsageDescription"
expect_refused "$copy" "no NSCalendarsFullAccessUsageDescription"

copy=$(fresh_copy agent-app)
plist "$copy" "Add :LSUIElement bool true"
expect_refused "$copy" "LSUIElement hides the Dock icon"

copy=$(fresh_copy no-icon-name)
plist "$copy" "Delete :CFBundleIconFile"
expect_refused "$copy" "no CFBundleIconFile"

copy=$(fresh_copy no-icon)
rm "$copy/Contents/Resources/Attune.icns"
expect_refused "$copy" "the icon Info.plist names is missing"

copy=$(fresh_copy broken-icon)
printf 'not an icon' >"$copy/Contents/Resources/Attune.icns"
expect_refused "$copy" "the icon is not an icon set"

copy=$(fresh_copy no-license)
rm "$copy/Contents/Resources/LICENSE"
expect_refused "$copy" "LICENSE is missing from Resources"

copy=$(fresh_copy no-third-party-notices)
rm "$copy/Contents/Resources/THIRD_PARTY_NOTICES.md"
expect_refused "$copy" "THIRD_PARTY_NOTICES.md is missing from Resources"

copy=$(fresh_copy no-entitlements)
codesign --force --options runtime --sign - "$copy" 2>/dev/null
expect_refused "$copy" "the microphone entitlement is missing"

copy=$(fresh_copy not-hardened)
codesign --force --entitlements "$root/app/Attune.entitlements" --sign - "$copy" 2>/dev/null
expect_refused "$copy" "the hardened runtime is off"

if [[ "$(uname -m)" == arm64 ]]; then
    # Signed without its entitlements, llama-server cannot load its libraries
    # on a Mac that enforces library validation.
    copy=$(fresh_copy helper-without-entitlements)
    codesign --force --options runtime --sign - "$copy/Contents/Helpers/llama/llama-server" 2>/dev/null
    codesign --force --options runtime --entitlements "$root/app/Attune.entitlements" --sign - "$copy" 2>/dev/null
    expect_refused "$copy" "the bundled llama-server lacks its library-validation exemption"
fi

# A library from the build machine's Nix or Homebrew: dyld refuses it at
# launch, and no other Mac has it.
copy=$(fresh_copy foreign-library)
system_library=$(otool -L "$copy/Contents/MacOS/$ATTUNE_EXECUTABLE" | awk '$1 ~ /^\/usr\/lib\// {print $1; exit}')
install_name_tool -change "$system_library" "/opt/homebrew/lib/${system_library##*/}" \
    "$copy/Contents/MacOS/$ATTUNE_EXECUTABLE" 2>/dev/null
expect_refused "$copy" "loads /opt/homebrew/lib/${system_library##*/}, from outside the system and the bundle"

if [[ "$(uname -m)" == arm64 ]]; then
    copy=$(fresh_copy missing-helper-library)
    rm "$copy/Contents/Helpers/llama/libllama.1.dylib"
    expect_refused "$copy" "loads @rpath/libllama.1.dylib, which is not in the bundle"
fi

copy=$(fresh_copy tampered)
printf 'x' >>"$copy/Contents/MacOS/$ATTUNE_EXECUTABLE"
expect_refused "$copy" "the signature does not verify"

# Notarization is refused before anything is built or sent without a
# Developer ID identity, so an ad-hoc build can never be submitted.
if output=$(ATTUNE_NOTARY_PROFILE=unused "$root/scripts/package-app.sh" 2>&1); then
    echo "package-app.sh notarized without a Developer ID identity" >&2
    exit 1
fi
grep -Fq "Notarization needs a Developer ID identity" <<<"$output" || {
    echo "package-app.sh failed for another reason: $output" >&2
    exit 1
}
echo "Refused as expected: notarization without a Developer ID identity"

echo "App bundle identity checks passed."
