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

$accessToken = if ($null -eq $env:SYSTEM_ACCESSTOKEN) { "" } else { $env:SYSTEM_ACCESSTOKEN }
if ([string]::IsNullOrWhiteSpace($accessToken) -or $accessToken.Trim() -eq '$(System.AccessToken)') {
    throw "SYSTEM_ACCESSTOKEN environment variable must be set to an expanded access token to configure the dynwinrt-cargo Azure Artifacts feed"
}

if (-not [string]::IsNullOrWhiteSpace($env:CARGO_HOME)) {
    $cargoHome = [IO.Path]::GetFullPath($env:CARGO_HOME).TrimEnd('\', '/')
} elseif (-not [string]::IsNullOrWhiteSpace($env:USERPROFILE)) {
    $cargoHome = [IO.Path]::GetFullPath((Join-Path $env:USERPROFILE ".cargo")).TrimEnd('\', '/')
} else {
    throw "Neither CARGO_HOME nor USERPROFILE is set; cannot locate Cargo home directory"
}

$feedUrl = "sparse+https://pkgs.dev.azure.com/microsoft/pde-oss/_packaging/dynwinrt-cargo/Cargo/index/"
$utf8NoBom = [Text.UTF8Encoding]::new($false)

# Project-level config: credential provider + registry + source replacement.
# Placing credential-provider and global-credential-providers here avoids
# clobbering any existing user/CARGO_HOME config.toml (for example proxy or
# unrelated registry settings) while omitting cargo:wincred (whose RPC stub can
# fail with `os error 1783` on hosted ADO Windows images).
$projectCargoDir = Join-Path $RepositoryRoot ".cargo"
New-Item -ItemType Directory -Path $projectCargoDir -Force | Out-Null
$projectConfigContent = @(
    "[registry]"
    'global-credential-providers = ["cargo:token"]'
    ""
    "[registries.dynwinrt-cargo]"
    "index = `"$feedUrl`""
    'credential-provider = "cargo:token"'
    ""
    "[source.crates-io]"
    'replace-with = "dynwinrt-cargo"'
    ""
    "[source.dynwinrt-cargo]"
    "registry = `"$feedUrl`""
    ""
) -join "`n"
[IO.File]::WriteAllText((Join-Path $projectCargoDir "config.toml"), $projectConfigContent, $utf8NoBom)

# Upsert [registries.dynwinrt-cargo] in the effective Cargo home's
# credentials.toml while preserving unrelated credential sections. This writes
# the token directly and bypasses the deprecated `cargo login <token>` stdin path.
$token = "Basic " + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes("PAT:$accessToken"))
New-Item -ItemType Directory -Path $cargoHome -Force | Out-Null
$credsPath = Join-Path $cargoHome "credentials.toml"
$keptLines = [System.Collections.Generic.List[string]]::new()
if (Test-Path -LiteralPath $credsPath -PathType Leaf) {
    $existingLines = [IO.File]::ReadAllText($credsPath) -split "\r?\n"
    $section = ""
    foreach ($line in $existingLines) {
        if ($line -match '^\s*\[') {
            if ($line -match '^\s*\[\s*registries\s*\.\s*(?:dynwinrt-cargo|"dynwinrt-cargo"|''dynwinrt-cargo'')\s*\]\s*(?:#.*)?$') {
                $section = "dynwinrt-cargo"
                continue
            }
            if ($line -match '^\s*\[\s*registries\s*\]\s*(?:#.*)?$') {
                $section = "registries"
                $keptLines.Add($line)
                continue
            }
            $section = "other"
            $keptLines.Add($line)
            continue
        }

        if ($section -eq "dynwinrt-cargo") {
            continue
        }
        if ($section -eq "registries" -and
            $line -match '^\s*(?:dynwinrt-cargo|"dynwinrt-cargo"|''dynwinrt-cargo'')\s*(?:=|\.)') {
            continue
        }
        if ($section -eq "" -and
            $line -match '^\s*registries\s*\.\s*(?:dynwinrt-cargo|"dynwinrt-cargo"|''dynwinrt-cargo'')\s*(?:=|\.)') {
            continue
        }
        $keptLines.Add($line)
    }
}

while ($keptLines.Count -gt 0 -and [string]::IsNullOrWhiteSpace($keptLines[$keptLines.Count - 1])) {
    $keptLines.RemoveAt($keptLines.Count - 1)
}
if ($keptLines.Count -gt 0) {
    $keptLines.Add("")
}
$keptLines.Add("[registries.dynwinrt-cargo]")
$keptLines.Add("token = `"$token`"")
$credsContent = ($keptLines -join "`n") + "`n"
[IO.File]::WriteAllText($credsPath, $credsContent, $utf8NoBom)

Write-Host "Configured Cargo feed with auth"
