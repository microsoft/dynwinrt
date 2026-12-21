# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

from __future__ import annotations

import ctypes
import os
import subprocess
import sys

import pytest

import dynwinrt
from dynwinrt import (
    DynWinRTMethodSig,
    DynWinRTType,
    DynWinRTValue,
    WinGUID,
    get_display_id_from_monitor,
    get_icon_from_icon_id,
    get_icon_id_from_icon,
    get_monitor_from_display_id,
    get_window_from_window_id,
    get_window_id_from_window,
    initialize_with_window,
)

E_NOINTERFACE = -2147467262  # 0x80004002
HRESULT_ERROR_MOD_NOT_FOUND = -2147024770  # 0x8007007E
POINTER_MAX = (1 << (ctypes.sizeof(ctypes.c_void_p) * 8)) - 1


class _IndexHandle:
    def __init__(self, raw: int) -> None:
        self._raw = raw

    def __index__(self) -> int:
        return self._raw


class _FakeIdStruct:
    def __init__(self, value: object) -> None:
        self.value = value


class _ProjectedWrapper:
    def __init__(self, obj: object) -> None:
        self._obj = obj


def _create_uri() -> DynWinRTValue:
    factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
    iid = WinGUID.parse("44A9796F-723E-4FDF-A218-033E75B0C084")
    iface = DynWinRTType.register_interface("IUriRuntimeClassFactory", iid)
    iface.add_method(
        "CreateUri",
        DynWinRTMethodSig().add_in(DynWinRTType.hstring()).add_out(DynWinRTType.object()),
    )
    cast_factory = factory.cast(iid)
    return iface.method(6).invoke(cast_factory, [DynWinRTValue.from_hstring("https://example.com")])


def _create_file_open_picker() -> DynWinRTValue:
    factory = DynWinRTValue.activation_factory("Windows.Storage.Pickers.FileOpenPicker")
    return factory.activate()


def test_project_as_round_trip_without_private_members(storage_sdk):
    uri = storage_sdk.Uri("https://example.com")
    native = dynwinrt.unwrap_native_value(uri)
    projected = dynwinrt.project_as(native, storage_sdk.Uri)
    native.release()
    assert projected.host == uri.host == "example.com"
    dynwinrt.release_projected(projected)
    with pytest.raises(RuntimeError, match="released"):
        dynwinrt.unwrap_native_value(projected)
    dynwinrt.release_projected(uri)


@pytest.mark.skipif(not os.getenv("DYNWINRT_DESKTOP_PY"), reason="needs a generated desktop SDK")
def test_project_desktop_factory_results(monkeypatch):
    monkeypatch.syspath_prepend(os.environ["DYNWINRT_DESKTOP_PY"])
    from desktop_py import DataTransferManager, GraphicsCaptureItem, SystemMediaTransportControls
    from dynwinrt.win32 import DynWin32MessageWindow

    def check(raw, cls):
        item = dynwinrt.project_as(raw, cls)
        raw.release()
        copy = dynwinrt.unwrap_native_value(item)
        dynwinrt.release_projected(item)
        assert copy.identity_raw()
        copy.release()

    with DynWin32MessageWindow() as window:
        check(dynwinrt.get_data_transfer_manager_for_window(window.hwnd), DataTransferManager)
        check(dynwinrt.get_system_media_transport_controls_for_window(window.hwnd), SystemMediaTransportControls)
        if monitor := os.getenv("DYNWINRT_HMONITOR"):
            check(dynwinrt.create_graphics_capture_item_for_monitor(int(monitor)), GraphicsCaptureItem)


def test_unwrap_native_value_owns_an_independent_reference():
    assert dynwinrt.unwrap_native_value(DynWinRTValue.from_i32(42)).to_number() == 42
    uri = _create_uri()
    wrapper = _ProjectedWrapper(uri)
    copy = dynwinrt.unwrap_native_value(wrapper)
    assert copy is not uri
    identity = uri.identity_raw()
    dynwinrt.unwrap_native_value(copy).release()
    with pytest.raises(OSError) as caught:
        dynwinrt.get_window_native_handle(wrapper)
    assert caught.value.winerror == E_NOINTERFACE
    info = dynwinrt.inspect_error(caught.value)
    assert info.surface == caught.value.dynwinrt_surface == "winrt"
    assert info.code == caught.value.dynwinrt_code == "ERR_NO_INTERFACE"
    assert info.hresult == E_NOINTERFACE and info.hresult_hex == "0x80004002"
    assert info.win32_error is None
    assert info.remediation == caught.value.dynwinrt_remediation
    assert info.retryable is caught.value.dynwinrt_retryable is False
    uri.release()
    with pytest.raises(RuntimeError, match="released"):
        dynwinrt.unwrap_native_value(wrapper)
    assert copy.identity_raw() == identity
    copy.release()
    with pytest.raises(TypeError):
        dynwinrt.unwrap_native_value(_ProjectedWrapper(1))


def test_desktop_factory_validation():
    for fn in (
        dynwinrt.create_graphics_capture_item_for_window,
        dynwinrt.create_graphics_capture_item_for_monitor,
        dynwinrt.get_data_transfer_manager_for_window,
        dynwinrt.get_system_media_transport_controls_for_window,
        dynwinrt.show_share_ui_for_window,
    ):
        with pytest.raises(OSError) as caught:
            fn(_IndexHandle(0))
        assert caught.value.winerror == -2147024809  # E_INVALIDARG
        with pytest.raises(TypeError):
            fn(True)
        with pytest.raises(OverflowError):
            fn(POINTER_MAX + 1)
    iid = WinGUID.parse("ddb0472d-c911-4a1f-86d9-dc3d71a95f5a")
    with pytest.raises(OSError) as caught:
        dynwinrt.get_for_window("Windows.Media.SystemMediaTransportControls", iid, 1, iid, 3)
    assert caught.value.winerror == -2147024809


def test_initialize_with_window_on_stock_file_open_picker_raw_and_wrapper():
    picker = _create_file_open_picker()
    try:
        initialize_with_window(picker, 0)
        initialize_with_window(picker, 0x0001_0000)
        initialize_with_window(_ProjectedWrapper(picker), _IndexHandle(0x0001_0000))
    finally:
        picker.release()


def test_initialize_with_window_e_nointerface_on_uri():
    uri = _create_uri()
    try:
        with pytest.raises(OSError) as caught:
            initialize_with_window(uri, 0x0001_0000)
        assert caught.value.winerror == E_NOINTERFACE
        with pytest.raises(OSError) as caught_wrapper:
            initialize_with_window(_ProjectedWrapper(uri), 0x0001_0000)
        assert caught_wrapper.value.winerror == E_NOINTERFACE
    finally:
        uri.release()


def test_initialize_with_window_input_validation():
    picker = _create_file_open_picker()
    try:
        with pytest.raises(TypeError, match="not bool"):
            initialize_with_window(picker, True)
        with pytest.raises(TypeError, match="SupportsIndex"):
            initialize_with_window(picker, "0x1000")  # type: ignore[arg-type]
        with pytest.raises(OverflowError):
            initialize_with_window(picker, -1)
        with pytest.raises(OverflowError):
            initialize_with_window(picker, POINTER_MAX + 1)

        with pytest.raises(TypeError):
            initialize_with_window("not-an-object", 0)
        with pytest.raises(TypeError, match="_obj"):
            initialize_with_window(_ProjectedWrapper("not-a-value"), 0)
        with pytest.raises(RuntimeError):
            initialize_with_window(DynWinRTValue.from_i32(42), 0)
        with pytest.raises(RuntimeError):
            initialize_with_window(DynWinRTValue.null_value(), 0)
    finally:
        picker.release()

    # Released receiver must fail with RuntimeError before COM dispatch.
    with pytest.raises(RuntimeError, match="released"):
        initialize_with_window(picker, 0)


@pytest.mark.parametrize(
    "fn",
    [
        get_window_id_from_window,
        get_display_id_from_monitor,
        get_icon_id_from_icon,
    ],
)
def test_handle_to_id_validation_and_uninitialized_error(fn):
    with pytest.raises(TypeError, match="not bool"):
        fn(False)
    with pytest.raises(TypeError):
        fn("123")
    with pytest.raises(OverflowError):
        fn(-1)
    with pytest.raises(OverflowError):
        fn(POINTER_MAX + 1)

    with pytest.raises(OSError) as caught:
        fn(_IndexHandle(0x0001_0000))
    assert caught.value.winerror == HRESULT_ERROR_MOD_NOT_FOUND
    assert "Microsoft.Internal.FrameworkUdk.dll" in str(caught.value)


@pytest.mark.parametrize(
    "fn",
    [
        get_window_from_window_id,
        get_monitor_from_display_id,
        get_icon_from_icon_id,
    ],
)
def test_id_to_handle_validation_and_uninitialized_error(fn):
    with pytest.raises(TypeError, match="not bool"):
        fn(True)
    with pytest.raises(TypeError):
        fn("123")
    with pytest.raises(TypeError, match="not bool"):
        fn(_FakeIdStruct(True))
    with pytest.raises(OverflowError):
        fn(-1)
    with pytest.raises(OverflowError):
        fn(1 << 64)
    with pytest.raises(OverflowError):
        fn(_FakeIdStruct(-5))
    with pytest.raises(OverflowError):
        fn(_FakeIdStruct(1 << 64))

    for candidate in (0, _IndexHandle(0x1000C), _FakeIdStruct(0x1000C)):
        with pytest.raises(OSError) as caught:
            fn(candidate)
        assert caught.value.winerror == HRESULT_ERROR_MOD_NOT_FOUND
        assert "Microsoft.Internal.FrameworkUdk.dll" in str(caught.value)


def test_desktop_interop_and_bootstrap_mypy_strict(tmp_path):
    positive = tmp_path / "positive.py"
    positive.write_text(
        """
from __future__ import annotations
import dynwinrt

class FakeWindowId:
    value: int
    def __init__(self, value: int) -> None:
        self.value = value

def ok(obj: object, hwnd: int, wid: FakeWindowId) -> None:
    dynwinrt.initialize_with_window(obj, hwnd)
    raw: dynwinrt.DynWinRTValue = dynwinrt.get_data_transfer_manager_for_window(hwnd)
    copied: dynwinrt.DynWinRTValue = dynwinrt.unwrap_native_value(raw)
    native: int = dynwinrt.get_window_native_handle(copied)
    w_id: int = dynwinrt.get_window_id_from_window(hwnd)
    h1: int = dynwinrt.get_window_from_window_id(w_id)
    h2: int = dynwinrt.get_window_from_window_id(wid)
    d_id: int = dynwinrt.get_display_id_from_monitor(h1)
    h3: int = dynwinrt.get_monitor_from_display_id(d_id)
    i_id: int = dynwinrt.get_icon_id_from_icon(h2)
    h4: int = dynwinrt.get_icon_from_icon_id(i_id)
    flags = (
        dynwinrt.WinAppSDKInitializeOptions.ON_NO_MATCH_SHOW_UI
        | dynwinrt.WinAppSDKInitializeOptions.ON_PACKAGE_IDENTITY_NOOP
    )
    with dynwinrt.init_winappsdk(
        1,
        8,
        version_tag="preview1",
        min_version=(8000, 1, 2, 3),
        options=flags,
    ) as ctx:
        _pri: str = ctx.resource_pri_path()
        _closed: bool = ctx.is_shutdown
        ctx.shutdown()
    dynwinrt.shutdown_winappsdk()
    _ = (h3, h4)
""",
        encoding="utf-8",
    )
    negative = tmp_path / "negative.py"
    negative.write_text(
        """
from __future__ import annotations
import dynwinrt

def bad(obj: object) -> None:
    dynwinrt.initialize_with_window(obj, "not-an-int")  # type: ignore[arg-type]
    dynwinrt.unwrap_native_value(1)  # type: ignore[arg-type]
    dynwinrt.get_window_id_from_window("bad")  # type: ignore[arg-type]
    dynwinrt.get_window_from_window_id("bad")  # type: ignore[arg-type]
    dynwinrt.init_winappsdk(1, 8, min_version=(1, 2, 3))  # type: ignore[arg-type]
    dynwinrt.init_winappsdk(1)  # type: ignore[call-overload]
""",
        encoding="utf-8",
    )
    for script in (positive, negative):
        result = subprocess.run(
            [
                sys.executable,
                "-m",
                "mypy",
                "--strict",
                "--warn-unused-ignores",
                "--no-incremental",
                "--cache-dir",
                str(tmp_path / "mypy_cache"),
                str(script),
            ],
            capture_output=True,
            text=True,
            timeout=60,
        )
        assert result.returncode == 0, f"{script.name}:\n{result.stdout}\n{result.stderr}"

    # Verify with pyright when available (DYNWINRT_PYRIGHT -> PATH -> python -m pyright),
    # matching the repository's other Python typing tests.
    import importlib.util
    import os
    from pathlib import Path
    import shutil

    def _resolve_pyright_command() -> list[str] | None:
        configured = os.environ.get("DYNWINRT_PYRIGHT")
        if configured:
            path = Path(configured)
            if len(path.parts) > 1:
                assert path.is_file(), f"Configured DYNWINRT_PYRIGHT does not exist: {path}"
            return [configured]
        for candidate in ("pyright.cmd", "pyright"):
            found = shutil.which(candidate)
            if found:
                return [found]
        if importlib.util.find_spec("pyright") is not None:
            return [sys.executable, "-m", "pyright"]
        return None

    pyright_cmd = _resolve_pyright_command()
    if pyright_cmd is None:
        assert os.environ.get("DYNWINRT_REQUIRE_PYRIGHT") != "1", (
            "pyright is required (DYNWINRT_REQUIRE_PYRIGHT=1); set DYNWINRT_PYRIGHT or install pyright"
        )
    else:
        pyright_pos = subprocess.run(
            [*pyright_cmd, "--pythonpath", sys.executable, str(positive)],
            capture_output=True,
            text=True,
            timeout=60,
        )
        assert pyright_pos.returncode == 0, (
            f"pyright positive:\n{pyright_pos.stdout}\n{pyright_pos.stderr}"
        )

        negative_raw = tmp_path / "negative_raw.py"
        negative_raw.write_text(
            """
from __future__ import annotations
import dynwinrt

def bad(obj: object) -> None:
    dynwinrt.initialize_with_window(obj, "not-an-int")
    dynwinrt.unwrap_native_value(1)
    dynwinrt.get_window_id_from_window("bad")
    dynwinrt.get_window_from_window_id("bad")
    dynwinrt.init_winappsdk(1, 8, min_version=(1, 2, 3))
    dynwinrt.init_winappsdk(1)
""",
            encoding="utf-8",
        )
        pyright_neg = subprocess.run(
            [*pyright_cmd, "--pythonpath", sys.executable, str(negative_raw)],
            capture_output=True,
            text=True,
            timeout=60,
        )
        assert pyright_neg.returncode != 0, (
            f"pyright negative unexpectedly passed:\n{pyright_neg.stdout}"
        )
        assert "6 errors" in pyright_neg.stdout, pyright_neg.stdout
