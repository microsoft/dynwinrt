#!/usr/bin/env pwsh

param(
    [string]$Win32Winmd,

    [string]$Codegen = "dynwinrt-codegen"
)

$ErrorActionPreference = "Stop"
$caller = (Get-Location).Path

function Resolve-CallerPath([string]$Path) {
    if ([System.IO.Path]::IsPathRooted($Path)) {
        return [System.IO.Path]::GetFullPath($Path)
    }
    return [System.IO.Path]::GetFullPath((Join-Path $caller $Path))
}

function Resolve-Win32Winmd([string]$ExplicitPath) {
    if ($ExplicitPath) {
        return Resolve-CallerPath $ExplicitPath
    }
    if ($env:DYNWINRT_WIN32_WINMD) {
        return Resolve-CallerPath $env:DYNWINRT_WIN32_WINMD
    }
    if ($env:USERPROFILE) {
        $nugetRoot = Join-Path $env:USERPROFILE ".nuget\packages"
        if (Test-Path -LiteralPath $nugetRoot -PathType Container) {
            $pinned = Get-ChildItem -LiteralPath $nugetRoot -Directory -Filter "microsoft.windows.sdk.win32metadata*" -ErrorAction SilentlyContinue |
                ForEach-Object {
                    Get-ChildItem -LiteralPath $_.FullName -Filter "Windows.Win32.winmd" -File -Recurse -ErrorAction SilentlyContinue
                } |
                Where-Object { $_.FullName -like "*71.0.14-preview*" } |
                Select-Object -First 1
            if ($pinned) {
                return $pinned.FullName
            }
        }
    }
    throw "Windows.Win32.winmd was not found. Pass -Win32Winmd, set DYNWINRT_WIN32_WINMD, or install Microsoft.Windows.SDK.Win32Metadata 71.0.14-preview."
}

$Win32Winmd = Resolve-Win32Winmd $Win32Winmd
if (-not (Test-Path -LiteralPath $Win32Winmd -PathType Leaf)) {
    throw "Windows.Win32.winmd was not found: $Win32Winmd"
}

$codegenCandidate = Resolve-CallerPath $Codegen
if (Test-Path -LiteralPath $codegenCandidate -PathType Leaf) {
    $codegenCommand = $codegenCandidate
} else {
    $codegenCommand = (Get-Command $Codegen -ErrorAction Stop).Source
}

$output = Join-Path $PSScriptRoot "generated"
if (Test-Path -LiteralPath $output) {
    Remove-Item -LiteralPath $output -Recurse -Force
}

$targets = @(
    "Windows.Win32.Foundation.Apis",
    "Windows.Win32.System.Registry.Apis",
    "Windows.Win32.System.SystemInformation.Apis",
    "Windows.Win32.Graphics.Gdi.Apis",
    "Windows.Win32.Storage.FileSystem.Apis",
    "Windows.Win32.System.Pipes.Apis",
    "Windows.Win32.System.Threading.Apis",
    "Windows.Win32.Security.Cryptography.Apis",
    "Windows.Win32.UI.Shell.Apis",
    "Windows.Win32.UI.WindowsAndMessaging.Apis",
    "Windows.Win32.System.Com.IMalloc",
    "Windows.Win32.UI.Shell.IShellLinkW"
) -join ","

& $codegenCommand generate `
    --winmd $Win32Winmd `
    --class-name $targets `
    --lang py `
    --emit-wheel `
    --output $output
if ($LASTEXITCODE -ne 0) {
    throw "dynwinrt-codegen failed with exit code $LASTEXITCODE"
}

Write-Host "Generated unified Flat Win32 + Classic COM wheel in $output\dist"
Write-Host "Install into the sample interpreter with: python -m pip install (Get-ChildItem `"$output\dist\*.whl`").FullName"
