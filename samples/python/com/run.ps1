#!/usr/bin/env pwsh

[CmdletBinding(PositionalBinding = $false)]
param(
    [ValidateNotNullOrEmpty()]
    [string]$Python = "python",
    [ValidateSet("uia", "wmi", "shell")][string]$Sample = "uia",
    [Parameter(ValueFromRemainingArguments)]
    [string[]]$SampleArgs = @()
)

$ErrorActionPreference = "Stop"
if ($SampleArgs.Count -and -not $SampleArgs[0].StartsWith("-")) {
    if ($PSBoundParameters.ContainsKey("Python")) {
        throw "Specify the interpreter either positionally or with -Python, not both."
    }
    $Python = $SampleArgs[0]
    $SampleArgs = @($SampleArgs | Select-Object -Skip 1)
}
if ($SampleArgs.Count) {
    throw "Unexpected argument for ${Sample}: $($SampleArgs[0])"
}
if (-not [System.IO.Path]::IsPathRooted($Python)) {
    $callerPython = Join-Path (Get-Location).Path $Python
    if (Test-Path -LiteralPath $callerPython -PathType Leaf) {
        $Python = [System.IO.Path]::GetFullPath($callerPython)
    }
}

$distDir = Join-Path $PSScriptRoot "generated\dist"
$wheels = @(
    if (Test-Path -LiteralPath $distDir -PathType Container) {
        Get-ChildItem -LiteralPath $distDir -Filter "*.whl" -File
    }
)
if ($wheels.Count -ne 1) {
    throw "Expected one generated wheel under '$distDir'. Run generate.ps1 first."
}
& $Python -c "import dynwinrt" 2>$null
if ($LASTEXITCODE -eq 0) {
    & $Python -m pip install --no-deps --force-reinstall --quiet $wheels[0].FullName
} else {
    & $Python -m pip install $wheels[0].FullName
}
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$scripts = @{ uia = "uia_inspector.py"; wmi = "wmi_system_info.py"; shell = "shell_shortcut.py" }
& $Python (Join-Path $PSScriptRoot $scripts[$Sample])
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
