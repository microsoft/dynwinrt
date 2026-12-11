# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

function Resolve-TscInvocation {
    param(
        [Parameter(Mandatory = $true)][string]$Root
    )

    $explicit = [bool]$env:DYNWINRT_TSC
    $tsc = if ($explicit) {
        $env:DYNWINRT_TSC
    } else {
        Join-Path $Root "bindings\js\node_modules\typescript\bin\tsc"
    }
    if (-not (Test-Path -LiteralPath $tsc -PathType Leaf)) {
        $hint = if ($explicit) {
            "Configured DYNWINRT_TSC does not exist: $tsc"
        } else {
            "TypeScript static type check requires TypeScript compiler at $tsc. Run npm install in bindings/js first."
        }
        return @{ Ok = $false; Error = $hint }
    }

    $ext = [IO.Path]::GetExtension($tsc).ToLowerInvariant()
    if ($ext -in @(".cmd", ".bat", ".exe", ".ps1")) {
        return @{
            Ok = $true
            Command = $tsc
            PrefixArguments = [string[]]@()
        }
    }
    return @{
        Ok = $true
        Command = "node"
        PrefixArguments = [string[]]@($tsc)
    }
}

function Invoke-StrictTypeScriptTypecheck {
    param(
        [Parameter(Mandatory = $true)][string]$Root,
        [Parameter(Mandatory = $true)][string]$WorkingDir,
        [Parameter(Mandatory = $true)][string]$ConfigFileName,
        [Parameter(Mandatory = $true)][string[]]$Include
    )

    $invocation = Resolve-TscInvocation -Root $Root
    if (-not $invocation.Ok) {
        return @{ Ok = $false; Error = $invocation.Error }
    }

    $winrtDeclarations = Join-Path $Root "bindings\js\dist\winrt.d.ts"
    if (-not (Test-Path -LiteralPath $winrtDeclarations -PathType Leaf)) {
        return @{
            Ok = $false
            Error = "TypeScript static type check requires built runtime declarations at $winrtDeclarations."
        }
    }

    $typeRoots = Join-Path $Root "bindings\js\node_modules\@types"
    if (-not (Test-Path -LiteralPath $typeRoots -PathType Container)) {
        return @{
            Ok = $false
            Error = "TypeScript static type check requires Node type declarations at $typeRoots. Run npm install in bindings/js first."
        }
    }

    $configPath = Join-Path $WorkingDir $ConfigFileName
    $tsConfig = @{
        compilerOptions = @{
            target = "ES2022"
            module = "Node16"
            moduleResolution = "Node16"
            strict = $true
            noEmit = $true
            skipLibCheck = $false
            types = @("node")
            typeRoots = @([IO.Path]::GetRelativePath($WorkingDir, $typeRoots).Replace('\', '/'))
            paths = @{
                "@microsoft/dynwinrt" = @([IO.Path]::GetRelativePath($WorkingDir, $winrtDeclarations).Replace('\', '/'))
            }
        }
        include = $Include
    }
    $tsConfig | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $configPath
    $prefixArgs = $invocation.PrefixArguments
    & $invocation.Command @prefixArgs --noEmit -p $configPath | Out-Host
    if ($LASTEXITCODE -ne 0) {
        return @{ Ok = $false; Error = "TypeScript static type check failed" }
    }
    return @{ Ok = $true; Error = $null }
}

function Invoke-StrictPythonTypecheck {
    param(
        [Parameter(Mandatory = $true)][string]$PythonExe,
        [Parameter(Mandatory = $true)][string]$GeneratedProjectDir,
        [Parameter(Mandatory = $true)][string]$ConsumerFile,
        [Parameter(Mandatory = $true)][string]$WorkingDir,
        [switch]$UseExtendedMypyPath
    )

    $sourceRoot = Join-Path $GeneratedProjectDir "src"
    $packageDir = Join-Path $sourceRoot "python_bindings"
    $mypySourceRoot = if ($UseExtendedMypyPath -and $env:OS -eq "Windows_NT" -and -not $sourceRoot.StartsWith('\\?\')) {
        if ($sourceRoot.StartsWith('\\')) { '\\?\UNC\' + $sourceRoot.Substring(2) }
        else { '\\?\' + $sourceRoot }
    } else { $sourceRoot }
    $mypyPackageDir = Join-Path $mypySourceRoot "python_bindings"

    $previousMypyPath = $env:MYPYPATH
    try {
        $env:MYPYPATH = $mypySourceRoot
        & $PythonExe -m mypy --strict --no-incremental --cache-dir (Join-Path $WorkingDir ".mypy_cache") `
            $mypyPackageDir $ConsumerFile | Out-Host
        if ($LASTEXITCODE -ne 0) {
            return @{ Ok = $false; Error = "Python static type check failed" }
        }
    } finally {
        $env:MYPYPATH = $previousMypyPath
    }

    $pyrightExe = $null
    if ($env:DYNWINRT_PYRIGHT) {
        if (-not (Test-Path -LiteralPath $env:DYNWINRT_PYRIGHT -PathType Leaf)) {
            return @{
                Ok = $false
                Error = "Configured DYNWINRT_PYRIGHT does not exist: $($env:DYNWINRT_PYRIGHT)"
            }
        }
        $pyrightExe = $env:DYNWINRT_PYRIGHT
    } else {
        $pyrightCmd = Get-Command pyright -ErrorAction SilentlyContinue
        if ($pyrightCmd) { $pyrightExe = $pyrightCmd.Source }
    }

    if (-not $pyrightExe) {
        if ($env:DYNWINRT_REQUIRE_PYRIGHT -eq "1") {
            return @{
                Ok = $false
                Error = "Python static type check requires pyright (DYNWINRT_REQUIRE_PYRIGHT=1). Set DYNWINRT_PYRIGHT or install pyright on PATH."
            }
        }
        Write-Host "  SKIP pyright (not installed; set DYNWINRT_PYRIGHT to enable)" -ForegroundColor DarkYellow
        return @{ Ok = $true; Error = $null }
    }

    $relativeSrc = [IO.Path]::GetRelativePath($WorkingDir, $sourceRoot).Replace('\', '/')
    $relativeConsumer = [IO.Path]::GetRelativePath($WorkingDir, $ConsumerFile).Replace('\', '/')

    $pyrightStubsConfig = Join-Path $WorkingDir "pyrightconfig.stubs.json"
    @{
        typeCheckingMode = "strict"
        reportUnusedImport = "none"
        reportPrivateUsage = "none"
        extraPaths = @($relativeSrc)
        include = @("$relativeSrc/python_bindings/**/*.pyi")
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $pyrightStubsConfig
    & $pyrightExe --pythonpath $PythonExe -p $pyrightStubsConfig | Out-Host
    if ($LASTEXITCODE -ne 0) {
        return @{ Ok = $false; Error = "Python generated stub pyright check failed" }
    }

    $pyrightConsumerConfig = Join-Path $WorkingDir "pyrightconfig.consumer.json"
    @{
        typeCheckingMode = "strict"
        extraPaths = @($relativeSrc)
        include = @($relativeConsumer)
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $pyrightConsumerConfig
    & $pyrightExe --pythonpath $PythonExe -p $pyrightConsumerConfig | Out-Host
    if ($LASTEXITCODE -ne 0) {
        return @{ Ok = $false; Error = "Python consumer pyright check failed" }
    }

    return @{ Ok = $true; Error = $null }
}

function Invoke-StrictPythonComTypecheck {
    param(
        [Parameter(Mandatory = $true)][string]$PythonExe,
        [Parameter(Mandatory = $true)][string]$GeneratedComRoot,
        [Parameter(Mandatory = $true)][string]$ConsumerFile,
        [Parameter(Mandatory = $true)][string]$WorkingDir
    )

    $comPackageDir = Join-Path $GeneratedComRoot "com"
    if (-not (Test-Path -LiteralPath $comPackageDir -PathType Container)) {
        return @{ Ok = $false; Error = "Generated Python COM package directory does not exist: $comPackageDir" }
    }

    $previousMypyPath = $env:MYPYPATH
    try {
        $env:MYPYPATH = $GeneratedComRoot
        & $PythonExe -m mypy --strict --warn-unused-ignores --no-incremental `
            --cache-dir (Join-Path $WorkingDir ".mypy_cache_com_py") `
            $comPackageDir $ConsumerFile | Out-Host
        if ($LASTEXITCODE -ne 0) {
            return @{ Ok = $false; Error = "Python Classic COM mypy --strict check failed" }
        }
    } finally {
        $env:MYPYPATH = $previousMypyPath
    }

    $pyrightExe = $null
    if ($env:DYNWINRT_PYRIGHT) {
        if (-not (Test-Path -LiteralPath $env:DYNWINRT_PYRIGHT -PathType Leaf)) {
            return @{
                Ok = $false
                Error = "Configured DYNWINRT_PYRIGHT does not exist: $($env:DYNWINRT_PYRIGHT)"
            }
        }
        $pyrightExe = $env:DYNWINRT_PYRIGHT
    } else {
        $pyrightCmd = Get-Command pyright -ErrorAction SilentlyContinue
        if ($pyrightCmd) { $pyrightExe = $pyrightCmd.Source }
    }

    if (-not $pyrightExe) {
        if ($env:DYNWINRT_REQUIRE_PYRIGHT -eq "1") {
            return @{
                Ok = $false
                Error = "Python Classic COM static type check requires pyright (DYNWINRT_REQUIRE_PYRIGHT=1). Set DYNWINRT_PYRIGHT or install pyright on PATH."
            }
        }
        Write-Host "  SKIP pyright (not installed; set DYNWINRT_PYRIGHT to enable)" -ForegroundColor DarkYellow
        return @{ Ok = $true; Error = $null }
    }

    $relativeRoot = [IO.Path]::GetRelativePath($WorkingDir, $GeneratedComRoot).Replace('\', '/')
    $relativeConsumer = [IO.Path]::GetRelativePath($WorkingDir, $ConsumerFile).Replace('\', '/')

    $pyrightStubsConfig = Join-Path $WorkingDir "pyrightconfig.com_py.stubs.json"
    @{
        typeCheckingMode = "strict"
        reportUnusedImport = "none"
        reportPrivateUsage = "none"
        extraPaths = @($relativeRoot)
        include = @("$relativeRoot/com/**/*.pyi")
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $pyrightStubsConfig
    & $pyrightExe --pythonpath $PythonExe -p $pyrightStubsConfig | Out-Host
    if ($LASTEXITCODE -ne 0) {
        return @{ Ok = $false; Error = "Python Classic COM generated stub pyright check failed" }
    }

    $pyrightConsumerConfig = Join-Path $WorkingDir "pyrightconfig.com_py.consumer.json"
    @{
        typeCheckingMode = "strict"
        reportUnnecessaryTypeIgnoreComment = $true
        extraPaths = @($relativeRoot)
        include = @($relativeConsumer)
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $pyrightConsumerConfig
    & $pyrightExe --pythonpath $PythonExe -p $pyrightConsumerConfig | Out-Host
    if ($LASTEXITCODE -ne 0) {
        return @{ Ok = $false; Error = "Python Classic COM consumer pyright check failed" }
    }

    return @{ Ok = $true; Error = $null }
}
