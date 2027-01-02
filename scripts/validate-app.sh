#!/usr/bin/env bash
# Checks an app bundle is the one scripts/build-app.sh means to make:
#
#   scripts/validate-app.sh target/app/Attune.app
#
# It reads the bundle the way macOS does (PlistBuddy for Info.plist,
# codesign for the signature and entitlements) and runs the executable, then
# prints the bundle's path. The first failure exits 1 and says what is wrong.
set -euo pipefail

if [[ $# -ne 1 ]]; then
    echo "Usage: $0 <app bundle>" >&2
    exit 1
fi
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
. "$root/scripts/app-identity.sh"
bundle=$1
plist="$bundle/Contents/Info.plist"
executable="$bundle/Contents/MacOS/$ATTUNE_EXECUTABLE"

fail() {
    echo "App bundle check failed: $*" >&2
    exit 1
}
value() {
    /usr/libexec/PlistBuddy -c "Print :$1" "$2" 2>/dev/null
}

[[ -d "$bundle" ]] || fail "$bundle does not exist"
[[ -f "$plist" ]] || fail "Info.plist is missing"

# Identity: the one scripts/app-identity.sh names, and no other.
bundle_id=$(value CFBundleIdentifier "$plist") || fail "no bundle identifier"
[[ "$bundle_id" == "$ATTUNE_BUNDLE_ID" ]] || fail "wrong bundle identifier $bundle_id"
[[ "$(value CFBundleName "$plist")" == "$ATTUNE_APP_NAME" ]] || fail "wrong bundle name"
[[ "$(value CFBundleDisplayName "$plist")" == "$ATTUNE_APP_NAME" ]] || fail "wrong display name"
[[ "$(value CFBundleExecutable "$plist")" == "$ATTUNE_EXECUTABLE" ]] || fail "wrong executable name"
[[ "$(value CFBundlePackageType "$plist")" == APPL ]] || fail "not an application"
[[ "$(value LSMinimumSystemVersion "$plist")" == 15.0 ]] || fail "wrong minimum macOS"
version=$(attune_version "$root")
short_version=$(attune_short_version "$version") || fail "invalid version in Cargo.toml: $version"
plist_short=$(value CFBundleShortVersionString "$plist") || fail "no CFBundleShortVersionString"
[[ "$plist_short" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] \
    || fail "CFBundleShortVersionString is not strictly numeric: $plist_short"
[[ "$plist_short" == "$short_version" ]] \
    || fail "CFBundleShortVersionString ($plist_short) differs from Cargo.toml ($short_version)"
plist_build=$(value CFBundleVersion "$plist") || fail "no build number"
[[ "$plist_build" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]] \
    || fail "CFBundleVersion is not strictly numeric: $plist_build"
plist_full=$(value AttuneVersion "$plist") || fail "no AttuneVersion"
[[ "$plist_full" == "$version" ]] \
    || fail "AttuneVersion ($plist_full) differs from Cargo.toml ($version)"

# Notifications ask with the bundle's name and are allowed per bundle
# identifier, both checked above, and show the icon checked below. The Dock's
# progress and badge need a Dock icon: an agent app has none.
for key in LSUIElement LSBackgroundOnly; do
    [[ "$(value "$key" "$plist")" != true ]] || fail "$key hides the Dock icon"
done

# What macOS shows when it asks for each permission.
for key in NSMicrophoneUsageDescription NSAudioCaptureUsageDescription \
    NSScreenCaptureUsageDescription NSRemindersFullAccessUsageDescription \
    NSCalendarsFullAccessUsageDescription; do
    [[ -n "$(value "$key" "$plist")" ]] || fail "no $key: macOS would refuse without asking"
done

# The icon the Dock, the app switcher and Finder show: the file
# CFBundleIconFile names (".icns" may be left off), which iconutil can read.
icon_name=$(value CFBundleIconFile "$plist") || fail "no CFBundleIconFile: macOS would show a generic icon"
icon="$bundle/Contents/Resources/${icon_name%.icns}.icns"
[[ -f "$icon" ]] || fail "the icon Info.plist names is missing"
icon_set=$(mktemp -d "${TMPDIR:-/tmp}/attune-icon.XXXXXX")
if ! iconutil --convert iconset --output "$icon_set/icon.iconset" "$icon" 2>/dev/null; then
    rm -rf "$icon_set"
    fail "the icon is not an icon set"
fi
rm -rf "$icon_set"

[[ -s "$bundle/Contents/Resources/LICENSE" ]] \
    || fail "LICENSE is missing from Resources"
[[ -s "$bundle/Contents/Resources/THIRD_PARTY_NOTICES.md" ]] \
    || fail "THIRD_PARTY_NOTICES.md is missing from Resources"

[[ -x "$executable" ]] || fail "the executable is missing"

# Every Mach-O in the bundle loads libraries from the system (/usr/lib,
# /System) or from the bundle, by a path relative to itself (@loader_path,
# @executable_path, or @rpath through such run paths). A library anywhere
# else, such as a Nix store or Homebrew path, exists only on the build
# machine, and the hardened runtime refuses it even there: the app aborts at
# launch. @executable_path is taken as the file's own folder: each executable
# here sits beside the libraries it loads.
bundle_real=$(cd "$bundle" && pwd -P)
in_bundle() {
    [[ -e "$1" ]] && [[ "$(cd "$(dirname "$1")" && pwd -P)/" == "$bundle_real"/* ]]
}
# Prints the run paths (`rpath`) or the libraries (`load`) a Mach-O names in
# its load commands; not a library's own install name.
load_commands() {
    otool -l "$1" | awk -v want="$2" '
        $1 == "cmd" { cmd = $2 }
        ($1 == "name" && cmd ~ /^LC_(LOAD|LOAD_WEAK|REEXPORT|LAZY_LOAD|LOAD_UPWARD)_DYLIB$/ && want == "load") ||
        ($1 == "path" && cmd == "LC_RPATH" && want == "rpath") {
            path = $0
            sub(/^[ \t]*(name|path) /, "", path)
            sub(/ \(offset [0-9]+\)$/, "", path)
            print path
        }'
}
check_links() {
    local file=$1 name=${1#"$bundle/"} dir path rpath found
    local rpaths=()
    dir=$(dirname "$file")
    while IFS= read -r path; do
        case "$path" in
            @loader_path* | @executable_path*) rpaths+=("$dir${path#@*_path}") ;;
            *) fail "$name has the run path $path, outside the bundle" ;;
        esac
    done < <(load_commands "$file" rpath)
    while IFS= read -r path; do
        case "$path" in
            /usr/lib/* | /System/*) ;;
            @loader_path/* | @executable_path/*)
                in_bundle "$dir/${path#*/}" || fail "$name loads $path, which is not in the bundle"
                ;;
            @rpath/*)
                found=false
                for rpath in ${rpaths[@]+"${rpaths[@]}"}; do
                    if in_bundle "$rpath/${path#@rpath/}"; then found=true; fi
                done
                $found || fail "$name loads $path, which is not in the bundle"
                ;;
            *) fail "$name loads $path, from outside the system and the bundle" ;;
        esac
    done < <(load_commands "$file" load)
}
while IFS= read -r -d '' file; do
    if file -b "$file" | grep -q Mach-O; then
        check_links "$file"
    fi
done < <(find "$bundle" -type f -print0)

# The signature: valid, sealed over the bundle, hardened, with the bundle's
# identifier (privacy grants key on it), and the microphone and calendars
# (Reminders and From Calendar) entitlements the hardened runtime needs.
codesign --verify --strict "$bundle" 2>/dev/null || fail "the signature does not verify"
signature=$(codesign --display --verbose=2 "$bundle" 2>&1)
grep -q "^Identifier=$ATTUNE_BUNDLE_ID\$" <<<"$signature" || fail "the signature has the wrong identifier"
grep -Eq '^CodeDirectory .*flags=0x[0-9a-f]+\([^)]*runtime' <<<"$signature" \
    || fail "the hardened runtime is off"
entitlements=$(mktemp "${TMPDIR:-/tmp}/attune-entitlements.XXXXXX")
trap 'rm -f "$entitlements"' EXIT
codesign --display --entitlements - --xml "$bundle" >"$entitlements" 2>/dev/null \
    || fail "the entitlements can't be read"
[[ "$(value com.apple.security.device.audio-input "$entitlements")" == true ]] \
    || fail "the microphone entitlement is missing"
[[ "$(value com.apple.security.personal-information.calendars "$entitlements")" == true ]] \
    || fail "the calendars entitlement Reminders and From Calendar need is missing"
if value com.apple.security.app-sandbox "$entitlements" >/dev/null; then
    fail "the app is sandboxed; capture needs it not to be"
fi

# On Apple silicon, the bundled llama-server runs under the hardened runtime.
# Developer ID Application builds share a Team ID across the helper and its
# bundled libraries, so library validation stays on. Ad-hoc and self-signed
# builds lack a Team ID and need app/llama-server.entitlements. The entitlement
# is read from the signature: whether a missing one stops the helper depends on
# the Mac (CI runners do not enforce library validation).
helper="$bundle/Contents/Helpers/llama/llama-server"
if [[ "$(uname -m)" == arm64 ]]; then
    [[ -x "$helper" ]] || fail "the bundled llama-server is missing"
    helper_signature=$(codesign --display --verbose=2 "$helper" 2>&1) \
        || fail "the bundled llama-server is not signed"
    grep -Eq '^CodeDirectory .*flags=0x[0-9a-f]+\([^)]*runtime' <<<"$helper_signature" \
        || fail "the bundled llama-server's hardened runtime is off"
    helper_entitlements=$(mktemp "${TMPDIR:-/tmp}/attune-helper-entitlements.XXXXXX")
    trap 'rm -f "$entitlements" "$helper_entitlements"' EXIT
    codesign --display --entitlements - --xml "$helper" >"$helper_entitlements" 2>/dev/null || true
    if grep -Eq '^Authority=Developer ID Application:' <<<"$helper_signature"; then
        if [[ "$(value com.apple.security.cs.disable-library-validation "$helper_entitlements" 2>/dev/null || true)" == true ]]; then
            fail "the Developer ID bundled llama-server must not disable library validation"
        fi
    else
        [[ "$(value com.apple.security.cs.disable-library-validation "$helper_entitlements")" == true ]] \
            || fail "the bundled llama-server lacks its library-validation exemption"
    fi
    "$helper" --version >/dev/null 2>&1 || fail "the bundled llama-server does not run"
fi

# The signed, hardened executable runs and reports the bundle's version.
ver=$("$executable" --version) || fail "the executable does not run"
[[ "$ver" == "attune-app $version" ]] \
    || fail "the executable reports unexpected version: $ver"

echo "$bundle"
