# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

[CmdletBinding()]
param(
    [ValidateNotNullOrEmpty()][string]$RepositoryRoot
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if (-not $PSBoundParameters.ContainsKey("RepositoryRoot")) {
    # Windows PowerShell 5.1 evaluates dot-sourced parameter defaults in the caller's scope.
    $RepositoryRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..\..")).Path
}

if (-not (Test-Path -LiteralPath $RepositoryRoot -PathType Container)) {
    throw "Repository root directory does not exist: $RepositoryRoot"
}

if ([string]::IsNullOrWhiteSpace($env:SYSTEM_ACCESSTOKEN)) {
    throw "SYSTEM_ACCESSTOKEN environment variable is required to configure the dynwinrt-cargo Azure Artifacts feed"
}

$candidates = @()
if (-not [string]::IsNullOrWhiteSpace($env:USERPROFILE)) {
    $candidates += Join-Path $env:USERPROFILE ".cargo"
}
if (-not [string]::IsNullOrWhiteSpace($env:CARGO_HOME)) {
    $candidates += $env:CARGO_HOME
}

$cargoHomes = @()
$seenHomes = @{}
foreach ($candidate in $candidates) {
    $normalized = [IO.Path]::GetFullPath($candidate).TrimEnd('\', '/')
    $key = $normalized.ToLowerInvariant()
    if (-not $seenHomes.ContainsKey($key)) {
        $seenHomes[$key] = $true
        $cargoHomes += $normalized
    }
}
if ($cargoHomes.Count -eq 0) {
    throw "Neither USERPROFILE nor CARGO_HOME is set; cannot locate Cargo home directory"
}

$feedUrl = "sparse+https://pkgs.dev.azure.com/microsoft/pde-oss/_packaging/dynwinrt-cargo/Cargo/index/"
$utf8NoBom = [Text.UTF8Encoding]::new($false)

# Project-level config: registry + source replacement
$projectCargoDir = Join-Path $RepositoryRoot ".cargo"
New-Item -ItemType Directory -Path $projectCargoDir -Force | Out-Null
$projectConfigContent = @(
    "[registries]"
    "dynwinrt-cargo = { index = `"$feedUrl`" }"
    ""
    "[source.crates-io]"
    'replace-with = "dynwinrt-cargo"'
    ""
    "[source.dynwinrt-cargo]"
    "registry = `"$feedUrl`""
    ""
) -join "`n"
[IO.File]::WriteAllText((Join-Path $projectCargoDir "config.toml"), $projectConfigContent, $utf8NoBom)

# User-level config: credential providers.
# Omits cargo:wincred (its RPC stub crashes with `os error 1783`
# on some hosted ADO Windows images during the `cargo login`
# write path). cargo:token reads the credentials.toml written
# below, which is all CI needs.
$userConfigContent = @(
    "[registry]"
    'global-credential-providers = ["cargo:token"]'
    ""
) -join "`n"

# Write token directly to credentials.toml — bypasses the
# deprecated `cargo login <token>` stdin path entirely.
$token = "Basic " + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes("PAT:$($env:SYSTEM_ACCESSTOKEN)"))
$credsContent = @(
    "[registries.dynwinrt-cargo]"
    "token = `"$token`""
    ""
) -join "`n"

$projectCargoKey = [IO.Path]::GetFullPath($projectCargoDir).TrimEnd('\', '/').ToLowerInvariant()
foreach ($cargoHome in $cargoHomes) {
    New-Item -ItemType Directory -Path $cargoHome -Force | Out-Null
    $configToWrite = if ($cargoHome.ToLowerInvariant() -eq $projectCargoKey) {
        $projectConfigContent + "`n" + $userConfigContent
    } else {
        $userConfigContent
    }
    [IO.File]::WriteAllText((Join-Path $cargoHome "config.toml"), $configToWrite, $utf8NoBom)
    [IO.File]::WriteAllText((Join-Path $cargoHome "credentials.toml"), $credsContent, $utf8NoBom)
}

Write-Host "Configured Cargo feed with auth"
