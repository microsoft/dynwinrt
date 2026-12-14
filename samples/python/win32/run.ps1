#!/usr/bin/env pwsh

param(
    [string]$Python = "python"
)

$ErrorActionPreference = "Stop"

$distDir = Join-Path $PSScriptRoot "generated\dist"
$wheels = @(
    if (Test-Path -LiteralPath $distDir -PathType Container) {
        Get-ChildItem -LiteralPath $distDir -Filter "*.whl" -File
    }
)
if ($wheels.Count -ne 1) {
    throw "Expected one generated wheel under '$distDir'. Run generate.ps1 first."
}

if (-not [System.IO.Path]::IsPathRooted($Python)) {
    $callerPython = Join-Path (Get-Location).Path $Python
    if (Test-Path -LiteralPath $callerPython -PathType Leaf) {
        $Python = [System.IO.Path]::GetFullPath($callerPython)
    }
}

$wheelPath = $wheels[0].FullName

& $Python -c "import dynwinrt" 2>$null
if ($LASTEXITCODE -eq 0) {
    & $Python -m pip install --no-deps --force-reinstall --quiet $wheelPath
} else {
    & $Python -m pip install $wheelPath
}
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

& $Python (Join-Path $PSScriptRoot "app.py")
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
