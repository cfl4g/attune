# Sourced by the app scripts: who the app bundle is, in one place.
#
# macOS keys the app's privacy grants, preferences domain and Application
# Support folder (crates/attune-app/src/macos.rs, `support_dir`) to the
# bundle identifier.

ATTUNE_APP_NAME="Attune"
ATTUNE_BUNDLE_ID="com.g0nz.attune"
ATTUNE_EXECUTABLE="attune-app"
# The GitHub repository (owner/name) whose releases the app offers as
# updates (crates/attune-app/src/updates.rs), stamped into the build. Empty,
# the default until releases have a home: the app never checks. Set
# ATTUNE_RELEASES_REPO in the environment to name one.
ATTUNE_RELEASES_REPO="${ATTUNE_RELEASES_REPO:-}"

# The app's version, from attune-app's Cargo.toml (the workspace version).
attune_version() {
    local pkgid
    pkgid=$(cargo pkgid --locked --manifest-path "$1/Cargo.toml" -p attune-app)
    printf '%s\n' "${pkgid##*[#@]}"
}

# Strictly numeric MAJOR.MINOR.PATCH for macOS CFBundleShortVersionString
# (strips any prerelease or build suffix such as -rc.1).
attune_short_version() {
    local version=$1 short
    short=${version%%[-+]*}
    if [[ ! "$short" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
        echo "Could not derive numeric short version from '$version'" >&2
        return 1
    fi
    printf '%s\n' "$short"
}

# CFBundleVersion: ATTUNE_BUILD_NUMBER, else the commit count, so a rebuild
# of the same commit gets the same number. Apple requires one to three
# dot-separated integers.
attune_build_number() {
    local num
    if [[ -n "${ATTUNE_BUILD_NUMBER:-}" ]]; then
        num=$ATTUNE_BUILD_NUMBER
    else
        num=$(git -C "$1" rev-list --count HEAD)
    fi
    if [[ ! "$num" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]]; then
        echo "CFBundleVersion must be 1 to 3 dot-separated integers, got '$num'" >&2
        return 1
    fi
    printf '%s\n' "$num"
}

# Builds with rustup's toolchain (the one rust-toolchain.toml pins) and
# Apple's compiler, linker and SDK, whatever the caller's shell puts first.
# A Nix or Homebrew shell links its own libraries into the app through its
# compiler wrappers and variables (NIX_LDFLAGS, NIX_CFLAGS_COMPILE,
# LIBRARY_PATH, SDKROOT, ...): such an app runs on no other Mac, and under
# the hardened runtime not even on this one, since dyld refuses a library
# signed by another team. So the environment keeps only the variables named
# here; PATH puts the toolchain and the system's directories first, and
# keeps the caller's after them for tools macOS lacks, such as cmake.
# scripts/validate-app.sh then refuses any library from outside the system
# and the bundle.
attune_build_environment() {
    # Its locals have names no caller exports: unset would remove a local that
    # shadows an exported variable, not the variable.
    local attune_root=$1 attune_path=$PATH attune_rustup attune_variable attune_cargo
    attune_rustup=$(command -v rustup || true)
    [[ -n "$attune_rustup" ]] || attune_rustup="${CARGO_HOME:-$HOME/.cargo}/bin/rustup"
    if [[ ! -x "$attune_rustup" ]]; then
        echo "rustup is missing; install it from https://rustup.rs. The app is built" >&2
        echo "with the Rust toolchain rust-toolchain.toml pins, not the shell's." >&2
        return 1
    fi
    for attune_variable in $(compgen -e); do
        case "$attune_variable" in
            HOME | USER | LOGNAME | TMPDIR | TERM | LANG | LC_* | CARGO_HOME | RUSTUP_HOME | ATTUNE_*) ;;
            # A dev bundle reuses the tests' debug build; keeping CI's dev
            # profile and incremental settings avoids invalidating every
            # crate's fingerprint while leaving release builds untouched.
            CARGO_PROFILE_DEV_DEBUG | CARGO_INCREMENTAL)
                [[ "${ATTUNE_BUILD_PROFILE:-release}" == dev ]] || unset "$attune_variable" 2>/dev/null || true
                ;;
            *) unset "$attune_variable" 2>/dev/null || true ;;
        esac
    done
    export PATH="/usr/bin:/bin:/usr/sbin:/sbin"
    if ! xcrun --find clang >/dev/null 2>&1 || ! xcrun --show-sdk-path >/dev/null 2>&1; then
        echo "Apple's compilers are missing; install them with: xcode-select --install" >&2
        return 1
    fi
    # The pinned toolchain, installed on first use as cargo's own proxy would.
    if ! attune_cargo=$(cd "$attune_root" && "$attune_rustup" which cargo 2>/dev/null); then
        (cd "$attune_root" && "$attune_rustup" toolchain install >&2)
        attune_cargo=$(cd "$attune_root" && "$attune_rustup" which cargo)
    fi
    export PATH="$(dirname "$attune_cargo"):$PATH:$attune_path"
    # As rustup's proxy would: the toolchain's tools (rust-objcopy, which
    # strips a release build) find its libLLVM.dylib there.
    export DYLD_FALLBACK_LIBRARY_PATH="$(dirname "$(dirname "$attune_cargo")")/lib"
}

# The signing identity: ATTUNE_CODESIGN_IDENTITY (a keychain identity, e.g.
# "Developer ID Application: Name (TEAMID)"), else "-", ad-hoc, which needs
# no certificate and no secret.
attune_identity() {
    printf '%s\n' "${ATTUNE_CODESIGN_IDENTITY:--}"
}
