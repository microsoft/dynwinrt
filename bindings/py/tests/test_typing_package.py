# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

from pathlib import Path
import inspect
import subprocess
import sys

import dynwinrt


def test_wheel_contains_typing_metadata():
    package_dir = Path(dynwinrt.__file__).parent

    assert (package_dir / "__init__.pyi").is_file()
    assert (package_dir / "py.typed").is_file()
    assert (package_dir / "auto_init.py").is_file()


def test_installed_auto_init_and_bootstrap_discovery_are_typed(tmp_path):
    consumer = tmp_path / "consumer.py"
    consumer.write_text(
        """
import dynwinrt.auto_init
from pathlib import Path
from typing import assert_type
from dynwinrt import find_winappsdk_bootstrap_dll

assert_type(find_winappsdk_bootstrap_dll(major=2, minor=2, arch="arm64", search_roots=[Path(".")]), str | None)
find_winappsdk_bootstrap_dll(arch="x86")  # type: ignore[arg-type]
""",
        encoding="utf-8",
    )
    result = subprocess.run(
        [sys.executable, "-m", "mypy", "--strict", "--no-incremental",
         "--cache-dir", str(tmp_path / "cache"), str(consumer)],
        capture_output=True, text=True, timeout=60,
    )
    assert result.returncode == 0, result.stdout + result.stderr


def test_installed_public_stubs_include_auto_init():
    tests = Path(__file__).parent
    result = subprocess.run(
        [sys.executable, str(tests / "run_stubtest.py"), "dynwinrt",
         "--allowlist", str(tests.parent / "stubtest_allowlist.txt"), "--ignore-disjoint-bases"],
        capture_output=True, text=True, timeout=60,
    )
    assert result.returncode == 0, result.stdout + result.stderr


def test_installed_com_variant_and_medium_types(tmp_path):
    consumer = tmp_path / "variant_consumer.py"
    consumer.write_text(
        """
from typing import assert_type
from dynwinrt import WinGUID
from dynwinrt.com import DynComFormatEtc, DynComPropVariant, DynComStgMedium, DynComVariant
from dynwinrt.com.abi import DynComValue

assert_type(DynComVariant.from_date(-1.25).to_date(), float)
assert_type(DynComVariant.from_currency(12345).to_currency(), int)
decimal = DynComVariant.from_decimal(scale=2, sign=True, hi32=0, lo64=123)
assert_type(decimal.to_decimal(), tuple[int, bool, int, int])
assert_type(decimal.vt, int)
assert_type(DynComVariant.from_error(-1).to_error(), int)
assert_type(DynComVariant.missing(), DynComVariant)

DynComVariant.from_date("today")  # type: ignore[arg-type]
DynComVariant.from_currency(1.25)  # type: ignore[arg-type]
DynComVariant.from_decimal(1, 0, 0, 0)  # type: ignore[arg-type]
DynComVariant.from_error("missing")  # type: ignore[arg-type]
wrong: tuple[int, int, bool, int] = decimal.to_decimal()  # type: ignore[assignment]

assert_type(DynComFormatEtc.file(13).tymed, int)
assert_type(DynComFormatEtc.stream(13, 1, -1), DynComFormatEtc)
assert_type(DynComStgMedium.from_owned_file("path").file_path, str)
assert_type(DynComStgMedium.from_stream(DynComValue.null_value()).to_stream(), DynComValue)
assert_type(DynComPropVariant.from_u8_vector(b"abc").to_u8_vector(), list[int])
assert_type(DynComPropVariant.from_guid_vector([]).to_guid_vector(), list[WinGUID])
assert_type(DynComPropVariant.from_str_vector(["ok"]).to_str_vector(), list[str])
DynComStgMedium.from_stream(123)  # type: ignore[arg-type]
DynComStgMedium.from_owned_file(b"path")  # type: ignore[arg-type]
DynComPropVariant.from_u32_vector(["bad"])  # type: ignore[list-item]
""",
        encoding="utf-8",
    )
    result = subprocess.run(
        [sys.executable, "-m", "mypy", "--strict", "--no-incremental",
         "--cache-dir", str(tmp_path / "cache"), str(consumer)],
        capture_output=True, text=True, timeout=60,
    )
    assert result.returncode == 0, result.stdout + result.stderr


def test_wheel_exports_async_event_scope_without_changing_native_exports():
    stub = (Path(dynwinrt.__file__).parent / "__init__.pyi").read_text(encoding="utf-8")
    assert "class AsyncEventScope:" in stub
    assert "AsyncEventScope" in dynwinrt.__all__
    assert "AsyncEventScope" not in dynwinrt.dynwinrt.__all__
    assert inspect.signature(dynwinrt.AsyncEventScope).parameters["loop"].kind == (
        inspect.Parameter.KEYWORD_ONLY
    )


def test_wheel_exports_typed_implementation_surface():
    stub = (Path(dynwinrt.__file__).parent / "__init__.pyi").read_text(encoding="utf-8")
    for name in (
        "DynWinRTImplementationMethod",
        "DynWinRTInterfacePlan",
        "DynWinRTImplementationDescriptor",
        "DynWinRTImplementation",
        "DynWinRTDelegateMethod",
    ):
        assert name in dynwinrt.__all__
        assert hasattr(dynwinrt, name)
        assert f"class {name}:" in stub
    assert "DynWinRTImplementationHandle" in dynwinrt.__all__
    assert "class DynWinRTImplementationHandle(Generic[_Projected_co])" in stub
    assert dynwinrt.DynWinRTImplementationHandle[int]
    signature = inspect.signature(dynwinrt.DynWinRTInterfacePlan.create)
    assert signature.parameters["required_iids"].default == ()
    assert "def from_hresult(" in stub


def test_wheel_stubs_raw_native_scope_tracking():
    stub = (Path(dynwinrt.__file__).parent / "__init__.pyi").read_text(encoding="utf-8")
    scope = stub.split("class ProjectedLifetimeScope:", 1)[1].split(
        "\ndef projected_lifetime_scope()", 1
    )[0]
    assert 'def track_native(self, value: "DynWinRTValue") -> "DynWinRTValue": ...' in scope
    for name in ("DynWinRTArray", "DynWinRTStruct"):
        assert f'def track_native(self, value: "{name}") -> "{name}": ...' in scope
        class_body = stub.split(f"class {name}:", 1)[1].split("\n@final\nclass ", 1)[0]
        assert "def is_released(self) -> bool: ..." in class_body
        assert "def release(self) -> None: ..." in class_body
    assert tuple(inspect.signature(dynwinrt.ProjectedLifetimeScope.track_native).parameters) == (
        "self",
        "value",
    )
