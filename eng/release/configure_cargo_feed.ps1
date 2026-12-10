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

function Parse-TomlKeyPath {
    param(
        [Parameter(Mandatory = $true)][string]$Line,
        [Parameter(Mandatory = $true)][int]$StartIndex,
        [Parameter(Mandatory = $true)][ValidateSet(']', ']]', '=')][string]$StopToken
    )

    $keys = [System.Collections.Generic.List[string]]::new()
    $index = $StartIndex
    $length = $Line.Length

    while ($true) {
        while ($index -lt $length -and ($Line[$index] -eq ' ' -or $Line[$index] -eq "`t")) {
            $index++
        }
        if ($index -ge $length) {
            return $null
        }

        $ch = $Line[$index]
        if ($ch -eq '"') {
            $index++
            $builder = [System.Text.StringBuilder]::new()
            $closed = $false
            while ($index -lt $length) {
                $c = $Line[$index]
                $index++
                if ($c -eq '"') {
                    $closed = $true
                    break
                }
                if ($c -eq '\') {
                    if ($index -ge $length) {
                        return $null
                    }
                    $esc = $Line[$index]
                    $index++
                    switch -CaseSensitive ($esc) {
                        'b' { $null = $builder.Append([char]8) }
                        't' { $null = $builder.Append("`t") }
                        'n' { $null = $builder.Append("`n") }
                        'f' { $null = $builder.Append([char]12) }
                        'r' { $null = $builder.Append("`r") }
                        '"' { $null = $builder.Append('"') }
                        '\' { $null = $builder.Append('\') }
                        'u' {
                            if ($index + 4 -gt $length) { return $null }
                            $hex = $Line.Substring($index, 4)
                            if ($hex -notmatch '^[0-9A-Fa-f]{4}$') { return $null }
                            $cp = [Convert]::ToInt32($hex, 16)
                            if ($cp -ge 0xD800 -and $cp -le 0xDFFF) { return $null }
                            $null = $builder.Append([char]::ConvertFromUtf32($cp))
                            $index += 4
                        }
                        'U' {
                            if ($index + 8 -gt $length) { return $null }
                            $hex = $Line.Substring($index, 8)
                            if ($hex -notmatch '^[0-9A-Fa-f]{8}$') { return $null }
                            $cp = [Convert]::ToInt32($hex, 16)
                            if ($cp -lt 0 -or $cp -gt 0x10FFFF -or ($cp -ge 0xD800 -and $cp -le 0xDFFF)) { return $null }
                            $null = $builder.Append([char]::ConvertFromUtf32($cp))
                            $index += 8
                        }
                        default { return $null }
                    }
                } else {
                    if ([int]$c -lt 0x20 -or [int]$c -eq 0x7F) {
                        return $null
                    }
                    $null = $builder.Append($c)
                }
            }
            if (-not $closed) {
                return $null
            }
            $keys.Add($builder.ToString())
        } elseif ($ch -eq "'") {
            $index++
            $startKey = $index
            $closed = $false
            while ($index -lt $length) {
                $c = $Line[$index]
                if ($c -eq "'") {
                    $closed = $true
                    break
                }
                if ([int]$c -lt 0x20 -or [int]$c -eq 0x7F) {
                    return $null
                }
                $index++
            }
            if (-not $closed) {
                return $null
            }
            $keys.Add($Line.Substring($startKey, $index - $startKey))
            $index++
        } elseif ($ch -cmatch '^[A-Za-z0-9_-]$') {
            $startKey = $index
            while ($index -lt $length -and $Line[$index] -cmatch '^[A-Za-z0-9_-]$') {
                $index++
            }
            $keys.Add($Line.Substring($startKey, $index - $startKey))
        } else {
            return $null
        }

        while ($index -lt $length -and ($Line[$index] -eq ' ' -or $Line[$index] -eq "`t")) {
            $index++
        }
        if ($index -lt $length -and $Line[$index] -eq '.') {
            $index++
            continue
        }
        break
    }

    if ($keys.Count -eq 0) {
        return $null
    }

    if ($StopToken -ceq '=') {
        if ($index -ge $length -or $Line[$index] -ne '=') {
            return $null
        }
        return [pscustomobject]@{
            Keys      = [string[]]$keys.ToArray()
            NextIndex = $index + 1
        }
    }

    $stopLen = $StopToken.Length
    if ($index + $stopLen -gt $length -or $Line.Substring($index, $stopLen) -cne $StopToken) {
        return $null
    }
    $index += $stopLen
    while ($index -lt $length -and ($Line[$index] -eq ' ' -or $Line[$index] -eq "`t")) {
        $index++
    }
    if ($index -lt $length -and $Line[$index] -ne '#') {
        return $null
    }

    return [pscustomobject]@{
        Keys      = [string[]]$keys.ToArray()
        NextIndex = $index
    }
}

$feedUrl = "sparse+https://pkgs.dev.azure.com/microsoft/pde-oss/_packaging/dynwinrt-cargo/Cargo/index/"
$utf8NoBom = [Text.UTF8Encoding]::new($false)

# Prepare the updated credentials.toml content BEFORE writing any files so any
# unsupported or malformed existing credentials.toml fails closed without
# mutating either .cargo/config.toml or credentials.toml.
$token = "Basic " + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes("PAT:$accessToken"))
$credsPath = Join-Path $cargoHome "credentials.toml"
$keptLines = [System.Collections.Generic.List[string]]::new()
if (Test-Path -LiteralPath $credsPath -PathType Leaf) {
    $existingLines = [IO.File]::ReadAllText($credsPath) -split "\r?\n"
    $currentSection = @()
    $skipSection = $false
    $lineNumber = 0
    foreach ($line in $existingLines) {
        $lineNumber++
        $trimmed = $line.TrimStart(' ', "`t")
        if ($trimmed.Length -eq 0 -or $trimmed.StartsWith('#')) {
            if (-not $skipSection) {
                $keptLines.Add($line)
            }
            continue
        }

        if ($trimmed.StartsWith('[')) {
            $isArrayTable = $trimmed.StartsWith('[[')
            $parsedHeader = if ($isArrayTable) {
                Parse-TomlKeyPath -Line $trimmed -StartIndex 2 -StopToken ']]'
            } else {
                Parse-TomlKeyPath -Line $trimmed -StartIndex 1 -StopToken ']'
            }
            if ($null -eq $parsedHeader) {
                throw "Failed to parse TOML table header at ${credsPath}:${lineNumber}; refusing to modify credentials.toml"
            }

            $headerKeys = @($parsedHeader.Keys)
            if ($isArrayTable) {
                if ($headerKeys[0] -ceq 'registries' -and ($headerKeys.Count -eq 1 -or $headerKeys[1] -ceq 'dynwinrt-cargo')) {
                    throw "Unsupported array-of-tables entry touching registries/dynwinrt-cargo at ${credsPath}:${lineNumber}; refusing to modify credentials.toml"
                }
                $currentSection = $headerKeys
                $skipSection = $false
                $keptLines.Add($line)
                continue
            }

            if ($headerKeys.Count -ge 2 -and $headerKeys[0] -ceq 'registries' -and $headerKeys[1] -ceq 'dynwinrt-cargo') {
                $currentSection = $headerKeys
                $skipSection = $true
                continue
            }

            $currentSection = $headerKeys
            $skipSection = $false
            $keptLines.Add($line)
            continue
        }

        if ($skipSection) {
            if ($trimmed.Contains('"""') -or $trimmed.Contains("'''")) {
                throw "Unsupported multiline string inside [registries.dynwinrt-cargo] at ${credsPath}:${lineNumber}; refusing to modify credentials.toml"
            }
            continue
        }

        $parsedKey = Parse-TomlKeyPath -Line $trimmed -StartIndex 0 -StopToken '='
        if ($null -eq $parsedKey) {
            if ($currentSection.Count -eq 0 -or ($currentSection.Count -eq 1 -and $currentSection[0] -ceq 'registries')) {
                throw "Unsupported TOML syntax in root/[registries] scope at ${credsPath}:${lineNumber}; refusing to modify credentials.toml"
            }
            $keptLines.Add($line)
            continue
        }

        $fullKeyPath = @($currentSection) + @($parsedKey.Keys)
        if ($fullKeyPath.Count -eq 1 -and $fullKeyPath[0] -ceq 'registries') {
            throw "Unsupported inline or top-level 'registries' assignment at ${credsPath}:${lineNumber}; refusing to modify credentials.toml"
        }
        if ($fullKeyPath.Count -ge 2 -and $fullKeyPath[0] -ceq 'registries' -and $fullKeyPath[1] -ceq 'dynwinrt-cargo') {
            throw "Unsupported inline or dotted 'registries.dynwinrt-cargo' assignment at ${credsPath}:${lineNumber}; refusing to modify credentials.toml"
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

# Write updated credentials.toml directly to the effective Cargo home —
# bypasses the deprecated `cargo login <token>` stdin path entirely.
New-Item -ItemType Directory -Path $cargoHome -Force | Out-Null
[IO.File]::WriteAllText($credsPath, $credsContent, $utf8NoBom)

Write-Host "Configured Cargo feed with auth"
