#!/usr/bin/env pwsh
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$coverageScript = Join-Path $root "eng\coverage\coverage.ps1"
$fixture = Join-Path $root "eng\coverage\testdata\threshold-baseline"

function Assert-ExpectedFailure {
    param(
        [scriptblock]$Command,
        [string]$ExpectedMessage
    )

    try {
        & $Command
    } catch {
        $global:LASTEXITCODE = 0
        if ($_.Exception.Message -like "*$ExpectedMessage*") {
            return
        }
        throw
    }

    throw "Expected failure containing: $ExpectedMessage"
}

Write-Host "Validating default coverage thresholds against the recorded baseline..."
& $coverageScript `
    -OutputDirectory $fixture `
    -ValidateOnly

Write-Host "Validating Rust threshold failures..."
Assert-ExpectedFailure {
    & $coverageScript `
        -OutputDirectory $fixture `
        -ValidateOnly `
        -MinRustLineCoverage 47 `
        -MinPythonLineCoverage 70 `
        -MinJavaScriptLineCoverage 18
} "Rust line coverage 46.67% is below the required 47%"

Write-Host "Validating JavaScript threshold failures..."
Assert-ExpectedFailure {
    & $coverageScript `
        -OutputDirectory $fixture `
        -ValidateOnly `
        -MinRustLineCoverage 45 `
        -MinPythonLineCoverage 70 `
        -MinJavaScriptLineCoverage 19
} "JavaScript aggregate line coverage 18.77% is below the required 19%"

Write-Host "Validating Python threshold failures..."
Assert-ExpectedFailure {
    & $coverageScript `
        -OutputDirectory $fixture `
        -ValidateOnly `
        -MinPythonLineCoverage 73
} "Generated Python line coverage 72.27% is below the required 73%"

# Load report helpers without running builds or touching native binding outputs.
$ast = [Management.Automation.Language.Parser]::ParseFile($coverageScript, [ref]$null, [ref]$null)
foreach ($name in @(
    "Get-JavaScriptCoverageLayers",
    "Test-LcovSourceCovered",
    "Assert-NativeSourceCoverage",
    "Assert-MinimumCoverage",
    "Get-CoverageSummaryMarkdown",
    "Write-CoverageSummary"
)) {
    $function = $ast.Find({
        param($node)
        $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name
    }, $false)
    if (-not $function) { throw "Missing coverage report helper: $name" }
    . ([scriptblock]::Create($function.Extent.Text))
}

Write-Host "Validating JavaScript source families..."
$jsReport = Join-Path $fixture "javascript"
$jsRuntimeReport = Join-Path $jsReport "runtime"
$jsWinrtReport = Join-Path $jsReport "generated-winrt"
$jsImplementationReport = Join-Path $jsReport "generated-implementations"
$jsComReport = Join-Path $jsReport "generated-classic-com"
$winrtCoverageExpected = $true
$comCoverageExpected = $true
$layers = @(Get-JavaScriptCoverageLayers)
$includes = @($layers | ForEach-Object { $_.Includes })
foreach ($expected in @(
    "bindings/js/dist/**/*.js",
    "tests/e2e/e2e_generated/ts/**/*.js",
    "tests/e2e/e2e_generated/implementations/js/**/*.js",
    "tests/e2e/e2e_generated/com/**/*.js"
)) {
    if ($includes -notcontains $expected) { throw "Missing JavaScript source family: $expected" }
}
if ($layers.Count -ne 4) { throw "Expected four distinct JavaScript source families" }
$comCoverageExpected = $false
if (@(Get-JavaScriptCoverageLayers).Count -ne 3) { throw "Skipping COM must preserve implementation coverage" }
$winrtCoverageExpected = $false
if (@(Get-JavaScriptCoverageLayers).Count -ne 1) { throw "Skipping E2E must preserve runtime coverage" }
if (@(Get-JavaScriptCoverageLayers -All).Count -ne 4) { throw "Summary must discover every generated family" }

Write-Host "Validating native source execution checks..."
$pattern = "bindings[\\/]py[\\/]src[\\/]implementation\.rs"
foreach ($separator in @("/", "\")) {
    $source = (@("bindings", "py", "src", "implementation.rs") -join $separator)
    if (-not (Test-LcovSourceCovered "SF:$source`r`nLH:1`r`nend_of_record`r`n" $pattern)) {
        throw "Covered native implementation source was not detected: $source"
    }
    if (Test-LcovSourceCovered "SF:$source`nLH:0`nend_of_record`n" $pattern) {
        throw "An unexecuted native source must not satisfy coverage presence checks"
    }
}

function New-NativeLcovFixture {
    param(
        [string[]]$Sources,
        [string[]]$UncoveredSources = @(),
        [string]$Prefix = "",
        [string]$Separator = "/",
        [string]$NewLine = "`n"
    )
    return (@(
        foreach ($source in $Sources) {
            $path = if ($source.EndsWith("/")) { "${source}mod.rs" } else { $source }
            $path = ($Prefix + $path).Replace("/", $Separator)
            $hits = if ($UncoveredSources -contains $source) { 0 } else { 1 }
            @("SF:$path", "DA:1,$hits", "LF:1", "LH:$hits", "end_of_record", "") -join $NewLine
        }
    ) -join "")
}

Write-Host "Validating split native binding source guards..."
$nativeSources = @(
    "bindings/js/src/winrt_types.rs",
    "bindings/js/src/winrt_methods.rs",
    "bindings/js/src/value.rs",
    "bindings/js/src/winrt_array.rs",
    "bindings/js/src/winrt_struct.rs",
    "bindings/js/src/js_storage.rs",
    "bindings/js/src/com_value.rs",
    "bindings/py/src/runtime.rs"
)
$implementationSources = @(
    "bindings/js/src/winrt_implementation.rs",
    "bindings/py/src/implementation.rs",
    "crates/dynwinrt/src/winrt_implementation/"
)
$wiringSource = "bindings/js/src/lib.rs"
$unrelatedSources = @(
    $wiringSource,
    "bindings/js/src/benchmarks.rs",
    "bindings/py/src/value.rs",
    "tests/e2e/e2e_generated/ts/value.js"
)
foreach ($separator in @("/", "\")) {
    foreach ($prefix in @("", "D:/a/dynwinrt/dynwinrt/")) {
        foreach ($newLine in @("`n", "`r`n")) {
            $format = @{ Separator = $separator; Prefix = $prefix; NewLine = $newLine }
            foreach ($requireImplementation in @($false, $true)) {
                $requiredSources = @($nativeSources)
                if ($requireImplementation) { $requiredSources += $implementationSources }

                $lcov = New-NativeLcovFixture -Sources $requiredSources @format
                Assert-NativeSourceCoverage -Lcov $lcov -RequireWinrtImplementation:$requireImplementation
                $lcov = New-NativeLcovFixture `
                    -Sources ($requiredSources + $wiringSource) -UncoveredSources $wiringSource @format
                Assert-NativeSourceCoverage -Lcov $lcov -RequireWinrtImplementation:$requireImplementation

                foreach ($requiredSource in $requiredSources) {
                    $remainingSources = @($requiredSources | Where-Object { $_ -ne $requiredSource })
                    $lcov = New-NativeLcovFixture -Sources ($remainingSources + $unrelatedSources) @format
                    Assert-ExpectedFailure {
                        Assert-NativeSourceCoverage -Lcov $lcov -RequireWinrtImplementation:$requireImplementation
                    } "Rust coverage did not execute native binding source: $requiredSource"

                    $lcov = New-NativeLcovFixture `
                        -Sources ($requiredSources + $unrelatedSources) -UncoveredSources $requiredSource @format
                    Assert-ExpectedFailure {
                        Assert-NativeSourceCoverage -Lcov $lcov -RequireWinrtImplementation:$requireImplementation
                    } "Rust coverage did not execute native binding source: $requiredSource"
                }
            }
        }
    }
}

Write-Host "Validating failed gates retain the complete summary..."
$output = Join-Path $PSScriptRoot "testdata\.summary-test-$([guid]::NewGuid().ToString('N'))"
$rustReport = Join-Path $fixture "rust"
$pythonReport = Join-Path $fixture "python"
$pythonRuntimeReport = Join-Path $pythonReport "runtime"
$pythonWinrtReport = Join-Path $pythonReport "generated-winrt"
$pythonImplementationReport = Join-Path $pythonReport "generated-implementations"
$MinRustLineCoverage = 45
$MinPythonLineCoverage = 73
$MinJavaScriptLineCoverage = 18
New-Item -ItemType Directory -Path $output | Out-Null
try {
    Assert-ExpectedFailure { Write-CoverageSummary } "Generated Python line coverage 72.27%"
    $summary = Get-Content -LiteralPath (Join-Path $output "summary.md") -Raw
    if ($summary -notmatch "Python aggregate.*72\.27%" -or $summary -notmatch "JavaScript aggregate.*18\.77%") {
        throw "A failing Python gate hid coverage diagnostics for another layer"
    }

    Write-Host "Validating the unchanged default Python 70% boundary..."
    $boundaryDirectory = Join-Path $output "python"
    New-Item -ItemType Directory -Path $boundaryDirectory | Out-Null
    $boundary = @{
        totals = @{
            covered_lines = 70
            num_statements = 100
            covered_branches = 0
            num_branches = 0
        }
    }
    $boundary | ConvertTo-Json -Depth 3 |
        Set-Content -LiteralPath (Join-Path $boundaryDirectory "coverage.json")
    & $coverageScript -OutputDirectory $output -ValidateOnly
    $boundary.totals.covered_lines = 69
    $boundary | ConvertTo-Json -Depth 3 |
        Set-Content -LiteralPath (Join-Path $boundaryDirectory "coverage.json")
    Assert-ExpectedFailure {
        & $coverageScript -OutputDirectory $output -ValidateOnly
    } "Generated Python line coverage 69% is below the required 70%"
} finally {
    Remove-Item -LiteralPath $output -Recurse -Force
}

Write-Host "Validating Report phase fail-closed guards..."
$reportRoot = Join-Path ([IO.Path]::GetTempPath()) "dynwinrt-report-phase-test-$([guid]::NewGuid().ToString('N'))"
$reportOutput = Join-Path $reportRoot "out"
$collectorA = Join-Path $reportRoot "collector-a"
$collectorB = Join-Path $reportRoot "collector-b"
$collectorJsNoCom = Join-Path $reportRoot "collector-js-no-com"
New-Item -ItemType Directory -Path $reportOutput -Force | Out-Null
try {
    function New-CollectorFixture {
        param(
            [string]$Path,
            [string]$PhaseName,
            [string]$Target = "x86_64-pc-windows-msvc",
            [bool]$SkipE2EValue = $false,
            [bool]$SkipComValue = $false,
            [bool]$ComCollectedValue = $false,
            [bool]$IncludeManifest = $true,
            [bool]$IncludeProfraw = $true,
            [bool]$IncludeObject = $true
        )
        if (Test-Path -LiteralPath $Path) {
            Remove-Item -LiteralPath $Path -Recurse -Force
        }
        New-Item -ItemType Directory -Path $Path -Force | Out-Null
        if ($IncludeProfraw) {
            $profDir = Join-Path $Path "raw\rust"
            New-Item -ItemType Directory -Path $profDir -Force | Out-Null
            Set-Content -LiteralPath (Join-Path $profDir "sample.profraw") -Value "fixture" -Encoding ascii
        }
        if ($IncludeObject) {
            $objDir = Join-Path $Path "raw\objects"
            New-Item -ItemType Directory -Path $objDir -Force | Out-Null
            Set-Content -LiteralPath (Join-Path $objDir "dynwinrt-fixture.exe") -Value "fixture" -Encoding ascii
        }
        if ($IncludeManifest) {
            [ordered]@{
                schema = 1
                phase = $PhaseName
                target = $Target
                skipE2E = $SkipE2EValue
                skipCom = $SkipComValue
                comCollected = $ComCollectedValue
                profrawCount = 1
                objectCount = 1
            } | ConvertTo-Json -Depth 4 |
                Set-Content -LiteralPath (Join-Path $Path "collector-manifest.json") -Encoding utf8
        }
    }

    # Seed managed sentinel files in $reportOutput and verify pre-validation failures never delete them.
    Set-Content -LiteralPath (Join-Path $reportOutput ".dynwinrt-coverage-output") -Value "Managed by eng/coverage/coverage.ps1" -Encoding ascii
    $sentinelDir = Join-Path $reportOutput "raw\rust"
    New-Item -ItemType Directory -Path $sentinelDir -Force | Out-Null
    $sentinelFile = Join-Path $sentinelDir "existing.profraw"
    Set-Content -LiteralPath $sentinelFile -Value "preserve-me" -Encoding ascii

    Assert-ExpectedFailure {
        & $coverageScript -OutputDirectory $reportOutput -Phase Report
    } "-Phase Report requires one or more -CollectorInputs directories"
    if ((Get-Content -LiteralPath $sentinelFile -Raw).Trim() -ne "preserve-me") {
        throw "Empty -CollectorInputs deleted existing output files"
    }

    $nestedInput = Join-Path $reportOutput "raw"
    Assert-ExpectedFailure {
        & $coverageScript -OutputDirectory $reportOutput -Phase Report -CollectorInputs @($nestedInput)
    } "Collector input directory cannot overlap OutputDirectory"
    if ((Get-Content -LiteralPath $sentinelFile -Raw).Trim() -ne "preserve-me") {
        throw "Overlapping -CollectorInputs deleted existing output files"
    }

    Assert-ExpectedFailure {
        & $coverageScript -OutputDirectory $reportOutput -Phase Report -CollectorInputs @($reportOutput)
    } "Collector input directory cannot overlap OutputDirectory"
    if ((Get-Content -LiteralPath $sentinelFile -Raw).Trim() -ne "preserve-me") {
        throw "Self-overlapping -CollectorInputs deleted existing output files"
    }

    Assert-ExpectedFailure {
        & $coverageScript -OutputDirectory $reportOutput -Phase Report -CollectorInputs @($reportRoot)
    } "Collector input directory cannot overlap OutputDirectory"
    if ((Get-Content -LiteralPath $sentinelFile -Raw).Trim() -ne "preserve-me") {
        throw "Parent-overlapping -CollectorInputs deleted existing output files"
    }

    Assert-ExpectedFailure {
        & $coverageScript -OutputDirectory $reportOutput -Phase Report -CollectorInputs @($collectorA) -RequireCom -SkipCom
    } "-RequireCom cannot be combined with -SkipCom or -SkipE2E"

    New-CollectorFixture -Path $collectorA -PhaseName "RustCore"
    Assert-ExpectedFailure {
        & $coverageScript `
            -OutputDirectory $reportOutput `
            -CargoTarget "x86_64-pc-windows-msvc" `
            -Phase Report `
            -CollectorInputs @($collectorA) `
            -RequiredPhases RustCore,Python
    } "Missing required coverage collector phase: Python"

    New-CollectorFixture -Path $collectorB -PhaseName "Python" -IncludeProfraw:$false
    Assert-ExpectedFailure {
        & $coverageScript `
            -OutputDirectory $reportOutput `
            -CargoTarget "x86_64-pc-windows-msvc" `
            -Phase Report `
            -CollectorInputs @($collectorA, $collectorB)
    } "Collector 'Python' is missing Rust .profraw files"

    New-CollectorFixture -Path $collectorB -PhaseName "Python" -IncludeObject:$false
    Assert-ExpectedFailure {
        & $coverageScript `
            -OutputDirectory $reportOutput `
            -CargoTarget "x86_64-pc-windows-msvc" `
            -Phase Report `
            -CollectorInputs @($collectorA, $collectorB)
    } "Collector 'Python' is missing instrumented Rust binaries"

    New-CollectorFixture -Path $collectorB -PhaseName "Python" -IncludeManifest:$false
    Assert-ExpectedFailure {
        & $coverageScript `
            -OutputDirectory $reportOutput `
            -CargoTarget "x86_64-pc-windows-msvc" `
            -Phase Report `
            -CollectorInputs @($collectorA, $collectorB)
    } "Collector input is missing collector-manifest.json"

    New-CollectorFixture -Path $collectorB -PhaseName "RustCore"
    Assert-ExpectedFailure {
        & $coverageScript `
            -OutputDirectory $reportOutput `
            -CargoTarget "x86_64-pc-windows-msvc" `
            -Phase Report `
            -CollectorInputs @($collectorA, $collectorB)
    } "Duplicate coverage collector phase: RustCore"

    New-CollectorFixture -Path $collectorB -PhaseName "Python" -Target "aarch64-pc-windows-msvc"
    Assert-ExpectedFailure {
        & $coverageScript `
            -OutputDirectory $reportOutput `
            -CargoTarget "x86_64-pc-windows-msvc" `
            -Phase Report `
            -CollectorInputs @($collectorA, $collectorB)
    } "does not match expected target 'x86_64-pc-windows-msvc'"

    New-CollectorFixture -Path $collectorJsNoCom -PhaseName "JavaScript" -ComCollectedValue:$false
    Assert-ExpectedFailure {
        & $coverageScript `
            -OutputDirectory $reportOutput `
            -CargoTarget "x86_64-pc-windows-msvc" `
            -Phase Report `
            -CollectorInputs @($collectorJsNoCom) `
            -RequireCom
    } "JavaScript collector did not collect Classic COM coverage as required by -RequireCom"

    # Verify -Phase Report never modifies or deletes files in the caller's workspace target/.
    $targetSentinelDir = Join-Path $root "target\x86_64-pc-windows-msvc\coverage\deps"
    $targetSentinelCreatedDir = -not (Test-Path -LiteralPath $targetSentinelDir)
    if ($targetSentinelCreatedDir) {
        New-Item -ItemType Directory -Path $targetSentinelDir -Force | Out-Null
    }
    $targetSentinel = Join-Path $targetSentinelDir ".report-isolation-sentinel-$PID"
    Set-Content -LiteralPath $targetSentinel -Value "untouched" -Encoding ascii
    try {
        Assert-ExpectedFailure {
            & $coverageScript `
                -OutputDirectory $reportOutput `
                -CargoTarget "x86_64-pc-windows-msvc" `
                -Phase Report `
                -CollectorInputs @($collectorA) `
                -RequiredPhases RustCore,Python
        } "Missing required coverage collector phase: Python"
        if (-not (Test-Path -LiteralPath $targetSentinel -PathType Leaf) -or
            (Get-Content -LiteralPath $targetSentinel -Raw).Trim() -ne "untouched") {
            throw "-Phase Report modified or deleted caller workspace target/ files"
        }
    } finally {
        Remove-Item -LiteralPath $targetSentinel -Force -ErrorAction SilentlyContinue
        if ($targetSentinelCreatedDir -and (Test-Path -LiteralPath $targetSentinelDir)) {
            $remaining = @(Get-ChildItem -LiteralPath $targetSentinelDir -Force -ErrorAction SilentlyContinue)
            if ($remaining.Count -eq 0) {
                Remove-Item -LiteralPath $targetSentinelDir -Force -ErrorAction SilentlyContinue
            }
        }
    }
} finally {
    if (Test-Path -LiteralPath $reportRoot) {
        Remove-Item -LiteralPath $reportRoot -Recurse -Force
    }
}

Write-Host "Coverage threshold validation passed."
