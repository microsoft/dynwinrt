# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import ast
import asyncio
from concurrent.futures import ThreadPoolExecutor
from importlib import import_module
import inspect
from pathlib import Path
import shutil
import subprocess
import sys
from threading import Barrier

import pytest

import dynwinrt


def _isolated(script):
    subprocess.run(
        [
            sys.executable,
            "-I",
            "-B",
            "-S",
            "-c",
            "import sys\nsys.path.insert(0, sys.argv[1])\n" + script,
            str(Path(dynwinrt.__file__).resolve().parent.parent),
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
del native._dynwinrt_projected_from_native_exact
del native.DynWinRTValue._cached_activation_factory
del native.DynWinRTMethodHandle.get_obj
del native.DynWinRTMethodHandle.invoke_hstring
reload(dynwinrt._contract)
reload(dynwinrt)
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


def _context_functions(tree):
    dependencies = {
        node.name: {ref.id for ref in ast.walk(node) if isinstance(ref, ast.Name)}
        for node in tree.body
        if isinstance(node, (ast.FunctionDef, ast.ClassDef))
    }
    roots = {"__package__"}
    while new := {name for name, refs in dependencies.items() if refs & roots} - roots:
        roots.update(new)
    return roots - {"__package__"}


def _parameters(fn):
    return [
        (p.name, p.kind, p.default) for p in inspect.signature(fn).parameters.values()
    ]


def test_embedded_runtime_parity_and_live_shim(storage_sdk, tmp_path, monkeypatch):
    # Use the fully assembled runtime, including implementation.rs, not a sample
    # of the names imported by the selected SDK classes.
    embedded = import_module(f"{storage_sdk.__name__}._runtime")
    runtime = Path(embedded.__file__)
    tree = ast.parse(runtime.read_text(encoding="utf-8"))
    bound = {name: name.removeprefix("_dynwinrt_") for name in _context_functions(tree)}
    bound["_dynwinrt_runtime_classes"] = "classes"
    bound.update({name: name for name in vars(embedded) if name.endswith("Base")})
    names = {
        node.name
        for node in tree.body
        if isinstance(node, (ast.FunctionDef, ast.ClassDef))
        and node.name != "_check_runtime_contract"
    }
    names.update(
        name
        for name in vars(embedded)
        if name.startswith(("_dynwinrt_", "_implementation_", "_override_"))
    )
    names.update(
        alias.asname or alias.name
        for node in tree.body
        if isinstance(node, ast.ImportFrom) and node.module != "__future__"
        for alias in node.names
    )
    assert "_dynwinrt_string" in names
    for file in runtime.parent.glob("*.py"):
        for node in ast.walk(ast.parse(file.read_text(encoding="utf-8"))):
            if isinstance(node, ast.ImportFrom) and node.module == "_runtime":
                names.update(alias.name for alias in node.names)

    package = tmp_path / "bound_sdk"
    shutil.copytree(
        runtime.parent, package, ignore=shutil.ignore_patterns("__pycache__")
    )
    shim = [
        "from dynwinrt import _require_runtime_contract",
        "_require_runtime_contract(1, 2, ('projection-support-v1',))",
        "from dynwinrt._projection_v1 import bind_package",
        "_ctx = bind_package(__package__)",
    ]
    for name in sorted(names):
        shim.append(
            f"{name} = _ctx.{bound[name]}"
            if name in bound
            else f"from dynwinrt._projection_v1 import {name}"
        )
    (package / "_runtime.py").write_text("\n".join(shim), encoding="utf-8")
    monkeypatch.syspath_prepend(str(tmp_path))
    sdk = import_module("bound_sdk")
    projected = import_module("bound_sdk._runtime")
    for name in names:
        expected, actual = getattr(embedded, name), getattr(projected, name)
        assert callable(expected) == callable(actual), name
        if expected is actual or not callable(expected):
            continue
        assert _parameters(expected) == _parameters(actual), name
        if inspect.isclass(expected):
            for member, value in vars(expected).items():
                if inspect.isfunction(value) or isinstance(value, classmethod):
                    assert _parameters(getattr(expected, member)) == _parameters(
                        getattr(actual, member)
                    ), member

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
        assert not isinstance(uri, embedded._ProjectedBase)
        assert (
            type(
                projected._dynwinrt_project_object(
                    uri._obj.cast(uri._dynwinrt_default_iid)
                )
            )
            is sdk.Uri
        )
        mapping = sdk.StringMap()
        mapping["key"] = "\ud800"
        assert mapping["key"] == "\ud800"
        with sdk.IStringable.implement(Handler()) as handle:
            assert handle.value.to_string() == "bound"
        asyncio.run(read_file())
