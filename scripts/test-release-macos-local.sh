#!/usr/bin/env bash
# Self-test for scripts/release-macos-local using a temporary git repository,
# a stateful fake `gh` CLI, and fake build/signing/mount tools. Touches no
# remote repository, keychain, or real release.
#
#   scripts/test-release-macos-local.sh
set -euo pipefail

if [[ "$(uname -s)" != Darwin ]]; then
    echo "scripts/test-release-macos-local.sh runs on macOS only" >&2
    exit 0
fi

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/attune-release-macos-local-test.XXXXXX")
trap 'rm -rf "$work"' EXIT

# Minimal fake repository with a copy of the real scripts/release-macos-local
# and stubbed package-app.sh / validate-app.sh so tests run in seconds.
repo_dir="$work/repo"
mkdir -p "$repo_dir/scripts"
cp "$root/scripts/release-macos-local" "$repo_dir/scripts/release-macos-local"
chmod +x "$repo_dir/scripts/release-macos-local"

cat >"$repo_dir/scripts/app-identity.sh" <<'EOF'
ATTUNE_APP_NAME="Attune"
ATTUNE_BUNDLE_ID="com.g0nz.attune"
ATTUNE_EXECUTABLE="attune-app"
ATTUNE_RELEASES_REPO="${ATTUNE_RELEASES_REPO:-}"
attune_build_environment() { :; }
attune_version() { cat "$1/VERSION"; }
attune_short_version() {
    local short=${1%%[-+]*}
    [[ "$short" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || return 1
    printf '%s\n' "$short"
}
EOF

cat >"$repo_dir/scripts/package-app.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
version=$(cat "$root/VERSION")
if [[ -n "${FAKE_PACKAGE_LOG:-}" ]]; then
    printf 'root=%s sign_only=%s build_only=%s extra=%s identity=%s repo=%s build=%s stale_helper=%s\n' \
        "$root" \
        "${ATTUNE_SIGN_ONLY:-unset}" \
        "${ATTUNE_BUILD_ONLY:-unset}" \
        "${ATTUNE_EXTRA_LEAK:-unset}" \
        "${ATTUNE_CODESIGN_IDENTITY:-}" \
        "${ATTUNE_RELEASES_REPO:-}" \
        "${ATTUNE_BUILD_NUMBER:-}" \
        "$( [[ -e "$root/target/llama-server/stale-marker" ]] && echo yes || echo no )" \
        >>"$FAKE_PACKAGE_LOG"
fi
mkdir -p "$root/target/app/Attune.app/Contents/MacOS" "$root/dist"
dmg="$root/dist/attune-${version}-macos-$(uname -m).dmg"
printf 'fake-dmg-version=%s-identity=%s-repo=%s-build=%s\n' \
    "$version" "${ATTUNE_CODESIGN_IDENTITY:-}" "${ATTUNE_RELEASES_REPO:-}" "${ATTUNE_BUILD_NUMBER:-}" >"$dmg"
echo "$dmg"
EOF
chmod +x "$repo_dir/scripts/package-app.sh"

cat >"$repo_dir/scripts/validate-app.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "$1"
EOF
chmod +x "$repo_dir/scripts/validate-app.sh"

cat >"$repo_dir/Cargo.toml" <<'EOF'
[other.section]
version = "9.9.9"

[workspace.package]
version = "0.0.9"
EOF
printf '0.0.9\n' >"$repo_dir/VERSION"
printf 'dist/\ntarget/\n' >"$repo_dir/.gitignore"

git -C "$repo_dir" init -q
git -C "$repo_dir" config user.name "Test"
git -C "$repo_dir" config user.email "test@example.com"
git -C "$repo_dir" config commit.gpgSign false
git -C "$repo_dir" config tag.gpgSign false
git -C "$repo_dir" config tag.forceSignAnnotated false
git -C "$repo_dir" add .
git -C "$repo_dir" commit -q -m "initial"
git -C "$repo_dir" tag --no-sign v0.0.9
head_sha=$(git -C "$repo_dir" rev-parse HEAD)

# Plant stale ignored files in the working tree (target/llama-server and target/app).
mkdir -p "$repo_dir/target/llama-server" "$repo_dir/target/app/Attune.app"
printf 'stale\n' >"$repo_dir/target/llama-server/stale-marker"

# Stateful fake CLI tools.
bin_dir="$work/bin"
state_dir="$work/gh-state"
mkdir -p "$bin_dir"
gh_log="$work/gh.log"
pkg_log="$work/pkg.log"

reset_gh_state() {
    rm -rf "$state_dir"
    mkdir -p "$state_dir/assets"
    printf 'true\n' >"$state_dir/exists"
    printf 'true\n' >"$state_dir/is_draft"
    printf 'false\n' >"$state_dir/is_prerelease"
    printf '%s\n' "$head_sha" >"$state_dir/remote_sha"
    printf '0\n' >"$state_dir/annotated"
    printf '42\n' >"$state_dir/run_number"
    printf 'linux-tar\n' >"$state_dir/assets/attune-0.0.9-linux-x86_64.tar.gz"
    printf 'linux-sha\n' >"$state_dir/assets/attune-0.0.9-linux-x86_64.tar.gz.sha256"
    printf 'win-msi\n' >"$state_dir/assets/attune-0.0.9-windows-x86_64.msi"
    printf 'win-sha\n' >"$state_dir/assets/attune-0.0.9-windows-x86_64.msi.sha256"
    : >"$gh_log"
    : >"$pkg_log"
}

cat >"$bin_dir/rustup" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
cat >"$bin_dir/cmake" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
cat >"$bin_dir/security" <<'EOF'
#!/usr/bin/env bash
if [[ "${FAKE_NO_IDENTITY:-0}" == 1 ]]; then
    exit 0
fi
cat <<'OUT'
  1) 0123456789ABCDEF0123456789ABCDEF01234567 "Attune Release Signing"
     1 valid identities found
OUT
EOF
cat >"$bin_dir/codesign" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "$*" == *"--display"* ]]; then
    echo "Identifier=com.g0nz.attune"
    echo "Authority=Attune Release Signing"
fi
exit 0
EOF
cat >"$bin_dir/lipo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
uname -m
EOF
cat >"$bin_dir/hdiutil" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
sub=${1:-}
if [[ "$sub" == attach ]]; then
    mount_point=""
    shift
    while (($# > 0)); do
        case "$1" in
            -mountpoint)
                mount_point=$2
                shift 2
                ;;
            *)
                shift
                ;;
        esac
    done
    mkdir -p "$mount_point/Attune.app/Contents/MacOS"
    dmg_short=${FAKE_DMG_SHORT_VERSION:-0.0.9}
    dmg_build=${FAKE_DMG_BUILD_NUMBER:-42}
    dmg_full=${FAKE_DMG_FULL_VERSION:-$dmg_short}
    cat >"$mount_point/Attune.app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>com.g0nz.attune</string>
  <key>CFBundleShortVersionString</key>
  <string>${dmg_short}</string>
  <key>CFBundleVersion</key>
  <string>${dmg_build}</string>
  <key>AttuneVersion</key>
  <string>${dmg_full}</string>
</dict>
</plist>
PLIST
    touch "$mount_point/Attune.app/Contents/MacOS/attune-app"
elif [[ "$sub" == detach ]]; then
    for arg in "$@"; do
        if [[ -d "$arg/Attune.app" ]]; then
            rm -rf "$arg/Attune.app"
        fi
    done
fi
exit 0
EOF
cat >"$bin_dir/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$FAKE_GH_LOG"
case "${1:-}" in
    api)
        endpoint=${2:-}
        if [[ "$endpoint" == *"/git/ref/tags/"* ]]; then
            if [[ ! -f "$FAKE_GH_STATE/remote_sha" ]]; then
                exit 1
            fi
            sha=$(cat "$FAKE_GH_STATE/remote_sha")
            if [[ "$(cat "$FAKE_GH_STATE/annotated")" == 1 ]]; then
                echo "tag 1111111111111111111111111111111111111111"
            else
                echo "commit $sha"
            fi
        elif [[ "$endpoint" == *"/git/tags/"* ]]; then
            cat "$FAKE_GH_STATE/remote_sha"
        fi
        ;;
    release)
        sub=${2:-}
        shift 2
        case "$sub" in
            view)
                if [[ "$(cat "$FAKE_GH_STATE/exists")" != true ]]; then
                    exit 1
                fi
                if [[ "$*" == *"isDraft"* ]]; then
                    printf '%s\t%s\t%s\n' \
                        "$(cat "$FAKE_GH_STATE/is_draft")" \
                        "$(cat "$FAKE_GH_STATE/is_prerelease")" \
                        "https://github.com/example/attune/releases/tag/v0.0.9"
                else
                    for f in "$FAKE_GH_STATE/assets"/*; do
                        [[ -e "$f" ]] && basename "$f"
                    done
                fi
                ;;
            upload)
                # gh release upload <tag> <file> --repo <repo>
                file=$2
                cp "$file" "$FAKE_GH_STATE/assets/$(basename "$file")"
                if [[ -n "${FAKE_TAMPER_UPLOAD:-}" ]]; then
                    printf 'tampered\n' >>"$FAKE_GH_STATE/assets/$(basename "$file")"
                fi
                if [[ -n "${FAKE_REMOVE_ASSET_AFTER_UPLOAD:-}" ]]; then
                    rm -f "$FAKE_GH_STATE/assets/$FAKE_REMOVE_ASSET_AFTER_UPLOAD"
                fi
                if [[ -n "${FAKE_MOVE_TAG_AFTER_UPLOAD:-}" ]]; then
                    printf '%s\n' "$FAKE_MOVE_TAG_AFTER_UPLOAD" >"$FAKE_GH_STATE/remote_sha"
                fi
                ;;
            download)
                # gh release download <tag> --repo <repo> --pattern <name> --output <path>
                pattern=""
                out=""
                shift # tag
                while (($# > 0)); do
                    case "$1" in
                        --pattern) pattern=$2; shift 2 ;;
                        --output) out=$2; shift 2 ;;
                        *) shift ;;
                    esac
                done
                [[ -f "$FAKE_GH_STATE/assets/$pattern" ]] || exit 1
                cp "$FAKE_GH_STATE/assets/$pattern" "$out"
                ;;
            edit)
                if [[ "$*" == *"--draft=false"* ]]; then
                    printf 'false\n' >"$FAKE_GH_STATE/is_draft"
                fi
                ;;
        esac
        ;;
    run)
        cat "$FAKE_GH_STATE/run_number"
        ;;
esac
EOF
chmod +x "$bin_dir"/*

run_script() {
    PATH="$bin_dir:/usr/bin:/bin" \
    FAKE_GH_LOG="$gh_log" \
    FAKE_GH_STATE="$state_dir" \
    FAKE_PACKAGE_LOG="$pkg_log" \
    GH_REPO="example/attune" \
    "$repo_dir/scripts/release-macos-local" "$@"
}

expect_fail() {
    local expected=$1
    shift
    local output
    if output=$(run_script "$@" 2>&1); then
        echo "FAIL: expected failure containing '$expected', but succeeded: $output" >&2
        exit 1
    fi
    if ! grep -Fq -- "$expected" <<<"$output"; then
        echo "FAIL: expected '$expected', got: $output" >&2
        exit 1
    fi
    echo "PASS (refused as expected): $expected"
}

# 1. Wrong tag (does not exist locally).
reset_gh_state
expect_fail "local tag v0.0.8 does not exist" --dry-run v0.0.8

# 2. Tag version mismatch with Cargo.toml.
reset_gh_state
git -C "$repo_dir" tag --no-sign v0.0.10
expect_fail "tag v0.0.10 does not match Cargo.toml workspace version 0.0.9" --dry-run v0.0.10
git -C "$repo_dir" tag -d v0.0.10 >/dev/null

# 3. Dirty working tree.
reset_gh_state
printf 'dirty\n' >"$repo_dir/untracked.txt"
expect_fail "working tree is not clean" --dry-run v0.0.9
rm "$repo_dir/untracked.txt"

# 4. Missing draft release.
reset_gh_state
printf 'false\n' >"$state_dir/exists"
expect_fail "draft release v0.0.9 does not exist" --dry-run v0.0.9

# 5. Already published release.
reset_gh_state
printf 'false\n' >"$state_dir/is_draft"
expect_fail "is already published" --dry-run v0.0.9

# 6. Missing Linux/Windows assets.
reset_gh_state
rm "$state_dir/assets/attune-0.0.9-windows-x86_64.msi"
expect_fail "missing expected Linux/Windows assets" --dry-run v0.0.9

# 7. Remote GitHub tag points to a different commit.
reset_gh_state
printf '0000000000000000000000000000000000000000\n' >"$state_dir/remote_sha"
expect_fail "does not match local HEAD" --dry-run v0.0.9

# 8. Missing cmake gives clear error.
reset_gh_state
mkdir -p "$work/no-cmake-bin"
cp "$bin_dir/gh" "$bin_dir/rustup" "$bin_dir/security" "$bin_dir/codesign" "$bin_dir/hdiutil" "$bin_dir/lipo" "$work/no-cmake-bin/"
if output=$(PATH="$work/no-cmake-bin:/usr/bin:/bin" GH_REPO="example/attune" "$repo_dir/scripts/release-macos-local" --dry-run v0.0.9 2>&1); then
    echo "FAIL: expected missing cmake error" >&2
    exit 1
fi
grep -Fq "cmake is missing from PATH" <<<"$output" || { echo "FAIL: wrong cmake error: $output" >&2; exit 1; }
echo "PASS (refused as expected): cmake is missing from PATH"

# 9. Missing rustup gives clear error.
reset_gh_state
mkdir -p "$work/no-rustup-bin"
cp "$bin_dir/gh" "$bin_dir/cmake" "$bin_dir/security" "$bin_dir/codesign" "$bin_dir/hdiutil" "$bin_dir/lipo" "$work/no-rustup-bin/"
if output=$(CARGO_HOME="$work/empty-cargo" PATH="$work/no-rustup-bin:/usr/bin:/bin" GH_REPO="example/attune" "$repo_dir/scripts/release-macos-local" --dry-run v0.0.9 2>&1); then
    echo "FAIL: expected missing rustup error" >&2
    exit 1
fi
grep -Fq "rustup is missing from PATH" <<<"$output" || { echo "FAIL: wrong rustup error: $output" >&2; exit 1; }
echo "PASS (refused as expected): rustup is missing from PATH"

# 10. Dry-run verifies annotated tag and makes no upload/edit calls.
reset_gh_state
printf '1\n' >"$state_dir/annotated"
output=$(run_script --dry-run v0.0.9)
grep -Fq "Dry run — all preconditions passed" <<<"$output"
grep -Fq "Build number:     42 (release workflow run number)" <<<"$output"
if grep -Eq '^release (upload|edit) ' "$gh_log"; then
    echo "FAIL: --dry-run called upload or edit: $(cat "$gh_log")" >&2
    exit 1
fi
echo "PASS: --dry-run verified annotated tag and made no remote changes"

# 11 & 12. Inherited ATTUNE_SIGN_ONLY=1, ATTUNE_BUILD_ONLY=1, stray ATTUNE_*,
# and stale helper cache in working tree do NOT affect the release build.
reset_gh_state
output=$(
    ATTUNE_SIGN_ONLY=1 \
    ATTUNE_BUILD_ONLY=1 \
    ATTUNE_EXTRA_LEAK=poison \
    run_script --draft-only v0.0.9
)
grep -Fq "Stopped at draft (--draft-only)" <<<"$output"
pkg_line=$(cat "$pkg_log")
grep -Fq "sign_only=0 build_only=0 extra=unset" <<<"$pkg_line" || {
    echo "FAIL: inherited ATTUNE_* leaked into package-app.sh: $pkg_line" >&2
    exit 1
}
grep -Fq "stale_helper=no" <<<"$pkg_line" || {
    echo "FAIL: stale helper cache was visible in build checkout: $pkg_line" >&2
    exit 1
}
[[ "$(cat "$state_dir/is_draft")" == true ]] || { echo "FAIL: --draft-only cleared draft" >&2; exit 1; }
echo "PASS: inherited ATTUNE_SIGN_ONLY/BUILD_ONLY scrubbed and fresh checkout excluded stale helper cache"

# 16. Continue from --draft-only with --publish-draft (wrong sha256 fails, right sha256 publishes without rebuilding).
dmg_sha=$(shasum -a 256 "$state_dir/assets/attune-0.0.9-macos-$(uname -m).dmg" | awk '{print $1}')
: >"$pkg_log"
expect_fail "does not match --expect-sha256" --publish-draft --expect-sha256 "0000000000000000000000000000000000000000000000000000000000000000" v0.0.9
output=$(printf 'publish v0.0.9\n' | run_script --publish-draft --expect-sha256 "$dmg_sha" v0.0.9)
grep -Fq "Published release v0.0.9" <<<"$output"
[[ "$(cat "$state_dir/is_draft")" == false ]] || { echo "FAIL: --publish-draft did not publish" >&2; exit 1; }
[[ ! -s "$pkg_log" ]] || { echo "FAIL: --publish-draft unexpectedly invoked package-app.sh" >&2; exit 1; }
echo "PASS: --draft-only then --publish-draft verified sha256 and published without rebuilding"

# 17. Declined confirmation leaves draft with DMG, then --publish-draft continues and publishes.
reset_gh_state
if output=$(printf 'no\n' | run_script v0.0.9 2>&1); then
    echo "FAIL: declined confirmation should not publish" >&2
    exit 1
fi
grep -Fq 'Confirmation did not match "publish v0.0.9"' <<<"$output"
[[ "$(cat "$state_dir/is_draft")" == true ]] || { echo "FAIL: declined confirmation published" >&2; exit 1; }
: >"$pkg_log"
output=$(printf 'publish v0.0.9\n' | run_script --publish-draft v0.0.9)
grep -Fq "Published release v0.0.9" <<<"$output"
[[ "$(cat "$state_dir/is_draft")" == false ]] || { echo "FAIL: continuation after decline did not publish" >&2; exit 1; }
[[ ! -s "$pkg_log" ]] || { echo "FAIL: continuation rebuilt" >&2; exit 1; }
echo "PASS: declined confirmation left draft, then --publish-draft published without rebuilding"

# 13. Asset removed while confirmation prompt waits -> publish refused.
reset_gh_state
if output=$(printf 'publish v0.0.9\n' | FAKE_REMOVE_ASSET_AFTER_UPLOAD="attune-0.0.9-linux-x86_64.tar.gz" run_script v0.0.9 2>&1); then
    echo "FAIL: should have refused publish when Linux asset was removed mid-prompt" >&2
    exit 1
fi
grep -Fq "missing expected Linux/Windows assets" <<<"$output" || { echo "FAIL: wrong error: $output" >&2; exit 1; }
[[ "$(cat "$state_dir/is_draft")" == true ]] || { echo "FAIL: published despite missing asset" >&2; exit 1; }
echo "PASS: refused publish when Linux asset was removed while confirmation waited"

# 14. Tag moved on GitHub while confirmation prompt waits -> publish refused.
reset_gh_state
if output=$(printf 'publish v0.0.9\n' | FAKE_MOVE_TAG_AFTER_UPLOAD="deadbeefdeadbeefdeadbeefdeadbeefdeadbeef" run_script v0.0.9 2>&1); then
    echo "FAIL: should have refused publish when GitHub tag moved mid-prompt" >&2
    exit 1
fi
grep -Fq "does not match local HEAD" <<<"$output" || { echo "FAIL: wrong error: $output" >&2; exit 1; }
[[ "$(cat "$state_dir/is_draft")" == true ]] || { echo "FAIL: published despite moved tag" >&2; exit 1; }
echo "PASS: refused publish when GitHub tag moved while confirmation waited"

# 15. Uploaded DMG differs from verified local DMG -> publish refused.
reset_gh_state
if output=$(printf 'publish v0.0.9\n' | FAKE_TAMPER_UPLOAD=1 run_script v0.0.9 2>&1); then
    echo "FAIL: should have refused publish when uploaded DMG differed" >&2
    exit 1
fi
grep -Fq "differs from verified sha256" <<<"$output" || { echo "FAIL: wrong error: $output" >&2; exit 1; }
[[ "$(cat "$state_dir/is_draft")" == true ]] || { echo "FAIL: published despite tampered DMG" >&2; exit 1; }
echo "PASS: refused publish when uploaded DMG differed from verified local DMG"

# 18. --publish-draft works without rustup or cargo on PATH, parsing [workspace.package] version from Cargo.toml.
reset_gh_state
run_script --draft-only v0.0.9 >/dev/null
dmg_sha=$(shasum -a 256 "$state_dir/assets/attune-0.0.9-macos-$(uname -m).dmg" | awk '{print $1}')
mkdir -p "$work/no-rust-bin"
cp "$bin_dir/gh" "$bin_dir/security" "$bin_dir/codesign" "$bin_dir/hdiutil" "$bin_dir/lipo" "$work/no-rust-bin/"
output=$(
    printf 'publish v0.0.9\n' | \
    CARGO_HOME="$work/empty-cargo" \
    PATH="$work/no-rust-bin:/usr/bin:/bin" \
    FAKE_GH_LOG="$gh_log" \
    FAKE_GH_STATE="$state_dir" \
    FAKE_PACKAGE_LOG="$pkg_log" \
    GH_REPO="example/attune" \
    "$repo_dir/scripts/release-macos-local" --publish-draft --expect-sha256 "$dmg_sha" v0.0.9
)
grep -Fq "Published release v0.0.9" <<<"$output"
[[ "$(cat "$state_dir/is_draft")" == false ]] || { echo "FAIL: --publish-draft without rustup/cargo did not publish" >&2; exit 1; }
echo "PASS: --publish-draft parsed Cargo.toml without rustup or cargo on PATH and published"

# 19. Final tag refuses a draft marked as prerelease.
reset_gh_state
printf 'true\n' >"$state_dir/is_prerelease"
expect_fail "has isPrerelease=true, expected false" --dry-run v0.0.9

# 20. Prerelease tag (v0.0.10-rc.1): refuses non-prerelease draft, checks numeric
# CFBundleShortVersionString + full AttuneVersion, and publishes with
# --prerelease=true --latest=false.
cat >"$repo_dir/Cargo.toml" <<'EOF'
[workspace.package]
version = "0.0.10-rc.1"
EOF
printf '0.0.10-rc.1\n' >"$repo_dir/VERSION"
git -C "$repo_dir" add Cargo.toml VERSION
git -C "$repo_dir" commit -q -m "bump to 0.0.10-rc.1"
git -C "$repo_dir" tag --no-sign v0.0.10-rc.1
head_sha=$(git -C "$repo_dir" rev-parse HEAD)

reset_rc_state() {
    reset_gh_state
    rm -rf "$state_dir/assets"
    mkdir -p "$state_dir/assets"
    printf 'true\n' >"$state_dir/is_prerelease"
    printf 'linux-tar\n' >"$state_dir/assets/attune-0.0.10-rc.1-linux-x86_64.tar.gz"
    printf 'linux-sha\n' >"$state_dir/assets/attune-0.0.10-rc.1-linux-x86_64.tar.gz.sha256"
    printf 'win-msi\n' >"$state_dir/assets/attune-0.0.10-rc.1-windows-x86_64.msi"
    printf 'win-sha\n' >"$state_dir/assets/attune-0.0.10-rc.1-windows-x86_64.msi.sha256"
}

reset_rc_state
printf 'false\n' >"$state_dir/is_prerelease"
expect_fail "has isPrerelease=false, expected true" --dry-run v0.0.10-rc.1

reset_rc_state
if output=$(
    FAKE_DMG_SHORT_VERSION="0.0.10" \
    FAKE_DMG_FULL_VERSION="0.0.10" \
    run_script --draft-only v0.0.10-rc.1 2>&1
); then
    echo "FAIL: should have refused DMG with final AttuneVersion for rc tag" >&2
    exit 1
fi
grep -Fq "AttuneVersion is '0.0.10', expected '0.0.10-rc.1'" <<<"$output" || {
    echo "FAIL: wrong AttuneVersion mismatch error: $output" >&2
    exit 1
}
echo "PASS (refused as expected): rc tag refused DMG with final AttuneVersion"

reset_rc_state
output=$(
    printf 'publish v0.0.10-rc.1\n' | \
    FAKE_DMG_SHORT_VERSION="0.0.10" \
    FAKE_DMG_FULL_VERSION="0.0.10-rc.1" \
    run_script v0.0.10-rc.1
)
grep -Fq "Published release v0.0.10-rc.1" <<<"$output"
grep -Fq "release edit v0.0.10-rc.1 --repo example/attune --draft=false --prerelease=true --latest=false" "$gh_log" || {
    echo "FAIL: rc publish did not pass --prerelease=true --latest=false: $(cat "$gh_log")" >&2
    exit 1
}
echo "PASS: rc tag verified numeric short version + full AttuneVersion and published as prerelease, never latest"

echo "All release-macos-local self-tests passed."
