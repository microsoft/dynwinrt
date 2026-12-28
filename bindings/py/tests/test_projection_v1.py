# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import ast
import asyncio
from concurrent.futures import ThreadPoolExecutor
from importlib import import_module, invalidate_caches
from pathlib import Path
import shutil
import subprocess
import sys
from threading import Barrier

import pytest

import dynwinrt


def _isolated(script, *paths):
    subprocess.run(
        [
            sys.executable,
            "-I",
            "-B",
            "-S",
            "-c",
            "import sys\nsys.path.insert(0, sys.argv[1])\n" + script,
            str(Path(dynwinrt.__file__).resolve().parent.parent),
            *paths,
        ],
        check=True,
    )


def test_cold_import():
    _isolated("""
import dynwinrt
for name in ("dynwinrt._projection_v1", "dynwinrt.values", "inspect", "asyncio",
             "_socket", "importlib.metadata", "fractions"):
    assert name not in sys.modules, name
from dynwinrt._projection_v1 import bind_package
bind_package("sync_example")
assert "asyncio" not in sys.modules
assert dynwinrt.values is sys.modules["dynwinrt.values"]
""")


@pytest.mark.parametrize(
    "missing",
    [
        "_dynwinrt_map_view",
        "WinGUID.parse",
        "DynWinRTType.interface",
        "DynWinRTMethodSig.add_out",
        "DynWinRTMethodHandle.invoke_all",
        "DynWinRTValue.is_released",
        "DynWinRTValue.to_string",
        "DynWinRTValue.from_hstring",
        "DynWinRtDelegate.create",
        "DynWinRTDelegateMethod.invoke",
        "DynWinRTImplementationHandle.to_value",
    ],
)
def test_projection_capability_rejects_stale_extension(missing):
    dynwinrt._require_runtime_contract(1, 2, ("winrt-core", "projection-support-v1"))
    _isolated(f"""
import dynwinrt
from importlib import reload
del dynwinrt.dynwinrt.{missing}
reload(dynwinrt._contract)
reload(dynwinrt)
assert "projection-support-v1" not in dynwinrt.RUNTIME_CAPABILITIES
dynwinrt._require_runtime_contract(1, 2, ("winrt-core",))
try:
    dynwinrt._require_runtime_contract(1, 2, ("projection-support-v1",))
except RuntimeError as error:
    assert "missing required capabilities projection-support-v1" in str(error)
else:
    raise AssertionError("stale extension accepted")
""")


def test_projection_capability_accepts_fallbacks():
    _isolated("""
import dynwinrt
from importlib import reload
native = dynwinrt.dynwinrt
dynwinrt._require_runtime_contract(1, 2, ("uncounted-fill",))
del native.DynWinRTMethodSig.without_fill_count
del native._dynwinrt_projected_from_native_exact
del native.DynWinRTValue._cached_activation_factory
del native.DynWinRTMethodHandle.get_obj
del native.DynWinRTMethodHandle.invoke_hstring
reload(dynwinrt._contract)
reload(dynwinrt)
assert "uncounted-fill" not in dynwinrt.RUNTIME_CAPABILITIES
dynwinrt._require_runtime_contract(1, 2, ("projection-support-v1",))
from dynwinrt import _projection_v1
assert _projection_v1._dynwinrt_exact_wrap is _projection_v1._dynwinrt_exact_wrap_fallback
del native.DynWinRTValue.activation_factory
assert not dynwinrt._contract._supports_projection_v1(native)
""")


def _package(root, name, table=None):
    path = root / name
    path.mkdir()
    (path / "__init__.py").write_text(
        "from dynwinrt._projection_v1 import bind_package\nctx = bind_package(__package__)\n"
    )
    if table is not None:
        (path / "_runtime_classes.py").write_text(table)
    invalidate_caches()
    return path


def test_concurrent_packages_and_circular_imports(tmp_path, monkeypatch):
    monkeypatch.syspath_prepend(str(tmp_path))
    contexts = []
    for name in ("pkg_a", "pkg_b"):
        path = _package(
            tmp_path, name, "RUNTIME_CLASSES = {'Example': ('model', 'Example')}"
        )
        (path / "model.py").write_text(
            "from . import ctx\n"
            "class Example(ctx._RuntimeClassBase): pass\n"
            "from . import other\n"
        )
        (path / "other.py").write_text(
            "from . import ctx\nExample = ctx.symbol('model', 'Example')\n"
        )
        contexts.append(import_module(name).ctx)

    barrier = Barrier(8)

    def resolve(ctx):
        barrier.wait(timeout=10)
        table = ctx.classes()
        return table, ctx.symbol(*table["Example"])

    with ThreadPoolExecutor(max_workers=8) as pool:
        results = list(pool.map(resolve, contexts * 4))
    assert results[0][0] is not results[1][0]
    for i, ctx in enumerate(contexts):
        table, cls = results[i]
        name = ("pkg_a", "pkg_b")[i]
        assert cls is import_module(f"{name}.other").Example
        assert all(t is table and c is cls for t, c in results[i::2])
        assert cls.__mro__ == (cls, ctx._RuntimeClassBase, ctx._ProjectedBase, object)
        assert ctx._ProjectedBase.__module__ == f"{name}._runtime"
        assert not isinstance(object.__new__(cls), contexts[1 - i]._ProjectedBase)
        assert not issubclass(
            ctx._ImplementableInterfaceBase, contexts[1 - i]._InterfaceBase
        )
        assert ctx._InterfaceBase.__module__ == f"{name}._runtime"


def test_only_absent_tables_are_optional(tmp_path, monkeypatch):
    monkeypatch.syspath_prepend(str(tmp_path))
    _package(tmp_path, "no_table")
    _package(tmp_path, "bad_import", "raise ImportError('broken table')")
    _package(tmp_path, "bad_dependency", "import missing_projection_dependency")
    _package(
        tmp_path, "bad_table", "raise ModuleNotFoundError('internal', name=__name__)"
    )
    assert import_module("no_table").ctx.classes() == {}
    with pytest.raises(ImportError, match="broken table"):
        import_module("bad_import").ctx.classes()
    with pytest.raises(ModuleNotFoundError, match="missing_projection_dependency"):
        import_module("bad_dependency").ctx.classes()
    with pytest.raises(ModuleNotFoundError, match="internal"):
        import_module("bad_table").ctx.classes()


def test_generated_cold_import(storage_sdk):
    _isolated("""
sys.path.insert(0, sys.argv[2])
import storage_sdk
assert "dynwinrt._projection_v1" not in sys.modules
assert "storage_sdk._runtime_classes" not in sys.modules
assert storage_sdk.Uri("https://example.com").host == "example.com"
assert "dynwinrt._projection_v1" in sys.modules
assert "asyncio" not in sys.modules
""", Path(storage_sdk.__file__).parents[1])


@pytest.mark.parametrize("module", ["storage_sdk", "storage_sdk._runtime"])
def test_generated_contract_precedes_support_import(storage_sdk, module):
    _isolated("""
import dynwinrt
import importlib
import types
sys.path.insert(0, sys.argv[2])
dynwinrt._contract.RUNTIME_CAPABILITIES -= {"projection-support-v1"}
if sys.argv[3].endswith("._runtime"):
    package = types.ModuleType("storage_sdk")
    package.__path__ = [sys.argv[2] + "/storage_sdk"]
    sys.modules["storage_sdk"] = package
sys.modules["dynwinrt._projection_v1"] = None
try:
    importlib.import_module(sys.argv[3])
except RuntimeError as error:
    assert "missing required capabilities projection-support-v1" in str(error)
else:
    raise AssertionError("stale runtime accepted")
""", Path(storage_sdk.__file__).parents[1], module)


def test_generated_runtime_and_live_shim(storage_sdk, tmp_path, monkeypatch):
    original = import_module(f"{storage_sdk.__name__}._runtime")
    runtime = Path(original.__file__)
    # The 4 KiB shim also includes legacy factory (1.5 KiB) and nullable
    # getter / lazy type adapters (0.5 KiB) for pre-existing wheels.
    assert runtime.stat().st_size <= 4096 + 1536 + 512
    for file in runtime.parent.rglob("*.py"):
        for node in ast.walk(ast.parse(file.read_text(encoding="utf-8"))):
            if isinstance(node, ast.ImportFrom) and node.module == "_runtime":
                for alias in node.names:
                    assert hasattr(original, alias.name), (file, alias.name)

    shutil.copytree(
        runtime.parent, tmp_path / "bound_sdk", ignore=shutil.ignore_patterns("__pycache__")
    )
    invalidate_caches()
    monkeypatch.syspath_prepend(str(tmp_path))
    sdk = import_module("bound_sdk")
    projected = import_module("bound_sdk._runtime")
    assert original._dynwinrt_runtime_classes() is not projected._dynwinrt_runtime_classes()
    for package, shim in ((storage_sdk, original), (sdk, projected)):
        entry = shim._dynwinrt_runtime_classes()["Windows.Foundation.Uri"]
        assert shim._dynwinrt_symbol(*entry) is package.Uri
        assert package.Uri.__mro__ == (
            package.Uri, shim._RuntimeClassBase, shim._ProjectedBase, object
        )
        assert shim._ProjectedBase.__module__ == shim.__name__

    class Handler:
        def to_string(self):
            return "bound"

    async def read_file():
        file = await sdk.StorageFile.get_file_from_path_async(str(runtime.resolve()))
        assert file.name == "_runtime.py"

    with dynwinrt.RoApartment(), dynwinrt.projected_lifetime_scope():
        uri = sdk.Uri("https://example.com/a")
        assert uri.host == "example.com"
        assert type(uri.combine_uri("b")) is sdk.Uri
        assert not isinstance(uri, original._ProjectedBase)
        assert not isinstance(uri, storage_sdk.Uri)
        assert projected._dynwinrt_project_object(
            uri._obj.cast(uri._dynwinrt_default_iid)
        ) is uri
        other = original._dynwinrt_project_object(
            uri._obj.cast(uri._dynwinrt_default_iid)
        )
        assert type(other) is storage_sdk.Uri
        assert not isinstance(other, projected._ProjectedBase)
        mapping = sdk.StringMap()
        mapping["key"] = "\ud800"
        assert mapping["key"] == "\ud800"
        with sdk.IStringable.implement(Handler()) as handle:
            assert handle.value.to_string() == "bound"
        asyncio.run(read_file())
