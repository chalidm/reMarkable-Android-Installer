# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Chalid Raqami
param(
    [Parameter(Mandatory = $true)]
    [string]$OutputDirectory
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$Workspace = Split-Path -Parent $PSScriptRoot
$Documents = [ordered]@{
    "LICENSE" = "LICENSE"
    "THIRD_PARTY-NOTICES.md" = "THIRD_PARTY-NOTICES.md"
    "SECURITY.md" = "SECURITY.md"
    "PRIVACY.md" = "PRIVACY.md"
    "USAGE_COUNTS.md" = "USAGE_COUNTS.md"
    "docs/USING_THE_INSTALLER.md" = "USING_THE_INSTALLER.md"
}
foreach ($Source in $Documents.Keys) {
    $SourcePath = Join-Path $Workspace $Source
    if (-not (Test-Path -LiteralPath $SourcePath -PathType Leaf) -or
        (Get-Item -LiteralPath $SourcePath -Force).Length -eq 0) {
        throw "Required release document is missing or empty: $Source"
    }
}

$AboutVersion = & cargo about --version
if ($LASTEXITCODE -ne 0 -or ($AboutVersion -join "").Trim() -ne "cargo-about 0.8.4") {
    throw "cargo-about 0.8.4 is required; install it with cargo install --locked --version =0.8.4 cargo-about."
}

$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
$LicenseFile = Join-Path $OutputDirectory "RUST-THIRD-PARTY-LICENSES.html"
$Partial = Join-Path $OutputDirectory (".rust-licenses-" + [Guid]::NewGuid().ToString("N") + ".partial")
try {
    $GenerateArguments = @(
        "about", "generate",
        "--manifest-path", (Join-Path $Workspace "src-tauri/Cargo.toml"),
        "--config", (Join-Path $Workspace "about.toml"),
        "--target", "x86_64-pc-windows-msvc",
        "--locked", "--fail", "--output-file", $Partial,
        (Join-Path $Workspace "about.hbs")
    )
    & cargo @GenerateArguments
    if ($LASTEXITCODE -ne 0) {
        throw "Windows dependency licence generation failed."
    }
    if (-not (Test-Path -LiteralPath $Partial -PathType Leaf) -or
        (Get-Item -LiteralPath $Partial -Force).Length -eq 0) {
        throw "Windows dependency licence generation produced no notice file."
    }
    if (-not (Get-Content -Raw -LiteralPath $Partial -Encoding UTF8).Contains("Rust third-party licences")) {
        throw "Windows dependency licence generation produced an invalid notice file."
    }
    Move-Item -LiteralPath $Partial -Destination $LicenseFile -Force
    foreach ($Source in $Documents.Keys) {
        Copy-Item -LiteralPath (Join-Path $Workspace $Source) -Destination (Join-Path $OutputDirectory $Documents[$Source]) -Force
    }
    foreach ($Name in @($Documents.Values) + @("RUST-THIRD-PARTY-LICENSES.html")) {
        $Packaged = Join-Path $OutputDirectory $Name
        if (-not (Test-Path -LiteralPath $Packaged -PathType Leaf) -or
            (Get-Item -LiteralPath $Packaged -Force).Length -eq 0) {
            throw "Required packaged release document is missing or empty: $Name"
        }
    }
} finally {
    if (Test-Path -LiteralPath $Partial) {
        Remove-Item -LiteralPath $Partial -Force
    }
}
Write-Host "Verified locked Windows dependency licences and all required release documents."
