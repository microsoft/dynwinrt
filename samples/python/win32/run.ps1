#!/usr/bin/env pwsh

[CmdletBinding(PositionalBinding = $false)]
param(
    [ValidateNotNullOrEmpty()]
    [string]$Python = "python",
    [ValidateSet("app", "tray")][string]$Sample = "app",
    [Parameter(ValueFromRemainingArguments)]
    [string[]]$SampleArgs = @()
)

$ErrorActionPreference = "Stop"

# Position 0 would also consume a leading tray option such as --seconds.
if ($SampleArgs.Count -and -not $SampleArgs[0].StartsWith("-")) {
    if ($PSBoundParameters.ContainsKey("Python")) {
        throw "Specify the interpreter either positionally or with -Python, not both."
    }
    $Python = $SampleArgs[0]
    $SampleArgs = @($SampleArgs | Select-Object -Skip 1)
}

# Reject stray interpreter paths before installing into the selected environment.
for ($i = 0; $i -lt $SampleArgs.Count; $i++) {
    $arg = $SampleArgs[$i]
    if ($Sample -ne "tray") {
        throw "Unexpected argument for app: $arg"
    }
    if ($arg -cin "--seconds", "--icon") {
        $i++
        if ($i -ge $SampleArgs.Count -or $SampleArgs[$i].StartsWith("--")) {
            throw "Missing value for $arg."
        }
    } elseif ($arg -cnotmatch '^--(seconds|icon)=' -and $arg -cnotin "--help", "-h") {
        throw "Unexpected argument '$arg'. Put the interpreter first or use -Python."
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

if ($Sample -eq "tray") {
    & $Python (Join-Path $PSScriptRoot "tray_icon.py") @SampleArgs
} else {
    & $Python (Join-Path $PSScriptRoot "app.py")
}
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
