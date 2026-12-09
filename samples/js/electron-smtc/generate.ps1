# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path
$output = Join-Path $PSScriptRoot "generated"

function Remove-GeneratedOutput([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) {
        return
    }
    $fullPath = [System.IO.Path]::GetFullPath($Path)
    $extendedPath = if ($fullPath.StartsWith("\\")) {
        "\\?\UNC\" + $fullPath.TrimStart("\")
    } else {
        "\\?\$fullPath"
    }
    [System.IO.Directory]::Delete($extendedPath, $true)
}

$windowsWinmd = Get-ChildItem `
    "C:\Program Files (x86)\Windows Kits\10\UnionMetadata" `
    -Filter Windows.winmd `
    -Recurse `
    -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending |
    Select-Object -First 1 -ExpandProperty FullName

if (-not $windowsWinmd) {
    throw "Windows.winmd was not found. Install a Windows 10/11 SDK."
}

$win32Winmd = $env:DYNWINRT_WIN32_WINMD
if (-not $win32Winmd -or -not (Test-Path -LiteralPath $win32Winmd -PathType Leaf)) {
    $nugetRoots = @()
    if ($env:NUGET_PACKAGES) {
        $nugetRoots += $env:NUGET_PACKAGES
    }
    $defaultNugetRoot = Join-Path $env:USERPROFILE ".nuget\packages"
    if ($nugetRoots -notcontains $defaultNugetRoot) {
        $nugetRoots += $defaultNugetRoot
    }

    foreach ($nugetRoot in $nugetRoots) {
        if (-not (Test-Path -LiteralPath $nugetRoot -PathType Container)) {
            continue
        }
        $versionDirs = @()
        foreach ($dir in (Get-ChildItem `
            -LiteralPath $nugetRoot `
            -Directory `
            -Filter "microsoft.windows.sdk.win32metadata*" `
            -ErrorAction SilentlyContinue)) {
            if ($dir.Name -ieq "microsoft.windows.sdk.win32metadata") {
                foreach ($child in (Get-ChildItem -LiteralPath $dir.FullName -Directory -ErrorAction SilentlyContinue)) {
                    if ($child.Name -match '^(?<major>\d+)\.(?<minor>\d+)\.(?<patch>\d+)(?:-(?<pre>[0-9A-Za-z.-]+))?$') {
                        $versionDirs += [pscustomobject]@{
                            Path = $child.FullName
                            Major = [long]$Matches.major
                            Minor = [long]$Matches.minor
                            Patch = [long]$Matches.patch
                            IsStable = [int]([string]::IsNullOrEmpty($Matches.pre))
                            Prerelease = if ($Matches.pre) { $Matches.pre } else { "" }
                        }
                    }
                }
            } elseif ($dir.Name -imatch '^microsoft\.windows\.sdk\.win32metadata\.(?<major>\d+)\.(?<minor>\d+)\.(?<patch>\d+)(?:-(?<pre>[0-9A-Za-z.-]+))?$') {
                $versionDirs += [pscustomobject]@{
                    Path = $dir.FullName
                    Major = [long]$Matches.major
                    Minor = [long]$Matches.minor
                    Patch = [long]$Matches.patch
                    IsStable = [int]([string]::IsNullOrEmpty($Matches.pre))
                    Prerelease = if ($Matches.pre) { $Matches.pre } else { "" }
                }
            }
        }

        $win32Winmd = $versionDirs |
            Sort-Object `
                @{ Expression = "Major"; Descending = $true }, `
                @{ Expression = "Minor"; Descending = $true }, `
                @{ Expression = "Patch"; Descending = $true }, `
                @{ Expression = "IsStable"; Descending = $true }, `
                @{ Expression = "Prerelease"; Descending = $true } |
            ForEach-Object {
                Get-ChildItem `
                    -LiteralPath $_.Path `
                    -Filter Windows.Win32.winmd `
                    -File `
                    -Recurse `
                    -ErrorAction SilentlyContinue |
                    Select-Object -First 1 -ExpandProperty FullName
            } |
            Select-Object -First 1
        if ($win32Winmd) {
            break
        }
    }
}

if (-not $win32Winmd) {
    throw "Windows.Win32.winmd was not found. Set DYNWINRT_WIN32_WINMD or install Microsoft.Windows.SDK.Win32Metadata."
}

if (Test-Path $output) {
    Remove-GeneratedOutput $output
}

& cargo run --quiet --manifest-path (Join-Path $repoRoot "Cargo.toml") `
    -p dynwinrt-codegen -- generate `
    --winmd $windowsWinmd `
    --class-name "Windows.Media.SystemMediaTransportControls,Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager" `
    --output $output
if ($LASTEXITCODE -ne 0) {
    throw "WinRT generation failed with exit code $LASTEXITCODE."
}

& cargo run --quiet --manifest-path (Join-Path $repoRoot "Cargo.toml") `
    -p dynwinrt-codegen -- generate `
    --winmd $win32Winmd `
    --ref $windowsWinmd `
    --class-name Windows.Win32.System.WinRT.ISystemMediaTransportControlsInterop `
    --output $output
if ($LASTEXITCODE -ne 0) {
    throw "Classic COM generation failed with exit code $LASTEXITCODE."
}

Write-Host "Generated SMTC and GSMTC bindings in $output"
