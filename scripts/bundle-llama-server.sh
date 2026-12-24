#!/usr/bin/env bash
# Builds llama.cpp's llama-server from a pinned commit with Attune's patches in
# vendor/patches/llama.cpp/ and puts the executable and the libraries it loads
# into the first directory given (Contents/Helpers/llama in the app) and its
# licence at the second path. The source tarball is downloaded once into
# target/llama-server and checked against its SHA-256 before anything is
# unpacked; the build is cached per commit and patch hash. Signing is the
# caller's job (scripts/build-app.sh).
#
#   scripts/bundle-llama-server.sh <destination directory> <licence path>
#
# Bundled for macOS on Apple silicon (Metal) and Linux on x86_64 (Vulkan); on
# other platforms the app has no bundled server and finds one via
# ATTUNE_LLAMA_SERVER or PATH.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
destination=${1:?usage: bundle-llama-server.sh <destination directory> <licence path>}
licence=${2:?usage: bundle-llama-server.sh <destination directory> <licence path>}

build=b13695
commit=e4b54f391e206bd8c6527ee0d01ef16bf499b503
tarball=llama-$build-src.tar.gz
url=https://github.com/ggml-org/llama.cpp/archive/$commit.tar.gz
sha256=5f859bad6411a46f1d0e1e8f9a0b01ef475b502318f7dd87b14356637cbccfc5
patch_dir="$root/vendor/patches/llama.cpp"

# Debian 12's libvulkan-dev ships 1.3.239 headers, which predate
# VK_EXT_layer_settings (1.3.268) used by ggml-vulkan.cpp; header-only
# Vulkan-Headers v1.3.275 compiles against Debian 12's libvulkan1 without
# patching llama.cpp.
vk_headers_version=1.3.275
vk_headers_commit=217e93c664ec6704ec2d8c36fa116c1a4a1e2d40
vk_headers_tarball=Vulkan-Headers-$vk_headers_version.tar.gz
vk_headers_url=https://github.com/KhronosGroup/Vulkan-Headers/archive/$vk_headers_commit.tar.gz
vk_headers_sha256=44650ba0438084df8c90f9601c73fb0e7a746ba187292d65d3ecf7f642c6112a

platform="$(uname -s)-$(uname -m)"
case "$platform" in
    Darwin-arm64 | Linux-x86_64) ;;
    *)
        echo "llama.cpp $build is bundled for macOS arm64 and Linux x86_64 only (got $platform)" >&2
        exit 1
        ;;
esac

cache="${CARGO_TARGET_DIR:-$root/target}/llama-server"
mkdir -p "$cache"
checksum() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}
checksum_stdin() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum | awk '{print $1}'
    else
        shasum -a 256 | awk '{print $1}'
    fi
}
if [[ ! -f "$cache/$tarball" || "$(checksum "$cache/$tarball")" != "$sha256" ]]; then
    curl -fsSL -o "$cache/$tarball.download" "$url"
    [[ "$(checksum "$cache/$tarball.download")" == "$sha256" ]] || {
        echo "$tarball does not match the pinned SHA-256; refusing to bundle it" >&2
        rm -f "$cache/$tarball.download"
        exit 1
    }
    mv "$cache/$tarball.download" "$cache/$tarball"
fi

patches=()
if [[ -d "$patch_dir" ]]; then
    while IFS= read -r p; do
        patches+=("$p")
    done < <(find "$patch_dir" -maxdepth 1 -name '*.patch' -type f | LC_ALL=C sort)
fi
patch_hash=$(
    if ((${#patches[@]})); then
        cat "${patches[@]}" | checksum_stdin | awk '{print substr($1, 1, 12)}'
    else
        echo "unpatched"
    fi
)

src="$cache/src-$build-$patch_hash"
build_dir="$cache/build-$build-$patch_hash-$platform"
bin_dir="$build_dir/bin"
if [[ ! -x "$bin_dir/llama-server" ]]; then
    rm -rf "$build_dir"
    if [[ ! -f "$src/CMakeLists.txt" ]]; then
        rm -rf "$src"
        mkdir -p "$src"
        tar -xzf "$cache/$tarball" --strip-components=1 -C "$src"
        for p in ${patches[@]+"${patches[@]}"}; do
            patch -d "$src" -p1 <"$p" >&2
        done
    fi
    if [[ "$platform" == Darwin-arm64 ]]; then
        cc=$(xcrun --find clang)
        cxx=$(xcrun --find clang++)
        ncpu=$(sysctl -n hw.ncpu)
        jobs=$(( (ncpu + 1) / 2 ))
        (( jobs >= 1 )) || jobs=1
        cmake -S "$src" -B "$build_dir" \
            -DCMAKE_BUILD_TYPE=Release \
            -DCMAKE_C_COMPILER="$cc" \
            -DCMAKE_CXX_COMPILER="$cxx" \
            -DCMAKE_OSX_ARCHITECTURES=arm64 \
            -DCMAKE_OSX_DEPLOYMENT_TARGET=15.0 \
            -DCMAKE_MACOSX_RPATH=ON \
            -DCMAKE_INSTALL_RPATH=@loader_path \
            -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON \
            -DBUILD_SHARED_LIBS=ON \
            -DGGML_METAL=ON \
            -DGGML_METAL_EMBED_LIBRARY=ON \
            -DGGML_NATIVE=OFF \
            -DLLAMA_OPENSSL=OFF \
            -DLLAMA_BUILD_TESTS=OFF \
            -DLLAMA_BUILD_EXAMPLES=OFF \
            -DLLAMA_BUILD_TOOLS=ON \
            -DLLAMA_BUILD_SERVER=ON \
            -DLLAMA_BUILD_APP=OFF \
            -DLLAMA_BUILD_UI=OFF \
            -DLLAMA_USE_PREBUILT_UI=OFF >&2
    else
        if [[ ! -f "$cache/$vk_headers_tarball" || "$(checksum "$cache/$vk_headers_tarball")" != "$vk_headers_sha256" ]]; then
            curl -fsSL -o "$cache/$vk_headers_tarball.download" "$vk_headers_url"
            [[ "$(checksum "$cache/$vk_headers_tarball.download")" == "$vk_headers_sha256" ]] || {
                echo "$vk_headers_tarball does not match the pinned SHA-256; refusing to use it" >&2
                rm -f "$cache/$vk_headers_tarball.download"
                exit 1
            }
            mv "$cache/$vk_headers_tarball.download" "$cache/$vk_headers_tarball"
        fi
        vk_headers="$cache/vulkan-headers-$vk_headers_version"
        if [[ ! -f "$vk_headers/include/vulkan/vulkan.hpp" ]]; then
            rm -rf "$vk_headers"
            mkdir -p "$vk_headers"
            tar -xzf "$cache/$vk_headers_tarball" --strip-components=1 -C "$vk_headers"
        fi
        ncpu=$(nproc)
        jobs=$(( (ncpu + 1) / 2 ))
        (( jobs >= 1 )) || jobs=1
        cmake -S "$src" -B "$build_dir" \
            -DCMAKE_BUILD_TYPE=Release \
            -DCMAKE_INSTALL_RPATH='$ORIGIN' \
            -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON \
            -DBUILD_SHARED_LIBS=ON \
            -DGGML_VULKAN=ON \
            -DVulkan_INCLUDE_DIR="$vk_headers/include" \
            -DGGML_NATIVE=OFF \
            -DLLAMA_OPENSSL=OFF \
            -DLLAMA_BUILD_TESTS=OFF \
            -DLLAMA_BUILD_EXAMPLES=OFF \
            -DLLAMA_BUILD_TOOLS=ON \
            -DLLAMA_BUILD_SERVER=ON \
            -DLLAMA_BUILD_APP=OFF \
            -DLLAMA_BUILD_UI=OFF \
            -DLLAMA_USE_PREBUILT_UI=OFF >&2
    fi
    cmake --build "$build_dir" --target llama-server -j "$jobs" >&2
fi

# llama-server loads its own shared libraries relative to itself
# (@rpath = @loader_path on macOS; RUNPATH = $ORIGIN on Linux). Copy each
# dependency built beside llama-server under the name it asks for, and follow
# transitive dependencies until nothing new turns up. Only code may sit in
# Helpers on macOS: codesign refuses the app when a plain file does.
rm -rf "$destination"
mkdir -p "$destination" "$(dirname "$licence")"
cp "$bin_dir/llama-server" "$destination/"
cp "$src/LICENSE" "$licence"
queue=(llama-server)
while ((${#queue[@]})); do
    file=${queue[0]}
    queue=("${queue[@]:1}")
    if [[ "$platform" == Darwin-arm64 ]]; then
        for dependency in $(otool -L "$destination/$file" | awk '/@rpath\//{sub("@rpath/", "", $1); print $1}'); do
            [[ -e "$destination/$dependency" ]] && continue
            cp -L "$bin_dir/$dependency" "$destination/$dependency"
            queue+=("$dependency")
        done
    else
        while IFS= read -r dependency; do
            [[ -n "$dependency" ]] || continue
            [[ -e "$bin_dir/$dependency" ]] || continue
            [[ -e "$destination/$dependency" ]] && continue
            cp -L "$bin_dir/$dependency" "$destination/$dependency"
            queue+=("$dependency")
        done < <(readelf -d "$destination/$file" | sed -n 's/.*(NEEDED).*Shared library: \[\([^]]*\)\].*/\1/p')
    fi
done
echo "$destination"
