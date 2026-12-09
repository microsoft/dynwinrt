# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

param(
    [Parameter(Mandatory = $true)][string]$Python,
    [Parameter(Mandatory = $true)][string]$WheelDirectory,
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][string]$PythonPackageVersion,
    [Parameter(Mandatory = $true)][ValidateSet('x64', 'arm64')][string]$Architecture
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$root = Join-Path $repoRoot ".python-release\codegen-$Architecture"
Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
New-Item $root -ItemType Directory -Force | Out-Null

& $Python -m venv (Join-Path $root 'venv')
$venvPython = Join-Path $root 'venv\Scripts\python.exe'
& $venvPython -m pip install --disable-pip-version-check --no-index `
    --find-links $WheelDirectory "dynwinrt-codegen==$PythonPackageVersion"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$scripts = Join-Path $root 'venv\Scripts'
$env:PATH = "$scripts;$env:SystemRoot\System32;$env:SystemRoot"
if (Get-Command cargo -ErrorAction SilentlyContinue) {
    throw 'cargo must not be visible to the codegen wheel consumer'
}
if (Get-Command rustc -ErrorAction SilentlyContinue) {
    throw 'rustc must not be visible to the codegen wheel consumer'
}

$codegen = Join-Path $scripts 'dynwinrt-codegen.exe'
$jsOutput = Join-Path $root 'generated_js'
$pyOutput = Join-Path $root 'generated_py'
& $codegen generate --namespace Windows.Foundation --class-name Uri `
    --lang js --output $jsOutput
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
& $codegen generate --namespace Windows.Foundation --class-name Uri `
    --lang py --output $pyOutput
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

if (-not (Get-ChildItem $jsOutput -Filter *.js -File -Recurse) -or
    -not (Get-ChildItem $jsOutput -Filter *.d.ts -File -Recurse)) {
    throw 'The installed codegen wheel did not generate JS and TypeScript declarations'
}
if (-not (Get-ChildItem $pyOutput -Filter *.py -File -Recurse) -or
    -not (Get-ChildItem $pyOutput -Filter *.pyi -File -Recurse) -or
    -not (Test-Path (Join-Path $pyOutput 'pyproject.toml'))) {
    throw 'The installed codegen wheel did not generate a typed Python package'
}

$expectedRuntimeFloor = ($PythonPackageVersion -split '\+', 2)[0]
if (-not $expectedRuntimeFloor) {
    throw "PythonPackageVersion '$PythonPackageVersion' does not contain a public PEP 440 version"
}
$manifest = Get-Content (Join-Path $pyOutput 'pyproject.toml') -Raw
if ($manifest -notmatch [regex]::Escape("dependencies = [`"dynwinrt>=$expectedRuntimeFloor,<")) {
    throw "Generated package does not declare a compatible dynwinrt>=$expectedRuntimeFloor range (PythonPackageVersion=$PythonPackageVersion)"
}
if ($manifest -notmatch 'requires = \[\]' -or $manifest -notmatch 'build-backend = "_dynwinrt_build"') {
    throw 'Generated package does not configure the zero-dependency PEP 517 backend'
}
if (-not (Test-Path (Join-Path $pyOutput '_dynwinrt_build.py'))) {
    throw 'Generated package is missing _dynwinrt_build.py'
}
Write-Host "Standalone $Architecture codegen wheel ($Version / PEP 440 $PythonPackageVersion) consumed without cargo or rustc"
