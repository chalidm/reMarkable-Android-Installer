# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Chalid Raqami
param(
    [switch]$Test,
    [string]$BuildConfig = $env:RM_INSTALLER_BUILD_CONFIG
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$Workspace = Split-Path -Parent $PSScriptRoot
$TauriRoot = Join-Path $Workspace "src-tauri"
$ReleaseCatalogUrl = $null
$DistributionMode = $null
$BuildCommit = $null
$ApplicationExecutable = Join-Path $TauriRoot "target\release\rm-android-installer.exe"
$PortableDirectory = Join-Path $TauriRoot "target\release\portable"
$PortableName = if ($Test) {
    "reMarkable-Android-test-windows-x86_64.exe"
} else {
    "reMarkable-Android-windows-x86_64.exe"
}
$PortableExecutable = Join-Path $PortableDirectory $PortableName

if (-not $BuildConfig -or -not (Test-Path $BuildConfig -PathType Leaf)) {
    throw "Pass -BuildConfig or set RM_INSTALLER_BUILD_CONFIG to the build configuration."
}
$BuildConfig = (Resolve-Path $BuildConfig).Path
$BuildDocument = Get-Content -Raw -LiteralPath $BuildConfig | ConvertFrom-Json
$ReleaseCatalogUrl = [string]$BuildDocument.release_index_url
$DistributionMode = [string]$BuildDocument.distribution_mode
if (($Test -and $DistributionMode -ne "test") -or (-not $Test -and $DistributionMode -ne "production")) {
    throw "The build configuration distribution mode does not match this build command."
}
$ParsedReleaseCatalogUrl = [Uri]$ReleaseCatalogUrl
if ($ParsedReleaseCatalogUrl.Scheme -ne "https" -or -not $ParsedReleaseCatalogUrl.Host -or
    $ParsedReleaseCatalogUrl.UserInfo -or $ParsedReleaseCatalogUrl.Query -or
    $ParsedReleaseCatalogUrl.Fragment -or
    $ParsedReleaseCatalogUrl.Host.EndsWith(".invalid") -or
    -not $ParsedReleaseCatalogUrl.AbsolutePath.EndsWith("/releases.json")) {
    throw "The build configuration must contain a stable credential-free HTTPS catalog URL ending in /releases.json."
}

try {
    $BuildCommit = (& git -C $Workspace rev-parse --verify HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or $BuildCommit -notmatch "^[0-9a-f]{40}$") {
        throw "Could not determine the exact installer source commit."
    }
    $Dirty = (& git -C $Workspace status --porcelain=v1 --untracked-files=all)
    if ($LASTEXITCODE -ne 0 -or $Dirty) {
        throw "Refusing to build a portable executable from a dirty worktree."
    }
    $env:RM_INSTALLER_BUILD_ID = $BuildCommit
    $env:RM_INSTALLER_BUILD_CONFIG = $BuildConfig

    # Keep the builder's profile, cargo registry and checkout paths out of the executable.
    # rustc uses the last matching mapping, so list the broadest prefix first.
    $UserProfile = $env:USERPROFILE
    $CargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $UserProfile ".cargo" }
    $RustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $UserProfile ".rustup" }
    $BuildPaths = @($Workspace, $CargoHome, $RustupHome, $UserProfile)
    $RemapFlags = @()
    if ($env:CARGO_ENCODED_RUSTFLAGS) { $RemapFlags += $env:CARGO_ENCODED_RUSTFLAGS.Split([char]0x1f) }
    elseif ($env:RUSTFLAGS) { $RemapFlags += $env:RUSTFLAGS.Split(" ", [StringSplitOptions]::RemoveEmptyEntries) }
    if ($UserProfile.Length -gt 3) { $RemapFlags += "--remap-path-prefix=$UserProfile=/builder" }
    $RemapFlags += "--remap-path-prefix=$RustupHome=/rustup"
    $RemapFlags += "--remap-path-prefix=$CargoHome=/cargo"
    $RemapFlags += "--remap-path-prefix=$Workspace=/src/installer"
    $env:CARGO_ENCODED_RUSTFLAGS = $RemapFlags -join [char]0x1f

    Remove-Item $PortableDirectory -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item $ApplicationExecutable -Force -ErrorAction SilentlyContinue
    # Fail before building an executable if its required notices cannot be staged.
    & (Join-Path $PSScriptRoot "package-windows-notices.ps1") -OutputDirectory $PortableDirectory
    Push-Location $TauriRoot
    try {
        & cargo tauri build --no-bundle -- --locked
        if ($LASTEXITCODE -ne 0) { throw "The Tauri portable Windows build failed." }
    } finally {
        Pop-Location
    }

    if (-not (Test-Path $ApplicationExecutable -PathType Leaf)) {
        throw "Tauri produced no portable Windows application executable."
    }
    $ApplicationText = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($ApplicationExecutable))
    if (-not $ApplicationText.Contains($ReleaseCatalogUrl)) {
        throw "The portable Windows application does not contain the selected release catalog URL."
    }
    if (-not $ApplicationText.Contains($BuildCommit)) {
        throw "The portable Windows application does not contain its exact source identity."
    }
    $ApplicationUtf16 = [Text.Encoding]::Unicode.GetString([IO.File]::ReadAllBytes($ApplicationExecutable))
    foreach ($BuildPath in $BuildPaths) {
        foreach ($Variant in @($BuildPath, $BuildPath.Replace("\", "/"))) {
            if ($Variant.Length -gt 3 -and ($ApplicationText.Contains($Variant) -or $ApplicationUtf16.Contains($Variant))) {
                throw "The portable Windows application embeds a local build path: $BuildPath"
            }
        }
    }
    New-Item -ItemType Directory -Path $PortableDirectory -Force | Out-Null
    Copy-Item $ApplicationExecutable $PortableExecutable
    $Signature = Get-AuthenticodeSignature $PortableExecutable
    if ($Signature.Status -ne "NotSigned") {
        throw "The hobby-project release is expected to be unsigned, but the portable executable has signature state $($Signature.Status)."
    }
    $Digest = (Get-FileHash -Algorithm SHA256 $PortableExecutable).Hash.ToLowerInvariant()
    $Sidecar = $PortableExecutable + ".sha256"
    [System.IO.File]::WriteAllText(
        $Sidecar,
        "$Digest  $([IO.Path]::GetFileName($PortableExecutable))`n",
        [System.Text.UTF8Encoding]::new($false)
    )
    Write-Warning "Built unsigned $DistributionMode portable Windows executable $([IO.Path]::GetFileName($PortableExecutable)). Windows will identify the publisher as Unknown and may show a SmartScreen warning."
    Write-Warning "Microsoft Edge WebView2 Runtime must already be installed; current Windows 10 and Windows 11 systems normally include it."
} finally {
    $BuildCommit = $null
    $env:RM_INSTALLER_BUILD_ID = $null
    $env:RM_INSTALLER_BUILD_CONFIG = $null
    $env:CARGO_ENCODED_RUSTFLAGS = $null
}

Write-Host "Verified portable executable, checksum and licence documents under src-tauri\target\release\portable. Distribute the complete directory."
