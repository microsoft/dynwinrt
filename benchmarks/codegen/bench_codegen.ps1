#!/usr/bin/env pwsh
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

<#
.SYNOPSIS
Reproducible wall-clock, file-count, and output-size benchmark for dynwinrt-codegen.

.DESCRIPTION
Times fresh `dynwinrt-codegen` CLI invocations into clean temporary directories
(auto-cleaned on exit) across WinRT (`Uri`, `Windows.Foundation`, `Windows.UI.Xaml`
in JS and Python; honors `DYNWINRT_WINDOWS_WINMD` / `-WindowsWinmd`) and Classic COM
(`IStream` + `com-census`, when `Windows.Win32.winmd` is available via
`DYNWINRT_WIN32_WINMD` / `-Win32Winmd` or `NUGET_PACKAGES` / `$HOME/.nuget/packages`).

.EXAMPLE
.\benchmarks\codegen\bench_codegen.ps1

.EXAMPLE
.\benchmarks\codegen\bench_codegen.ps1 -Runs 1 -Warmup 0 -Targets uri,foundation,com -JsonPath .\bench_codegen.json
#>

param(
    [string]$Codegen = $env:DYNWINRT_CODEGEN,
    [string]$WindowsWinmd = $env:DYNWINRT_WINDOWS_WINMD,
    [string]$Win32Winmd = $env:DYNWINRT_WIN32_WINMD,
    [ValidateRange(1, 100)]
    [int]$Runs = 3,
    [ValidateRange(0, 20)]
    [int]$Warmup = 1,
    [string[]]$Targets = @("all"),
    [string]$JsonPath,
    [switch]$JsonOnly,
    [switch]$Build,
    [switch]$KeepGenerated
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent

function Resolve-CargoTargetRoot {
    if ($env:CARGO_TARGET_DIR -and $env:CARGO_TARGET_DIR.Trim()) {
        if ([System.IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) {
            return $env:CARGO_TARGET_DIR
        }
        return [System.IO.Path]::GetFullPath((Join-Path $repoRoot $env:CARGO_TARGET_DIR))
    }
    return (Join-Path $repoRoot "target")
}

function Resolve-WindowsWinmd {
    param(
        [string]$ExplicitPath,
        [bool]$WasConfigured
    )

    if (-not $WasConfigured -and -not $ExplicitPath) {
        return $null
    }
    if (-not $ExplicitPath -or -not $ExplicitPath.Trim()) {
        throw "Configured Windows metadata path (DYNWINRT_WINDOWS_WINMD / -WindowsWinmd) is empty."
    }
    if (-not (Test-Path -LiteralPath $ExplicitPath -PathType Leaf)) {
        throw "Configured Windows metadata file not found (DYNWINRT_WINDOWS_WINMD / -WindowsWinmd): $ExplicitPath"
    }
    return (Resolve-Path -LiteralPath $ExplicitPath).Path
}

function Resolve-CodegenExe {
    param(
        [string]$ExplicitPath,
        [bool]$WasConfigured,
        [switch]$AllowBuild
    )

    if ($WasConfigured -or $ExplicitPath) {
        if (-not $ExplicitPath -or -not $ExplicitPath.Trim()) {
            throw "Configured dynwinrt-codegen path (DYNWINRT_CODEGEN / -Codegen) is empty."
        }
        if (-not (Test-Path -LiteralPath $ExplicitPath -PathType Leaf)) {
            throw "dynwinrt-codegen executable not found: $ExplicitPath"
        }
        return (Resolve-Path -LiteralPath $ExplicitPath).Path
    }

    $targetRoot = Resolve-CargoTargetRoot

    if ($AllowBuild) {
        $manifestPath = Join-Path $repoRoot "Cargo.toml"
        Push-Location $repoRoot
        try {
            & cargo build --manifest-path $manifestPath -p dynwinrt-codegen --release | ForEach-Object {
                [Console]::Error.WriteLine($_)
            }
            if ($LASTEXITCODE -ne 0) {
                throw "Failed to build dynwinrt-codegen --release (exit $LASTEXITCODE)"
            }
        } finally {
            Pop-Location
        }
        $builtExe = Join-Path $targetRoot "release\dynwinrt-codegen.exe"
        if (-not (Test-Path -LiteralPath $builtExe -PathType Leaf)) {
            throw "Built dynwinrt-codegen executable not found at expected target path: $builtExe"
        }
        return (Resolve-Path -LiteralPath $builtExe).Path
    }

    $candidates = @(
        (Join-Path $targetRoot "release\dynwinrt-codegen.exe"),
        (Join-Path $targetRoot "debug\dynwinrt-codegen.exe")
    )
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }

    throw "dynwinrt-codegen.exe not found under $targetRoot (release or debug). Build it with 'cargo build -p dynwinrt-codegen --release' or pass -Build / -Codegen <path>."
}

function Find-Win32Winmd {
    param(
        [string]$ExplicitPath,
        [bool]$WasConfigured
    )

    if ($WasConfigured -or $ExplicitPath) {
        if (-not $ExplicitPath -or -not $ExplicitPath.Trim()) {
            throw "Configured Win32 metadata path (DYNWINRT_WIN32_WINMD / -Win32Winmd) is empty."
        }
        if (-not (Test-Path -LiteralPath $ExplicitPath -PathType Leaf)) {
            throw "Specified Win32 metadata file not found: $ExplicitPath"
        }
        return (Resolve-Path -LiteralPath $ExplicitPath).Path
    }

    $nugetPackages = if ($env:NUGET_PACKAGES -and $env:NUGET_PACKAGES.Trim()) {
        $env:NUGET_PACKAGES
    } elseif ($HOME) {
        Join-Path $HOME ".nuget\packages"
    } else {
        Join-Path $env:USERPROFILE ".nuget\packages"
    }

    if ($nugetPackages -and (Test-Path -LiteralPath $nugetPackages -PathType Container)) {
        $pkgDirs = Get-ChildItem -LiteralPath $nugetPackages -Directory -Filter "microsoft.windows.sdk.win32metadata*" -ErrorAction SilentlyContinue
        $candidates = foreach ($dir in $pkgDirs) {
            Get-ChildItem -LiteralPath $dir.FullName -Filter "Windows.Win32.winmd" -File -Recurse -ErrorAction SilentlyContinue
        }
        $latest = $candidates | Sort-Object LastWriteTime -Descending | Select-Object -First 1
        if ($latest) {
            return $latest.FullName
        }
    }

    return $null
}

function Invoke-CodegenProcess {
    param(
        [string]$ExePath,
        [string[]]$Arguments
    )

    $psi = [System.Diagnostics.ProcessStartInfo]::new($ExePath)
    $psi.WorkingDirectory = $repoRoot
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    foreach ($arg in $Arguments) {
        [void]$psi.ArgumentList.Add($arg)
    }

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $proc = [System.Diagnostics.Process]::Start($psi)
    try {
        $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
        $stderrTask = $proc.StandardError.ReadToEndAsync()
        $proc.WaitForExit()
        $sw.Stop()
        $stdout = $stdoutTask.GetAwaiter().GetResult()
        $stderr = $stderrTask.GetAwaiter().GetResult()
        if ($proc.ExitCode -ne 0) {
            throw "dynwinrt-codegen exited with code $($proc.ExitCode) for [$($Arguments -join ' ')]:`n$stderr`n$stdout"
        }
        return [pscustomobject]@{
            ElapsedMs = [math]::Round($sw.Elapsed.TotalMilliseconds, 2)
            Stdout    = $stdout
            Stderr    = $stderr
        }
    } finally {
        $proc.Dispose()
    }
}

function Get-DirectoryStats {
    param([string]$Directory)

    $files = @(Get-ChildItem -LiteralPath $Directory -File -Recurse)
    $totalBytes = [int64]0
    $largestFile = $null
    $largestBytes = [int64]0
    $prefixLen = $Directory.TrimEnd('\', '/').Length + 1

    foreach ($file in $files) {
        $totalBytes += $file.Length
        if ($file.Length -gt $largestBytes) {
            $largestBytes = $file.Length
            $largestFile = $file.FullName.Substring($prefixLen).Replace('\', '/')
        }
    }

    return [pscustomobject]@{
        FileCount        = $files.Count
        TotalBytes       = $totalBytes
        LargestFile      = $largestFile
        LargestFileBytes = $largestBytes
    }
}

function Get-Median {
    param([double[]]$Values)

    $sorted = @($Values | Sort-Object)
    $mid = [int][math]::Floor($sorted.Count / 2)
    if (($sorted.Count % 2) -eq 1) {
        return [math]::Round($sorted[$mid], 2)
    }
    return [math]::Round(($sorted[$mid - 1] + $sorted[$mid]) / 2.0, 2)
}

$windowsWinmdConfigured = $PSBoundParameters.ContainsKey("WindowsWinmd") -or (Test-Path Env:DYNWINRT_WINDOWS_WINMD)
$win32WinmdConfigured = $PSBoundParameters.ContainsKey("Win32Winmd") -or (Test-Path Env:DYNWINRT_WIN32_WINMD)
$codegenConfigured = $PSBoundParameters.ContainsKey("Codegen") -or (Test-Path Env:DYNWINRT_CODEGEN)

$resolvedWindowsWinmd = Resolve-WindowsWinmd -ExplicitPath $WindowsWinmd -WasConfigured $windowsWinmdConfigured
$resolvedWin32Winmd = Find-Win32Winmd -ExplicitPath $Win32Winmd -WasConfigured $win32WinmdConfigured
$codegenExe = Resolve-CodegenExe -ExplicitPath $Codegen -WasConfigured $codegenConfigured -AllowBuild:$Build

$validTargetGroups = @("all", "uri", "foundation", "xaml", "com", "com_census")
$normalizedTargets = @(
    foreach ($entry in $Targets) {
        foreach ($part in ($entry -split ",")) {
            $trimmed = $part.Trim().ToLowerInvariant()
            if (-not $trimmed) { continue }
            if ($trimmed -notin $validTargetGroups) {
                throw "Invalid target '$trimmed'. Valid values: $($validTargetGroups -join ', ')."
            }
            $trimmed
        }
    }
)
if ($normalizedTargets.Count -eq 0) {
    throw "At least one target must be specified. Valid values: $($validTargetGroups -join ', ')."
}

[string[]]$selectedGroups = if ("all" -in $normalizedTargets) {
    @("uri", "foundation", "xaml", "com", "com_census")
} else {
    @($normalizedTargets | Select-Object -Unique)
}

$definitions = @(
    @{ Name = "uri_js"; Group = "uri"; Kind = "generate"; Args = @("generate", "--namespace", "Windows.Foundation", "--class-name", "Uri", "--lang", "js") }
    @{ Name = "uri_js_esm"; Group = "uri"; Kind = "generate"; Args = @("generate", "--namespace", "Windows.Foundation", "--class-name", "Uri", "--lang", "js", "--module-format", "esm") }
    @{ Name = "uri_py"; Group = "uri"; Kind = "generate"; Args = @("generate", "--namespace", "Windows.Foundation", "--class-name", "Uri", "--lang", "py") }
    @{ Name = "windows_foundation_js"; Group = "foundation"; Kind = "generate"; Args = @("generate", "--namespace", "Windows.Foundation", "--lang", "js") }
    @{ Name = "windows_foundation_py"; Group = "foundation"; Kind = "generate"; Args = @("generate", "--namespace", "Windows.Foundation", "--lang", "py") }
    @{ Name = "windows_ui_xaml_js"; Group = "xaml"; Kind = "generate"; Args = @("generate", "--namespace", "Windows.UI.Xaml", "--lang", "js") }
    @{ Name = "windows_ui_xaml_py"; Group = "xaml"; Kind = "generate"; Args = @("generate", "--namespace", "Windows.UI.Xaml", "--lang", "py") }
    @{ Name = "com_istream_js"; Group = "com"; Kind = "generate"; RequiresWin32 = $true; Args = @("generate", "--namespace", "Windows.Win32.System.Com", "--class-name", "IStream", "--lang", "js") }
    @{ Name = "com_census"; Group = "com_census"; Kind = "com_census"; RequiresWin32 = $true; Args = @("com-census", "--json") }
)

$tempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("dynwinrt-bench-codegen-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tempRoot | Out-Null

$results = [System.Collections.Generic.List[object]]::new()

try {
    foreach ($def in $definitions) {
        if ($def.Group -notin $selectedGroups) {
            continue
        }

        if ($def.RequiresWin32 -and -not $resolvedWin32Winmd) {
            $results.Add([ordered]@{
                name               = $def.Name
                group              = $def.Group
                skipped            = $true
                skip_reason        = "Windows.Win32.winmd not found (set DYNWINRT_WIN32_WINMD or install Microsoft.Windows.SDK.Win32Metadata)"
                runs               = 0
                median_ms          = $null
                min_ms             = $null
                max_ms             = $null
                samples_ms         = @()
                file_count         = 0
                total_bytes        = 0
                largest_file       = $null
                largest_file_bytes = 0
            })
            continue
        }

        $baseArgs = [System.Collections.Generic.List[string]]::new()
        foreach ($a in $def.Args) {
            $baseArgs.Add($a)
        }
        if ($def.RequiresWin32) {
            $baseArgs.Add("--winmd")
            $baseArgs.Add($resolvedWin32Winmd)
        } elseif ($resolvedWindowsWinmd) {
            $baseArgs.Add("--winmd")
            $baseArgs.Add($resolvedWindowsWinmd)
        }

        # Warmup runs (unmeasured)
        for ($w = 0; $w -lt $Warmup; $w++) {
            $runArgs = @($baseArgs)
            $outDir = $null
            $runParent = $null
            if ($def.Kind -eq "generate") {
                # Keep the leaf directory name constant across runs so Python package
                # import_name (derived from the leaf directory name) is deterministic.
                $runParent = Join-Path $tempRoot "warmup_$w"
                $outDir = Join-Path $runParent $def.Name
                New-Item -ItemType Directory -Force -Path $runParent | Out-Null
                $runArgs += @("--output", $outDir)
            }
            $null = Invoke-CodegenProcess -ExePath $codegenExe -Arguments $runArgs
            if ($outDir -and (Test-Path -LiteralPath $outDir)) {
                Remove-Item -LiteralPath $outDir -Recurse -Force
            }
        }

        $samples = [System.Collections.Generic.List[double]]::new()
        $stats = [pscustomobject]@{
            FileCount        = 0
            TotalBytes       = [int64]0
            LargestFile      = $null
            LargestFileBytes = [int64]0
        }
        $censusSummary = $null

        for ($r = 0; $r -lt $Runs; $r++) {
            $runArgs = @($baseArgs)
            $outDir = $null
            if ($def.Kind -eq "generate") {
                $runParent = Join-Path $tempRoot "run_$r"
                $outDir = Join-Path $runParent $def.Name
                New-Item -ItemType Directory -Force -Path $runParent | Out-Null
                $runArgs += @("--output", $outDir)
            }

            $inv = Invoke-CodegenProcess -ExePath $codegenExe -Arguments $runArgs
            $samples.Add($inv.ElapsedMs)

            if ($def.Kind -eq "generate") {
                $runStats = Get-DirectoryStats -Directory $outDir
                if ($runStats.FileCount -le 0 -or $runStats.TotalBytes -le 0) {
                    throw "Benchmark '$($def.Name)' produced empty output in $outDir"
                }
                if ($r -eq 0) {
                    $stats = $runStats
                } else {
                    if ($runStats.FileCount -ne $stats.FileCount -or $runStats.TotalBytes -ne $stats.TotalBytes) {
                        throw "Non-deterministic codegen output for '$($def.Name)': run 0 had $($stats.FileCount) files / $($stats.TotalBytes) B vs run $r with $($runStats.FileCount) files / $($runStats.TotalBytes) B"
                    }
                }
                if (-not $KeepGenerated -or $r -lt ($Runs - 1)) {
                    Remove-Item -LiteralPath $outDir -Recurse -Force
                }
            } elseif ($def.Kind -eq "com_census") {
                $parsed = $inv.Stdout | ConvertFrom-Json
                if ($parsed.eligible_interfaces -le 0) {
                    throw "com-census reported non-positive eligible_interfaces: $($parsed.eligible_interfaces)"
                }
                $censusSummary = [ordered]@{
                    eligible_interfaces   = $parsed.eligible_interfaces
                    complete_interfaces   = $parsed.complete_interfaces
                    incomplete_interfaces = $parsed.incomplete_interfaces
                }
            }
        }

        $entry = [ordered]@{
            name               = $def.Name
            group              = $def.Group
            skipped            = $false
            runs               = $Runs
            median_ms          = Get-Median -Values $samples.ToArray()
            min_ms             = [math]::Round(($samples | Measure-Object -Minimum).Minimum, 2)
            max_ms             = [math]::Round(($samples | Measure-Object -Maximum).Maximum, 2)
            samples_ms         = $samples.ToArray()
            file_count         = $stats.FileCount
            total_bytes        = $stats.TotalBytes
            largest_file       = $stats.LargestFile
            largest_file_bytes = $stats.LargestFileBytes
        }
        if ($censusSummary) {
            $entry["census"] = $censusSummary
        }
        $results.Add($entry)
    }

    $report = [ordered]@{
        schema_version = 1
        harness        = "codegen_cli"
        timestamp      = [DateTime]::UtcNow.ToString("o")
        host           = [ordered]@{
            os            = [System.Environment]::OSVersion.VersionString
            ps_version    = $PSVersionTable.PSVersion.ToString()
            logical_cores = [System.Environment]::ProcessorCount
        }
        config         = [ordered]@{
            codegen_exe   = $codegenExe
            windows_winmd = $resolvedWindowsWinmd
            win32_winmd   = $resolvedWin32Winmd
            runs          = $Runs
            warmup        = $Warmup
            targets       = $selectedGroups
        }
        targets        = $results.ToArray()
    }
    if ($KeepGenerated) {
        $report["kept_dir"] = $tempRoot
    }

    $jsonText = $report | ConvertTo-Json -Depth 6
    if ($JsonPath) {
        $resolvedJson = [System.IO.Path]::GetFullPath($JsonPath)
        $jsonDir = Split-Path $resolvedJson -Parent
        if ($jsonDir -and -not (Test-Path -LiteralPath $jsonDir)) {
            New-Item -ItemType Directory -Force -Path $jsonDir | Out-Null
        }
        Set-Content -LiteralPath $resolvedJson -Value $jsonText -Encoding utf8
    }

    if ($JsonOnly) {
        Write-Output $jsonText
    } else {
        Write-Host ""
        Write-Host "dynwinrt-codegen CLI Benchmark ($Runs timed runs, $Warmup warmup)" -ForegroundColor Cyan
        Write-Host "  Binary: $codegenExe"
        if ($resolvedWindowsWinmd) {
            Write-Host "  WinRT:  $resolvedWindowsWinmd"
        }
        if ($resolvedWin32Winmd) {
            Write-Host "  Win32:  $resolvedWin32Winmd"
        } else {
            Write-Host "  Win32:  <not found — Classic COM targets skipped>" -ForegroundColor DarkYellow
        }
        Write-Host ""

        $nameW = [int][math]::Max(6, ($results | ForEach-Object { $_.name.Length } | Measure-Object -Maximum).Maximum)
        $header = "{0,-$nameW} | {1,10} | {2,10} | {3,10} | {4,6} | {5,10} | {6}" -f "Target", "Median ms", "Min ms", "Max ms", "Files", "Size KB", "Status"
        Write-Host $header
        Write-Host ("-" * $header.Length)

        foreach ($r in $results) {
            if ($r.skipped) {
                Write-Host ("{0,-$nameW} | {1,10} | {2,10} | {3,10} | {4,6} | {5,10} | {6}" -f $r.name, "-", "-", "-", "-", "-", "SKIPPED") -ForegroundColor DarkYellow
            } else {
                $kb = [math]::Round($r.total_bytes / 1024.0, 1)
                $status = if ($r.Contains("census")) {
                    "OK ($($r.census.complete_interfaces)/$($r.census.eligible_interfaces) complete)"
                } else {
                    "OK"
                }
                Write-Host ("{0,-$nameW} | {1,10:N2} | {2,10:N2} | {3,10:N2} | {4,6} | {5,10:N1} | {6}" -f $r.name, $r.median_ms, $r.min_ms, $r.max_ms, $r.file_count, $kb, $status)
            }
        }

        Write-Host ""
        Write-Host "JSON:"
        Write-Output $jsonText
    }
} finally {
    if (-not $KeepGenerated) {
        if (Test-Path -LiteralPath $tempRoot) {
            Remove-Item -LiteralPath $tempRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
    } else {
        [Console]::Error.WriteLine("Kept generated directory: $tempRoot")
    }
}
