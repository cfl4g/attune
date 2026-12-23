#!/usr/bin/env bash
# Self-test for scripts/release-macos-local using a temporary git repository,
# a fake `gh` CLI, and fake build/signing tools. Touches no remote repository,
# keychain, or real release.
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

# Create a minimal fake repository layout with copies of the real scripts under
# test and stubbed package-app.sh / validate-app.sh so tests run in seconds.
repo_dir="$work/repo"
mkdir -p "$repo_dir/scripts" "$repo_dir/target/app/Attune.app"
cp "$root/scripts/release-macos-local" "$repo_dir/scripts/release-macos-local"
chmod +x "$repo_dir/scripts/release-macos-local"

cat >"$repo_dir/scripts/app-identity.sh" <<'EOF'
ATTUNE_APP_NAME="Attune"
ATTUNE_BUNDLE_ID="com.g0nz.attune"
ATTUNE_EXECUTABLE="attune-app"
ATTUNE_RELEASES_REPO="${ATTUNE_RELEASES_REPO:-}"
attune_build_environment() { :; }
attune_version() { cat "$1/VERSION"; }
EOF

cat >"$repo_dir/scripts/package-app.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
version=$(cat "$root/VERSION")
mkdir -p "$root/dist"
dmg="$root/dist/attune-${version}-macos-$(uname -m).dmg"
printf 'fake-dmg-identity=%s-repo=%s-build=%s\n' \
    "${ATTUNE_CODESIGN_IDENTITY:-}" "${ATTUNE_RELEASES_REPO:-}" "${ATTUNE_BUILD_NUMBER:-}" >"$dmg"
echo "$dmg"
EOF
chmod +x "$repo_dir/scripts/package-app.sh"

cat >"$repo_dir/scripts/validate-app.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "$1"
EOF
chmod +x "$repo_dir/scripts/validate-app.sh"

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

# Fake CLI tools (gh, security, codesign, rustup, cmake) in a dedicated bin dir.
bin_dir="$work/bin"
mkdir -p "$bin_dir"
gh_log="$work/gh.log"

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
            if [[ "${FAKE_MISSING_REMOTE_TAG:-0}" == 1 ]]; then
                exit 1
            fi
            if [[ "${FAKE_ANNOTATED_TAG:-0}" == 1 ]]; then
                echo "tag 1111111111111111111111111111111111111111"
            else
                echo "commit ${FAKE_REMOTE_SHA}"
            fi
        elif [[ "$endpoint" == *"/git/tags/"* ]]; then
            echo "${FAKE_REMOTE_SHA}"
        fi
        ;;
    release)
        sub=${2:-}
        case "$sub" in
            view)
                if [[ "${FAKE_MISSING_DRAFT:-0}" == 1 ]]; then
                    exit 1
                fi
                if [[ "$*" == *"isDraft"* ]]; then
                    printf '%s\t%s\t%s\n' \
                        "${FAKE_IS_DRAFT:-true}" \
                        "${FAKE_IS_PRERELEASE:-false}" \
                        "https://github.com/example/attune/releases/tag/v0.0.9"
                else
                    printf '%s' "${FAKE_ASSETS:-}"
                fi
                ;;
            upload | edit)
                exit 0
                ;;
        esac
        ;;
    run)
        echo "${FAKE_RUN_NUMBER:-42}"
        ;;
esac
EOF
chmod +x "$bin_dir"/*

default_assets=$'attune-0.0.9-linux-x86_64.tar.gz\nattune-0.0.9-linux-x86_64.tar.gz.sha256\nattune-0.0.9-windows-x86_64.msi\nattune-0.0.9-windows-x86_64.msi.sha256\n'

run_script() {
    PATH="$bin_dir:/usr/bin:/bin" \
    FAKE_GH_LOG="$gh_log" \
    FAKE_REMOTE_SHA="${FAKE_REMOTE_SHA:-$head_sha}" \
    FAKE_IS_DRAFT="${FAKE_IS_DRAFT:-true}" \
    FAKE_ASSETS="${FAKE_ASSETS-$default_assets}" \
    FAKE_MISSING_DRAFT="${FAKE_MISSING_DRAFT:-0}" \
    FAKE_MISSING_REMOTE_TAG="${FAKE_MISSING_REMOTE_TAG:-0}" \
    FAKE_ANNOTATED_TAG="${FAKE_ANNOTATED_TAG:-0}" \
    FAKE_NO_IDENTITY="${FAKE_NO_IDENTITY:-0}" \
    FAKE_RUN_NUMBER="${FAKE_RUN_NUMBER:-42}" \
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
expect_fail "local tag v0.0.8 does not exist" --dry-run v0.0.8

# 2. Tag version mismatch with Cargo.toml.
git -C "$repo_dir" tag --no-sign v0.0.10
expect_fail "tag v0.0.10 does not match Cargo.toml workspace version 0.0.9" --dry-run v0.0.10
git -C "$repo_dir" tag -d v0.0.10 >/dev/null

# 3. Dirty working tree.
printf 'dirty\n' >"$repo_dir/untracked.txt"
expect_fail "working tree is not clean" --dry-run v0.0.9
rm "$repo_dir/untracked.txt"

# 4. Missing draft release.
FAKE_MISSING_DRAFT=1 expect_fail "draft release v0.0.9 does not exist" --dry-run v0.0.9

# 5. Already published release.
FAKE_IS_DRAFT=false expect_fail "is already published" --dry-run v0.0.9

# 6. Missing Linux/Windows assets.
FAKE_ASSETS=$'attune-0.0.9-linux-x86_64.tar.gz\n' \
    expect_fail "missing expected Linux/Windows assets" --dry-run v0.0.9

# 7. Remote GitHub tag points to a different commit.
FAKE_REMOTE_SHA="0000000000000000000000000000000000000000" \
    expect_fail "does not match local HEAD" --dry-run v0.0.9

# 8. Missing cmake gives clear error.
mkdir -p "$work/no-cmake-bin"
cp "$bin_dir/gh" "$bin_dir/rustup" "$bin_dir/security" "$bin_dir/codesign" "$work/no-cmake-bin/"
if output=$(PATH="$work/no-cmake-bin:/usr/bin:/bin" GH_REPO="example/attune" "$repo_dir/scripts/release-macos-local" --dry-run v0.0.9 2>&1); then
    echo "FAIL: expected missing cmake error" >&2
    exit 1
fi
grep -Fq "cmake is missing from PATH" <<<"$output" || { echo "FAIL: wrong cmake error: $output" >&2; exit 1; }
echo "PASS (refused as expected): cmake is missing from PATH"

# 8b. Missing rustup gives clear error.
mkdir -p "$work/no-rustup-bin"
cp "$bin_dir/gh" "$bin_dir/cmake" "$bin_dir/security" "$bin_dir/codesign" "$work/no-rustup-bin/"
if output=$(CARGO_HOME="$work/empty-cargo" PATH="$work/no-rustup-bin:/usr/bin:/bin" GH_REPO="example/attune" "$repo_dir/scripts/release-macos-local" --dry-run v0.0.9 2>&1); then
    echo "FAIL: expected missing rustup error" >&2
    exit 1
fi
grep -Fq "rustup is missing from PATH" <<<"$output" || { echo "FAIL: wrong rustup error: $output" >&2; exit 1; }
echo "PASS (refused as expected): rustup is missing from PATH"

# 9. Dry-run succeeds, resolves annotated tag, and makes no upload/edit calls.
: >"$gh_log"
output=$(FAKE_ANNOTATED_TAG=1 run_script --dry-run v0.0.9)
grep -Fq "Dry run — all preconditions passed" <<<"$output"
grep -Fq "Build number:     42 (release workflow run number)" <<<"$output"
if grep -Eq '^release (upload|edit) ' "$gh_log"; then
    echo "FAIL: --dry-run called upload or edit: $(cat "$gh_log")" >&2
    exit 1
fi
echo "PASS: --dry-run verified annotated tag and made no remote changes"

# 10. --draft-only builds, uploads DMG, and does NOT publish.
: >"$gh_log"
output=$(run_script --draft-only v0.0.9)
grep -Fq "Stopped at draft (--draft-only)" <<<"$output"
grep -Eq "^release upload v0\.0\.9 .*attune-0\.0\.9-macos-$(uname -m)\.dmg --repo example/attune$" "$gh_log"
if grep -Eq '^release edit ' "$gh_log"; then
    echo "FAIL: --draft-only called release edit" >&2
    exit 1
fi
# Verify build stamped identity, update repo, and workflow run build number.
dmg_content=$(cat "$repo_dir/dist/attune-0.0.9-macos-$(uname -m).dmg")
[[ "$dmg_content" == "fake-dmg-identity=Attune Release Signing-repo=example/attune-build=42" ]] || {
    echo "FAIL: unexpected DMG build metadata: $dmg_content" >&2
    exit 1
}
echo "PASS: --draft-only uploaded DMG with expected metadata and did not publish"

# 11. Wrong typed confirmation aborts publish (leaves draft).
: >"$gh_log"
if output=$(printf 'yes\n' | run_script v0.0.9 2>&1); then
    echo "FAIL: wrong confirmation should not publish" >&2
    exit 1
fi
grep -Fq 'Confirmation did not match "publish v0.0.9"' <<<"$output"
if grep -Eq '^release edit ' "$gh_log"; then
    echo "FAIL: wrong confirmation called release edit" >&2
    exit 1
fi
echo "PASS: wrong confirmation aborted publish and left release as draft"

# 12. Exact typed confirmation publishes the draft release.
: >"$gh_log"
output=$(printf 'publish v0.0.9\n' | run_script v0.0.9)
grep -Fq "Published release v0.0.9" <<<"$output"
grep -Eq '^release edit v0\.0\.9 --repo example/attune --draft=false$' "$gh_log"
echo "PASS: exact confirmation published the release"

echo "All release-macos-local self-tests passed."
