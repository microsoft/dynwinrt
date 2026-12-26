#!/usr/bin/env pwsh

param(
    [string]$Win32Winmd = $env:DYNWINRT_WIN32_WINMD,
    [string]$Codegen = "dynwinrt-codegen"
)

$ErrorActionPreference = "Stop"
if (-not $Win32Winmd) {
    $Win32Winmd = Get-ChildItem "$HOME\.nuget\packages\microsoft.windows.sdk.win32metadata*" -Directory |
        Get-ChildItem -Filter Windows.Win32.winmd -Recurse -File |
        Where-Object FullName -like "*71.0.14-preview*" |
        Select-Object -First 1 -ExpandProperty FullName
}
if (-not $Win32Winmd -or -not (Test-Path -LiteralPath $Win32Winmd -PathType Leaf)) {
    throw "Pass -Win32Winmd or set DYNWINRT_WIN32_WINMD to the path of Windows.Win32.winmd."
}

$targets = @(
    # CUIAutomation has no projected default interface. Activate it by CLSID.
    "Windows.Win32.UI.Accessibility.IUIAutomation",
    "Windows.Win32.UI.Accessibility.IUIAutomationElement",
    "Windows.Win32.UI.Accessibility.IUIAutomationCondition",
    "Windows.Win32.UI.Accessibility.IUIAutomationAndCondition",
    "Windows.Win32.UI.Accessibility.IUIAutomationElementArray",
    "Windows.Win32.System.Wmi.WbemLocator",
    "Windows.Win32.System.Wmi.WbemContext",
    "Windows.Win32.System.Wmi.IWbemLocator",
    "Windows.Win32.System.Wmi.IWbemServices",
    "Windows.Win32.System.Wmi.IEnumWbemClassObject",
    "Windows.Win32.System.Wmi.IWbemClassObject",
    "Windows.Win32.UI.Shell.ShellLink",
    "Windows.Win32.UI.Shell.IShellLinkW",
    "Windows.Win32.System.Com.IPersistFile",
    "Windows.Win32.UI.Shell.PropertiesSystem.IPropertyStore"
)
$output = Join-Path $PSScriptRoot "generated"
& $Codegen generate --winmd $Win32Winmd --class-name ($targets -join ",") --lang py --emit-wheel --output $output
if ($LASTEXITCODE -ne 0) { throw "Classic COM generation failed ($LASTEXITCODE)." }
