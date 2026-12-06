#!/usr/bin/env pwsh
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

param(
    [string]$OutputDirectory = "artifacts\coverage",
    [string]$Python,
    [string]$CargoTarget,
    [string]$Win32Winmd = $env:DYNWINRT_WIN32_WINMD,
    [ValidateRange(0, 100)]
    [double]$MinRustLineCoverage = 45,
    [ValidateRange(0, 100)]
    [double]$MinPythonLineCoverage = 70,
    [ValidateRange(0, 100)]
    [double]$MinJavaScriptLineCoverage = 18,
    [ValidateSet("All", "RustCore", "RustCodegenLib", "RustCodegenTests", "Python", "JavaScript", "Report")]
    [string]$Phase = "All",
    [string[]]$CollectorInputs = @(),
    [switch]$ValidateOnly,
    [switch]$SkipE2E,
    [switch]$SkipCom
)

$ErrorActionPreference = "Stop"
$outputSyntax = $OutputDirectory.Replace("/", "\")
if (
    $outputSyntax.StartsWith("\\?\") -or
    $outputSyntax.StartsWith("\\.\") -or
    $outputSyntax.StartsWith("\??\")
) {
    throw "OutputDirectory cannot use Windows device-path syntax"
}
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$output = if ([IO.Path]::IsPathRooted($OutputDirectory)) {
    [IO.Path]::GetFullPath($OutputDirectory)
} else {
    [IO.Path]::GetFullPath((Join-Path $root $OutputDirectory))
}
$rustReport = Join-Path $output "rust"
$pythonReport = Join-Path $output "python"
$pythonRuntimeReport = Join-Path $pythonReport "runtime"
$pythonWinrtReport = Join-Path $pythonReport "generated-winrt"
$pythonImplementationReport = Join-Path $pythonReport "generated-implementations"
$jsReport = Join-Path $output "javascript"
$jsRuntimeReport = Join-Path $jsReport "runtime"
$jsWinrtReport = Join-Path $jsReport "generated-winrt"
$jsImplementationReport = Join-Path $jsReport "generated-implementations"
$jsComReport = Join-Path $jsReport "generated-classic-com"
$jsTemp = Join-Path $output "raw\javascript"
$rustRaw = Join-Path $output "raw\rust"
$objectsRaw = Join-Path $output "raw\objects"
$pythonConfig = Join-Path $PSScriptRoot "python-coveragerc"
$repositoryArtifactRoot = Join-Path $root "artifacts"
$outputMarker = Join-Path $output ".dynwinrt-coverage-output"
$outputMarkerText = "Managed by eng/coverage/coverage.ps1"
$pipelineError = $null
$pythonStartup = $null
$originalLocation = (Get-Location).Path
$scratchRoot = Join-Path $output ".scratch-$PID-$([guid]::NewGuid().ToString('N'))"
$pythonEnvironment = Join-Path $scratchRoot "python"
$jsDist = Join-Path $root "bindings\js\dist"
$jsDistBackup = Join-Path $scratchRoot "js-dist"
$jsDistPrepared = $false
$jsDistWasPresent = $false
$e2eGenerated = Join-Path $root "tests\e2e\e2e_generated"
$e2eGeneratedByCoverage = $false
$winrtCoverageExpected = $false
$comCoverageExpected = $false
$originalEnvironment = @{}
Get-ChildItem Env: | ForEach-Object {
    $originalEnvironment[$_.Name] = $_.Value
}

function Get-NormalizedPath {
    param([string]$Path)
    return [IO.Path]::GetFullPath($Path).TrimEnd(
        [IO.Path]::DirectorySeparatorChar,
        [IO.Path]::AltDirectorySeparatorChar
    )
}

function Test-PathContains {
    param(
        [string]$Container,
        [string]$Contained
    )
    $containerPath = Get-NormalizedPath $Container
    $containedPath = Get-NormalizedPath $Contained
    return (
        $containedPath.Equals($containerPath, [StringComparison]::OrdinalIgnoreCase) -or
        $containedPath.StartsWith(
            "$containerPath$([IO.Path]::DirectorySeparatorChar)",
            [StringComparison]::OrdinalIgnoreCase
        )
    )
}

function Assert-NoReparsePoint {
    param([string]$Path)
    $current = [IO.Path]::GetFullPath($Path)
    while ($current) {
        if (Test-Path -LiteralPath $current) {
            $item = Get-Item -LiteralPath $current -Force
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "OutputDirectory cannot traverse a reparse point: $current"
            }
        }
        $parent = [IO.Directory]::GetParent($current)
        $current = if ($parent) { $parent.FullName } else { $null }
    }
}

function Assert-NoReparsePointTree {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) {
        return
    }
    $items = @(
        Get-Item -LiteralPath $Path -Force
        Get-ChildItem -LiteralPath $Path -Force -Recurse
    )
    foreach ($item in $items) {
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Refusing to clean a report tree containing a reparse point: $($item.FullName)"
        }
    }
}

Assert-NoReparsePoint $output
$outputCandidates = @($output)
if (Test-Path -LiteralPath $output) {
    $outputCandidates += (Resolve-Path -LiteralPath $output).Path
}
foreach ($candidate in ($outputCandidates | Select-Object -Unique)) {
    $filesystemRoot = [IO.Path]::GetPathRoot($candidate)
    if ((Get-NormalizedPath $candidate).Equals(
        (Get-NormalizedPath $filesystemRoot),
        [StringComparison]::OrdinalIgnoreCase
    )) {
        throw "OutputDirectory cannot be a filesystem root: $candidate"
    }
    if (-not $ValidateOnly) {
        foreach ($protectedPath in @($originalLocation, $root)) {
            if (Test-PathContains $candidate $protectedPath) {
                throw "OutputDirectory cannot contain protected directory: $protectedPath"
            }
        }
        if (
            (Test-PathContains $root $candidate) -and
            -not (Test-PathContains $repositoryArtifactRoot $candidate)
        ) {
            throw "OutputDirectory inside the repository must be under: $repositoryArtifactRoot"
        }
    }
}

function Invoke-Step {
    param(
        [string]$Name,
        [scriptblock]$Action
    )
    Write-Host "`n=== $Name ===" -ForegroundColor Cyan
    & $Action
    if ($LASTEXITCODE -ne 0) {
        throw "$Name failed with exit code $LASTEXITCODE"
    }
}

function Assert-MinimumCoverage {
    param(
        [string]$Name,
        [double]$Actual,
        [double]$Minimum
    )
    if ($Actual -lt $Minimum) {
        throw "$Name line coverage $Actual% is below the required $Minimum%"
    }
}

function New-LiteralDirectory {
    param([string[]]$Path)
    foreach ($directory in $Path) {
        [void][IO.Directory]::CreateDirectory($directory)
    }
}

function Resolve-Python {
    if ($Python) {
        return (Resolve-Path -LiteralPath $Python).Path
    }
    return (Get-Command python -ErrorAction Stop).Source
}

function Prepare-JavaScriptOutput {
    New-LiteralDirectory $scratchRoot
    if (Test-Path -LiteralPath $jsDist) {
        Move-Item -LiteralPath $jsDist -Destination $jsDistBackup
        $script:jsDistWasPresent = $true
    }
    $script:jsDistPrepared = $true
}

function Restore-JavaScriptOutput {
    if (-not $jsDistPrepared) {
        return
    }
    if (Test-Path -LiteralPath $jsDist) {
        Remove-Item -LiteralPath $jsDist -Recurse -Force
    }
    if ($jsDistWasPresent) {
        Move-Item -LiteralPath $jsDistBackup -Destination $jsDist
    }
    $script:jsDistPrepared = $false
}

function Stop-PythonCoverage {
    if ($pythonStartup -and (Test-Path -LiteralPath $pythonStartup)) {
        Remove-Item -LiteralPath $pythonStartup -Force
    }
    Remove-Item Env:COVERAGE_PROCESS_START -ErrorAction SilentlyContinue
}

function Restore-ProcessState {
    Get-ChildItem Env: | ForEach-Object {
        if (-not $originalEnvironment.ContainsKey($_.Name)) {
            [Environment]::SetEnvironmentVariable($_.Name, $null, "Process")
        }
    }
    foreach ($entry in $originalEnvironment.GetEnumerator()) {
        [Environment]::SetEnvironmentVariable(
            $entry.Key,
            [string]$entry.Value,
            "Process"
        )
    }
    Set-Location $originalLocation
}

function Test-LcovSourceCovered {
    param(
        [string]$Lcov,
        [string]$SourcePattern
    )
    foreach ($record in ($Lcov -split "(?m)^end_of_record\r?\n?")) {
        if (
            $record -match "(?m)^SF:.*$SourcePattern.*$" -and
            $record -match "(?m)^LH:(\d+)\r?$" -and
            [int]$matches[1] -gt 0
        ) {
            return $true
        }
    }
    return $false
}

function Assert-NativeSourceCoverage {
    param(
        [string]$Lcov,
        [switch]$RequireWinrtImplementation
    )
    $requiredNativeSources = @(
        "bindings/js/src/winrt_types.rs",
        "bindings/js/src/winrt_methods.rs",
        "bindings/js/src/value.rs",
        "bindings/js/src/winrt_array.rs",
        "bindings/js/src/winrt_struct.rs",
        "bindings/js/src/js_storage.rs",
        "bindings/js/src/com_value.rs",
        "bindings/py/src/runtime.rs"
    )
    if ($RequireWinrtImplementation) {
        $requiredNativeSources += @(
            "bindings/js/src/winrt_implementation.rs",
            "bindings/py/src/implementation.rs",
            "crates/dynwinrt/src/winrt_implementation/"
        )
    }
    foreach ($requiredSource in $requiredNativeSources) {
        $pattern = [regex]::Escape($requiredSource).Replace("/", "[\\/]")
        if (-not (Test-LcovSourceCovered $Lcov $pattern)) {
            throw "Rust coverage did not execute native binding source: $requiredSource"
        }
    }
}

function Write-JavaScriptCoverageReport {
    param(
        [string]$Name,
        [string]$ReportDirectory,
        [string[]]$Includes,
        [string]$RequiredSourcePattern
    )
    $c8 = Join-Path $root "bindings\js\node_modules\.bin\c8.cmd"
    $includeArgs = @()
    foreach ($include in $Includes) {
        $includeArgs += @("--include", $include)
    }
    New-LiteralDirectory $ReportDirectory
    Invoke-Step "$Name coverage reports" {
        & $c8 report `
            --temp-directory $jsTemp `
            --reports-dir $ReportDirectory `
            --reporter text-summary `
            --reporter html `
            --reporter lcov `
            --reporter json-summary `
            --all `
            @includeArgs `
            --exclude "node_modules/**"
    }

    $lcovPath = Join-Path $ReportDirectory "lcov.info"
    $summaryPath = Join-Path $ReportDirectory "coverage-summary.json"
    $lcov = Get-Content -LiteralPath $lcovPath -Raw
    if (-not (Test-LcovSourceCovered $lcov $RequiredSourcePattern)) {
        throw "$Name coverage did not execute its required source family"
    }
    $totals = (Get-Content -LiteralPath $summaryPath -Raw | ConvertFrom-Json).total
    if ($totals.lines.total -eq 0 -or $totals.lines.covered -eq 0) {
        throw "$Name coverage did not execute any source lines"
    }
}

function Get-JavaScriptCoverageLayers {
    param([switch]$All)
    [pscustomobject]@{
        Name = "JavaScript runtime"
        Path = $jsRuntimeReport
        Includes = @("bindings/js/dist/**/*.js", "bindings/js/dist/**/*.cjs")
        RequiredSourcePattern = "bindings[\\/]js[\\/]dist[\\/]index\.js"
    }
    if ($All -or $winrtCoverageExpected) {
        [pscustomobject]@{
            Name = "Generated WinRT projections"
            Path = $jsWinrtReport
            Includes = @("tests/e2e/e2e_generated/ts/**/*.js")
            RequiredSourcePattern = "tests[\\/]e2e[\\/]e2e_generated[\\/]ts[\\/]"
        }
        [pscustomobject]@{
            Name = "Generated WinRT implementations"
            Path = $jsImplementationReport
            Includes = @("tests/e2e/e2e_generated/implementations/js/**/*.js")
            RequiredSourcePattern = "tests[\\/]e2e[\\/]e2e_generated[\\/]implementations[\\/]js[\\/]"
        }
    }
    if ($All -or $comCoverageExpected) {
        [pscustomobject]@{
            Name = "Generated Classic COM projections"
            Path = $jsComReport
            Includes = @("tests/e2e/e2e_generated/com/**/*.js")
            RequiredSourcePattern = "tests[\\/]e2e[\\/]e2e_generated[\\/]com[\\/]"
        }
    }
}

function Resolve-CargoTarget {
    if ($CargoTarget) {
        return $CargoTarget
    }
    $hostLine = & rustc -vV | Where-Object { $_ -like "host:*" }
    if (-not $hostLine) { throw "Could not determine the Rust host target" }
    return ($hostLine -split ":", 2)[1].Trim()
}

function Initialize-LlvmCovEnvironment {
    param([string]$ProfilePrefix = "")

    if (-not (Get-Command cargo-llvm-cov -ErrorAction SilentlyContinue)) {
        throw "cargo-llvm-cov 0.8.7 is required. Run: cargo install cargo-llvm-cov --version 0.8.7 --locked"
    }
    $env:CARGO_INCREMENTAL = "0"
    $env:LLVM_PROFILE_FILE_NAME = if ($ProfilePrefix) {
        "dynwinrt-$ProfilePrefix-%p-%m.profraw"
    } else {
        "dynwinrt-%p-%m.profraw"
    }
    $coverageEnvironment = (
        & cargo llvm-cov show-env --pwsh --target $script:cargoTarget | Out-String
    )
    if ($LASTEXITCODE -ne 0) {
        throw "cargo llvm-cov show-env failed"
    }
    Invoke-Expression $coverageEnvironment
    return (Split-Path -Parent $env:LLVM_PROFILE_FILE)
}

function Get-CargoCompiledArtifacts {
    param(
        [string[]]$CargoArguments,
        [switch]$IntegrationTestsOnly
    )

    $lines = & cargo @CargoArguments --no-run --message-format=json
    if ($LASTEXITCODE -ne 0) {
        throw "cargo $($CargoArguments -join ' ') --no-run --message-format=json failed with exit code $LASTEXITCODE"
    }
    $paths = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($line in $lines) {
        if (-not $line -or -not $line.StartsWith("{")) {
            continue
        }
        try {
            $message = $line | ConvertFrom-Json -ErrorAction Stop
        } catch {
            continue
        }
        if ($message.reason -ne "compiler-artifact") {
            continue
        }
        if (
            $message.target -and (
                ($message.target.kind -contains "custom-build") -or
                ($message.target.kind -contains "proc-macro")
            )
        ) {
            continue
        }
        if (-not $message.manifest_path -or -not (Test-PathContains $root $message.manifest_path)) {
            continue
        }
        if ($IntegrationTestsOnly -and $message.target) {
            $isIntegrationTest = $message.target.kind -contains "test"
            $isNormalBin = ($message.target.kind -contains "bin") -and (-not ($message.profile -and $message.profile.test))
            if (-not $isIntegrationTest -and -not $isNormalBin) {
                continue
            }
        }
        if ($message.executable -and (Test-Path -LiteralPath $message.executable -PathType Leaf)) {
            [void]$paths.Add((Resolve-Path -LiteralPath $message.executable).Path)
        }
    }
    $result = @($paths | Sort-Object)
    if ($result.Count -eq 0) {
        throw "No instrumented Cargo binary artifacts were discovered for: cargo $($CargoArguments -join ' ')"
    }
    return $result
}

function Export-CollectorRustData {
    param(
        [string]$ProfileDirectory,
        [string[]]$ObjectPaths,
        [switch]$ArchiveObjects
    )

    $profiles = @(
        Get-ChildItem -LiteralPath $ProfileDirectory -Filter "*.profraw" -File -ErrorAction SilentlyContinue
    )
    if ($profiles.Count -eq 0) {
        throw "No Rust .profraw files were produced in $ProfileDirectory"
    }
    New-LiteralDirectory @($rustRaw, $objectsRaw)
    Copy-Item -LiteralPath $profiles.FullName -Destination $rustRaw -Force

    $resolvedObjects = @(
        foreach ($objectPath in $ObjectPaths) {
            if (-not (Test-Path -LiteralPath $objectPath -PathType Leaf)) {
                throw "Missing instrumented coverage object binary: $objectPath"
            }
            (Resolve-Path -LiteralPath $objectPath).Path
        }
    ) | Select-Object -Unique
    if ($resolvedObjects.Count -eq 0) {
        throw "No instrumented coverage object binaries were exported"
    }

    if ($ArchiveObjects) {
        $stageDir = Join-Path $scratchRoot "objects-stage"
        New-LiteralDirectory $stageDir
        foreach ($objectPath in $resolvedObjects) {
            Copy-Item -LiteralPath $objectPath -Destination $stageDir -Force
        }
        $tarVersion = (& tar --version 2>&1 | Out-String)
        if ($tarVersion -match "zstd") {
            $archivePath = Join-Path $objectsRaw "objects.tar.zst"
            Invoke-Step "Archive instrumented coverage binaries (zstd)" {
                & tar --zstd -cf $archivePath -C $stageDir .
            }
        } else {
            $archivePath = Join-Path $objectsRaw "objects.tar.gz"
            Invoke-Step "Archive instrumented coverage binaries (gzip)" {
                & tar -czf $archivePath -C $stageDir .
            }
        }
    } else {
        foreach ($objectPath in $resolvedObjects) {
            Copy-Item -LiteralPath $objectPath -Destination $objectsRaw -Force
        }
    }
}

function Invoke-RustCoverageReports {
    param(
        [string]$ProfileDirectory,
        [switch]$RequireWinrtImplementation
    )

    $profiles = @(
        Get-ChildItem -LiteralPath $ProfileDirectory -Filter "*.profraw" -File -ErrorAction SilentlyContinue
    )
    if ($profiles.Count -eq 0) {
        throw "No Rust .profraw files were produced"
    }
    New-LiteralDirectory @($rustReport, $rustRaw)
    foreach ($profile in $profiles) {
        $destination = Join-Path $rustRaw $profile.Name
        if (-not (Get-NormalizedPath $profile.FullName).Equals(
            (Get-NormalizedPath $destination),
            [StringComparison]::OrdinalIgnoreCase
        )) {
            Copy-Item -LiteralPath $profile.FullName -Destination $destination -Force
        }
    }

    Invoke-Step "Rust HTML coverage report" {
        & cargo llvm-cov report --profile coverage --target $script:cargoTarget --failure-mode any `
            --html --output-dir $rustReport
    }
    Invoke-Step "Rust LCOV coverage report" {
        & cargo llvm-cov report --profile coverage --target $script:cargoTarget --failure-mode any `
            --lcov --output-path (Join-Path $rustReport "lcov.info")
    }
    Invoke-Step "Rust Cobertura coverage report" {
        & cargo llvm-cov report --profile coverage --target $script:cargoTarget --failure-mode any `
            --cobertura --output-path (Join-Path $rustReport "cobertura.xml")
    }
    Invoke-Step "Rust JSON coverage summary" {
        & cargo llvm-cov report --profile coverage --target $script:cargoTarget --failure-mode any `
            --json --summary-only --output-path (Join-Path $rustReport "summary.json")
    }

    $lcov = Get-Content -LiteralPath (Join-Path $rustReport "lcov.info") -Raw
    Assert-NativeSourceCoverage -Lcov $lcov -RequireWinrtImplementation:$RequireWinrtImplementation
}

function Invoke-PythonCoverageReports {
    $pythonData = @(Get-ChildItem -LiteralPath $pythonReport -Filter ".coverage.*" -File -ErrorAction SilentlyContinue)
    if ($pythonData.Count -eq 0) {
        throw "No Python coverage data was produced"
    }
    $pythonReportArgs = @(
        "--root", $root,
        "--output", $pythonReport,
        "--config", $pythonConfig
    )
    if ($winrtCoverageExpected) {
        $pythonReportArgs += "--require-generated"
    }
    Invoke-Step "Python aggregate and per-family coverage reports" {
        & $script:pythonExe (Join-Path $PSScriptRoot "python_coverage.py") @pythonReportArgs
    }
}

function Invoke-JavaScriptCoverageReports {
    $jsData = @(Get-ChildItem -LiteralPath $jsTemp -Filter "*.json" -File -ErrorAction SilentlyContinue)
    if ($jsData.Count -eq 0) {
        throw "No V8 coverage data was produced"
    }
    $layers = @(Get-JavaScriptCoverageLayers)
    $aggregateIncludes = @($layers | ForEach-Object { $_.Includes })

    Write-JavaScriptCoverageReport `
        -Name "JavaScript aggregate" `
        -ReportDirectory $jsReport `
        -Includes $aggregateIncludes `
        -RequiredSourcePattern "bindings[\\/]js[\\/]dist[\\/]index\.js"
    foreach ($layer in $layers) {
        Write-JavaScriptCoverageReport `
            -Name $layer.Name `
            -ReportDirectory $layer.Path `
            -Includes $layer.Includes `
            -RequiredSourcePattern $layer.RequiredSourcePattern
    }
}

function Initialize-IsolatedPython {
    param([string[]]$Packages)

    $basePython = Resolve-Python
    New-LiteralDirectory $scratchRoot
    Invoke-Step "Create isolated Python coverage environment" {
        & $basePython -m venv $pythonEnvironment
    }
    $script:pythonExe = (Resolve-Path -LiteralPath (Join-Path $pythonEnvironment "Scripts\python.exe")).Path
    $env:VIRTUAL_ENV = $pythonEnvironment
    $env:PATH = "$(Join-Path $pythonEnvironment 'Scripts');$env:PATH"

    Invoke-Step "Upgrade isolated Python pip" {
        & $script:pythonExe -m pip install "pip>=25.1,<27" --quiet
    }
    Invoke-Step "Install Python coverage dependencies" {
        & $script:pythonExe -m pip install @Packages --quiet
    }
}

function Write-Reports {
    Stop-PythonCoverage
    Remove-Item Env:NODE_V8_COVERAGE -ErrorAction SilentlyContinue

    $profileDirectory = Split-Path -Parent $env:LLVM_PROFILE_FILE
    Invoke-RustCoverageReports `
        -ProfileDirectory $profileDirectory `
        -RequireWinrtImplementation:$winrtCoverageExpected
    Invoke-PythonCoverageReports
    Invoke-JavaScriptCoverageReports
}

function Get-CoverageSummaryMarkdown {
    param([switch]$CheckThresholds)
    $rows = @()

    $rustSummary = Join-Path $rustReport "summary.json"
    if (Test-Path -LiteralPath $rustSummary) {
        $totals = (Get-Content -LiteralPath $rustSummary -Raw | ConvertFrom-Json).data[0].totals
        if ($CheckThresholds) {
            Assert-MinimumCoverage "Rust" $totals.lines.percent $MinRustLineCoverage
        }
        $rows += "| Rust, including native .pyd/.node | $([math]::Round($totals.lines.percent, 2))% | $([math]::Round($totals.functions.percent, 2))% | $([math]::Round($totals.regions.percent, 2))% regions |"
    }

    foreach ($pythonLayer in @(
        [pscustomobject]@{ Name = "Python aggregate"; Path = $pythonReport }
        [pscustomobject]@{ Name = "Python runtime"; Path = $pythonRuntimeReport }
        [pscustomobject]@{ Name = "Generated Python WinRT projections"; Path = $pythonWinrtReport }
        [pscustomobject]@{ Name = "Generated Python WinRT implementations"; Path = $pythonImplementationReport }
    )) {
        $pythonSummary = Join-Path $pythonLayer.Path "coverage.json"
        if (-not (Test-Path -LiteralPath $pythonSummary)) {
            continue
        }
        $totals = (Get-Content -LiteralPath $pythonSummary -Raw | ConvertFrom-Json -AsHashtable)["totals"]
        $linePercent = if ($totals["num_statements"]) {
            [math]::Round(100 * $totals["covered_lines"] / $totals["num_statements"], 2)
        } else {
            100
        }
        $branchPercent = if ($totals["num_branches"]) {
            [math]::Round(100 * $totals["covered_branches"] / $totals["num_branches"], 2)
        } else {
            100
        }
        if ($CheckThresholds -and $pythonLayer.Name -eq "Python aggregate") {
            Assert-MinimumCoverage "Generated Python" $linePercent $MinPythonLineCoverage
        }
        $rows += "| $($pythonLayer.Name) | $linePercent% | n/a | $branchPercent% branches |"
    }

    foreach ($javascriptLayer in @(
        [pscustomobject]@{ Name = "JavaScript aggregate"; Path = $jsReport }
        Get-JavaScriptCoverageLayers -All
    )) {
        $jsSummary = Join-Path $javascriptLayer.Path "coverage-summary.json"
        if (Test-Path -LiteralPath $jsSummary) {
            $totals = (Get-Content -LiteralPath $jsSummary -Raw | ConvertFrom-Json).total
            if ($CheckThresholds -and $javascriptLayer.Name -eq "JavaScript aggregate") {
                Assert-MinimumCoverage `
                    $javascriptLayer.Name `
                    $totals.lines.pct `
                    $MinJavaScriptLineCoverage
            }
            $rows += "| $($javascriptLayer.Name) | $($totals.lines.pct)% | $($totals.functions.pct)% | $($totals.branches.pct)% branches |"
        }
    }

    if ($rows.Count -gt 0) {
        return @(
            "# Mixed-language coverage"
            ""
            "| Layer | Lines | Functions | Branches/regions |"
            "| --- | ---: | ---: | ---: |"
        ) + $rows
    }

    return @()
}

function Write-CoverageSummary {
    $summary = @(Get-CoverageSummaryMarkdown)
    if ($summary.Count -gt 0) {
        Set-Content -LiteralPath (Join-Path $output "summary.md") -Value $summary -Encoding utf8
    }
    Get-CoverageSummaryMarkdown -CheckThresholds | Out-Null
}

if ($ValidateOnly) {
    Set-Location $root
    $summary = @(Get-CoverageSummaryMarkdown -CheckThresholds)
    if ($summary.Count -eq 0) {
        throw "No coverage summaries were found under $output"
    }
    foreach ($line in $summary) {
        Write-Host $line
    }
    return
}

$scriptError = $null
$objectExtractRoot = $null
try {
    Set-Location $root
    if ($Phase -in @("All", "Python", "JavaScript") -and -not $SkipE2E) {
        $e2eGeneratedByCoverage = $true
        if (Test-Path -LiteralPath $e2eGenerated) {
            Remove-Item -LiteralPath $e2eGenerated -Recurse -Force
        }
    }
    if (Test-Path -LiteralPath $output -PathType Leaf) {
        throw "OutputDirectory must be a directory: $output"
    }
    $hasValidOutputMarker = $false
    if (Test-Path -LiteralPath $outputMarker) {
        $marker = Get-Item -LiteralPath $outputMarker -Force
        if (
            $marker.PSIsContainer -or
            (($marker.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)
        ) {
            throw "Coverage output marker must be a regular file: $outputMarker"
        }
        $markerContent = [string](Get-Content -LiteralPath $outputMarker -Raw)
        $hasValidOutputMarker = $markerContent.Trim() -eq $outputMarkerText
    }
    if (Test-Path -LiteralPath $output) {
        $existingOutput = @(Get-ChildItem -LiteralPath $output -Force)
        if (
            $existingOutput.Count -gt 0 -and
            -not $hasValidOutputMarker -and
            -not (Test-PathContains $repositoryArtifactRoot $output)
        ) {
            throw "Refusing to clean a non-empty, unmanaged output directory: $output"
        }
    } else {
        New-LiteralDirectory $output
    }
    Set-Content -LiteralPath $outputMarker -Value $outputMarkerText -Encoding ascii
    foreach ($ownedOutput in @(
        $rustReport,
        $pythonReport,
        $jsReport,
        (Join-Path $output "raw"),
        (Join-Path $output "summary.md")
    )) {
        if (Test-Path -LiteralPath $ownedOutput) {
            Assert-NoReparsePointTree $ownedOutput
            Remove-Item -LiteralPath $ownedOutput -Recurse -Force
        }
    }
    New-LiteralDirectory @($rustReport, $rustRaw, $pythonReport, $jsTemp, $scratchRoot)

    $script:cargoTarget = Resolve-CargoTarget
    $script:cargoTargetDir = if ($env:CARGO_TARGET_DIR) {
        $env:CARGO_TARGET_DIR
    } else {
        Join-Path $root "target"
    }
    if ($Win32Winmd) {
        $resolvedWinmd = (Resolve-Path -LiteralPath $Win32Winmd).Path
        $env:DYNWINRT_WIN32_WINMD = $resolvedWinmd
        $env:DYNWINRT_REQUIRE_WIN32_METADATA = "1"
    }

    switch ($Phase) {
        "All" {
            $env:LLVM_PROFILE_FILE = Join-Path $rustRaw "dynwinrt-%p-%m.profraw"
            Initialize-IsolatedPython -Packages @(
                "coverage[toml]>=7.15,<8",
                "maturin>=1.11,<2",
                "mypy>=1.13,<2",
                "pytest>=8.3.5"
            )
            try {
                if (-not (Get-Command node -ErrorAction SilentlyContinue)) {
                    throw "Node.js is required"
                }
                Invoke-Step "Python coverage report regression tests" {
                    & $script:pythonExe -m unittest discover -s eng\coverage -p test_python_coverage.py
                }
                Invoke-Step "Install JavaScript dependencies" {
                    Push-Location (Join-Path $root "bindings\js")
                    try {
                        & npm ci --no-audit --no-fund
                    } finally {
                        Pop-Location
                    }
                }

                $null = Initialize-LlvmCovEnvironment
                Invoke-Step "Clean previous Rust coverage data" {
                    & cargo llvm-cov clean --workspace
                }
                Invoke-Step "Rust workspace tests" {
                    & cargo test `
                        -p dynwinrt-com-contracts `
                        -p dynwinrt-win32-contracts `
                        -p dynwinrt `
                        -p dynwinrt-codegen `
                        -p dynwinrt-py `
                        -p jswinrt_rs `
                        --profile coverage `
                        --target $script:cargoTarget
                }
                Invoke-Step "Build instrumented Python binding" {
                    Push-Location (Join-Path $root "bindings\py")
                    try {
                        & $script:pythonExe -m maturin develop --profile coverage `
                            --target $script:cargoTarget
                    } finally {
                        Pop-Location
                    }
                }
                Invoke-Step "Build instrumented JavaScript binding" {
                    Prepare-JavaScriptOutput
                    Push-Location (Join-Path $root "bindings\js")
                    try {
                        $napi = Join-Path $root "bindings\js\node_modules\.bin\napi.cmd"
                        if (-not (Test-Path -LiteralPath $napi)) {
                            throw "NAPI CLI is missing: $napi"
                        }
                        & $napi build --no-const-enum --profile coverage --platform `
                            --target $script:cargoTarget -o dist
                        if ($LASTEXITCODE -ne 0) { return }
                        & npm run build:entrypoints --silent
                    } finally {
                        Pop-Location
                    }
                }

                $env:COVERAGE_FILE = Join-Path $pythonReport ".coverage"
                & $script:pythonExe -m coverage erase
                if ($LASTEXITCODE -ne 0) {
                    throw "coverage erase failed"
                }
                $env:COVERAGE_PROCESS_START = $pythonConfig
                $sitePackages = (
                    & $script:pythonExe -c "import sysconfig; print(sysconfig.get_path('purelib'))"
                ).Trim()
                $pythonStartup = Join-Path $sitePackages "dynwinrt_coverage.pth"
                Set-Content -LiteralPath $pythonStartup -Value "import coverage; coverage.process_startup()" -Encoding ascii

                $env:NODE_V8_COVERAGE = $jsTemp

                Invoke-Step "Python binding tests" {
                    & $script:pythonExe -m pytest bindings\py\tests -q
                }
                Invoke-Step "Python stubtest" {
                    & $script:pythonExe bindings\py\tests\run_stubtest.py dynwinrt `
                        --allowlist bindings\py\stubtest_allowlist.txt `
                        --ignore-disjoint-bases
                }
                Invoke-Step "JavaScript binding tests" {
                    Push-Location (Join-Path $root "bindings\js")
                    try {
                        & npm test -- --no-color
                    } finally {
                        Pop-Location
                    }
                }

                if (-not $SkipE2E) {
                    $winrtCoverageExpected = $true
                    $languages = @("py", "ts")
                    if (-not $SkipCom -and $env:DYNWINRT_WIN32_WINMD) {
                        $languages += "com"
                        $comCoverageExpected = $true
                    }
                    $coverageCodegen = Join-Path $script:cargoTargetDir "$($script:cargoTarget)\coverage\dynwinrt-codegen.exe"
                    if (-not (Test-Path -LiteralPath $coverageCodegen -PathType Leaf)) {
                        Invoke-Step "Build instrumented codegen CLI" {
                            & cargo build -p dynwinrt-codegen --profile coverage --target $script:cargoTarget
                        }
                    }
                    Invoke-Step "Cross-language E2E tests" {
                        & (Join-Path $root "tests\e2e\e2e_test.ps1") `
                            -SkipBuild `
                            -KeepGenerated `
                            -Codegen $coverageCodegen `
                            -CargoProfile coverage `
                            -CargoTarget $script:cargoTarget `
                            -Python $script:pythonExe `
                            -Suite all `
                            -Lang $languages
                    }
                }
            } catch {
                $pipelineError = $_
                Write-Warning "Coverage test pipeline failed: $($_.Exception.Message)"
            } finally {
                try {
                    Write-Reports
                } catch {
                    if (-not $pipelineError) {
                        $pipelineError = $_
                    } else {
                        Write-Warning "Coverage report generation also failed: $($_.Exception.Message)"
                    }
                }
                try {
                    Stop-PythonCoverage
                } catch {
                    if (-not $pipelineError) {
                        $pipelineError = $_
                    } else {
                        Write-Warning "Coverage cleanup also failed: $($_.Exception.Message)"
                    }
                }
                try {
                    Write-CoverageSummary
                } catch {
                    if (-not $pipelineError) {
                        $pipelineError = $_
                    } else {
                        Write-Warning "Coverage summary generation also failed: $($_.Exception.Message)"
                    }
                }
            }
        }

        "RustCore" {
            $profileDirectory = Initialize-LlvmCovEnvironment -ProfilePrefix "rust-core"
            $cargoTestArgs = @(
                "test",
                "-p", "dynwinrt-com-contracts",
                "-p", "dynwinrt-win32-contracts",
                "-p", "dynwinrt",
                "-p", "dynwinrt-py",
                "-p", "jswinrt_rs",
                "--profile", "coverage",
                "--target", $script:cargoTarget
            )
            try {
                Invoke-Step "Clean previous Rust coverage data" {
                    & cargo llvm-cov clean --workspace
                }
                Invoke-Step "Rust core and native binding tests" {
                    & cargo @cargoTestArgs
                }
            } catch {
                $pipelineError = $_
                Write-Warning "RustCore coverage collector failed: $($_.Exception.Message)"
            } finally {
                try {
                    $objects = Get-CargoCompiledArtifacts -CargoArguments $cargoTestArgs
                    Export-CollectorRustData -ProfileDirectory $profileDirectory -ObjectPaths $objects
                } catch {
                    if (-not $pipelineError) { $pipelineError = $_ }
                    else { Write-Warning "RustCore artifact export also failed: $($_.Exception.Message)" }
                }
            }
        }

        "RustCodegenLib" {
            $profileDirectory = Initialize-LlvmCovEnvironment -ProfilePrefix "rust-codegen-lib"
            $cargoTestArgs = @(
                "test",
                "-p", "dynwinrt-codegen",
                "--lib", "--bins",
                "--profile", "coverage",
                "--target", $script:cargoTarget
            )
            try {
                Invoke-Step "Clean previous Rust coverage data" {
                    & cargo llvm-cov clean --workspace
                }
                Invoke-Step "Rust codegen unit tests (--lib --bins)" {
                    & cargo @cargoTestArgs
                }
            } catch {
                $pipelineError = $_
                Write-Warning "RustCodegenLib coverage collector failed: $($_.Exception.Message)"
            } finally {
                try {
                    $objects = Get-CargoCompiledArtifacts -CargoArguments $cargoTestArgs
                    Export-CollectorRustData -ProfileDirectory $profileDirectory -ObjectPaths $objects
                } catch {
                    if (-not $pipelineError) { $pipelineError = $_ }
                    else { Write-Warning "RustCodegenLib artifact export also failed: $($_.Exception.Message)" }
                }
            }
        }

        "RustCodegenTests" {
            Initialize-IsolatedPython -Packages @("mypy>=1.13,<2")
            $env:DYNWINRT_TEST_PYTHON = $script:pythonExe
            $profileDirectory = Initialize-LlvmCovEnvironment -ProfilePrefix "rust-codegen-tests"
            $cargoBuildArgs = @(
                "test",
                "-p", "dynwinrt-codegen",
                "--tests",
                "--profile", "coverage",
                "--target", $script:cargoTarget
            )
            try {
                if (-not (Get-Command cargo-nextest -ErrorAction SilentlyContinue)) {
                    throw "cargo-nextest is required for RustCodegenTests coverage phase"
                }
                Invoke-Step "Clean previous Rust coverage data" {
                    & cargo llvm-cov clean --workspace
                }
                Invoke-Step "Rust codegen integration tests (nextest)" {
                    & cargo nextest run `
                        --no-fail-fast `
                        --cargo-profile coverage `
                        --target $script:cargoTarget `
                        -p dynwinrt-codegen `
                        --tests `
                        -E 'kind(test)'
                }
            } catch {
                $pipelineError = $_
                Write-Warning "RustCodegenTests coverage collector failed: $($_.Exception.Message)"
            } finally {
                try {
                    $objects = Get-CargoCompiledArtifacts -CargoArguments $cargoBuildArgs -IntegrationTestsOnly
                    Export-CollectorRustData -ProfileDirectory $profileDirectory -ObjectPaths $objects -ArchiveObjects
                } catch {
                    if (-not $pipelineError) { $pipelineError = $_ }
                    else { Write-Warning "RustCodegenTests artifact export also failed: $($_.Exception.Message)" }
                }
            }
        }

        "Python" {
            Initialize-IsolatedPython -Packages @(
                "coverage[toml]>=7.15,<8",
                "maturin>=1.11,<2",
                "mypy>=1.13,<2",
                "pytest>=8.3.5"
            )
            $profileDirectory = Initialize-LlvmCovEnvironment -ProfilePrefix "python"
            $coverageCodegen = Join-Path $script:cargoTargetDir "$($script:cargoTarget)\coverage\dynwinrt-codegen.exe"
            $pyDll = Join-Path $script:cargoTargetDir "$($script:cargoTarget)\coverage\dynwinrt.dll"
            try {
                Invoke-Step "Python coverage report regression tests" {
                    & $script:pythonExe -m unittest discover -s eng\coverage -p test_python_coverage.py
                }
                Invoke-Step "Clean previous Rust coverage data" {
                    & cargo llvm-cov clean --workspace
                }
                Invoke-Step "Build instrumented codegen CLI" {
                    & cargo build -p dynwinrt-codegen --profile coverage --target $script:cargoTarget
                }
                $env:DYNWINRT_CODEGEN = $coverageCodegen
                Invoke-Step "Build instrumented Python binding" {
                    Push-Location (Join-Path $root "bindings\py")
                    try {
                        & $script:pythonExe -m maturin develop --profile coverage `
                            --target $script:cargoTarget
                    } finally {
                        Pop-Location
                    }
                }

                $env:COVERAGE_FILE = Join-Path $pythonReport ".coverage"
                & $script:pythonExe -m coverage erase
                if ($LASTEXITCODE -ne 0) { throw "coverage erase failed" }
                $env:COVERAGE_PROCESS_START = $pythonConfig
                $sitePackages = (
                    & $script:pythonExe -c "import sysconfig; print(sysconfig.get_path('purelib'))"
                ).Trim()
                $pythonStartup = Join-Path $sitePackages "dynwinrt_coverage.pth"
                Set-Content -LiteralPath $pythonStartup -Value "import coverage; coverage.process_startup()" -Encoding ascii

                Invoke-Step "Python binding tests" {
                    & $script:pythonExe -m pytest bindings\py\tests -q
                }
                Invoke-Step "Python stubtest" {
                    & $script:pythonExe bindings\py\tests\run_stubtest.py dynwinrt `
                        --allowlist bindings\py\stubtest_allowlist.txt `
                        --ignore-disjoint-bases
                }
                if (-not $SkipE2E) {
                    $winrtCoverageExpected = $true
                    Invoke-Step "Python WinRT E2E tests" {
                        & (Join-Path $root "tests\e2e\e2e_test.ps1") `
                            -SkipBuild `
                            -KeepGenerated `
                            -Codegen $coverageCodegen `
                            -CargoProfile coverage `
                            -CargoTarget $script:cargoTarget `
                            -Python $script:pythonExe `
                            -Suite all `
                            -Lang @("py")
                    }
                }
            } catch {
                $pipelineError = $_
                Write-Warning "Python coverage collector failed: $($_.Exception.Message)"
            } finally {
                try {
                    Stop-PythonCoverage
                } catch {
                    if (-not $pipelineError) { $pipelineError = $_ }
                }
                try {
                    Invoke-PythonCoverageReports
                } catch {
                    if (-not $pipelineError) { $pipelineError = $_ }
                    else { Write-Warning "Python report generation also failed: $($_.Exception.Message)" }
                }
                try {
                    $resolvedPyBinary = if (Test-Path -LiteralPath $pyDll -PathType Leaf) {
                        $pyDll
                    } elseif ($sitePackages) {
                        $pyd = @(Get-ChildItem -LiteralPath (Join-Path $sitePackages "dynwinrt") -Filter "*.pyd" -File -ErrorAction SilentlyContinue |
                            Select-Object -First 1 -ExpandProperty FullName)[0]
                        if ($pyd) {
                            $stagedPyDll = Join-Path $scratchRoot "dynwinrt.dll"
                            Copy-Item -LiteralPath $pyd -Destination $stagedPyDll -Force
                            $stagedPyDll
                        } else { $null }
                    } else {
                        $null
                    }
                    $objects = @()
                    if ($resolvedPyBinary) { $objects += $resolvedPyBinary }
                    if (-not $SkipE2E -or (Test-Path -LiteralPath $coverageCodegen -PathType Leaf)) {
                        $objects += $coverageCodegen
                    }
                    Export-CollectorRustData -ProfileDirectory $profileDirectory -ObjectPaths $objects
                } catch {
                    if (-not $pipelineError) { $pipelineError = $_ }
                    else { Write-Warning "Python native coverage export also failed: $($_.Exception.Message)" }
                }
            }
        }

        "JavaScript" {
            $profileDirectory = Initialize-LlvmCovEnvironment -ProfilePrefix "javascript"
            $coverageCodegen = Join-Path $script:cargoTargetDir "$($script:cargoTarget)\coverage\dynwinrt-codegen.exe"
            $jsDll = Join-Path $script:cargoTargetDir "$($script:cargoTarget)\coverage\jswinrt_rs.dll"
            try {
                if (-not (Get-Command node -ErrorAction SilentlyContinue)) {
                    throw "Node.js is required"
                }
                Invoke-Step "Install JavaScript dependencies" {
                    Push-Location (Join-Path $root "bindings\js")
                    try {
                        & npm ci --no-audit --no-fund
                    } finally {
                        Pop-Location
                    }
                }
                Invoke-Step "Clean previous Rust coverage data" {
                    & cargo llvm-cov clean --workspace
                }
                Invoke-Step "Build instrumented codegen CLI" {
                    & cargo build -p dynwinrt-codegen --profile coverage --target $script:cargoTarget
                }
                $env:DYNWINRT_CODEGEN = $coverageCodegen
                Invoke-Step "Build instrumented JavaScript binding" {
                    Prepare-JavaScriptOutput
                    Push-Location (Join-Path $root "bindings\js")
                    try {
                        $napi = Join-Path $root "bindings\js\node_modules\.bin\napi.cmd"
                        if (-not (Test-Path -LiteralPath $napi)) {
                            throw "NAPI CLI is missing: $napi"
                        }
                        & $napi build --no-const-enum --profile coverage --platform `
                            --target $script:cargoTarget -o dist
                        if ($LASTEXITCODE -ne 0) { return }
                        & npm run build:entrypoints --silent
                    } finally {
                        Pop-Location
                    }
                }

                $env:NODE_V8_COVERAGE = $jsTemp
                Invoke-Step "JavaScript binding tests" {
                    Push-Location (Join-Path $root "bindings\js")
                    try {
                        & npm test -- --no-color
                    } finally {
                        Pop-Location
                    }
                }
                if (-not $SkipE2E) {
                    $winrtCoverageExpected = $true
                    $languages = @("ts")
                    if (-not $SkipCom -and $env:DYNWINRT_WIN32_WINMD) {
                        $languages += "com"
                        $comCoverageExpected = $true
                    }
                    Invoke-Step "JavaScript and Classic COM E2E tests" {
                        & (Join-Path $root "tests\e2e\e2e_test.ps1") `
                            -SkipBuild `
                            -KeepGenerated `
                            -Codegen $coverageCodegen `
                            -CargoProfile coverage `
                            -CargoTarget $script:cargoTarget `
                            -Suite all `
                            -Lang $languages
                    }
                }
            } catch {
                $pipelineError = $_
                Write-Warning "JavaScript coverage collector failed: $($_.Exception.Message)"
            } finally {
                Remove-Item Env:NODE_V8_COVERAGE -ErrorAction SilentlyContinue
                try {
                    Invoke-JavaScriptCoverageReports
                } catch {
                    if (-not $pipelineError) { $pipelineError = $_ }
                    else { Write-Warning "JavaScript report generation also failed: $($_.Exception.Message)" }
                }
                try {
                    $resolvedJsBinary = if (Test-Path -LiteralPath $jsDll -PathType Leaf) {
                        $jsDll
                    } else {
                        $nodeAddon = @(Get-ChildItem -LiteralPath $jsDist -Filter "*.node" -File -ErrorAction SilentlyContinue |
                            Select-Object -First 1 -ExpandProperty FullName)[0]
                        if ($nodeAddon) {
                            $stagedJsDll = Join-Path $scratchRoot "jswinrt_rs.dll"
                            Copy-Item -LiteralPath $nodeAddon -Destination $stagedJsDll -Force
                            $stagedJsDll
                        } else { $null }
                    }
                    $objects = @()
                    if ($resolvedJsBinary) { $objects += $resolvedJsBinary }
                    if (-not $SkipE2E -or (Test-Path -LiteralPath $coverageCodegen -PathType Leaf)) {
                        $objects += $coverageCodegen
                    }
                    Export-CollectorRustData -ProfileDirectory $profileDirectory -ObjectPaths $objects
                } catch {
                    if (-not $pipelineError) { $pipelineError = $_ }
                    else { Write-Warning "JavaScript native coverage export also failed: $($_.Exception.Message)" }
                }
            }
        }

        "Report" {
            if ($CollectorInputs.Count -eq 0) {
                throw "-Phase Report requires one or more -CollectorInputs directories"
            }
            $winrtCoverageExpected = -not $SkipE2E
            $comCoverageExpected = -not $SkipE2E -and -not $SkipCom
            $profileDirectory = Initialize-LlvmCovEnvironment -ProfilePrefix "report"
            # cargo-llvm-cov 0.8.7 discovers workspace .exe/.dll objects by walking
            # <llvm-cov-target>/<triple>/coverage; stage each collector into its own
            # deps/<index> slot so identically named binaries (e.g. dynwinrt-codegen.exe)
            # never collide while preserving Cargo target stems.
            $profileDirBase = Join-Path $profileDirectory "$($script:cargoTarget)\coverage"
            $objectExtractRoot = Join-Path $profileDirBase "deps"
            if (Test-Path -LiteralPath $objectExtractRoot) {
                Remove-Item -LiteralPath $objectExtractRoot -Recurse -Force
            }
            New-LiteralDirectory @($profileDirectory, $profileDirBase, $objectExtractRoot)
            Get-ChildItem -LiteralPath $profileDirectory -Filter "*.profraw" -File -ErrorAction SilentlyContinue |
                Remove-Item -Force
            Get-ChildItem -LiteralPath $profileDirectory -Filter "*.profdata" -File -ErrorAction SilentlyContinue |
                Remove-Item -Force

            $collectorIndex = 0
            $collectedObjects = [System.Collections.Generic.List[string]]::new()
            try {
                foreach ($inputPath in $CollectorInputs) {
                    if (-not (Test-Path -LiteralPath $inputPath -PathType Container)) {
                        throw "Collector input directory does not exist: $inputPath"
                    }
                    $resolvedInput = (Resolve-Path -LiteralPath $inputPath).Path

                    $inputProfrawDir = Join-Path $resolvedInput "raw\rust"
                    if (Test-Path -LiteralPath $inputProfrawDir -PathType Container) {
                        $profraws = @(Get-ChildItem -LiteralPath $inputProfrawDir -Filter "*.profraw" -File)
                        foreach ($profraw in $profraws) {
                            $targetName = "c$collectorIndex-$($profraw.Name)"
                            Copy-Item -LiteralPath $profraw.FullName -Destination (Join-Path $profileDirectory $targetName) -Force
                            Copy-Item -LiteralPath $profraw.FullName -Destination (Join-Path $rustRaw $targetName) -Force
                        }
                    }

                    $inputObjectsDir = Join-Path $resolvedInput "raw\objects"
                    if (Test-Path -LiteralPath $inputObjectsDir -PathType Container) {
                        $slotDir = Join-Path $objectExtractRoot "$collectorIndex"
                        New-LiteralDirectory $slotDir
                        foreach ($archive in @(Get-ChildItem -LiteralPath $inputObjectsDir -Filter "*.tar.zst" -File)) {
                            Invoke-Step "Extract coverage binaries from $($archive.Name)" {
                                & tar --zstd -xf $archive.FullName -C $slotDir
                            }
                        }
                        foreach ($archive in @(Get-ChildItem -LiteralPath $inputObjectsDir -Filter "*.tar.gz" -File)) {
                            Invoke-Step "Extract coverage binaries from $($archive.Name)" {
                                & tar -xzf $archive.FullName -C $slotDir
                            }
                        }
                        foreach ($binary in @(Get-ChildItem -LiteralPath $inputObjectsDir -File | Where-Object { $_.Extension -in @(".exe", ".dll") })) {
                            Copy-Item -LiteralPath $binary.FullName -Destination $slotDir -Force
                        }
                        foreach ($extracted in @(Get-ChildItem -LiteralPath $slotDir -File -Recurse | Where-Object { $_.Extension -in @(".exe", ".dll") } | Sort-Object FullName)) {
                            $collectedObjects.Add($extracted.FullName)
                        }
                    }

                    $inputPythonDir = Join-Path $resolvedInput "python"
                    if (Test-Path -LiteralPath (Join-Path $inputPythonDir "coverage.json") -PathType Leaf) {
                        Copy-Item -Path (Join-Path $inputPythonDir "*") -Destination $pythonReport -Recurse -Force
                    }

                    $inputJsDir = Join-Path $resolvedInput "javascript"
                    if (Test-Path -LiteralPath (Join-Path $inputJsDir "coverage-summary.json") -PathType Leaf) {
                        New-LiteralDirectory $jsReport
                        Copy-Item -Path (Join-Path $inputJsDir "*") -Destination $jsReport -Recurse -Force
                    }

                    $inputJsRawDir = Join-Path $resolvedInput "raw\javascript"
                    if (Test-Path -LiteralPath $inputJsRawDir -PathType Container) {
                        $jsRawFiles = @(Get-ChildItem -LiteralPath $inputJsRawDir -File)
                        if ($jsRawFiles.Count -gt 0) {
                            Copy-Item -LiteralPath $jsRawFiles.FullName -Destination $jsTemp -Force
                        }
                    }

                    $collectorIndex++
                }

                if ($collectedObjects.Count -eq 0) {
                    throw "No instrumented Rust coverage binaries were found in collector inputs"
                }

                Invoke-RustCoverageReports `
                    -ProfileDirectory $profileDirectory `
                    -RequireWinrtImplementation:$winrtCoverageExpected

                if (-not (Test-Path -LiteralPath (Join-Path $pythonReport "coverage.json") -PathType Leaf)) {
                    throw "Missing Python aggregate coverage summary from collector inputs"
                }
                if ($winrtCoverageExpected) {
                    foreach ($requiredPythonLayer in @($pythonRuntimeReport, $pythonWinrtReport, $pythonImplementationReport)) {
                        if (-not (Test-Path -LiteralPath (Join-Path $requiredPythonLayer "coverage.json") -PathType Leaf)) {
                            throw "Missing Python coverage layer summary: $requiredPythonLayer"
                        }
                    }
                }
                if (-not (Test-Path -LiteralPath (Join-Path $jsReport "coverage-summary.json") -PathType Leaf)) {
                    throw "Missing JavaScript aggregate coverage summary from collector inputs"
                }
                foreach ($requiredJsLayer in @(Get-JavaScriptCoverageLayers)) {
                    if (-not (Test-Path -LiteralPath (Join-Path $requiredJsLayer.Path "coverage-summary.json") -PathType Leaf)) {
                        throw "Missing JavaScript coverage layer summary: $($requiredJsLayer.Name)"
                    }
                }
            } catch {
                $pipelineError = $_
                Write-Warning "Coverage report merge failed: $($_.Exception.Message)"
            } finally {
                try {
                    Write-CoverageSummary
                } catch {
                    if (-not $pipelineError) { $pipelineError = $_ }
                    else { Write-Warning "Coverage summary generation also failed: $($_.Exception.Message)" }
                }
            }
        }
    }

    if ($pipelineError) {
        throw $pipelineError
    }

    if ($Phase -in @("All", "Report")) {
        Write-Host "`nCoverage reports:" -ForegroundColor Green
        Write-Host "  Rust:       $(Join-Path $rustReport 'html\index.html')"
        if (Test-Path -LiteralPath (Join-Path $pythonReport "html\index.html")) {
            Write-Host "  Python:     $(Join-Path $pythonReport 'html\index.html')"
        }
        Write-Host "  JavaScript: $(Join-Path $jsReport 'index.html')"
        Write-Host "    Runtime:  $(Join-Path $jsRuntimeReport 'index.html')"
        if ($winrtCoverageExpected) {
            Write-Host "    WinRT:    $(Join-Path $jsWinrtReport 'index.html')"
            Write-Host "    Impl:     $(Join-Path $jsImplementationReport 'index.html')"
        }
        if ($comCoverageExpected) {
            Write-Host "    COM:      $(Join-Path $jsComReport 'index.html')"
        }
    } else {
        Write-Host "`nCoverage collector phase '$Phase' completed: $output" -ForegroundColor Green
    }
} catch {
    $scriptError = $_
} finally {
    try {
        Restore-JavaScriptOutput
    } catch {
        if (-not $scriptError) {
            $scriptError = $_
        } else {
            Write-Warning "Restoring the JavaScript output also failed: $($_.Exception.Message)"
        }
    }
    try {
        if ($e2eGeneratedByCoverage -and (Test-Path -LiteralPath $e2eGenerated)) {
            Remove-Item -LiteralPath $e2eGenerated -Recurse -Force
        }
        if ($objectExtractRoot -and (Test-Path -LiteralPath $objectExtractRoot)) {
            Remove-Item -LiteralPath $objectExtractRoot -Recurse -Force
        }
        if (Test-Path -LiteralPath $scratchRoot) {
            Remove-Item -LiteralPath $scratchRoot -Recurse -Force
        }
    } catch {
        if (-not $scriptError) {
            $scriptError = $_
        } else {
            Write-Warning "Removing temporary coverage files also failed: $($_.Exception.Message)"
        }
    }
    try {
        Restore-ProcessState
    } catch {
        if (-not $scriptError) {
            $scriptError = $_
        } else {
            Write-Warning "Restoring the caller process state also failed: $($_.Exception.Message)"
        }
    }
}

if ($scriptError) {
    throw $scriptError
}
