# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import copy
from concurrent.futures import ThreadPoolExecutor
import hashlib
import importlib
import os
from pathlib import Path
import subprocess
import sys
from threading import Barrier
from types import SimpleNamespace

import pytest

import dynwinrt
from dynwinrt import _winappsdk

ENVIRONMENT = "WINAPPSDK_BOOTSTRAP_DLL_PATH"
DLL = "Microsoft.WindowsAppRuntime.Bootstrap.dll"


def test_discovery_ranks_packages_without_initializing(tmp_path, monkeypatch, native_calls):
    find = dynwinrt.find_winappsdk_bootstrap_dll
    home = tmp_path / "home"
    cache = tmp_path / "nuget"
    monkeypatch.setenv("USERPROFILE", str(home))
    monkeypatch.setenv("NUGET_PACKAGES", str(cache))
    monkeypatch.chdir(tmp_path)
    monkeypatch.setattr(sys, "argv", [str(tmp_path / "app.py")])
    monkeypatch.setattr(sys, "executable", str(tmp_path / "python.exe"))
    monkeypatch.setattr(_winappsdk.sysconfig, "get_platform", lambda: "win-amd64")

    def install(package, arch="x64"):
        file = package / "runtimes" / f"win-{arch}" / "native" / DLL
        file.parent.mkdir(parents=True)
        file.write_text("not a DLL")
        return str(file)

    assert find() is None
    package = cache / "microsoft.windowsappsdk"
    install(package / "1.8.9")
    preview = install(package / "1.8.10-preview.10")
    install(package / "1.8.10-preview.2")
    assert find() == preview
    stable = install(home / ".winapp" / "packages" / "Microsoft.WindowsAppSDK.Foundation.1.8.10")
    assert find() == stable
    newer = install(package / "2.2.1")
    arm = install(package / "3.0.0", "arm64")
    assert find() == newer
    assert find(arch="arm64") == arm
    monkeypatch.setenv(ENVIRONMENT, newer)
    assert find(major=1, minor=8) == stable
    assert find(major=65535) is None
    with pytest.raises(ValueError, match="arch"):
        find(arch="x86")
    with pytest.raises(ValueError, match="minor"):
        find(minor=True)
    assert not native_calls[0]


def test_discovery_ignores_app_version_and_works_without_profile(tmp_path, monkeypatch):
    find = dynwinrt.find_winappsdk_bootstrap_dll
    app = tmp_path / "42.7.0" / "app"
    local = app / ".winapp" / "bin" / "x64" / DLL
    cache = tmp_path / "nuget"
    sdk = cache / "Microsoft.WindowsAppSDK" / "42.7.1" / "runtimes" / "win-x64" / "native" / DLL
    for file in (local, sdk):
        file.parent.mkdir(parents=True)
        file.touch()
    for key in ("USERPROFILE", "HOMEPATH", "HOMEDRIVE", "HOME"):
        monkeypatch.delenv(key, raising=False)
    monkeypatch.setenv("NUGET_PACKAGES", str(cache))
    monkeypatch.setenv(ENVIRONMENT, str(local))
    assert find(arch="x64", search_roots=[app]) == str(local)
    assert find(arch="x64", major=42, minor=7, search_roots=[app]) == str(sdk)
    monkeypatch.delenv(ENVIRONMENT)
    monkeypatch.setattr(sys, "executable", str(tmp_path / "python.exe"))
    monkeypatch.setattr(sys, "argv", [])
    monkeypatch.chdir(tmp_path)
    adjacent = tmp_path / DLL
    adjacent.touch()
    assert find(arch="x64") == str(adjacent)


def test_discovery_prefers_override_then_custom_roots_then_cwd(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    find = dynwinrt.find_winappsdk_bootstrap_dll
    root = tmp_path / "custom"
    local = tmp_path / ".winapp" / "bin" / "arm64" / DLL
    custom = root / "runtimes" / "win-arm64" / "native" / DLL
    for file in (local, custom):
        file.parent.mkdir(parents=True)
        file.touch()
    monkeypatch.setenv(ENVIRONMENT, str(tmp_path / "missing.dll"))
    assert find(arch="arm64") == str(local)
    assert find(search_roots=["custom"], arch="arm64") == str(custom)
    monkeypatch.setenv(ENVIRONMENT, str(local))
    assert find(search_roots=[root], arch="arm64") == str(local)


def bundle(root, major=2, minor=5, architectures=("x64", "arm64")):
    config = {"schema_version": 1, "major": major, "minor": minor, "dlls": {}}
    for architecture in architectures:
        path = root / "_native" / "winappsdk" / architecture / DLL
        path.parent.mkdir(parents=True, exist_ok=True)
        data = f"test resource {architecture}".encode()
        path.write_bytes(data)
        config["dlls"][architecture] = hashlib.sha256(data).hexdigest()
    return str(root), config


def providers(monkeypatch, *values):
    entries = [
        SimpleNamespace(
            name=f"package_{index}",
            value=f"package_{index}._winappsdk:get_config",
            dist=SimpleNamespace(
                metadata={"Name": f"package-{index}"}, version="0.1.0"
            ),
            load=lambda value=value: lambda: value,
        )
        for index, value in enumerate(values)
    ]

    def discover(*, group):
        assert group == "dynwinrt.winappsdk"
        return entries

    monkeypatch.setattr(_winappsdk, "entry_points", discover)


@pytest.fixture
def native_calls(monkeypatch):
    calls = []
    result = object()

    def initialize(*args, **kwargs):
        calls.append((args, kwargs))
        return result

    monkeypatch.setattr(_winappsdk._native, "init_winappsdk", initialize)
    monkeypatch.setattr(_winappsdk.sysconfig, "get_platform", lambda: "win-amd64")
    monkeypatch.delenv(ENVIRONMENT, raising=False)
    return calls, result


def test_missing_provider_is_actionable(monkeypatch, native_calls):
    providers(monkeypatch)
    with pytest.raises(RuntimeError, match="No generated Windows App SDK configuration"):
        dynwinrt.init_winappsdk()
    assert native_calls[0] == []


@pytest.mark.parametrize("args,kwargs", [((2,), {}), ((), {"minor": 5})])
def test_partial_version_never_falls_back_to_discovery(monkeypatch, native_calls, args, kwargs):
    monkeypatch.setattr(_winappsdk, "entry_points", lambda **_: pytest.fail("must not discover"))
    with pytest.raises(TypeError, match="both major and minor"):
        dynwinrt.init_winappsdk(*args, **kwargs)
    assert native_calls[0] == []


def test_legacy_explicit_versions_bypass_configuration_and_preserve_env(monkeypatch, native_calls):
    monkeypatch.setenv(ENVIRONMENT, "old-relative-dll-path.dll")
    monkeypatch.setattr(_winappsdk, "entry_points", lambda **_: pytest.fail("must not discover"))
    calls, result = native_calls
    assert dynwinrt.init_winappsdk(2, 5) is result
    assert dynwinrt.init_winappsdk(major=2, minor=5) is result
    assert calls == [((2, 5), {}), ((2, 5), {})]
    assert _winappsdk.os.environ[ENVIRONMENT] == "old-relative-dll-path.dll"


@pytest.mark.parametrize("platform,architecture", [("win-amd64", "x64"), ("win-arm64", "arm64")])
def test_generated_resources_use_interpreter_architecture_and_not_cwd(
    monkeypatch, tmp_path, native_calls, platform, architecture
):
    root = tmp_path / "installed"
    providers(monkeypatch, bundle(root))
    monkeypatch.setattr(_winappsdk.sysconfig, "get_platform", lambda: platform)
    elsewhere = tmp_path / "different_cwd"
    elsewhere.mkdir()
    monkeypatch.chdir(elsewhere)
    calls, result = native_calls
    assert dynwinrt.init_winappsdk() is result
    assert calls == [
        ((2, 5), {"bootstrap_dll_path": str(root / "_native" / "winappsdk" / architecture / DLL)})
    ]
    assert ENVIRONMENT not in _winappsdk.os.environ


def test_consistent_providers_merge_and_conflicting_providers_list_sources(
    monkeypatch, tmp_path, native_calls
):
    first = bundle(tmp_path / "first")
    second = bundle(tmp_path / "second")
    providers(monkeypatch, first, second)
    dynwinrt.init_winappsdk()
    assert len(native_calls[0]) == 1
    for changed in [
        {**second[1], "minor": 6},
        {**second[1], "dlls": {**second[1]["dlls"], "x64": "0" * 64}},
    ]:
        providers(monkeypatch, first, (second[0], changed))
        with pytest.raises(RuntimeError, match="Conflicting") as error:
            dynwinrt.init_winappsdk()
        assert "package-0" in str(error.value) and "package-1" in str(error.value)
        assert len(native_calls[0]) == 1


def test_explicit_path_and_environment_override_generated_resource(
    monkeypatch, tmp_path, native_calls
):
    root, config = bundle(tmp_path / "package")
    providers(monkeypatch, (root, config))
    override = tmp_path / "override.dll"
    override.touch()
    explicit = tmp_path / "explicit.dll"
    explicit.touch()
    monkeypatch.setenv(ENVIRONMENT, str(override))
    for path in Path(root).rglob("*.dll"):
        path.unlink()
    dynwinrt.init_winappsdk()
    dynwinrt.init_winappsdk(bootstrap_dll_path=explicit)
    dynwinrt.init_winappsdk(2, 5, bootstrap_dll_path=explicit)
    assert [call[1]["bootstrap_dll_path"] for call in native_calls[0]] == [
        str(override), str(explicit), str(explicit)
    ]
    assert _winappsdk.os.environ[ENVIRONMENT] == str(override)


@pytest.mark.parametrize("override", ["", "   ", "bad\0path", "missing.dll"])
def test_bad_overrides_do_not_silently_use_bundle(
    monkeypatch, tmp_path, native_calls, override
):
    providers(monkeypatch, bundle(tmp_path / "package"))
    with pytest.raises((ValueError, FileNotFoundError)):
        dynwinrt.init_winappsdk(bootstrap_dll_path=override)
    monkeypatch.setenv(ENVIRONMENT, override.replace("\0", ""))
    with pytest.raises((ValueError, FileNotFoundError)):
        dynwinrt.init_winappsdk()
    assert not native_calls[0]


def test_modified_resource_rejected_before_native_call(monkeypatch, tmp_path, native_calls):
    root = tmp_path / "package"
    providers(monkeypatch, bundle(root))
    (root / "_native" / "winappsdk" / "x64" / DLL).write_bytes(b"changed")
    with pytest.raises(ValueError, match="digest mismatch"):
        dynwinrt.init_winappsdk()
    assert not native_calls[0]


def test_missing_generated_resource_reports_reinstallation(monkeypatch, tmp_path, native_calls):
    root = tmp_path / "package"
    providers(monkeypatch, bundle(root))
    (root / "_native" / "winappsdk" / "x64" / DLL).unlink()
    with pytest.raises(FileNotFoundError, match="Reinstall the complete generated"):
        dynwinrt.init_winappsdk()
    assert not native_calls[0]


def test_unsupported_architecture_is_clear(monkeypatch, tmp_path, native_calls):
    providers(monkeypatch, bundle(tmp_path / "package", architectures=("arm64",)))
    with pytest.raises(RuntimeError, match="has no x64 DLL"):
        dynwinrt.init_winappsdk()
    monkeypatch.setattr(_winappsdk.sysconfig, "get_platform", lambda: "win32")
    with pytest.raises(RuntimeError, match="Unsupported Python platform"):
        dynwinrt.init_winappsdk()


@pytest.mark.parametrize(
    "change",
    [
        lambda c: c.update(schema_version=2),
        lambda c: c.update(schema_version=True),
        lambda c: c.update(major=-1),
        lambda c: c.update(minor=65536),
        lambda c: c.update(major=True),
        lambda c: c.update(dlls={}),
        lambda c: c.update(dlls={"x86": "0" * 64}),
        lambda c: c.update(dlls={"x64": "bad"}),
        lambda c: c.update(extra="ignored?"),
    ],
)
def test_invalid_provider_fails_closed(monkeypatch, tmp_path, native_calls, change):
    root, original = bundle(tmp_path / "package")
    config = copy.deepcopy(original)
    change(config)
    providers(monkeypatch, (root, config))
    with pytest.raises(ValueError, match="configuration from package-0"):
        dynwinrt.init_winappsdk()
    assert not native_calls[0]


def test_native_failure_propagates_and_can_retry(monkeypatch, tmp_path):
    providers(monkeypatch, bundle(tmp_path / "package"))
    monkeypatch.delenv(ENVIRONMENT, raising=False)
    failure = OSError("bootstrap failed")
    count = 0
    returned = object()

    def initialize(*args, **kwargs):
        nonlocal count
        count += 1
        if count == 1:
            raise failure
        return returned

    monkeypatch.setattr(_winappsdk._native, "init_winappsdk", initialize)
    with pytest.raises(OSError) as error:
        dynwinrt.init_winappsdk()
    assert error.value is failure
    assert dynwinrt.init_winappsdk() is returned
    assert count == 2


def test_real_native_missing_input_errors_and_return_type_contract(monkeypatch, tmp_path, auto_import):
    import ctypes

    monkeypatch.delenv(ENVIRONMENT, raising=False)
    with pytest.raises(OSError, match="bootstrap DLL path is required"):
        dynwinrt.init_winappsdk(2, 5)
    with pytest.raises(OSError, match="major version component"):
        dynwinrt.init_winappsdk(65536, 0)
    not_a_dll = tmp_path / "invalid.dll"
    not_a_dll.write_bytes(b"not a native library")
    kernel = ctypes.WinDLL("kernel32")
    kernel.SetErrorMode.argtypes = [ctypes.c_uint]
    kernel.SetErrorMode.restype = ctypes.c_uint
    previous = kernel.SetErrorMode(0x0001 | 0x8000)
    try:
        with pytest.raises(OSError):
            dynwinrt.init_winappsdk(2, 5, bootstrap_dll_path=not_a_dll)
        providers(monkeypatch, bundle(tmp_path / "generated"))
        monkeypatch.setattr(dynwinrt, "has_package_identity", lambda: False)
        with pytest.raises(OSError):
            auto_import()
    finally:
        kernel.SetErrorMode(previous)
    assert hasattr(dynwinrt.WinAppSDKContext, "resource_pri_path")
    assert hasattr(dynwinrt.WinAppSDKContext, "shutdown")
    assert hasattr(dynwinrt.WinAppSDKContext, "is_shutdown")
    assert hasattr(dynwinrt.WinAppSDKContext, "__enter__")
    assert hasattr(dynwinrt.WinAppSDKContext, "__exit__")
    stub = (Path(dynwinrt.__file__).parent / "__init__.pyi").read_text(encoding="utf-8")
    assert "def init_winappsdk(" in stub
    assert "bootstrap_dll_path: str | PathLike[str] | None = ...," in stub
    assert ") -> WinAppSDKContext:" in stub
    assert "def shutdown_winappsdk() -> None:" in stub


def test_full_bootstrap_options_forward_and_validate(monkeypatch, tmp_path, native_calls):
    opts = dynwinrt.WinAppSDKInitializeOptions
    assert opts.NONE == 0x0000
    assert opts.ON_ERROR_DEBUG_BREAK == 0x0001
    assert opts.ON_ERROR_DEBUG_BREAK_IF_DEBUGGER_ATTACHED == 0x0002
    assert opts.ON_ERROR_FAIL_FAST == 0x0004
    assert opts.ON_NO_MATCH_SHOW_UI == 0x0008
    assert opts.ON_PACKAGE_IDENTITY_NOOP == 0x0010

    calls, result = native_calls
    flags = opts.ON_NO_MATCH_SHOW_UI | opts.ON_PACKAGE_IDENTITY_NOOP
    assert (
        dynwinrt.init_winappsdk(
            1,
            8,
            version_tag="preview1",
            min_version="5001.70.1338.0",
            options=flags,
        )
        is result
    )
    assert calls[-1] == (
        (1, 8),
        {
            "version_tag": "preview1",
            "min_version": "5001.70.1338.0",
            "options": flags,
        },
    )

    # Discovered configuration forwards explicit options too.
    providers(monkeypatch, bundle(tmp_path / "pkg"))
    assert dynwinrt.init_winappsdk(options=opts.ON_PACKAGE_IDENTITY_NOOP) is result
    assert calls[-1][1]["options"] == opts.ON_PACKAGE_IDENTITY_NOOP

    with pytest.raises(TypeError, match="not bool"):
        dynwinrt.init_winappsdk(1, 8, options=True)
    with pytest.raises(TypeError, match="not float"):
        dynwinrt.init_winappsdk(1, 8, options=0.0)  # type: ignore[arg-type]
    with pytest.raises(TypeError, match="not str"):
        dynwinrt.init_winappsdk(1, 8, options="0")  # type: ignore[arg-type]


def test_real_native_bootstrap_parameter_validation_and_idempotent_shutdown(monkeypatch):
    monkeypatch.delenv(ENVIRONMENT, raising=False)
    # Uninitialized shutdown_winappsdk() is an idempotent no-op.
    dynwinrt.shutdown_winappsdk()
    dynwinrt.shutdown_winappsdk()

    with pytest.raises(ValueError, match="min_version"):
        dynwinrt.init_winappsdk(1, 8, min_version="1.2.3")
    with pytest.raises(ValueError, match="4 components"):
        dynwinrt.init_winappsdk(1, 8, min_version=(1, 2, 3))
    with pytest.raises(OverflowError):
        dynwinrt.init_winappsdk(1, 8, min_version=-1)
    with pytest.raises(OverflowError):
        dynwinrt.init_winappsdk(1, 8, min_version=(65536, 0, 0, 0))
    with pytest.raises(TypeError, match="bool"):
        dynwinrt.init_winappsdk(1, 8, min_version=True)
    with pytest.raises(TypeError, match="bool"):
        dynwinrt.init_winappsdk(1, 8, options=False)
    with pytest.raises(OverflowError):
        dynwinrt.init_winappsdk(1, 8, options=-1)
    with pytest.raises(OSError, match="NUL"):
        dynwinrt.init_winappsdk(1, 8, version_tag="bad\0tag")


@pytest.fixture
def live_bootstrap(monkeypatch):
    dll = os.environ.get("DYNWINRT_TEST_BOOTSTRAP_1_8")
    if not dll:
        pytest.skip("Set DYNWINRT_TEST_BOOTSTRAP_1_8 to a matching Bootstrap DLL")
    monkeypatch.delenv(ENVIRONMENT, raising=False)
    with dynwinrt.RoApartment():
        try:
            yield Path(dll)
        finally:
            dynwinrt.shutdown_winappsdk()


def test_matching_bootstrap_leases_and_conflicts(live_bootstrap, tmp_path):
    same = tmp_path / DLL
    same.write_bytes(live_bootstrap.read_bytes())
    other = tmp_path / "other.dll"
    other.write_bytes(b"different selection; must not load")
    with dynwinrt.init_winappsdk(1, 8, bootstrap_dll_path=live_bootstrap) as outer:
        pri = outer.resource_pri_path()
        assert Path(pri).is_file()
        with dynwinrt.init_winappsdk(1, 8, version_tag="", min_version="0.0.0.0") as inner:
            assert inner.resource_pri_path() == pri
            with dynwinrt.init_winappsdk(1, 8, bootstrap_dll_path=same) as copied:
                assert copied.resource_pri_path() == pri
        inner.shutdown()
        assert inner.is_shutdown
        with pytest.raises(OSError, match="shut down") as closed:
            inner.resource_pri_path()
        assert closed.value.winerror == -2147467259  # E_FAIL
        for major, minor, kwargs, field in [
            (2, 8, {}, "major"),
            (1, 7, {}, "minor"),
            (1, 8, {"version_tag": "preview"}, "version_tag"),
            (1, 8, {"min_version": (0, 0, 0, 1)}, "min_version"),
            (1, 8, {"options": 16}, "options"),
            (1, 8, {"bootstrap_dll_path": other}, "bootstrap_dll_path"),
        ]:
            with pytest.raises(ValueError, match=rf"{field}.*shutdown_winappsdk"):
                dynwinrt.init_winappsdk(major, minor, **kwargs)
            assert outer.resource_pri_path() == pri
    assert outer.is_shutdown
    with pytest.raises(OSError, match="bootstrap DLL path is required"):
        dynwinrt.init_winappsdk(1, 8)


def test_discarded_bootstrap_and_global_shutdown(live_bootstrap, monkeypatch):
    monkeypatch.setenv(ENVIRONMENT, str(live_bootstrap))
    dynwinrt.init_winappsdk(1, 8)
    monkeypatch.delenv(ENVIRONMENT)
    with dynwinrt.init_winappsdk(1, 8) as scoped:
        pri = scoped.resource_pri_path()
    assert dynwinrt.get_winappsdk_resource_pri_path() == pri
    stale = dynwinrt.init_winappsdk(1, 8)
    with pytest.raises(ValueError, match="bootstrap_dll_path"):
        dynwinrt.init_winappsdk(1, 8, bootstrap_dll_path=live_bootstrap)
    dynwinrt.shutdown_winappsdk()
    dynwinrt.shutdown_winappsdk()
    assert stale.is_shutdown
    with pytest.raises(OSError, match="shut down") as closed:
        stale.resource_pri_path()
    assert closed.value.winerror == -2147467259  # E_FAIL
    with dynwinrt.init_winappsdk(1, 8, bootstrap_dll_path=live_bootstrap) as current:
        stale.shutdown()
        assert current.resource_pri_path() == pri


def test_switch_bootstrap_version_after_shutdown(live_bootstrap):
    previous = os.environ.get("DYNWINRT_TEST_BOOTSTRAP_1_7")
    if not previous:
        pytest.skip("Set DYNWINRT_TEST_BOOTSTRAP_1_7 to a matching Bootstrap DLL")
    old = dynwinrt.init_winappsdk(1, 8, bootstrap_dll_path=live_bootstrap)
    dynwinrt.shutdown_winappsdk()
    with dynwinrt.init_winappsdk(1, 7, bootstrap_dll_path=previous) as current:
        old.shutdown()
        assert "Microsoft.WindowsAppRuntime.1.7_" in current.resource_pri_path()


@pytest.mark.parametrize("shared_dll", [False, True])
def test_conflicting_first_calls_publish_only_the_winning_package(
    live_bootstrap, monkeypatch, shared_dll
):
    previous = os.environ.get("DYNWINRT_TEST_BOOTSTRAP_1_7")
    if shared_dll:
        monkeypatch.setenv(ENVIRONMENT, str(live_bootstrap))
    elif not previous:
        pytest.skip("Set DYNWINRT_TEST_BOOTSTRAP_1_7 to a matching Bootstrap DLL")
    barrier = Barrier(2, timeout=10)

    def initialize(minor):
        dll = None if shared_dll else (previous if minor == 7 else live_bootstrap)
        with dynwinrt.RoApartment():
            barrier.wait()
            try:
                ctx = dynwinrt.init_winappsdk(1, minor, bootstrap_dll_path=dll)
            except ValueError as error:
                assert "shutdown_winappsdk" in str(error)
                return None
            # Joining the other worker first can hide a transient wrong package graph.
            return minor, ctx, ctx.resource_pri_path()

    with ThreadPoolExecutor(max_workers=2) as pool:
        for _ in range(5):
            results = list(pool.map(initialize, (7, 8)))
            (minor, ctx, immediate), = [result for result in results if result is not None]
            assert f"Microsoft.WindowsAppRuntime.1.{minor}_" in immediate
            assert ctx.resource_pri_path() == immediate
            ctx.shutdown()


@pytest.fixture
def auto_import(monkeypatch):
    monkeypatch.delitem(sys.modules, "dynwinrt.auto_init", raising=False)
    monkeypatch.delattr(dynwinrt, "auto_init", raising=False)
    yield lambda: importlib.import_module("dynwinrt.auto_init")
    sys.modules.pop("dynwinrt.auto_init", None)
    if hasattr(dynwinrt, "auto_init"):
        del dynwinrt.auto_init


def test_auto_identity_skips_before_discovery_or_dll_access(
    monkeypatch, tmp_path, native_calls, auto_import
):
    monkeypatch.setattr(dynwinrt, "has_package_identity", lambda: True)
    monkeypatch.setenv(ENVIRONMENT, str(tmp_path / "does-not-exist.dll"))
    monkeypatch.setattr(_winappsdk, "entry_points", lambda **_: pytest.fail("must not discover"))
    monkeypatch.setattr(_winappsdk, "_explicit_path", lambda _: pytest.fail("must not read DLL"))
    monkeypatch.setattr(_winappsdk, "_resource_path", lambda _: pytest.fail("must not read DLL"))
    module = auto_import()
    assert auto_import() is module
    assert module.__all__ == []
    assert native_calls[0] == []


def test_auto_no_identity_uses_existing_discovery_and_import_cache(
    monkeypatch, tmp_path, native_calls, auto_import
):
    providers(monkeypatch, bundle(tmp_path / "package"))
    calls = []
    monkeypatch.setattr(dynwinrt, "has_package_identity", lambda: calls.append("identity") or False)
    module = auto_import()
    assert auto_import() is module
    assert calls == ["identity"]
    assert native_calls[0] == [
        ((2, 5), {"bootstrap_dll_path": str(tmp_path / "package" / "_native" / "winappsdk" / "x64" / DLL)})
    ]
    assert dynwinrt.init_winappsdk() is native_calls[1]
    assert len(native_calls[0]) == 2  # Explicit calls are not suppressed by an imported module.


@pytest.mark.parametrize("failure", ["missing", "conflict", "path", "native", "identity"])
def test_auto_errors_propagate(monkeypatch, tmp_path, native_calls, auto_import, failure):
    monkeypatch.setattr(dynwinrt, "has_package_identity", lambda: False)
    expected = RuntimeError
    match = "No generated"
    if failure == "missing":
        providers(monkeypatch)
    else:
        providers(monkeypatch, bundle(tmp_path / "package"))
    if failure == "conflict":
        providers(monkeypatch, bundle(tmp_path / "one"), bundle(tmp_path / "two", minor=6))
        match = "Conflicting generated"
    elif failure == "path":
        monkeypatch.setenv(ENVIRONMENT, str(tmp_path / "missing.dll"))
        expected, match = FileNotFoundError, "bootstrap DLL not found"
    elif failure in ("native", "identity"):
        error = OSError(f"{failure} failure")

        def fail(*args, **kwargs):
            raise error

        if failure == "native":
            monkeypatch.setattr(_winappsdk._native, "init_winappsdk", fail)
        else:
            monkeypatch.setattr(dynwinrt, "has_package_identity", fail)
            monkeypatch.setattr(_winappsdk, "entry_points", lambda **_: pytest.fail("must not discover"))
        expected, match = OSError, f"{failure} failure"
    with pytest.raises(expected, match=match) as caught:
        auto_import()
    if failure in ("native", "identity"):
        assert caught.value is error
    assert "dynwinrt.auto_init" not in sys.modules
    assert native_calls[0] == []


def test_explicit_initializers_do_not_skip_for_identity(
    monkeypatch, tmp_path, native_calls, auto_import
):
    monkeypatch.setattr(dynwinrt, "has_package_identity", lambda: True)
    providers(monkeypatch, bundle(tmp_path / "package"))
    auto_import()
    explicit = tmp_path / "explicit.dll"
    explicit.touch()
    assert dynwinrt.init_winappsdk() is native_calls[1]
    assert dynwinrt.init_winappsdk(2, 5) is native_calls[1]
    assert dynwinrt.init_winappsdk(2, 5, bootstrap_dll_path=explicit) is native_calls[1]
    assert len(native_calls[0]) == 3


def test_fresh_import_and_native_identity_are_passive(tmp_path):
    script = r"""
import ctypes
import sys
kernel = ctypes.WinDLL("kernel32", use_last_error=True)
kernel.GetCurrentPackageFullName.argtypes = [ctypes.POINTER(ctypes.c_uint), ctypes.c_void_p]
kernel.GetCurrentPackageFullName.restype = ctypes.c_long
kernel.GetModuleHandleW.argtypes = [ctypes.c_wchar_p]
kernel.GetModuleHandleW.restype = ctypes.c_void_p
ole = ctypes.WinDLL("ole32")
ole.CoGetApartmentType.argtypes = [ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int)]
ole.CoGetApartmentType.restype = ctypes.c_long
apartment, qualifier = ctypes.c_int(), ctypes.c_int()
assert ole.CoGetApartmentType(ctypes.byref(apartment), ctypes.byref(qualifier)) == -2147221008
length = ctypes.c_uint()
status = kernel.GetCurrentPackageFullName(ctypes.byref(length), None)
assert status in (122, 15700), status
import dynwinrt
assert "dynwinrt.auto_init" not in sys.modules
assert dynwinrt.has_package_identity() == (status == 122)
assert ole.CoGetApartmentType(ctypes.byref(apartment), ctypes.byref(qualifier)) == -2147221008
assert not kernel.GetModuleHandleW("Microsoft.WindowsAppRuntime.Bootstrap.dll")
"""
    child = subprocess.run(
        [sys.executable, "-I", "-c", script], cwd=tmp_path, capture_output=True, text=True, timeout=30
    )
    assert child.returncode == 0, child.stdout + child.stderr
