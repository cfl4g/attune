<#
.SYNOPSIS
Builds llama.cpp's llama-server.exe from the pinned commit with Attune's
patches in vendor/patches/llama.cpp/ and copies the executable and its DLLs
into Destination and its LICENSE file to Licence.

.EXAMPLE
.\scripts\bundle-llama-server.ps1 -Destination dist\stage\Helpers\llama -Licence dist\stage\llama.cpp-LICENSE
#>
param(
    [Parameter(Mandatory = $true)]
    [string]$Destination,
    [Parameter(Mandatory = $true)]
    [string]$Licence
)

$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$build = "b13695"
$commit = "e4b54f391e206bd8c6527ee0d01ef16bf499b503"
$tarball = "llama-$build-src.tar.gz"
$url = "https://github.com/ggml-org/llama.cpp/archive/$commit.tar.gz"
$expectedSha256 = "5f859bad6411a46f1d0e1e8f9a0b01ef475b502318f7dd87b14356637cbccfc5"
$patchDir = Join-Path $root "vendor\patches\llama.cpp"

$targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root "target" }
$cache = Join-Path $targetRoot "llama-server"
New-Item -ItemType Directory -Force -Path $cache | Out-Null

function Get-FileSha256([string]$Path) {
    (Get-FileHash -Algorithm SHA256 -Path $Path).Hash.ToLowerInvariant()
}

$tarballPath = Join-Path $cache $tarball
if (-not (Test-Path $tarballPath) -or (Get-FileSha256 $tarballPath) -ne $expectedSha256) {
    $downloadPath = "$tarballPath.download"
    & curl.exe -fsSL -o $downloadPath $url
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to download $url"
    }
    if ((Get-FileSha256 $downloadPath) -ne $expectedSha256) {
        Remove-Item -Force -ErrorAction SilentlyContinue $downloadPath
        throw "$tarball does not match the pinned SHA-256; refusing to bundle it"
    }
    Move-Item -Force $downloadPath $tarballPath
}

$patches = @()
if (Test-Path $patchDir) {
    $patches = Get-ChildItem -Path $patchDir -Filter "*.patch" -File | Sort-Object Name
}

if ($patches.Count -gt 0) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $ms = New-Object System.IO.MemoryStream
        foreach ($p in $patches) {
            $bytes = [System.IO.File]::ReadAllBytes($p.FullName)
            $ms.Write($bytes, 0, $bytes.Length)
        }
        $hashBytes = $sha.ComputeHash($ms.ToArray())
        $patchHash = ([System.BitConverter]::ToString($hashBytes).Replace("-", "").ToLowerInvariant()).Substring(0, 12)
    } finally {
        $sha.Dispose()
    }
} else {
    $patchHash = "unpatched"
}

$src = Join-Path $cache "src-$build-$patchHash"
$buildDir = Join-Path $cache "build-$build-$patchHash-windows-x86_64"
$binDir = Join-Path $buildDir "bin\Release"
$serverExe = Join-Path $binDir "llama-server.exe"

if (-not (Test-Path $serverExe)) {
    if (Test-Path $buildDir) {
        Remove-Item -Recurse -Force $buildDir
    }
    if (-not (Test-Path (Join-Path $src "CMakeLists.txt"))) {
        if (Test-Path $src) {
            Remove-Item -Recurse -Force $src
        }
        New-Item -ItemType Directory -Force -Path $src | Out-Null
        & tar.exe -xzf $tarballPath --strip-components=1 -C $src
        if ($LASTEXITCODE -ne 0) {
            throw "Failed to extract $tarballPath"
        }
        foreach ($p in $patches) {
            & git.exe -C $src apply --whitespace=nowarn $p.FullName
            if ($LASTEXITCODE -ne 0) {
                throw "Failed to apply patch $($p.Name)"
            }
        }
    }

    $cmakeArgs = @(
        "-S", $src,
        "-B", $buildDir,
        "-A", "x64",
        "-DBUILD_SHARED_LIBS=ON",
        "-DGGML_NATIVE=OFF",
        "-DLLAMA_OPENSSL=OFF",
        "-DLLAMA_BUILD_TESTS=OFF",
        "-DLLAMA_BUILD_EXAMPLES=OFF",
        "-DLLAMA_BUILD_TOOLS=ON",
        "-DLLAMA_BUILD_SERVER=ON",
        "-DLLAMA_BUILD_APP=OFF",
        "-DLLAMA_BUILD_UI=OFF",
        "-DLLAMA_USE_PREBUILT_UI=OFF"
    )
    if ($env:VULKAN_SDK) {
        $cmakeArgs += "-DGGML_VULKAN=ON"
    }

    & cmake.exe @cmakeArgs
    if ($LASTEXITCODE -ne 0) {
        throw "CMake configure for llama-server failed"
    }

    $jobs = [Math]::Max(1, [Math]::Floor([Environment]::ProcessorCount / 2))
    & cmake.exe --build $buildDir --config Release --target llama-server --parallel $jobs
    if ($LASTEXITCODE -ne 0) {
        throw "CMake build for llama-server failed"
    }
}

if (Test-Path $Destination) {
    Remove-Item -Recurse -Force $Destination
}
New-Item -ItemType Directory -Force -Path $Destination | Out-Null
$licenceDir = Split-Path -Parent $Licence
if ($licenceDir) {
    New-Item -ItemType Directory -Force -Path $licenceDir | Out-Null
}

Copy-Item -Force $serverExe $Destination
Get-ChildItem -Path $binDir -Filter "*.dll" -File | ForEach-Object {
    Copy-Item -Force $_.FullName $Destination
}
Copy-Item -Force (Join-Path $src "LICENSE") $Licence

Write-Output $Destination
