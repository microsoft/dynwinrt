# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Tests for frozen-app loading, PyInstaller hooks, component DLL directories,
and free-threaded / multi-threaded concurrency safety."""

import concurrent.futures
import hashlib
import importlib.abc
import importlib.machinery
import importlib.metadata
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import sysconfig
import textwrap
import threading
import time
from types import ModuleType, SimpleNamespace

import pytest

import dynwinrt
from dynwinrt import (
    DynWinRTArray,
    DynWinRTImplementation,
    DynWinRTImplementationHandle,
    DynWinRTImplementationMethod,
    DynWinRTInterfacePlan,
    DynWinRTMethodSig,
    DynWinRTStruct,
    DynWinRTType,
    DynWinRTValue,
    RoApartment,
    WinGUID,
    _winappsdk,
    add_component_dll_directory,
    projected_lifetime_scope,
)
import dynwinrt.dynwinrt as native
from dynwinrt._pyinstaller import get_hook_dirs


PACKAGE = Path(dynwinrt.__file__).resolve().parent


def test_atexit_releases_ibuffer_after_callback_gate_closes():
    script = textwrap.dedent("""
        import atexit
        import ctypes
        import gc

        # Handlers run in reverse registration order, after dynwinrt's own drain.
        @atexit.register
        def drop_owner():
            global owner
            del owner
            gc.collect()
            addref(ptr)
            remaining = release(ptr)
            print(initial, remaining, release(ptr), flush=True)

        from dynwinrt import DynWinRTValue

        owner = DynWinRTValue.from_bytes(b"abc")
        ptr = owner.as_raw()
        vtable = ctypes.cast(ptr, ctypes.POINTER(ctypes.POINTER(ctypes.c_void_p)))[0]
        ref_fn = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
        addref, release = ref_fn(vtable[1]), ref_fn(vtable[2])
        initial = addref(ptr)  # Keep an independent reference across wrapper destruction.
    """)
    result = subprocess.run(
        [sys.executable, "-I", "-c", script], capture_output=True, text=True, timeout=30
    )
    assert result.returncode == 0, result.stderr
    # CPython reports atexit exceptions to stderr without failing the process.
    assert result.stdout.strip() == "2 1 0", (result.stdout, result.stderr)


def test_frozen_in_memory_loader_imports_dynwinrt_without_disk_py(tmp_path):
    """Simulate a frozen PYZ archive where dynwinrt._implementation has no disk .py file."""
    runtime = tmp_path / "frozen_runtime"
    pkg = runtime / "dynwinrt"
    pkg.mkdir(parents=True)
    for filename in (
        "__init__.py",
        "_contract.py",
        "_events.py",
        "_winappsdk.py",
        "values.py",
        "auto_init.py",
    ):
        shutil.copy2(PACKAGE / filename, pkg / filename)
    shutil.copy2(native.__file__, pkg / Path(native.__file__).name)
    # Intentionally DO NOT copy _implementation.py to disk!
    assert not (pkg / "_implementation.py").exists()

    impl_source = (PACKAGE / "_implementation.py").read_text(encoding="utf-8")
    source_holder = tmp_path / "embedded_source.txt"
    source_holder.write_text(impl_source, encoding="utf-8")

    script = textwrap.dedent("""
        import importlib.abc
        import importlib.machinery
        import pathlib
        import sys

        runtime = sys.argv[1]
        source_text = pathlib.Path(sys.argv[2]).read_text(encoding="utf-8")
        compiled = compile(source_text, "<frozen dynwinrt._implementation>", "exec")

        class FrozenImplLoader(importlib.abc.InspectLoader):
            def get_source(self, fullname):
                return None

            def get_code(self, fullname):
                if fullname == "dynwinrt._implementation":
                    return compiled
                raise ImportError(fullname)

        class FrozenImplFinder(importlib.abc.MetaPathFinder):
            def find_spec(self, fullname, path, target=None):
                if fullname == "dynwinrt._implementation":
                    return importlib.machinery.ModuleSpec(
                        fullname, FrozenImplLoader(), origin="frozen"
                    )
                return None

        sys.path.insert(0, runtime)
        sys.meta_path.insert(0, FrozenImplFinder())

        import dynwinrt
        import dynwinrt.dynwinrt as native_mod

        assert not (pathlib.Path(dynwinrt.__file__).parent / "_implementation.py").exists()
        assert dynwinrt.DynWinRTImplementationHandle.__module__ == "dynwinrt.dynwinrt"
        assert dynwinrt.DynWinRTImplementationDescriptor.__module__ == "dynwinrt.dynwinrt"
        assert (
            dynwinrt.DynWinRTImplementationHandle.value.fget.__code__.co_filename
            == "<frozen dynwinrt._implementation>"
        )
        assert native_mod.DynWinRTImplementationHandle is dynwinrt.DynWinRTImplementationHandle
    """)
    env = {**os.environ, "COVERAGE_PROCESS_START": ""}
    result = subprocess.run(
        [sys.executable, "-I", "-c", script, str(runtime), str(source_holder)],
        env=env,
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert result.returncode == 0, result.stdout + result.stderr


def test_missing_implementation_module_raises_clear_import_error(tmp_path):
    """If dynwinrt._implementation cannot be found by any finder, import fails cleanly."""
    runtime = tmp_path / "broken_runtime"
    pkg = runtime / "dynwinrt"
    pkg.mkdir(parents=True)
    for filename in ("__init__.py", "_contract.py", "_events.py", "_winappsdk.py", "values.py"):
        shutil.copy2(PACKAGE / filename, pkg / filename)
    shutil.copy2(native.__file__, pkg / Path(native.__file__).name)
    assert not (pkg / "_implementation.py").exists()

    script = textwrap.dedent("""
        import sys
        sys.path.insert(0, sys.argv[1])
        try:
            import dynwinrt
        except ImportError as exc:
            assert "dynwinrt._implementation" in str(exc), str(exc)
        else:
            raise AssertionError("expected ImportError when _implementation is missing")
    """)
    env = {**os.environ, "COVERAGE_PROCESS_START": ""}
    result = subprocess.run(
        [sys.executable, "-I", "-c", script, str(runtime)],
        env=env,
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert result.returncode == 0, result.stdout + result.stderr


def test_pyinstaller_hook_discovery_and_collection(monkeypatch):
    hook_dirs = get_hook_dirs()
    assert len(hook_dirs) == 1
    hook_file = Path(hook_dirs[0]) / "hook-dynwinrt.py"
    assert hook_file.is_file()

    # Check distribution metadata entry point when installed as a wheel.
    entries = [
        ep
        for ep in importlib.metadata.entry_points(group="pyinstaller40")
        if ep.value == "dynwinrt._pyinstaller:get_hook_dirs"
    ]
    assert len(entries) == 1
    assert entries[0].load()() == hook_dirs

    # Execute hook-dynwinrt.py against a mock PyInstaller.utils.hooks module.
    pyinstaller_pkg = ModuleType("PyInstaller")
    pyinstaller_utils = ModuleType("PyInstaller.utils")
    pyinstaller_hooks = ModuleType("PyInstaller.utils.hooks")

    def fake_collect_submodules(pkg, filter=None):
        candidates = [
            "dynwinrt",
            "dynwinrt.dynwinrt",
            "dynwinrt._contract",
            "dynwinrt._implementation",
            "dynwinrt._events",
            "dynwinrt._winappsdk",
            "dynwinrt.auto_init",
            "dynwinrt.values",
            "dynwinrt._pyinstaller",
            "dynwinrt._pyinstaller.helper",
        ]
        return [name for name in candidates if filter is None or filter(name)]

    def fake_copy_metadata(dist_name):
        return [(f"/dist/{dist_name}.dist-info", f"{dist_name}.dist-info")]

    pyinstaller_hooks.collect_submodules = fake_collect_submodules
    pyinstaller_hooks.copy_metadata = fake_copy_metadata
    monkeypatch.setitem(sys.modules, "PyInstaller", pyinstaller_pkg)
    monkeypatch.setitem(sys.modules, "PyInstaller.utils", pyinstaller_utils)
    monkeypatch.setitem(sys.modules, "PyInstaller.utils.hooks", pyinstaller_hooks)

    spec = importlib.util.spec_from_file_location("test_hook_dynwinrt", hook_file)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)

    assert "dynwinrt._implementation" in mod.hiddenimports
    assert "dynwinrt.dynwinrt" in mod.hiddenimports
    assert "dynwinrt._pyinstaller" not in mod.hiddenimports
    assert "dynwinrt._pyinstaller.helper" not in mod.hiddenimports
    assert mod.datas == [("/dist/dynwinrt.dist-info", "dynwinrt.dist-info")]


def test_winappsdk_resolves_meipass_and_verifies_sha256(monkeypatch, tmp_path):
    meipass = tmp_path / "meipass"
    dll_name = "Microsoft.WindowsAppRuntime.Bootstrap.dll"
    dll_path = meipass / "demo_pkg" / "_native" / "winappsdk" / "x64" / dll_name
    dll_path.parent.mkdir(parents=True)
    payload = b"frozen-bootstrap-dll-bytes"
    dll_path.write_bytes(payload)
    digest = hashlib.sha256(payload).hexdigest()

    missing_root = tmp_path / "not_extracted_here" / "demo_pkg"
    config = {"schema_version": 1, "major": 2, "minor": 5, "dlls": {"x64": digest}}
    entries = [
        SimpleNamespace(
            name="configuration",
            value="demo_pkg._winappsdk:get_config",
            dist=SimpleNamespace(metadata={"Name": "demo-pkg"}, version="0.1.0"),
            load=lambda: lambda: (str(missing_root), config),
        )
    ]
    calls = []
    monkeypatch.setattr(_winappsdk, "entry_points", lambda *, group: entries)
    monkeypatch.setattr(_winappsdk.sysconfig, "get_platform", lambda: "win-amd64")
    monkeypatch.setattr(_winappsdk._native, "init_winappsdk", lambda *a, **kw: calls.append((a, kw)))
    monkeypatch.delenv("WINAPPSDK_BOOTSTRAP_DLL_PATH", raising=False)
    monkeypatch.setattr(sys, "_MEIPASS", str(meipass), raising=False)

    dynwinrt.init_winappsdk()
    assert calls == [((2, 5), {"bootstrap_dll_path": str(dll_path.resolve())})]

    # Tampered DLL inside _MEIPASS must still fail SHA-256 verification.
    dll_path.write_bytes(b"tampered")
    with pytest.raises(ValueError, match="digest mismatch"):
        dynwinrt.init_winappsdk()


def test_add_component_dll_directory_validation_and_idempotency(tmp_path):
    assert add_component_dll_directory.__doc__ is not None
    assert "process-wide" in add_component_dll_directory.__doc__
    assert "irreversible" in add_component_dll_directory.__doc__

    with pytest.raises(TypeError):
        add_component_dll_directory(123)  # type: ignore[arg-type]
    with pytest.raises(TypeError):
        add_component_dll_directory(b"C:\\temp")  # type: ignore[arg-type]

    for bad in ("", "   ", "C:\\bad\0path"):
        with pytest.raises(ValueError):
            add_component_dll_directory(bad)

    missing = tmp_path / "does_not_exist"
    with pytest.raises(FileNotFoundError):
        add_component_dll_directory(missing)

    regular_file = tmp_path / "component.dll"
    regular_file.write_bytes(b"not-a-directory")
    with pytest.raises(NotADirectoryError):
        add_component_dll_directory(regular_file)

    valid_dir = tmp_path / "components"
    valid_dir.mkdir()
    add_component_dll_directory(valid_dir)
    add_component_dll_directory(str(valid_dir))

    # Standard WinRT activation continues working after directory registration.
    factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
    try:
        assert not factory.is_null()
    finally:
        factory.release()


def test_projected_wrapper_cache_is_thread_local():
    """Each thread owns an isolated WeakValueDictionary wrapper cache."""

    class DummyWrapper:
        def _init_native(self, native_value):
            self._obj = native_value

    factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
    try:
        iid = WinGUID.parse("00000000-0000-0000-c000-000000000046")
        main_w1 = native._dynwinrt_projected_from_native(
            DummyWrapper, factory.cast(iid), "_init_native"
        )
        main_w2 = native._dynwinrt_projected_from_native(
            DummyWrapper, factory.cast(iid), "_init_native"
        )
        assert main_w1 is main_w2

        def worker():
            w1 = native._dynwinrt_projected_from_native(
                DummyWrapper, factory.cast(iid), "_init_native"
            )
            w2 = native._dynwinrt_projected_from_native(
                DummyWrapper, factory.cast(iid), "_init_native"
            )
            assert w1 is w2
            return w1

        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            other_w = pool.submit(worker).result()
        assert other_w is not main_w1
        main_w1._obj.release()
        other_w._obj.release()
    finally:
        factory.release()


def test_multithreaded_winrt_and_container_concurrency():
    """Concurrent threads safely invoke WinRT APIs, buffers, arrays, and structs."""
    if sysconfig.get_config_var("Py_GIL_DISABLED") == 1:
        assert sys._is_gil_enabled() is False

    struct_type = DynWinRTType.struct_type(
        "Tests.ConcurrentPair", [DynWinRTType.i32_type(), DynWinRTType.f64_type()]
    )

    def worker(worker_id: int) -> int:
        with RoApartment(1), projected_lifetime_scope():
            for step in range(25):
                factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
                assert not factory.is_null()

                src = bytearray([worker_id & 0xFF, step & 0xFF, 0xAA, 0x55])
                buf = DynWinRTValue.from_bytes(src)
                mv = buf.as_memoryview()
                try:
                    assert bytes(mv) == bytes(src)
                    mv[3] = (worker_id ^ step) & 0xFF
                finally:
                    mv.release()
                assert buf.to_bytes()[3] == ((worker_id ^ step) & 0xFF)

                arr = DynWinRTArray.from_bytes(src)
                assert arr.to_bytes() == bytes(src)

                st = DynWinRTStruct.create(struct_type)
                st.set_i32(0, worker_id * 100 + step)
                st.set_f64(1, float(step))
                assert st.get_i32(0) == worker_id * 100 + step
                assert st.get_f64(1) == float(step)
        return worker_id

    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        assert list(pool.map(worker, range(4))) == [0, 1, 2, 3]


def test_implementation_handle_concurrent_value_waits_cleanly_and_preserves_reentrancy():
    """Concurrent .value reads across threads share one initialization without racing,
    while same-thread reentrant .value access still raises RuntimeError."""
    iid = WinGUID.parse("30d5a829-7fa4-4026-83bb-d75bae4ea99e")
    sig = DynWinRTMethodSig()
    iface_type = DynWinRTType.register_interface("Windows.Foundation.IClosable", iid).add_method(
        "Close", sig
    )
    plan = DynWinRTInterfacePlan.create(
        "Windows.Foundation.IClosable",
        iface_type,
        [DynWinRTImplementationMethod("Close", 6, sig)],
    )

    with RoApartment(1):
        owner = DynWinRTImplementation.create([plan], lambda *_: [])
        projector_calls = 0
        entered = threading.Event()
        release_projector = threading.Event()
        sentinel_view = SimpleNamespace(release=lambda: None)

        def slow_projector(_owner):
            nonlocal projector_calls
            projector_calls += 1
            entered.set()
            assert release_projector.wait(5), "test did not release projector"
            return sentinel_view

        handle = DynWinRTImplementationHandle(owner, slow_projector)
        try:
            with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
                first = pool.submit(lambda: handle.value)
                assert entered.wait(5), "first thread did not enter projector"
                # Spawn concurrent readers while the first thread is inside slow_projector.
                waiters = [pool.submit(lambda: handle.value) for _ in range(3)]
                time.sleep(0.05)
                release_projector.set()
                results = [first.result(timeout=5), *(f.result(timeout=5) for f in waiters)]

            assert projector_calls == 1
            assert all(view is sentinel_view for view in results)
            assert not handle.is_closed
        finally:
            handle.dispose()

        # Same-thread reentrant .value access still fails closed with reentrancy error.
        reentrant_owner = DynWinRTImplementation.create([plan], lambda *_: [])
        reentrant_handle = None

        def reentrant_projector(_owner):
            return reentrant_handle.value

        reentrant_handle = DynWinRTImplementationHandle(reentrant_owner, reentrant_projector)
        with pytest.raises(RuntimeError, match="reentrant"):
            _ = reentrant_handle.value
        assert reentrant_owner.is_closed
        assert not reentrant_handle._projecting


def test_concurrent_memory_buffer_and_array_buffer_protocol():
    """Concurrent IMemoryBuffer/IMemoryBufferReference memoryview acquire/release
    and DynWinRTArray buffer export/from_buffer across threads are data-race free."""
    import array as py_array

    iid_factory = WinGUID.parse("fbc4dd2b-245b-11e4-af98-689423260cf8")
    iid_mem_buf = WinGUID.parse("fbc4dd2a-245b-11e4-af98-689423260cf8")
    iid_closable = WinGUID.parse("30d5a829-7fa4-4026-83bb-d75bae4ea99e")
    factory_t = DynWinRTType.register_interface("IMemoryBufferFactory", iid_factory).add_method(
        "Create",
        DynWinRTMethodSig().add_in(DynWinRTType.u32_type()).add_out(DynWinRTType.object()),
    )
    mem_t = DynWinRTType.register_interface("IMemoryBuffer", iid_mem_buf).add_method(
        "CreateReference", DynWinRTMethodSig().add_out(DynWinRTType.object())
    )
    close_t = DynWinRTType.register_interface("IClosable", iid_closable).add_method(
        "Close", DynWinRTMethodSig()
    )

    with RoApartment(1):
        factory = DynWinRTValue.activation_factory("Windows.Foundation.MemoryBuffer").cast(
            iid_factory
        )
        shared_mem = factory_t.method(6).invoke(factory, [DynWinRTValue.from_u32(64)])
        shared_ref = mem_t.method(6).invoke(shared_mem.cast(iid_mem_buf), [])
        shared_arr = DynWinRTArray.from_i32_values(list(range(32)))
        shared_ba = bytearray(range(64))

        def worker(worker_id: int) -> int:
            with RoApartment(1):
                for step in range(30):
                    with shared_mem.as_memoryview() as mv_m, shared_ref.as_memoryview() as mv_r:
                        offset = worker_id * 4
                        mv_m[offset] = (worker_id + step) & 0xFF
                        assert mv_r[offset] == ((worker_id + step) & 0xFF)
                    with memoryview(shared_arr) as arr_mv:
                        assert arr_mv[worker_id] == worker_id
                    # Mutate shared bytearray from one thread while concurrently
                    # snapshotting via from_buffer (exercises critical section).
                    shared_ba[worker_id] = (worker_id + step) & 0xFF
                    snap_ba = DynWinRTArray.from_buffer(shared_ba, DynWinRTType.u8_type())
                    assert len(snap_ba) == 64
                    with memoryview(shared_ba) as shared_mv:
                        snap_mv = DynWinRTArray.from_buffer(shared_mv, DynWinRTType.u8_type())
                        assert len(snap_mv) == 64
                    src = py_array.array("i", [worker_id, step, worker_id + step])
                    copied = DynWinRTArray.from_buffer(src, DynWinRTType.i32_type())
                    with memoryview(copied) as copied_mv:
                        assert copied_mv.tolist() == [worker_id, step, worker_id + step]
            return worker_id

        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
            assert list(pool.map(worker, range(4))) == [0, 1, 2, 3]

        close_t.method(6).invoke(shared_ref.cast(iid_closable), [])
        close_t.method(6).invoke(shared_mem.cast(iid_closable), [])
        shared_ref.release()
        shared_mem.release()
        shared_arr.release()

