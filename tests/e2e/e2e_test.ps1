#!/usr/bin/env pwsh
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.
#
# E2E test orchestrator: build, generate, run language-specific runners, collect results.
# Test logic lives in runners/py_runner.py, runners/ts_runner.ts, runners/com/*.mjs,
# runners/com_py/*.py, runners/win32/*.mjs, runners/win32_py/*.py, and
# runners/implementation_{py.py,js.mjs}.
#
# Usage:
#   .\tests\e2e\e2e_test.ps1                    # Full (build + generate + test)
#   .\tests\e2e\e2e_test.ps1 -SkipBuild         # Skip build step
#   .\tests\e2e\e2e_test.ps1 -SkipBuild -Codegen C:\artifacts\dynwinrt-codegen.exe
#   .\tests\e2e\e2e_test.ps1 -Lang py           # Python WinRT only
#   .\tests\e2e\e2e_test.ps1 -Lang ts           # TypeScript WinRT only
#   .\tests\e2e\e2e_test.ps1 -Lang com          # Classic COM (JS) only
#   .\tests\e2e\e2e_test.ps1 -Lang com-py       # Classic COM (Python) only
#   .\tests\e2e\e2e_test.ps1 -Lang win32        # Contract-driven flat Win32 (JS) only
#   .\tests\e2e\e2e_test.ps1 -Lang win32-py     # Contract-driven flat Win32 (Python) only
#   .\tests\e2e\e2e_test.ps1 -SkipBuild -Suite implementations -Lang py,ts -KeepGenerated
#   .\tests\e2e\e2e_test.ps1 -SkipBuild -Suite standard  # Existing WinRT/COM cases only

param(
    [switch]$SkipBuild,
    [switch]$KeepGenerated,
    [string]$CargoProfile = "release",
    [string]$CargoTarget,
    [ValidateNotNullOrEmpty()]
    [string]$Codegen = $env:DYNWINRT_CODEGEN,
    [string]$Python,
    [ValidateSet("all", "standard", "implementations")]
    [string]$Suite = "all",
    [ValidateSet("py", "ts", "com", "com-py", "win32", "win32-py")]
    [string[]]$Lang = @("py", "ts", "com", "com-py", "win32", "win32-py")
)

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "codegen.ps1")
. (Join-Path $PSScriptRoot "typecheck.ps1")
$codegenInvocation = Get-CodegenInvocation -Codegen $Codegen -CargoProfile $CargoProfile -CargoTarget $CargoTarget
$codegenCommand = $codegenInvocation.Command
$codegenArguments = $codegenInvocation.Arguments
$codegenOptions = if ($Codegen) { @{ Codegen = $codegenCommand } } else { @{} }
$langWasExplicit = $PSBoundParameters.ContainsKey("Lang")
if ($Suite -eq "implementations") {
    $Lang = @($Lang | Where-Object { $_ -in @("py", "ts") })
    if ($Lang.Count -eq 0) { throw "The implementations suite requires -Lang py and/or ts." }
}
$root = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$specsFile = Join-Path $PSScriptRoot "e2e_specs.json"
$e2eDir = Join-Path $PSScriptRoot "e2e_generated"
$runnersDir = Join-Path $PSScriptRoot "runners"
$pyBindingsDir = Join-Path $e2eDir "python_bindings"
$comBindingsDir = Join-Path $e2eDir "com"
$comShellDir = Join-Path $comBindingsDir "shell"
$comInteropDir = Join-Path $comBindingsDir "interop"
$comWicDir = Join-Path $comBindingsDir "wic"
$comStreamDir = Join-Path $comBindingsDir "stream"
$comAutomationDir = Join-Path $comBindingsDir "automation"
$comInfrastructureDir = Join-Path $comBindingsDir "infrastructure"
$comSmtcDir = Join-Path $comBindingsDir "smtc"
$comPyBindingsDir = Join-Path $e2eDir "com_py"
$comPyWinrtDir = Join-Path $e2eDir "com_py_winrt"
$win32BindingsDir = Join-Path $e2eDir "win32"
$win32PyBindingsDir = Join-Path $e2eDir "win32_py"
[string[]]$cargoProfileArgs = @(
    if ($CargoProfile -eq "release") {
        "--release"
    } else {
        "--profile"
        $CargoProfile
    }
)
[string[]]$cargoTargetArgs = @(
    if ($CargoTarget) {
        "--target"
        $CargoTarget
    }
)

$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"

Write-Host "=== dynwinrt E2E Test ===" -ForegroundColor Cyan

# --------------------------------------------------------------------------
# Detect available tools
# --------------------------------------------------------------------------
$venvPython = Join-Path $root "bindings\py\.venv\Scripts\python.exe"
$pythonExe = if ($Python) {
    if (-not (Test-Path -LiteralPath $Python -PathType Leaf)) {
        throw "Configured -Python does not exist: $Python"
    }
    (Resolve-Path -LiteralPath $Python).Path
} elseif ($env:DYNWINRT_TEST_PYTHON) {
    if (-not (Test-Path -LiteralPath $env:DYNWINRT_TEST_PYTHON -PathType Leaf)) {
        throw "Configured DYNWINRT_TEST_PYTHON does not exist: $($env:DYNWINRT_TEST_PYTHON)"
    }
    (Resolve-Path -LiteralPath $env:DYNWINRT_TEST_PYTHON).Path
} elseif (Test-Path -LiteralPath $venvPython -PathType Leaf) {
    (Resolve-Path -LiteralPath $venvPython).Path
} else {
    (Get-Command python -ErrorAction SilentlyContinue).Source
}
$hasPython = [bool]$pythonExe
$hasNode = [bool](Get-Command node -ErrorAction SilentlyContinue)

if (("py" -in $Lang -or "com-py" -in $Lang -or "win32-py" -in $Lang) -and -not $hasPython) {
    Write-Host "  SKIP Python E2E (not installed)" -ForegroundColor DarkYellow
    $Lang = @($Lang | Where-Object { $_ -notin @("py", "com-py", "win32-py") })
}
if (("ts" -in $Lang -or "com" -in $Lang -or "win32" -in $Lang) -and -not $hasNode) {
    Write-Host "  SKIP JavaScript E2E (Node.js not installed)" -ForegroundColor DarkYellow
    $Lang = @($Lang | Where-Object { $_ -notin @("ts", "com", "win32") })
}

function Find-Win32Winmd {
    if ($env:DYNWINRT_WIN32_WINMD) {
        if (-not (Test-Path -LiteralPath $env:DYNWINRT_WIN32_WINMD -PathType Leaf)) {
            throw "Configured DYNWINRT_WIN32_WINMD does not exist: $($env:DYNWINRT_WIN32_WINMD)"
        }
        return (Resolve-Path -LiteralPath $env:DYNWINRT_WIN32_WINMD).Path
    }

    if ($env:USERPROFILE) {
        $nugetRoot = Join-Path $env:USERPROFILE ".nuget\packages"
        if (Test-Path -LiteralPath $nugetRoot -PathType Container) {
            $candidate = Get-ChildItem -LiteralPath $nugetRoot -Directory -Filter "microsoft.windows.sdk.win32metadata*" -ErrorAction SilentlyContinue |
                ForEach-Object {
                    Get-ChildItem -LiteralPath $_.FullName -Filter "Windows.Win32.winmd" -File -Recurse -ErrorAction SilentlyContinue
                } |
                Sort-Object LastWriteTime -Descending |
                Select-Object -First 1
            if ($candidate) { return $candidate.FullName }
        }
    }
    return $null
}

$windowsWinmd = $null
if ($env:DYNWINRT_WINDOWS_WINMD) {
    if (-not (Test-Path -LiteralPath $env:DYNWINRT_WINDOWS_WINMD -PathType Leaf)) {
        throw "Configured DYNWINRT_WINDOWS_WINMD does not exist: $($env:DYNWINRT_WINDOWS_WINMD)"
    }
    $windowsWinmd = (Resolve-Path -LiteralPath $env:DYNWINRT_WINDOWS_WINMD).Path
}
[string[]]$windowsWinmdArgs = @(
    if ($windowsWinmd) {
        "--winmd"
        $windowsWinmd
    }
)

$win32Winmd = $null
if ("com" -in $Lang -or "com-py" -in $Lang -or "win32" -in $Lang -or "win32-py" -in $Lang) {
    $win32Winmd = Find-Win32Winmd
    if (-not $win32Winmd) {
        if ($langWasExplicit -or $env:DYNWINRT_REQUIRE_WIN32_METADATA -eq "1") {
            Write-Error "Classic COM and flat Win32 E2E require Windows.Win32.winmd. Set DYNWINRT_WIN32_WINMD or install Microsoft.Windows.SDK.Win32Metadata."
            exit 1
        }
        Write-Host "  SKIP Classic COM and flat Win32 (Windows.Win32.winmd not found)" -ForegroundColor DarkYellow
        $Lang = @($Lang | Where-Object { $_ -notin @("com", "com-py", "win32", "win32-py") })
    } else {
        $env:DYNWINRT_WIN32_WINMD = $win32Winmd
        Write-Host "  Win32 metadata: $win32Winmd"
    }
}

if ($Lang.Count -eq 0) { Write-Error "No languages available"; exit 1 }

if ("py" -in $Lang -or "com-py" -in $Lang -or "win32-py" -in $Lang) {
    $pyrightPreflight = Resolve-PyrightExecutable
    if (-not $pyrightPreflight.Ok) {
        Write-Error $pyrightPreflight.Error
        exit 1
    }
}

function Invoke-ProcessRunner([string]$executable, [string]$runnerPath, [string[]]$runnerArguments = @(), [int]$timeoutSeconds = 180) {
    $start = [System.Diagnostics.ProcessStartInfo]::new($executable)
    $start.UseShellExecute = $false
    $start.ArgumentList.Add($runnerPath)
    foreach ($argument in $runnerArguments) { $start.ArgumentList.Add($argument) }
    $process = [System.Diagnostics.Process]::Start($start)
    try {
        if (-not $process.WaitForExit($timeoutSeconds * 1000)) {
            Write-Host "TIMEOUT: $runnerPath exceeded ${timeoutSeconds}s" -ForegroundColor Red
            Stop-Process -Id $process.Id -Force
            $process.WaitForExit()
            return 124
        }
        return $process.ExitCode
    } finally {
        $process.Dispose()
    }
}

function Invoke-NodeRunner([string]$runnerPath, [string[]]$runnerArguments = @(), [int]$timeoutSeconds = 180) {
    return Invoke-ProcessRunner (Get-Command node).Source $runnerPath $runnerArguments $timeoutSeconds
}

function Invoke-PythonRunner([string]$runnerPath, [string[]]$runnerArguments = @(), [int]$timeoutSeconds = 180) {
    $arguments = @($runnerPath) + $runnerArguments
    return Invoke-ProcessRunner $pythonExe (Join-Path $runnersDir "runtime_diagnostics.py") $arguments $timeoutSeconds
}

# --------------------------------------------------------------------------
# Build (optional)
# --------------------------------------------------------------------------
if (-not $SkipBuild) {
    Write-Host "`n--- Build ---" -ForegroundColor Yellow

    if (-not $Codegen) {
        & cargo build -p dynwinrt-codegen @cargoProfileArgs @cargoTargetArgs
        if ($LASTEXITCODE -ne 0) { Write-Error "dynwinrt-codegen build failed"; exit 1 }
    }

    if ("py" -in $Lang -or "com-py" -in $Lang -or "win32-py" -in $Lang) {
        Push-Location (Join-Path $root "bindings\py")
        if (-not $Python -and -not $env:DYNWINRT_TEST_PYTHON) {
            $venvPython = Join-Path (Get-Location) ".venv\Scripts\python.exe"
            if (-not (Test-Path $venvPython)) {
                & $pythonExe -m venv .venv
                if ($LASTEXITCODE -ne 0) { Write-Error "Python virtual environment creation failed"; exit 1 }
                & $venvPython -m pip install pytest maturin mypy "coverage>=7.15,<8" --quiet
                if ($LASTEXITCODE -ne 0) { Write-Error "Python test dependency installation failed"; exit 1 }
            }
            $pythonExe = (Resolve-Path -LiteralPath $venvPython).Path
        }
        [string[]]$maturinProfileArgs = @(
            if ($CargoProfile -eq "release") {
                "--release"
            } else {
                "--profile"
                $CargoProfile
            }
        )
        & $pythonExe -m maturin build @maturinProfileArgs @cargoTargetArgs --quiet 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) { Write-Error "maturin build failed"; exit 1 }
        $wheelDir = if ($env:CARGO_TARGET_DIR) { Join-Path $env:CARGO_TARGET_DIR "wheels" } else { Join-Path $root "target\wheels" }
        $whl = (Get-ChildItem (Join-Path $wheelDir "*.whl") | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName
        if (-not $whl) { Write-Error "No wheel found after maturin build"; exit 1 }
        & $pythonExe -m pip install $whl --force-reinstall --quiet 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) { Write-Error "pip install failed"; exit 1 }
        Pop-Location
    }

    if ("ts" -in $Lang -or "com" -in $Lang -or "win32" -in $Lang) {
        Push-Location (Join-Path $root "bindings\js")
        npm install --quiet 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) { Write-Error "npm install failed"; exit 1 }
        $napi = Join-Path $root "bindings\js\node_modules\.bin\napi.cmd"
        if (-not (Test-Path -LiteralPath $napi)) { Write-Error "NAPI CLI is missing: $napi"; exit 1 }
        # NAPI uses --profile literally as the artifact directory. Cargo's
        # built-in dev profile writes to debug, so let NAPI select its default
        # debug build rather than looking for a nonexistent target/.../dev DLL.
        [string[]]$napiProfileArgs = @(
            if ($CargoProfile -eq "release") { "--release" }
            elseif ($CargoProfile -ne "dev") { "--profile"; $CargoProfile }
        )
        & $napi build --no-const-enum --platform @napiProfileArgs @cargoTargetArgs -o dist 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) { Write-Error "napi build failed"; exit 1 }
        npm run build:entrypoints --silent
        if ($LASTEXITCODE -ne 0) { Write-Error "runtime entrypoint generation failed"; exit 1 }
        Pop-Location
    }
}

# Focused and full suites share preparation. Branch before reading or deleting
# any standard fixtures, preserving their retained output in focused runs.
if ($Suite -eq "implementations") {
    & (Join-Path $PSScriptRoot "implementation_test.ps1") `
        -Lang $Lang -Python $pythonExe -CargoProfile $CargoProfile -CargoTarget $CargoTarget `
        @codegenOptions -KeepGenerated:$KeepGenerated
    exit $LASTEXITCODE
}

# --------------------------------------------------------------------------
# Read specs & determine what to generate
# --------------------------------------------------------------------------
$specs = (Get-Content $specsFile -Raw | ConvertFrom-Json).specs
$skipped = $specs | Where-Object { $_.skip_reason }
$active = $specs | Where-Object { -not $_.skip_reason }

if ($skipped) {
    foreach ($s in $skipped) {
        Write-Host "  SKIP $($s.namespace).$($s.class): $($s.skip_reason)" -ForegroundColor DarkYellow
    }
}

# --------------------------------------------------------------------------
# Generate code
# --------------------------------------------------------------------------
if (Test-Path $e2eDir) { Remove-Item -Recurse -Force $e2eDir }

function Generate($lang, $outDir) {
    $langSpecs = $active | Where-Object { ($(if ($_.langs) { $_.langs } else { @("py","ts") })) -contains $lang }
    # codegen now uses "js" instead of "ts" — map accordingly
    $codegenLang = if ($lang -eq "ts") { "js" } else { $lang }
    $byNs = @{}
    foreach ($s in $langSpecs) {
        if (-not $byNs[$s.namespace]) { $byNs[$s.namespace] = @() }
        $classes = @($s.class)
        if ($s.extra_classes) { $classes += $s.extra_classes }
        $byNs[$s.namespace] += $classes
    }
    foreach ($ns in ($byNs.Keys | Sort-Object)) {
        $classes = ($byNs[$ns] | Select-Object -Unique) -join ","
        Write-Host "  $lang`: $ns [$classes]"
        & $codegenCommand @codegenArguments generate `
            @windowsWinmdArgs `
            --namespace $ns `
            --class-name $classes `
            --lang $codegenLang `
            --output $outDir
        if ($LASTEXITCODE -ne 0) { Write-Error "Generation failed: $ns ($lang)"; exit 1 }
    }
}

foreach ($l in @($Lang | Where-Object { $_ -in @("py", "ts") })) {
    Write-Host "`n--- Generate ($l) ---" -ForegroundColor Yellow
    $outDir = if ($l -eq "py") { $pyBindingsDir } else { Join-Path $e2eDir $l }
    Generate $l $outDir
}

# The flat Win32 factory tests also consume generated Classic COM projections.
$factoryInterfaces = @(
    "Windows.Win32.System.Com.IStream",
    "Windows.Win32.System.Com.IBindCtx",
    "Windows.Win32.Media.MediaFoundation.IMFSample",
    "Windows.Win32.UI.Shell.IShellItem",
    "Windows.Win32.Graphics.Direct2D.ID2D1Factory",
    "Windows.Win32.Graphics.DirectWrite.IDWriteFactory",
    "Windows.Win32.Graphics.DirectWrite.IDWriteFontCollection"
)
if ("com" -in $Lang -or "win32" -in $Lang) {
    $comRuntimeImport = "../../../../../../bindings/js/dist/com.js"
    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --class-name ($factoryInterfaces -join ",") `
        --output $comStreamDir `
        --import-name $comRuntimeImport
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM factory interface generation failed"; exit 1 }
}

$uiaWmiClasses = @(
    # CUIAutomation has no projected default interface. Activate it by CLSID.
    "Windows.Win32.UI.Accessibility.IUIAutomation",
    "Windows.Win32.UI.Accessibility.IUIAutomation6",
    "Windows.Win32.UI.Accessibility.IUIAutomationElement",
    "Windows.Win32.UI.Accessibility.IUIAutomationCondition",
    "Windows.Win32.UI.Accessibility.IUIAutomationAndCondition",
    "Windows.Win32.UI.Accessibility.IUIAutomationOrCondition",
    "Windows.Win32.System.Wmi.WbemLocator",
    "Windows.Win32.System.Wmi.WbemContext",
    "Windows.Win32.System.Wmi.IWbemLocator",
    "Windows.Win32.System.Wmi.IWbemServices",
    "Windows.Win32.System.Wmi.IEnumWbemClassObject",
    "Windows.Win32.System.Wmi.IWbemClassObject",
    "Windows.Win32.System.Wmi.IWbemQualifierSet"
)

if ("com" -in $Lang) {
    Write-Host "`n--- Generate (Classic COM) ---" -ForegroundColor Yellow
    $winrtRuntimeImport = "../../../../../bindings/js/dist/winrt.js"

    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --namespace Windows.Win32.UI.Shell `
        --class-name "TaskbarList,IShellLinkW,IShellItem2,IDataTransferManagerInterop,FileOperation,FileOpenDialog,IFileDialogEvents" `
        --output $comShellDir `
        --import-name $comRuntimeImport
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM Shell generation failed"; exit 1 }

    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --namespace Windows.Win32.System.Com `
        --class-name IPersistFile `
        --output $comShellDir `
        --import-name $comRuntimeImport
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM persistence generation failed"; exit 1 }

    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --namespace Windows.Win32.UI.Shell.PropertiesSystem `
        --class-name IPropertyStore `
        --output $comShellDir `
        --import-name $comRuntimeImport
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM property store generation failed"; exit 1 }

    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --namespace Windows.Win32.System.WinRT `
        --class-name ISystemMediaTransportControlsInterop `
        --output $comInteropDir `
        --import-name $comRuntimeImport
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM interop generation failed"; exit 1 }

    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --namespace Windows.Win32.Graphics.Imaging `
        --class-name "IWICImagingFactory,IWICBitmap,IWICStream,IWICBitmapLock,IWICBitmapEncoder,IWICBitmapFrameEncode,IWICPalette,IWICMetadataReader,IWICMetadataWriter" `
        --output $comWicDir `
        --import-name $comRuntimeImport
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM WIC generation failed"; exit 1 }

    $automationClasses = @(
        "Windows.Win32.System.Com.IDispatch",
        "Windows.Win32.System.Com.StructuredStorage.IPropertyBag",
        "Windows.Win32.System.Ole.IEnumVARIANT",
        "Windows.Win32.System.Wmi.IWbemContext"
    ) + $uiaWmiClasses
    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --class-name ($automationClasses -join ",") `
        --output $comAutomationDir `
        --import-name $comRuntimeImport
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM Automation generation failed"; exit 1 }

    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --namespace Windows.Win32.System.Com `
        --class-name "IMalloc,IClassFactory,IErrorInfo,IBindCtx,IRunningObjectTable,IDataObject" `
        --output $comInfrastructureDir `
        --import-name $comRuntimeImport
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM infrastructure generation failed"; exit 1 }

    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --class-name Windows.Win32.Media.DirectShow.IMediaSeeking `
        --output $comInfrastructureDir `
        --import-name $comRuntimeImport
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM seeking generation failed"; exit 1 }

    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --namespace Windows.Win32.System.Ole `
        --class-name ICreateErrorInfo `
        --output $comInfrastructureDir `
        --import-name $comRuntimeImport
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM error-info generation failed"; exit 1 }

    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --namespace Windows.Win32.System.Ole `
        --class-name IDropTarget `
        --output $comShellDir `
        --import-name $comRuntimeImport
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM callback generation failed"; exit 1 }

    & $codegenCommand @codegenArguments generate `
        @windowsWinmdArgs `
        --namespace Windows.Media `
        --class-name SystemMediaTransportControls `
        --output $comSmtcDir `
        --import-name $winrtRuntimeImport
    if ($LASTEXITCODE -ne 0) { Write-Error "SMTC WinRT generation failed"; exit 1 }
}

if ("com-py" -in $Lang) {
    Write-Host "`n--- Generate (Classic COM Python) ---" -ForegroundColor Yellow
    $comPyClasses = @(
        "Windows.Win32.UI.Shell.TaskbarList",
        "Windows.Win32.UI.Shell.IShellLinkW",
        "Windows.Win32.UI.Shell.IDataTransferManagerInterop",
        "Windows.Win32.UI.Shell.IInitializeWithWindow",
        "Windows.Win32.UI.Shell.FileOperation",
        "Windows.Win32.UI.Shell.FileOpenDialog",
        "Windows.Win32.UI.Shell.IFileDialogEvents",
        "Windows.Win32.UI.Shell.IShellItem2",
        "Windows.Win32.System.Com.IPersistFile",
        "Windows.Win32.System.Com.ISequentialStream",
        "Windows.Win32.System.Com.IDispatch",
        "Windows.Win32.System.Com.StructuredStorage.IPropertyBag",
        "Windows.Win32.System.Wmi.IWbemContext",
        "Windows.Win32.System.Com.IDataObject",
        "Windows.Win32.System.Com.IMalloc",
        "Windows.Win32.System.Com.IRunningObjectTable",
        "Windows.Win32.System.Com.IClassFactory",
        "Windows.Win32.System.Com.IErrorInfo",
        "Windows.Win32.System.Com.IEnumString",
        "Windows.Win32.UI.Shell.PropertiesSystem.IPropertyStore",
        "Windows.Win32.System.WinRT.ISystemMediaTransportControlsInterop",
        "Windows.Win32.Graphics.Imaging.IWICImagingFactory",
        "Windows.Win32.Graphics.Imaging.IWICPalette",
        "Windows.Win32.Graphics.Imaging.IWICBitmap",
        "Windows.Win32.Graphics.Imaging.IWICStream",
        "Windows.Win32.Graphics.Imaging.IWICBitmapLock",
        "Windows.Win32.Graphics.Imaging.IWICBitmapEncoder",
        "Windows.Win32.Graphics.Imaging.IWICBitmapFrameEncode",
        "Windows.Win32.Graphics.Imaging.IWICMetadataReader",
        "Windows.Win32.Graphics.Imaging.IWICMetadataWriter",
        "Windows.Win32.Media.DirectShow.IMediaSeeking",
        "Windows.Win32.Graphics.Direct3D11.ID3DX11FFT",
        "Windows.Win32.System.Ole.ICreateErrorInfo",
        "Windows.Win32.System.Ole.IDropTarget",
        "Windows.Win32.Media.Audio.IAudioClient",
        "Windows.Win32.Media.Audio.IAudioRenderClient",
        "Windows.Win32.Media.Audio.IAudioCaptureClient",
        "Windows.Win32.Media.MediaFoundation.IMFMediaBuffer",
        "Windows.Win32.Media.Audio.ActivateAudioInterfaceAsync"
    ) + $factoryInterfaces + $uiaWmiClasses
    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --class-name ($comPyClasses -join ",") `
        --lang py `
        --output $comPyBindingsDir
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM Python generation failed"; exit 1 }

    & $codegenCommand @codegenArguments generate `
        @windowsWinmdArgs `
        --class-name "Windows.Media.SystemMediaTransportControls,Windows.Storage.Pickers.FileOpenPicker" `
        --lang py `
        --output $comPyWinrtDir
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM Python WinRT interop generation failed"; exit 1 }
} elseif ("win32-py" -in $Lang) {
    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --class-name ($factoryInterfaces -join ",") `
        --lang py `
        --output $comPyBindingsDir
    if ($LASTEXITCODE -ne 0) { Write-Error "Classic COM Python factory interface generation failed"; exit 1 }
}

# --------------------------------------------------------------------------
$win32Namespaces = @(
    "Windows.Win32.System.Registry",
    "Windows.Win32.System.SystemInformation",
    "Windows.Win32.System.LibraryLoader",
    "Windows.Win32.Graphics.Gdi",
    "Windows.Win32.Graphics.Direct2D",
    "Windows.Win32.Graphics.DirectWrite",
    "Windows.Win32.System.Threading",
    "Windows.Win32.System.Com",
    "Windows.Win32.Networking.Ldap",
    "Windows.Win32.Networking.WinSock",
    "Windows.Win32.NetworkManagement.IpHelper",
    "Windows.Win32.Graphics.GdiPlus",
    "Windows.Win32.Media.MediaFoundation",
    "Windows.Win32.System.Pipes",
    "Windows.Win32.System.Diagnostics.ToolHelp",
    "Windows.Win32.Storage.FileSystem",
    "Windows.Win32.UI.Shell",
    "Windows.Win32.UI.WindowsAndMessaging",
    "Windows.Win32.Security.Cryptography",
    "Windows.Win32.Security.Authorization"
)
$win32Classes = $win32Namespaces | ForEach-Object { "$_.Apis" }

# The COM runners acquire monikers and Shell items through generated Win32 factories.
$comFactoryClasses = @("Windows.Win32.System.Com.Apis", "Windows.Win32.UI.Shell.Apis")
if ("win32" -in $Lang -or "com" -in $Lang) {
    $jsClasses = if ("win32" -in $Lang) { $win32Classes } else { $comFactoryClasses }
    Write-Host "`n--- Generate contract-driven flat Win32 (JS) ---" -ForegroundColor Yellow
    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --class-name ($jsClasses -join ",") `
        --output $win32BindingsDir `
        --import-name "../../../../bindings/js/dist/win32.js"
    if ($LASTEXITCODE -ne 0) { Write-Error "Flat Win32 contract generation failed"; exit 1 }
}

if ("win32-py" -in $Lang -or "com-py" -in $Lang) {
    $pyClasses = if ("win32-py" -in $Lang) { $win32Classes } else { $comFactoryClasses }
    Write-Host "`n--- Generate contract-driven flat Win32 (Python) ---" -ForegroundColor Yellow
    & $codegenCommand @codegenArguments generate `
        --winmd $win32Winmd `
        --class-name ($pyClasses -join ",") `
        --lang py `
        --emit-wheel `
        --output $win32PyBindingsDir
    if ($LASTEXITCODE -ne 0) { Write-Error "Flat Win32 Python generation failed"; exit 1 }
}

# Run language-specific runners
# --------------------------------------------------------------------------
$totalPass = 0
$totalFail = 0
$allResults = @()

if ("py" -in $Lang) {
    Write-Host "`n--- Generated Python name check ---" -ForegroundColor Yellow
    & $pythonExe (Join-Path $PSScriptRoot "check_generated_python.py") $pyBindingsDir
    if ($LASTEXITCODE -ne 0) { Write-Error "Generated Python name check failed"; exit 1 }

    Write-Host "`n--- Python static type check ---" -ForegroundColor Yellow
    $pyTypecheck = Invoke-StrictPythonTypecheck `
        -PythonExe $pythonExe `
        -GeneratedProjectDir $pyBindingsDir `
        -ConsumerFile (Join-Path $PSScriptRoot "typecheck\python_generated_api.py") `
        -WorkingDir $e2eDir
    if (-not $pyTypecheck.Ok) { Write-Error $pyTypecheck.Error; exit 1 }

    Write-Host "`n--- Python E2E ---" -ForegroundColor Yellow
    $pyResult = Join-Path $e2eDir "results_py.json"
    & $pythonExe (Join-Path $runnersDir "py_runner.py") `
        --specs $specsFile `
        --generated $pyBindingsDir `
        --output $pyResult
    if ($LASTEXITCODE -ne 0) { $totalFail++ } else { $totalPass++ }
    if (Test-Path $pyResult) { $allResults += (Get-Content $pyResult -Raw | ConvertFrom-Json) }
    & $pythonExe (Join-Path $runnersDir "implementation_py.py") `
        --generated $pyBindingsDir --cases "management_handle,property_views,multi_interface_lifetime,memory_buffer_event" `
        --output (Join-Path $e2eDir "standard_implementation_py.json")
    if ($LASTEXITCODE -ne 0) { $totalFail++ } else { $totalPass++ }
}

if ("ts" -in $Lang) {
    Write-Host "`n--- TypeScript static type check ---" -ForegroundColor Yellow
    $tsBindingsDir = Join-Path $e2eDir "ts"
    # Both Node runners (including coverage) must resolve the same package and subpaths.
    $scope = Join-Path $e2eDir "node_modules\@microsoft"
    New-Item -ItemType Directory -Path $scope -Force | Out-Null
    New-Item -ItemType Junction -Path (Join-Path $scope "dynwinrt") -Target (Join-Path $root "bindings\js") | Out-Null
    $tsTypecheck = Invoke-StrictTypeScriptTypecheck `
        -Root $root `
        -WorkingDir $e2eDir `
        -ConfigFileName "tsconfig.ts.json" `
        -Include @("ts/**/*.d.ts", "../typecheck/ts_generated_api.ts")
    if (-not $tsTypecheck.Ok) { Write-Error $tsTypecheck.Error; exit 1 }

    Write-Host "`n--- TypeScript E2E ---" -ForegroundColor Yellow
    $tsResult = Join-Path $e2eDir "results_ts.json"
    $tsx = Join-Path $root "bindings\js\node_modules\.bin\tsx.cmd"
    if (-not (Test-Path $tsx)) {
        Write-Error "TypeScript E2E requires bindings/js/node_modules/.bin/tsx.cmd. Run npm install in bindings/js first."
        exit 1
    }
    & $tsx (Join-Path $runnersDir "ts_runner.ts") `
        --specs $specsFile `
        --generated $tsBindingsDir `
        --runtime (Join-Path $root "bindings\js\dist\winrt.js") `
        --output $tsResult
    if ($LASTEXITCODE -ne 0) { $totalFail++ } else { $totalPass++ }
    if (Test-Path $tsResult) { $allResults += (Get-Content $tsResult -Raw | ConvertFrom-Json) }
    & node (Join-Path $runnersDir "implementation_js.mjs") `
        --generated $tsBindingsDir --runtime (Join-Path $root "bindings\js\dist\winrt.js") `
        --cases "management_handle,property_views,multi_interface_lifetime,memory_buffer_event" `
        --output (Join-Path $e2eDir "standard_implementation_ts.json")
    if ($LASTEXITCODE -ne 0) { $totalFail++ } else { $totalPass++ }
}

if ("com" -in $Lang) {
    Write-Host "`n--- Classic COM JS 3-layer boundary check ---" -ForegroundColor Yellow
    $jsUnsafeBoundaryViolations = Get-ChildItem -Path $comBindingsDir -Recurse -File -Include *.js,*.mjs,*.d.ts |
        Where-Object {
            $_.FullName -notlike "*\com\unsafe\*" -and
            $_.FullName -notlike "$comSmtcDir\*"
        } |
        Select-String -Pattern "com-unsafe|com/unsafe" -SimpleMatch:$false
    if ($jsUnsafeBoundaryViolations) {
        $jsUnsafeBoundaryViolations | ForEach-Object { Write-Host $_.ToString() -ForegroundColor Red }
        Write-Error "Safe generated JS COM files must import /com or /com/abi and never /com/unsafe"
        exit 1
    }

    Write-Host "`n--- Classic COM TypeScript static type check ---" -ForegroundColor Yellow
    $comTypecheck = Invoke-StrictTypeScriptTypecheck `
        -Root $root `
        -WorkingDir $e2eDir `
        -ConfigFileName "tsconfig.com.json" `
        -Include @("../typecheck/ts_com_generated_api.ts")
    if (-not $comTypecheck.Ok) { Write-Error $comTypecheck.Error; exit 1 }

    Write-Host "`n--- Classic COM E2E ---" -ForegroundColor Yellow
    $comRunners = @(
        "pointer-reject-object.mjs",
        "module-commonjs.cjs",
        "taskbarlist.mjs",
        "electron-hwnd-buffer.mjs",
        "persist-file.mjs",
        "property-store.mjs",
        "shell-link-pod.mjs",
        "file-operation.mjs",
        "file-open-dialog.mjs",
        "drop-target.mjs",
        "wic-imaging-factory.mjs",
        "sequential-stream-buffer.mjs",
        "data-object.mjs",
        "automation-values.mjs",
        "metadata-values.mjs",
        "automation-dispatch.mjs",
        "automation-scripting.mjs",
        "uia-wmi.mjs",
        "com-infrastructure.mjs",
        "dtm.mjs",
        "smtc.mjs",
        "wave8-pod-handles-disposal.mjs",
        "wave8-unsafe-companion.mjs"
    )
    $comPassed = 0
    $comFailed = 0
    foreach ($runner in $comRunners) {
        Write-Host "  $runner"
        $runnerExitCode = Invoke-NodeRunner (Join-Path $runnersDir "com\$runner")
        if ($runnerExitCode -eq 0) {
            $comPassed++
        } else {
            $comFailed++
        }
    }
    if ($comFailed -eq 0) { $totalPass++ } else { $totalFail++ }
    $allResults += [pscustomobject]@{
        language = "com"
        passed = $comPassed
        total = $comRunners.Count
    }
}

if ("com-py" -in $Lang) {
    Write-Host "`n--- Generated Python Classic COM name & unsafe-boundary check ---" -ForegroundColor Yellow
    & $pythonExe (Join-Path $PSScriptRoot "check_generated_python.py") (Join-Path $comPyBindingsDir "com")
    if ($LASTEXITCODE -ne 0) { Write-Error "Generated Python Classic COM name check failed"; exit 1 }
    $comPyUnsafeDir = Join-Path $comPyBindingsDir "com\unsafe"
    $unsafeViolations = Get-ChildItem -Path (Join-Path $comPyBindingsDir "com") -Recurse -File -Include *.py,*.pyi |
        Where-Object { $_.FullName -notlike "$comPyUnsafeDir\*" } |
        Select-String -Pattern "com\.unsafe" -SimpleMatch:$false
    if ($unsafeViolations) {
        $unsafeViolations | ForEach-Object { Write-Host $_.ToString() -ForegroundColor Red }
        Write-Error "Safe generated Python COM files must never import dynwinrt.com.unsafe"
        exit 1
    }

    Write-Host "`n--- Python Classic COM static type check ---" -ForegroundColor Yellow
    $comPyTypecheck = Invoke-StrictPythonComTypecheck `
        -PythonExe $pythonExe `
        -GeneratedComRoot $comPyBindingsDir `
        -ConsumerFile (Join-Path $PSScriptRoot "typecheck\python_com_generated_api.py") `
        -WorkingDir $e2eDir
    if (-not $comPyTypecheck.Ok) { Write-Error $comPyTypecheck.Error; exit 1 }

    Write-Host "`n--- Classic COM Python E2E ---" -ForegroundColor Yellow
    $comPyRunners = @(
        "taskbarlist.py",
        "shell_link_persist.py",
        "property_store.py",
        "metadata_values.py",
        "stream.py",
        "automation_dispatch.py",
        "automation_scripting.py",
        "uia_wmi.py",
        "data_object.py",
        "wic_imaging_factory.py",
        "shell_dialogs.py",
        "sinks.py",
        "audio_completion.py",
        "com_infrastructure.py",
        "winrt_interop.py",
        "wave8_pod_handles_disposal.py",
        "wave8_unsafe_companion.py"
    )
    $comPyPassed = 0
    $comPyFailed = 0
    foreach ($runner in $comPyRunners) {
        Write-Host "  $runner"
        $runnerArgs = @("--generated", $comPyBindingsDir)
        if ($runner -eq "winrt_interop.py") {
            $runnerArgs += @("--winrt-generated", $comPyWinrtDir)
        }
        $runnerExitCode = Invoke-PythonRunner (Join-Path $runnersDir "com_py\$runner") -runnerArguments $runnerArgs
        if ($runnerExitCode -eq 0) {
            $comPyPassed++
        } else {
            $comPyFailed++
        }
    }
    if ($comPyFailed -eq 0) { $totalPass++ } else { $totalFail++ }
    $allResults += [pscustomobject]@{
        language = "com-py"
        passed = $comPyPassed
        total = $comPyRunners.Count
    }
}

if ("win32" -in $Lang) {
    Write-Host "`n--- Flat Win32 contract E2E ---" -ForegroundColor Yellow
    $tsc = Join-Path $root "bindings\js\node_modules\.bin\tsc.cmd"
    if (-not (Test-Path -LiteralPath $tsc)) { Write-Error "Flat Win32 typecheck requires the JS development dependencies."; exit 1 }
    & $tsc --noEmit --strict --target ES2022 --module NodeNext --moduleResolution NodeNext `
        --types node --typeRoots (Join-Path $root "bindings\js\node_modules\@types") `
        (Join-Path $PSScriptRoot "typecheck\win32_contracts.ts") `
        (Join-Path $PSScriptRoot "typecheck\win32_esm.mts")
    if ($LASTEXITCODE -ne 0) { Write-Error "Flat Win32 declarations failed typecheck"; exit 1 }
    $win32Runners = @("registry.mjs", "returns.mjs", "com-factories.mjs", "subsystems.mjs", "contracts.mjs", "owned-fields.mjs", "snapshot-io.mjs", "tray-icon.mjs", "enumeration.mjs", "screenshot-png.mjs", "dpapi.mjs")
    $win32Passed = 0
    foreach ($runner in $win32Runners) {
        Write-Host "  $runner"
        $arguments = if ($runner -eq "contracts.mjs") { @("--generated", $win32BindingsDir) } else { @() }
        $runnerExitCode = Invoke-NodeRunner (Join-Path $runnersDir "win32\$runner") -runnerArguments $arguments
        if ($runnerExitCode -eq 0) { $win32Passed++ }
    }
    if ($win32Passed -eq $win32Runners.Count) { $totalPass++ } else { $totalFail++ }
    $allResults += [pscustomobject]@{
        language = "win32"
        passed = $win32Passed
        total = $win32Runners.Count
    }
}

if ("win32-py" -in $Lang) {
    Write-Host "`n--- Generated Python Flat Win32 name & 3-layer boundary check ---" -ForegroundColor Yellow
    $win32PyPackageDir = Join-Path $win32PyBindingsDir "win32"
    & $pythonExe (Join-Path $PSScriptRoot "check_generated_python.py") $win32PyPackageDir
    if ($LASTEXITCODE -ne 0) { Write-Error "Generated Python Flat Win32 name check failed"; exit 1 }
    $win32PyUnsafeViolations = Get-ChildItem -Path $win32PyPackageDir -Recurse -File -Include *.py,*.pyi |
        Select-String -Pattern "win32\.unsafe" -SimpleMatch:$false
    if ($win32PyUnsafeViolations) {
        $win32PyUnsafeViolations | ForEach-Object { Write-Host $_.ToString() -ForegroundColor Red }
        Write-Error "Safe generated Python Win32 files must never import dynwinrt.win32.unsafe"
        exit 1
    }
    $win32PyAbiStubViolations = Get-ChildItem -Path $win32PyPackageDir -Recurse -File -Include *.pyi |
        Select-String -Pattern "win32\.abi" -SimpleMatch:$false
    if ($win32PyAbiStubViolations) {
        $win32PyAbiStubViolations | ForEach-Object { Write-Host $_.ToString() -ForegroundColor Red }
        Write-Error "Public generated Python Win32 .pyi stubs must never expose dynwinrt.win32.abi"
        exit 1
    }

    Write-Host "`n--- Python Flat Win32 static type check ---" -ForegroundColor Yellow
    $win32PyTypecheck = Invoke-StrictPythonWin32Typecheck `
        -PythonExe $pythonExe `
        -GeneratedWin32Root $win32PyBindingsDir `
        -GeneratedComRoot $comPyBindingsDir `
        -ConsumerFile (Join-Path $PSScriptRoot "typecheck\win32_contracts.py") `
        -WorkingDir $e2eDir
    if (-not $win32PyTypecheck.Ok) { Write-Error $win32PyTypecheck.Error; exit 1 }

    Write-Host "`n--- Flat Win32 Python E2E ---" -ForegroundColor Yellow
    $win32PyRunners = @("contracts.py", "registry.py", "returns.py", "com_factories.py", "subsystems.py", "snapshot_io.py", "tray_icon.py", "enumeration.py", "screenshot_png.py", "dpapi.py")
    $win32PyPassed = 0
    $win32PyFailed = 0
    foreach ($runner in $win32PyRunners) {
        Write-Host "  $runner"
        $runnerExitCode = Invoke-PythonRunner (Join-Path $runnersDir "win32_py\$runner") -runnerArguments @("--generated", $win32PyBindingsDir)
        if ($runnerExitCode -eq 0) {
            $win32PyPassed++
        } else {
            $win32PyFailed++
        }
    }
    if ($win32PyFailed -eq 0) { $totalPass++ } else { $totalFail++ }
    $allResults += [pscustomobject]@{
        language = "win32-py"
        passed = $win32PyPassed
        total = $win32PyRunners.Count
    }
}

if ($Suite -eq "all" -and ("py" -in $Lang -or "ts" -in $Lang)) {
    Write-Host "`n--- Generated WinRT implementations ---" -ForegroundColor Yellow
    $implementationLangs = @($Lang | Where-Object { $_ -in @("py", "ts") })
    & (Join-Path $PSScriptRoot "implementation_test.ps1") `
        -Lang $implementationLangs -Python $pythonExe `
        -CargoProfile $CargoProfile -CargoTarget $CargoTarget @codegenOptions -KeepGenerated
    if ($LASTEXITCODE -ne 0) { $totalFail++ } else { $totalPass++ }
    foreach ($l in $implementationLangs) {
        $resultPath = Join-Path $e2eDir "implementations\results_$l.json"
        if (Test-Path $resultPath) {
            $allResults += Get-Content $resultPath -Raw | ConvertFrom-Json
        }
    }
}

# --------------------------------------------------------------------------
# Summary
# --------------------------------------------------------------------------
Write-Host "`n=== Summary ===" -ForegroundColor Cyan
foreach ($r in $allResults) {
    Write-Host "  $($r.language): $($r.passed)/$($r.total) passed"
}
if ($totalFail -eq 0) {
    Write-Host "ALL PASSED" -ForegroundColor Green
    if (-not $KeepGenerated) {
        Remove-Item -Recurse -Force $e2eDir
    }
    exit 0
} else {
    Write-Host "SOME FAILED" -ForegroundColor Red
    exit 1
}
