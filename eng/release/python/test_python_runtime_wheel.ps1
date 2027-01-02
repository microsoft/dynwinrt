# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

param(
    [Parameter(Mandatory = $true)][string]$Python,
    [Parameter(Mandatory = $true)][string]$RuntimeWheelDirectory,
    [Parameter(Mandatory = $true)][string]$CodegenWheelDirectory,
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][string]$PythonPackageVersion,
    [Parameter(Mandatory = $true)][ValidateSet('x64', 'arm64')][string]$Architecture,
    [Parameter(Mandatory = $true)][string]$PythonMinor
)

$ErrorActionPreference = 'Stop'
$label = $PythonMinor.Replace('.', '')
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$root = Join-Path $repoRoot ".python-release\runtime-$Architecture-cp$label"
Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
New-Item $root -ItemType Directory -Force | Out-Null

& $Python -m venv (Join-Path $root 'venv')
$venvPython = Join-Path $root 'venv\Scripts\python.exe'
& $venvPython -m pip install --disable-pip-version-check --no-index `
    --find-links $RuntimeWheelDirectory "dynwinrt==$Version"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
& $venvPython -m pip install --disable-pip-version-check --no-index `
    --find-links $CodegenWheelDirectory "dynwinrt-codegen==$Version"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
& $venvPython -m pip install --disable-pip-version-check "pytest>=8.3.5" --quiet
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
& $venvPython -m pytest (Join-Path $repoRoot 'bindings\py\tests\test_async_event_scope.py') `
    (Join-Path $repoRoot 'bindings\py\tests\test_implementation.py::test_subinterpreters_are_rejected_without_native_callback_publication') `
    (Join-Path $repoRoot 'bindings\py\tests\test_winappsdk.py') `
    (Join-Path $repoRoot 'bindings\py\tests\test_packaging_and_concurrency.py') -q
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$native = @(Get-ChildItem (Join-Path $root 'venv\Lib\site-packages\dynwinrt') -Filter *.pyd -File)
if ($native.Count -ne 1) { throw 'Expected exactly one installed production Python extension' }
& (Get-Command node -ErrorAction Stop).Source `
    (Join-Path $repoRoot 'bindings\js\scripts\check-ui-helper-imports.mjs') $native[0].FullName
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$scripts = Join-Path $root 'venv\Scripts'
$env:PATH = "$scripts;$env:SystemRoot\System32;$env:SystemRoot"
$env:PYTHONPATH = ''
$codegen = Join-Path $scripts 'dynwinrt-codegen.exe'
$generated = Join-Path $root 'generated_uri'
& $codegen generate `
    --class-name "Windows.Foundation.Uri,Windows.Foundation.Collections.PropertySet,Windows.Storage.StorageFolder" `
    --lang py --output $generated
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$generatedInstall = Join-Path $root 'consumer'
New-Item $generatedInstall -ItemType Directory -Force | Out-Null
& $venvPython -m pip install --disable-pip-version-check --no-deps $generated
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$test = @'
import asyncio
import concurrent.futures
import email
import importlib.metadata
import pathlib
import platform
import sys
import sysconfig

expected_arch, expected_spec, expected_version = sys.argv[1:4]
expected_free_threaded = expected_spec.endswith("t")
expected_minor = expected_spec[:-1] if expected_free_threaded else expected_spec

assert platform.machine().lower() in (
    ("amd64", "x86_64") if expected_arch == "x64" else ("arm64", "aarch64")
)
assert f"{sys.version_info.major}.{sys.version_info.minor}" == expected_minor
assert bool(sysconfig.get_config_var("Py_GIL_DISABLED")) == expected_free_threaded
assert importlib.metadata.version("dynwinrt") == expected_version
assert importlib.metadata.version("dynwinrt-codegen") == expected_version
platform_tag = "win_amd64" if expected_arch == "x64" else "win_arm64"
minor_tag = "cp" + expected_minor.replace(".", "")
runtime_tag = f"{minor_tag}-{minor_tag}t" if expected_free_threaded else "cp311-abi3"
wheel = email.message_from_string(importlib.metadata.distribution("dynwinrt").read_text("WHEEL"))
assert wheel.get_all("Tag") == [f"{runtime_tag}-{platform_tag}"], wheel

import dynwinrt
from dynwinrt import (
    DynWinRTStruct,
    DynWinRTType,
    DynWinRTValue,
    RoApartment,
    projected_lifetime_scope,
    to_winrt_object,
    unbox_object,
)
from dynwinrt._pyinstaller import get_hook_dirs as runtime_hook_dirs
from generated_uri import PropertySet, StorageFolder, Uri
from generated_uri._pyinstaller import get_hook_dirs as generated_hook_dirs

if expected_free_threaded:
    assert sys._is_gil_enabled() is False, (
        "importing dynwinrt or generated bindings unexpectedly re-enabled the GIL"
    )

assert any((pathlib.Path(d) / "hook-dynwinrt.py").is_file() for d in runtime_hook_dirs())
assert any((pathlib.Path(d) / "hook-generated_uri.py").is_file() for d in generated_hook_dirs())

assert ".python-release" in str(pathlib.Path(dynwinrt.__file__).resolve())
text = "\ufeff\U0001f600\0\ud800tail"
assert DynWinRTValue.from_hstring(text).to_string() == "\ufeff\U0001f600\0\ufffdtail"
with RoApartment(1), projected_lifetime_scope():
    uri = Uri("https://example.com:443/release?q=1")
    assert uri.host == "example.com"
    assert uri.scheme_name == "https"
    assert uri.port == 443

struct_type = DynWinRTType.struct_type(
    "Tests.ConcurrentPoint", [DynWinRTType.f64_type(), DynWinRTType.f64_type()]
)
temp_folder = str(pathlib.Path.cwd())


def worker(worker_id: int) -> int:
    with RoApartment(1), projected_lifetime_scope():
        for i in range(12):
            u = Uri(f"https://worker-{worker_id}.example.com/{i}")
            assert u.host == f"worker-{worker_id}.example.com"
            ps = PropertySet()
            ps[f"k{i}"] = to_winrt_object(worker_id * 100 + i)
            assert unbox_object(ps[f"k{i}"]) == worker_id * 100 + i

            buf = DynWinRTValue.from_bytes(bytes([worker_id & 0xFF, i & 0xFF, 0x5A]))
            mv = buf.as_memoryview()
            try:
                assert mv[0] == (worker_id & 0xFF)
                mv[2] = (worker_id + i) & 0xFF
            finally:
                mv.release()
            assert buf.to_bytes()[2] == ((worker_id + i) & 0xFF)

            st = DynWinRTStruct.create(struct_type)
            st.set_f64(0, float(worker_id))
            st.set_f64(1, float(i))
            assert st.get_f64(0) == float(worker_id)
            assert st.get_f64(1) == float(i)

        async def check_async() -> str:
            folder = await StorageFolder.get_folder_from_path_async(temp_folder)
            return folder.path

        resolved = asyncio.run(check_async())
        assert pathlib.Path(resolved).resolve() == pathlib.Path(temp_folder).resolve()
    return worker_id


with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
    results = list(pool.map(worker, range(4)))
assert results == [0, 1, 2, 3]
if expected_free_threaded:
    assert sys._is_gil_enabled() is False

print("isolated runtime consumer OK")
'@

Push-Location $generatedInstall
try {
    & $venvPython -c $test $Architecture $PythonMinor $PythonPackageVersion
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    & $venvPython -m pip install --disable-pip-version-check --no-deps --editable $generated
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    & $venvPython -c $test $Architecture $PythonMinor $PythonPackageVersion
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $pth = @(Get-ChildItem (Join-Path $root 'venv\Lib\site-packages') -Filter '*generated_uri*.pth')
    if ($pth.Count -ne 1 -or (Get-Content $pth[0].FullName -Raw).Trim() -ne (Join-Path $generated 'src')) {
        throw 'Generated Python editable install must use a plain src path .pth'
    }
    foreach ($mode in @(0, 1)) {
        & $venvPython -I (Join-Path $repoRoot 'tests\e2e\runners\py_async_events.py') `
            --generated $generated --mode $mode
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
} finally {
    Pop-Location
}
