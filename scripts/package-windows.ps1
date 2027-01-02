<#
.SYNOPSIS
Builds and packages the Windows x86_64 MSI installer and its SHA-256 checksum,
and prints the MSI path:

  scripts\package-windows.ps1  ->  dist\attune-<version>-windows-x86_64.msi
                                   dist\attune-<version>-windows-x86_64.msi.sha256

Requires WiX v5 CLI (`wix` on PATH; install with `dotnet tool install --global wix`).
ATTUNE_RELEASES_REPO is intentionally unset during the build so the Windows
binary never runs the macOS-only DMG update check.
#>
$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$manifest = Join-Path $root "Cargo.toml"

$pkgid = (& cargo.exe pkgid --locked --manifest-path $manifest -p attune-app).Trim()
if ($LASTEXITCODE -ne 0 -or -not $pkgid) {
    throw "Could not read attune-app's version from Cargo.toml"
}
$version = ($pkgid -split '[#@]')[-1]
if (-not $version) {
    throw "Could not parse version from pkgid: $pkgid"
}
# Windows Installer Package/@Version accepts numeric dot-separated components
# only, so strip any prerelease or build suffix (such as -rc.1) for WiX while
# keeping the full version in the output filename. app/windows/Attune.wxs sets
# AllowSameVersionUpgrades="yes" so upgrading from a prerelease (0.0.13-rc.1)
# to a newer candidate or the final release (0.0.13) replaces the existing
# installation instead of installing side-by-side.
$msiVersion = ($version -split '[-+]')[0]
if ($msiVersion -notmatch '^\d+\.\d+\.\d+(\.\d+)?$') {
    throw "Could not derive numeric MSI version from Cargo version: $version"
}

# Never stamp an update repository into the Windows binary: the in-app updater
# only handles macOS DMG releases.
Remove-Item Env:ATTUNE_RELEASES_REPO -ErrorAction SilentlyContinue

$targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root "target" }
& cargo.exe build --locked --profile release -p attune-app --bin attune-app --manifest-path $manifest | Out-Host
if ($LASTEXITCODE -ne 0) {
    throw "cargo build for attune-app failed (exit code $LASTEXITCODE)"
}

$work = Join-Path ([System.IO.Path]::GetTempPath()) ("attune-package-windows-" + [System.Guid]::NewGuid().ToString("N").Substring(0, 8))
$stage = Join-Path $work "stage"
New-Item -ItemType Directory -Force -Path (Join-Path $stage "bin"), (Join-Path $stage "Helpers\llama") | Out-Null

try {
    Copy-Item -Force (Join-Path $targetRoot "release\attune-app.exe") (Join-Path $stage "bin\attune-app.exe")

    & (Join-Path $PSScriptRoot "bundle-llama-server.ps1") `
        -Destination (Join-Path $stage "Helpers\llama") `
        -Licence (Join-Path $stage "llama.cpp-LICENSE") | Out-Host

    $licenseSrc = Join-Path $root "LICENSE"
    if (-not (Test-Path -Path $licenseSrc -PathType Leaf) -or (Get-Item $licenseSrc).Length -eq 0) {
        throw "LICENSE is missing or empty: $licenseSrc"
    }
    Copy-Item -Force $licenseSrc (Join-Path $stage "LICENSE")

    $noticesSrc = Join-Path $root "THIRD_PARTY_NOTICES.md"
    if (-not (Test-Path -Path $noticesSrc -PathType Leaf) -or (Get-Item $noticesSrc).Length -eq 0) {
        throw "THIRD_PARTY_NOTICES.md is missing or empty: $noticesSrc"
    }
    Copy-Item -Force $noticesSrc (Join-Path $stage "THIRD_PARTY_NOTICES.md")

    $dist = Join-Path $root "dist"
    New-Item -ItemType Directory -Force -Path $dist | Out-Null
    $msiName = "attune-$version-windows-x86_64.msi"
    $msiPath = Join-Path $dist $msiName
    $checksumPath = "$msiPath.sha256"

    Remove-Item -Force -ErrorAction SilentlyContinue $msiPath, $checksumPath

    & wix.exe build (Join-Path $root "app\windows\Attune.wxs") `
        -arch x64 `
        -d "Version=$msiVersion" `
        -d "StageDir=$stage" `
        -o $msiPath | Out-Host
    if ($LASTEXITCODE -ne 0) {
        throw "wix build failed (exit code $LASTEXITCODE)"
    }

    $hash = (Get-FileHash -Algorithm SHA256 -Path $msiPath).Hash.ToLowerInvariant()
    "$hash  $msiName" | Out-File -FilePath $checksumPath -Encoding ascii -NoNewline

    Write-Output $msiPath
} finally {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $work
}
