#!/usr/bin/env pwsh
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

$ErrorActionPreference = "Stop"
# Capture the intentional nonzero generation boundaries before checking them.
$PSNativeCommandUseErrorActionPreference = $false
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$scratch = Join-Path $root "target\prebuilt-codegen-$PID-$([Guid]::NewGuid().ToString('N'))"
$scripts = Join-Path $scratch "tests\e2e"
$shell = (Get-Process -Id $PID).Path
$trace = Join-Path $scratch "trace.jsonl"
$prebuilt = Join-Path $scratch "artifact with spaces\codegen.ps1"
$python = Join-Path $scratch "python.ps1"
$pyrightStub = Join-Path $scratch "pyright.ps1"
$tscStub = Join-Path $scratch "tsc.ps1"
try {
    New-Item -ItemType Directory -Path $scripts, (Split-Path $prebuilt) -Force | Out-Null
    foreach ($file in @(
        "e2e_test.ps1",
        "implementation_test.ps1",
        "codegen.ps1",
        "typecheck.ps1",
        "e2e_specs.json",
        "check_generated_python.py"
    )) {
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot $file) -Destination $scripts
    }
    Set-Content -LiteralPath (Join-Path $scratch "metadata.winmd") -Value "external metadata boundary"
    @'
if ($env:TYPECHECK_TRACE) {
    @{ kind = "python"; arguments = @($args); mypyPath = $env:MYPYPATH } | ConvertTo-Json -Compress |
        Add-Content -LiteralPath $env:TYPECHECK_TRACE
}
$global:LASTEXITCODE = if ($args.Count -ge 2 -and $args[0] -eq "-m" -and $args[1] -eq "mypy") {
    [int]$env:TYPECHECK_EXIT
} else { 0 }
'@ | Set-Content -LiteralPath $python
    @'
if ($env:TYPECHECK_TRACE) {
    $record = @{ kind = "pyright"; arguments = @($args) }
    $projectIndex = [Array]::IndexOf($args, "-p")
    if ($projectIndex -ge 0 -and $projectIndex + 1 -lt $args.Count -and (Test-Path -LiteralPath $args[$projectIndex + 1])) {
        $record.config = Get-Content -LiteralPath $args[$projectIndex + 1] -Raw | ConvertFrom-Json
    }
    $record | ConvertTo-Json -Depth 8 -Compress | Add-Content -LiteralPath $env:TYPECHECK_TRACE
}
$global:LASTEXITCODE = if ($env:PYRIGHT_EXIT) { [int]$env:PYRIGHT_EXIT } else { 0 }
'@ | Set-Content -LiteralPath $pyrightStub
    @'
@{ kind = "prebuilt"; arguments = @($args) } | ConvertTo-Json -Compress |
    Add-Content -LiteralPath $env:CODEGEN_TRACE
$outputIndex = [Array]::IndexOf($args, "--output")
if ($outputIndex -ge 0) { New-Item -ItemType Directory -Path $args[$outputIndex + 1] -Force | Out-Null }
$global:LASTEXITCODE = if (@(Get-Content $env:CODEGEN_TRACE).Count -eq [int]$env:CODEGEN_STOP) { 23 } else { 0 }
'@ | Set-Content -LiteralPath $prebuilt
    $jsDist = Join-Path $scratch "bindings\js\dist"
    $jsTsc = Join-Path $scratch "bindings\js\node_modules\typescript\bin\tsc"
    $jsTsx = Join-Path $scratch "bindings\js\node_modules\.bin\tsx.cmd"
    $jsTypes = Join-Path $scratch "bindings\js\node_modules\@types"
    New-Item -ItemType Directory -Path $jsDist, (Split-Path $jsTsc), (Split-Path $jsTsx), $jsTypes -Force | Out-Null
    Set-Content -LiteralPath (Join-Path $jsDist "winrt.d.ts") -Value "export {};"
    Set-Content -LiteralPath $jsTsc -Value "// stub tsc"
    Set-Content -LiteralPath $jsTsx -Value "@echo {`"kind`":`"tsx`"}>>`"%TS_TYPECHECK_TRACE%`"`r`n@exit /b 0"
    @'
if ($env:TS_TYPECHECK_TRACE) {
    $record = @{ kind = "tsc-direct"; arguments = @($args) }
    $projectIndex = [Array]::IndexOf($args, "-p")
    if ($projectIndex -ge 0 -and $projectIndex + 1 -lt $args.Count -and (Test-Path -LiteralPath $args[$projectIndex + 1])) {
        $record.tsconfig = Get-Content -LiteralPath $args[$projectIndex + 1] -Raw | ConvertFrom-Json
    }
    $record | ConvertTo-Json -Depth 8 -Compress | Add-Content -LiteralPath $env:TS_TYPECHECK_TRACE
}
$global:LASTEXITCODE = if ($env:TS_TYPECHECK_EXIT) { [int]$env:TS_TYPECHECK_EXIT } else { 0 }
'@ | Set-Content -LiteralPath $tscStub
    @'
param([string]$CaseFile)
$ErrorActionPreference = "Stop"
function cargo {
    @{ kind = "cargo"; arguments = @($args) } | ConvertTo-Json -Compress | Add-Content $env:CODEGEN_TRACE
    $global:LASTEXITCODE = 31
}
$case = Get-Content -LiteralPath $CaseFile -Raw | ConvertFrom-Json -AsHashtable
if ($case.ContainsKey("tsTypecheckExit")) {
    $env:TS_TYPECHECK_TRACE = Join-Path $PSScriptRoot "ts-typecheck-trace.jsonl"
    $env:TS_TYPECHECK_EXIT = $case.tsTypecheckExit
    $env:DYNWINRT_TSC = if ($case.ContainsKey("tscPath")) { $case.tscPath } else { $null }
    function node {
        $record = @{ kind = "node"; arguments = @($args) }
        $projectIndex = [Array]::IndexOf($args, "-p")
        if ($projectIndex -ge 0 -and $projectIndex + 1 -lt $args.Count -and (Test-Path -LiteralPath $args[$projectIndex + 1])) {
            $record.tsconfig = Get-Content -LiteralPath $args[$projectIndex + 1] -Raw | ConvertFrom-Json
        }
        $record | ConvertTo-Json -Depth 8 -Compress | Add-Content -LiteralPath $env:TS_TYPECHECK_TRACE
        $global:LASTEXITCODE = if ($args.Count -ge 2 -and $args[1] -eq "--noEmit") {
            [int]$env:TS_TYPECHECK_EXIT
        } else { 0 }
    }
}
$env:DYNWINRT_CODEGEN = $case.environmentCodegen
$env:DYNWINRT_WIN32_WINMD = Join-Path $PSScriptRoot "metadata.winmd"
$env:DYNWINRT_WINDOWS_WINMD = $env:DYNWINRT_WIN32_WINMD
$env:CODEGEN_TRACE = Join-Path $PSScriptRoot "trace.jsonl"
$env:CODEGEN_STOP = $case.stop
$env:TYPECHECK_TRACE = if ($case.ContainsKey("typecheckExit")) {
    Join-Path $PSScriptRoot "typecheck-trace.jsonl"
} else { $null }
$env:TYPECHECK_EXIT = $case.typecheckExit
$env:DYNWINRT_PYRIGHT = if ($case.ContainsKey("pyrightPath")) { $case.pyrightPath } else { $null }
$env:DYNWINRT_REQUIRE_PYRIGHT = if ($case.ContainsKey("requirePyright")) { $case.requirePyright } else { $null }
$env:PYRIGHT_EXIT = if ($case.ContainsKey("pyrightExit")) { $case.pyrightExit } else { 0 }
$env:MYPYPATH = "preserved-mypy-path"
$parameters = $case.parameters
& (Join-Path $PSScriptRoot "tests\e2e\$($case.script)") @parameters
exit $LASTEXITCODE
'@ | Set-Content -LiteralPath (Join-Path $scratch "harness.ps1")

    function Invoke-GenerationCase([string]$Script, [hashtable]$Parameters, [int]$Stop, [string]$EnvironmentCodegen = "") {
        if (Test-Path $trace) { Remove-Item -LiteralPath $trace }
        $caseFile = Join-Path $scratch "case.json"
        @{
            script = $Script; parameters = $Parameters; stop = $Stop
            environmentCodegen = if ($EnvironmentCodegen) { $EnvironmentCodegen } else { $null }
        } |
            ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $caseFile
        $output = & $shell -NoProfile -File (Join-Path $scratch "harness.ps1") $caseFile 2>&1 | Out-String
        if ($LASTEXITCODE -eq 0) { throw "The deliberately failing generation boundary became green: $output" }
        $records = @(Get-Content -LiteralPath $trace | ForEach-Object { $_ | ConvertFrom-Json })
        if ($records.Count -ne $Stop) { throw "Expected $Stop invocations, got $($records.Count): $output" }
        return $records
    }

    $active = (Get-Content (Join-Path $scripts "e2e_specs.json") -Raw | ConvertFrom-Json).specs |
        Where-Object { -not $_.skip_reason }
    $namespaces = @(
        foreach ($lang in @("py", "ts")) {
            $active | Where-Object { -not $_.langs -or $lang -in $_.langs } |
                Select-Object -ExpandProperty namespace -Unique
        }
    )
    $winrt = Invoke-GenerationCase "e2e_test.ps1" @{
        SkipBuild = $true; Suite = "standard"; Lang = @("py", "ts"); Python = $shell; Codegen = $prebuilt
    } $namespaces.Count
    $native = Invoke-GenerationCase "e2e_test.ps1" @{
        SkipBuild = $true; Suite = "standard"; Lang = @("com", "win32"); Python = $shell
    } 13 $prebuilt
    foreach ($record in @($winrt) + @($native)) {
        if ($record.kind -ne "prebuilt" -or $record.arguments[0] -ne "generate") {
            throw "Artifact mode invoked Cargo or lost generation arguments"
        }
    }
    if ("Windows.Media" -notin @($native | ForEach-Object {
        $index = [Array]::IndexOf($_.arguments, "--namespace")
        if ($index -ge 0) { $_.arguments[$index + 1] }
    })) { throw "COM interop lost WinRT generation" }
    if (-not ($native | Where-Object { ($_.arguments -join " ") -match '\bIWICPalette\b' })) {
        throw "Classic COM WIC generation lost the caller-sized palette output"
    }
    if (($native[-1].arguments -join " ") -notlike "*Windows.Win32.System.Registry.Apis*") {
        throw "Flat Win32 generation did not use the prebuilt path"
    }
    foreach ($language in @("py", "ts")) {
        $implementation = Invoke-GenerationCase "implementation_test.ps1" @{
            Lang = @($language); Codegen = $prebuilt
        } 1
        if ($implementation.kind -ne "prebuilt") { throw "Implementation generation rebuilt codegen" }
    }
    $pythonNamespaces = @($active | Where-Object { -not $_.langs -or "py" -in $_.langs } |
        Select-Object -ExpandProperty namespace -Unique)
    $all = Invoke-GenerationCase "e2e_test.ps1" @{
        SkipBuild = $true; Suite = "all"; Lang = @("py"); Python = $python; Codegen = $prebuilt
    } ($pythonNamespaces.Count + 1)
    if ($all[-1].kind -ne "prebuilt" -or ($all[-1].arguments -join " ") -notlike "*IBackgroundTask*") {
        throw "The full suite did not forward prebuilt codegen into its implementation sub-suite"
    }
    $fallback = Invoke-GenerationCase "e2e_test.ps1" @{
        SkipBuild = $true; Suite = "standard"; Lang = @("py"); Python = $shell
        CargoProfile = "coverage"; CargoTarget = "x86_64-pc-windows-msvc"
    } 1
    if ($fallback.kind -ne "cargo" -or ($fallback.arguments -join " ") -notlike
        "run -p dynwinrt-codegen --profile coverage --target x86_64-pc-windows-msvc --quiet -- generate *") {
        throw "Omitted prebuilt override changed the developer/profile fallback"
    }

    # Trace the real orchestrators past generation, including typecheck failure.
    # Native calls remain stubs here; actual generated-package checks run in E2E.
    foreach ($script in @("e2e_test.ps1", "implementation_test.ps1")) {
        foreach ($typecheckExit in @(0, 29)) {
            $typecheckTrace = Join-Path $scratch "typecheck-trace.jsonl"
            if (Test-Path $typecheckTrace) { Remove-Item -LiteralPath $typecheckTrace }
            $parameters = @{ Lang = @("py"); Python = $python; Codegen = $prebuilt; KeepGenerated = $true }
            if ($script -eq "e2e_test.ps1") {
                $parameters.Suite = "standard"
                $parameters.SkipBuild = $true
            }
            $caseFile = Join-Path $scratch "typecheck-case.json"
            $casePayload = @{
                script = $script; parameters = $parameters; stop = 0
                typecheckExit = $typecheckExit
                pyrightPath = $pyrightStub
                requirePyright = "1"
                pyrightExit = 0
            }
            $casePayload | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $caseFile
            $output = & $shell -NoProfile -File (Join-Path $scratch "harness.ps1") $caseFile 2>&1 | Out-String
            $expectedExit = if ($typecheckExit -eq 0) { 0 } else { 1 }
            if ($LASTEXITCODE -ne $expectedExit) {
                throw "Unexpected $script typecheck exit $LASTEXITCODE (expected $expectedExit): $output"
            }
            $records = @(Get-Content -LiteralPath $typecheckTrace | ForEach-Object { $_ | ConvertFrom-Json })
            $checks = @($records | Where-Object { $_.kind -eq "python" -and $_.arguments[0] -eq "-m" -and $_.arguments[1] -eq "mypy" })
            $prefix = if ($script -eq "implementation_test.ps1") { "implementations\" } else { "" }
            $expectedSource = Join-Path $scripts "e2e_generated\${prefix}python_bindings\src"
            if ($checks.Count -ne 1 -or $checks[0].mypyPath.Replace('\\?\', '') -ne $expectedSource) {
                throw "$script must check the generated project's src directory: $($checks | ConvertTo-Json -Depth 5)"
            }
            $expectedPackage = Join-Path $expectedSource "python_bindings"
            $expectedConsumer = if ($script -eq "implementation_test.ps1") {
                Join-Path $scripts "typecheck\python_implementation_api.py"
            } else {
                Join-Path $scripts "typecheck\python_generated_api.py"
            }
            $mypyArgs = @($checks[0].arguments | ForEach-Object { ([string]$_).Replace('\\?\', '') })
            if ($expectedPackage -notin $mypyArgs -or $expectedConsumer -notin $mypyArgs) {
                throw "$script mypy must check both generated package and consumer fixture: $($mypyArgs -join ' ')"
            }
            $pyrightChecks = @($records | Where-Object { $_.kind -eq "pyright" })
            $expectedConsumerRel = if ($script -eq "implementation_test.ps1") {
                "../../typecheck/python_implementation_api.py"
            } else {
                "../typecheck/python_generated_api.py"
            }
            if ($typecheckExit -eq 0) {
                if ($pyrightChecks.Count -ne 2) {
                    throw "$script must invoke pyright for both generated stubs and consumer: $($pyrightChecks | ConvertTo-Json -Depth 6)"
                }
                $stubsCfg = $pyrightChecks[0].config
                $consumerCfg = $pyrightChecks[1].config
                if (
                    $stubsCfg.typeCheckingMode -ne "strict" -or
                    "python_bindings/src/python_bindings/**/*.pyi" -notin @($stubsCfg.include) -or
                    $consumerCfg.typeCheckingMode -ne "strict" -or
                    $expectedConsumerRel -notin @($consumerCfg.include)
                ) {
                    throw "$script pyright configs weakened or incomplete: $($pyrightChecks | ConvertTo-Json -Depth 6)"
                }
            } elseif ($pyrightChecks.Count -ne 0) {
                throw "$script ran pyright after failing mypy"
            }
            $native = @($records | Where-Object { $_.kind -eq "python" -and $_.arguments[0] -like "*\runners\*.py" })
            if ($typecheckExit -eq 0 -or $script -eq "implementation_test.ps1") {
                if ($native.Count -eq 0) { throw "$script did not reach the expected native runner boundary" }
                if (@($native | Where-Object { $_.mypyPath -ne "preserved-mypy-path" }).Count -ne 0) {
                    throw "$script did not restore MYPYPATH after its typecheck"
                }
            } elseif ($native.Count -ne 0) {
                throw "$script continued past its failing static typecheck"
            }
        }
    }

    # Verify pyright failure and invalid DYNWINRT_PYRIGHT fail fast before py_runner.py
    # (invalid DYNWINRT_PYRIGHT fails in preflight before running mypy or codegen).
    foreach ($pyrightCase in @(
        @{ pyrightPath = $pyrightStub; requirePyright = "1"; pyrightExit = 29; expectPreflightFail = $false },
        @{ pyrightPath = (Join-Path $scratch "missing-pyright.cmd"); requirePyright = "1"; pyrightExit = 0; expectPreflightFail = $true }
    )) {
        $typecheckTrace = Join-Path $scratch "typecheck-trace.jsonl"
        if (Test-Path $typecheckTrace) { Remove-Item -LiteralPath $typecheckTrace }
        if (Test-Path $trace) { Remove-Item -LiteralPath $trace }
        $caseFile = Join-Path $scratch "pyright-fail-case.json"
        @{
            script = "e2e_test.ps1"
            parameters = @{
                Lang = @("py"); Suite = "standard"; SkipBuild = $true
                Python = $python; Codegen = $prebuilt; KeepGenerated = $true
            }
            stop = 0
            typecheckExit = 0
            pyrightPath = $pyrightCase.pyrightPath
            requirePyright = $pyrightCase.requirePyright
            pyrightExit = $pyrightCase.pyrightExit
        } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $caseFile
        $output = & $shell -NoProfile -File (Join-Path $scratch "harness.ps1") $caseFile 2>&1 | Out-String
        if ($LASTEXITCODE -ne 1) {
            throw "Expected pyright failure case to exit 1, got ${LASTEXITCODE}: $output"
        }
        $records = if (Test-Path -LiteralPath $typecheckTrace) {
            @(Get-Content -LiteralPath $typecheckTrace | ForEach-Object { $_ | ConvertFrom-Json })
        } else { @() }
        if ($pyrightCase.expectPreflightFail) {
            if ($records.Count -ne 0 -or (Test-Path -LiteralPath $trace)) {
                throw "Invalid DYNWINRT_PYRIGHT should fail in preflight before codegen/mypy: $output"
            }
        } else {
            $native = @($records | Where-Object { $_.kind -eq "python" -and $_.arguments[0] -like "*\runners\*.py" })
            if ($native.Count -ne 0) {
                throw "e2e_test.ps1 continued past failing pyright check: $($records | ConvertTo-Json -Depth 5)"
            }
        }
    }

    # Trace the WinRT TS static typecheck gate across both e2e_test.ps1 and implementation_test.ps1.
    foreach ($script in @("e2e_test.ps1", "implementation_test.ps1")) {
        foreach ($tsTypecheckExit in @(0, 29)) {
            $tsTrace = Join-Path $scratch "ts-typecheck-trace.jsonl"
            if (Test-Path $tsTrace) { Remove-Item -LiteralPath $tsTrace }
            $parameters = @{ Lang = @("ts"); Codegen = $prebuilt; KeepGenerated = $true }
            if ($script -eq "e2e_test.ps1") {
                $parameters.Suite = "standard"
                $parameters.SkipBuild = $true
            }
            $caseFile = Join-Path $scratch "ts-typecheck-case.json"
            @{
                script = $script
                parameters = $parameters
                stop = 0
                tsTypecheckExit = $tsTypecheckExit
            } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $caseFile
            $output = & $shell -NoProfile -File (Join-Path $scratch "harness.ps1") $caseFile 2>&1 | Out-String
            $expectedExit = if ($tsTypecheckExit -eq 0) { 0 } else { 1 }
            if ($LASTEXITCODE -ne $expectedExit) {
                throw "Unexpected $script TS typecheck exit $LASTEXITCODE (expected $expectedExit): $output"
            }
            $records = @(Get-Content -LiteralPath $tsTrace | ForEach-Object { $_ | ConvertFrom-Json })
            $checks = @($records | Where-Object { $_.kind -eq "node" -and $_.arguments.Count -ge 2 -and $_.arguments[1] -eq "--noEmit" })
            if ($checks.Count -ne 1) {
                throw "$script must invoke tsc --noEmit once for -Lang ts: $($records | ConvertTo-Json -Depth 6)"
            }
            $tsconfig = $checks[0].tsconfig
            $expectedGlob = if ($script -eq "implementation_test.ps1") { "js/**/*.d.ts" } else { "ts/**/*.d.ts" }
            $expectedTsConsumer = if ($script -eq "implementation_test.ps1") {
                "../../typecheck/ts_implementation_api.ts"
            } else {
                "../typecheck/ts_generated_api.ts"
            }
            $expectedRuntimeDts = if ($script -eq "implementation_test.ps1") {
                "../../../../bindings/js/dist/winrt.d.ts"
            } else {
                "../../../bindings/js/dist/winrt.d.ts"
            }
            if (
                -not $tsconfig.compilerOptions.strict -or
                $tsconfig.compilerOptions.skipLibCheck -ne $false -or
                $expectedGlob -notin @($tsconfig.include) -or
                $expectedTsConsumer -notin @($tsconfig.include) -or
                @($tsconfig.compilerOptions.paths.'@microsoft/dynwinrt') -notcontains $expectedRuntimeDts
            ) {
                throw "$script TS typecheck tsconfig weakened or incomplete: $($tsconfig | ConvertTo-Json -Depth 6)"
            }
            $runners = @($records | Where-Object { $_.kind -eq "tsx" -or ($_.kind -eq "node" -and $_.arguments[0] -like "*implementation_js.mjs") })
            if ($tsTypecheckExit -eq 0 -or $script -eq "implementation_test.ps1") {
                $minRunners = if ($script -eq "implementation_test.ps1") { 1 } else { 2 }
                if ($runners.Count -lt $minRunners) { throw "$script did not reach TS native runners as expected" }
            } elseif ($runners.Count -ne 0) {
                throw "$script continued past its failing TS static typecheck"
            }
        }
    }

    # Verify executable DYNWINRT_TSC overrides run directly without wrapping in `node`.
    $tsTrace = Join-Path $scratch "ts-typecheck-trace.jsonl"
    if (Test-Path $tsTrace) { Remove-Item -LiteralPath $tsTrace }
    $caseFile = Join-Path $scratch "ts-direct-case.json"
    @{
        script = "e2e_test.ps1"
        parameters = @{
            Lang = @("ts"); Suite = "standard"; SkipBuild = $true
            Codegen = $prebuilt; KeepGenerated = $true
        }
        stop = 0
        tsTypecheckExit = 0
        tscPath = $tscStub
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $caseFile
    $output = & $shell -NoProfile -File (Join-Path $scratch "harness.ps1") $caseFile 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {
        throw "Executable DYNWINRT_TSC override failed: $output"
    }
    $records = @(Get-Content -LiteralPath $tsTrace | ForEach-Object { $_ | ConvertFrom-Json })
    $directChecks = @($records | Where-Object { $_.kind -eq "tsc-direct" -and $_.arguments[0] -eq "--noEmit" })
    if ($directChecks.Count -ne 1) {
        throw "Executable DYNWINRT_TSC override must invoke directly without node: $($records | ConvertTo-Json -Depth 6)"
    }

    # Verify missing bindings/js/node_modules/@types fails clearly before invoking tsc.
    Remove-Item -LiteralPath $jsTypes -Recurse -Force
    if (Test-Path $tsTrace) { Remove-Item -LiteralPath $tsTrace }
    $caseFile = Join-Path $scratch "ts-missing-types-case.json"
    @{
        script = "e2e_test.ps1"
        parameters = @{
            Lang = @("ts"); Suite = "standard"; SkipBuild = $true
            Codegen = $prebuilt; KeepGenerated = $true
        }
        stop = 0
        tsTypecheckExit = 0
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $caseFile
    $output = & $shell -NoProfile -File (Join-Path $scratch "harness.ps1") $caseFile 2>&1 | Out-String
    if ($LASTEXITCODE -ne 1 -or $output -notlike "*Node type declarations*") {
        throw "Missing @types directory did not fail clearly: $output"
    }
    Write-Host "Prebuilt WinRT/COM/Win32/implementation generation and Cargo fallback regressions passed."
} finally {
    if (Test-Path -LiteralPath $scratch) { Remove-Item -LiteralPath $scratch -Recurse -Force }
}
exit 0
