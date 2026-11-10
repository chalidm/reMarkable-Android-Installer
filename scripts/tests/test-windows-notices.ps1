# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Chalid Raqami
# Hardware-free tests: cargo is mocked, filesystem operations and PowerShell are real.
$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$Workspace = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$Fixture = Join-Path ([IO.Path]::GetTempPath()) ("rm notices test " + [Guid]::NewGuid().ToString("N"))
$SourceNames = @("LICENSE", "THIRD_PARTY-NOTICES.md", "SECURITY.md", "PRIVACY.md", "USAGE_COUNTS.md", "docs/USING_THE_INSTALLER.md")
$global:RMNoticeTestMode = "ok"
$global:RMNoticeTestArguments = @()
$Count = 0

function Assert-True($Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}
function Assert-Fails([scriptblock]$Action, [string]$Expected) {
    try { & $Action } catch {
        if ($_.Exception.Message.Contains($Expected)) { return }
        throw
    }
    throw "Expected failure: $Expected"
}
function cargo {
    $Arguments = @($args)
    $global:LASTEXITCODE = 0
    if (($Arguments -join " ") -eq "about --version") {
        if ($global:RMNoticeTestMode -eq "wrong-version") { return "cargo-about 0.8.3" }
        if ($global:RMNoticeTestMode -eq "version-failed") { $global:LASTEXITCODE = 7 }
        return "cargo-about 0.8.4"
    }
    if ($Arguments[0] -ne "about" -or $Arguments[1] -ne "generate") {
        throw "Unexpected mock cargo invocation."
    }
    $global:RMNoticeTestArguments = $Arguments
    $Index = [Array]::IndexOf($Arguments, "--output-file")
    Assert-True ($Index -ge 0) "No output file passed to cargo-about."
    $Contents = "<html>Rust third-party licences: fixture</html>"
    switch ($global:RMNoticeTestMode) {
        "generator-failed" { $global:LASTEXITCODE = 8 }
        "empty" { $Contents = "" }
        "invalid" { $Contents = "<html>unrelated output</html>" }
        "missing-output" { return }
    }
    [IO.File]::WriteAllText($Arguments[$Index + 1], $Contents, [Text.UTF8Encoding]::new($false))
}

try {
    New-Item -ItemType Directory -Path (Join-Path $Fixture "scripts") -Force | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $Fixture "docs") -Force | Out-Null
    $Helper = Join-Path $Fixture "scripts/package-windows-notices.ps1"
    Copy-Item -LiteralPath (Join-Path $Workspace "scripts/package-windows-notices.ps1") -Destination $Helper
    foreach ($Name in $SourceNames) {
        [IO.File]::WriteAllText((Join-Path $Fixture $Name), ("fixture " + $Name), [Text.UTF8Encoding]::new($false))
    }
    $Output = Join-Path $Fixture "portable output"
    $License = Join-Path $Output "RUST-THIRD-PARTY-LICENSES.html"

    foreach ($Script in Get-ChildItem -LiteralPath (Join-Path $Workspace "scripts") -Filter "*.ps1" -Recurse) {
        $Tokens = $null
        $Errors = $null
        $null = [Management.Automation.Language.Parser]::ParseFile($Script.FullName, [ref]$Tokens, [ref]$Errors)
        Assert-True ($Errors.Count -eq 0) ("Invalid PowerShell syntax in " + $Script.Name)
    }
    $Count++

    & $Helper -OutputDirectory $Output
    foreach ($Name in $SourceNames) {
        $Packaged = Join-Path $Output ([IO.Path]::GetFileName($Name))
        Assert-True ((Get-FileHash -LiteralPath $Packaged).Hash -eq (Get-FileHash -LiteralPath (Join-Path $Fixture $Name)).Hash) ("Changed or missing document " + $Name)
    }
    Assert-True (Test-Path -LiteralPath $License) "Rust notices were not staged."
    foreach ($Argument in @("--locked", "--fail", "x86_64-pc-windows-msvc", "--manifest-path", "--config")) {
        Assert-True ($global:RMNoticeTestArguments -contains $Argument) ("Missing cargo-about argument " + $Argument)
    }
    $Count++

    foreach ($Mode in @("wrong-version", "version-failed")) {
        $global:RMNoticeTestMode = $Mode
        Assert-Fails { & $Helper -OutputDirectory $Output } "cargo-about 0.8.4 is required"
        $Count++
    }
    $OldDigest = (Get-FileHash -LiteralPath $License).Hash
    foreach ($Case in @(
        @("generator-failed", "licence generation failed"),
        @("empty", "produced no notice file"),
        @("missing-output", "produced no notice file"),
        @("invalid", "produced an invalid notice file")
    )) {
        $global:RMNoticeTestMode = $Case[0]
        Assert-Fails { & $Helper -OutputDirectory $Output } $Case[1]
        Assert-True ((Get-FileHash -LiteralPath $License).Hash -eq $OldDigest) "Failed generation replaced the last valid notices."
        Assert-True (@(Get-ChildItem -LiteralPath $Output -Force -Filter "*.partial").Count -eq 0) "Temporary notice output was not removed."
        $Count++
    }
    $global:RMNoticeTestMode = "ok"
    $Required = Join-Path $Fixture "PRIVACY.md"
    Remove-Item -LiteralPath $Required
    Assert-Fails { & $Helper -OutputDirectory $Output } "Required release document is missing or empty"
    $Count++
    [IO.File]::WriteAllText($Required, "")
    Assert-Fails { & $Helper -OutputDirectory $Output } "Required release document is missing or empty"
    $Count++
    Write-Host "Windows notice packaging: $Count tests passed."
} finally {
    if (Test-Path -LiteralPath $Fixture) { Remove-Item -LiteralPath $Fixture -Recurse -Force }
    Remove-Variable -Name RMNoticeTestMode,RMNoticeTestArguments -Scope Global -ErrorAction SilentlyContinue
}
