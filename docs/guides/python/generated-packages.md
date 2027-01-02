# Generated Python packages

[Quick start](../../../tools/dynwinrt-codegen/python/README.md#install-and-generate) ·
[Layout and installation](#generated-output) · [Windows App SDK](#windows-app-sdk-configuration) ·
[Component DLLs](#bundling-third-party-component-dlls) · [Path length](#windows-path-length) ·
[Upgrades](#upgrading-from-older-versions)

## Generate a package

PyPI `dynwinrt-codegen` defaults to Python. For Cargo workspace builds, add `--lang py` unless the spec selects Python.

| Goal | PowerShell |
| --- | --- |
| Develop locally | `dynwinrt-codegen generate --target Windows.Foundation:Uri -o .\generated_uri`<br>`python -m pip install -e .\generated_uri` (omit `-e` for a regular install) |
| Build a wheel for offline use | Add `--emit-wheel` to `generate`. Find the `.whl` in `.\generated_uri\dist\`. |
| Reuse a project configuration | Save the example below as `targets.json`, then run `dynwinrt-codegen generate --spec .\targets.json`. |

```json
{
  "version": 1, "lang": "py",
  "classes": ["Windows.Foundation.Uri", "Windows.Storage.Streams.Buffer"],
  "output": "generated_uri",
  "no_pyi": false, "emit_wheel": true
}
```

`no_pyi` and `emit_wheel` both default to `false`.

Repeat `--target` for multiple selections, `--winmd` for inputs and `--ref` for
dependencies. Don't combine `--spec` with `--target`.
See the [CLI reference for all v1 fields and overrides](../../../tools/dynwinrt-codegen/README.md#generate).

## Generated output

### Directory layout

`-o` / `--output` names the **installable project root**. Keep handwritten
files outside it. The last directory determines the import and distribution
names: `My Bindings` becomes `my_bindings` and `my-bindings`, respectively.

```text
generated_uri/
  pyproject.toml
  _dynwinrt_build.py
  .dynwinrt-generator.json
  .dynwinrt-generated-files
  .dynwinrt-generated-types
  src/generated_uri/
    __init__.py
    __init__.pyi
    py.typed
    _runtime.py
    _typing.pyi
    windows/
      __init__.py
      __init__.pyi
      foundation/
        __init__.py
        __init__.pyi
        uri.py
        uri.pyi
```

[Classic COM](../windows/classic-com-usage.md#4-generate-safe-bindings-with-codegen) and [Flat Win32](../windows/flat-win32-usage.md#discover-and-generate) use `com/` and `win32/` directly under the project root.

### Installing (`pip`, `uv`, `Poetry`)

| Tool | Install the project, not its `src/` directory |
| --- | --- |
| pip | `python -m pip install .\generated_uri` or `python -m pip install -e .\generated_uri` |
| uv | `uv pip install -e .\generated_uri` or `uv sync` with a local editable dependency |
| Poetry | Set `develop = true` on the local path dependency. |

- **Environment:** Generated packages declare `Requires-Python: >=3.11`. Standard CPython uses one `cp311-abi3` runtime wheel per Windows architecture; free-threaded 3.14t and 3.15t need their own wheels. Select that environment in your editor and type checker.
- **Offline builds:** `_dynwinrt_build.py` uses only the standard library (PEP 517/660, `requires = []`). No `setuptools` or `wheel` download is needed. Provide runtime dependencies separately.
- **Editable WinRT-only installs:** A plain `.pth` adds `src/` without an import hook. Restart Python and rerun your checker to see newly generated types.
- **Distribution:** The backend ships in sdists, not wheels. Neither `src` nor `_dynwinrt_build.py` becomes an installed package.

### What the generated package provides

- **Imports:** Namespaces mirror metadata; members use `snake_case`. Codegen resolves transitive dependencies and includes sibling XML docs when available.
- **Runtime checks:** `pyproject.toml` pins a compatible ABI range. At import, `dynwinrt._require_runtime_contract(...)` rejects ABI or capability mismatches.
- **Typing:** `.pyi` stubs and `py.typed` are on by default. `--no-pyi` omits both. WinMD `[DeprecatedAttribute]` becomes PEP 702 `@deprecated`.
- **Shared members:** With stubs enabled, runtime classes can import shared interface modules at class definition time and reuse their methods, properties, and events. These members query the declaring interface; default-interface calls stay direct. This reduces package size without adding Python base classes, but can increase the first import time for classes with many interfaces. With `--no-pyi`, members stay inline for type checkers.
- **Async:** Typed awaitables expose `IAsyncInfo` properties `id`, `status` and `error_code`.
- **Values:** Flags use `enum.IntFlag` with `boundary=KEEP`. Structs support `__match_args__` and `__replace__`; `--namespace` accepts struct-only namespaces.
- **Inputs:** Compatible parameters accept sequences, mappings, `bytes`, `bytearray`, `uuid.UUID`, `datetime.datetime` and `datetime.timedelta`. Reference `T[]` arrays allow `None` elements.

<details>
<summary>Interfaces and lifetime</summary>

- Protocols describe native instance identity and methods, not factories. A `StorageFile` satisfies `IStorageFile` without defining `from_value`.
- For a subclass `TaggedBuffer` of `IBuffer`, `TaggedBuffer.from_value(raw)` and `value.as_interface(TaggedBuffer)` check the IID and preserve the subclass. `IBuffer.from_bytes` keeps its declared base result.
- `IBuffer(raw)` checks the IID before retaining or caching and raises `E_NOINTERFACE` on mismatch. The view owns a separate reference; a cache hit never releases the caller's value.
- `with` preserves `Self` even through a base `Like` protocol and closes the object without suppressing exceptions.

</details>

<details>
<summary>Objects, collections and JSON nulls</summary>

- **WinRT `Object` inputs:** Pass `str`, `bool`, `uuid.UUID`, timezone-aware `datetime.datetime`, `datetime.timedelta`, `DynWinRTValue` or projected wrappers directly. Use `None` for null.
- **Numbers:** Bare `int` and `float` are ambiguous across WinRT numeric widths. [Box them explicitly](runtime-reference.md#explicit-boxing-and-unboxing-of-object-values) with `to_winrt_object(...)` or use a `dynwinrt.values` type tag.
- **`Object` outputs:** By default, known runtime classes return generated wrappers and null returns `None`. Boxed primitives and unknown classes stay raw `DynWinRTValue` objects. Use `unbox_object(raw)` for boxes.
- **Mappings:** WinRT collections, including `IPropertySet`, implement `collections.abc`. When `PropertySet` and `Uri` are generated together, a stored `Uri` reads back as a `Uri` wrapper.
- **Sequences:** Assignment and `insert` accept projected inputs without changing read types. An index takes one item; a slice takes an iterable.
- **JSON:** `JsonArray` and `JsonObject` require non-null `IJsonValue` in stubs and in runtime annotations (also with `--no-pyi`). Native calls reject `None` before mutation, including through generic views.
- **JSON null:** Use `JsonValue.create_null_value()`. Custom `IVector<IJsonValue>` and `IMap<String, IJsonValue>` implementations can still allow native nulls.

</details>

## Windows App SDK configuration

With restored SDK inputs, pair the stable product version (`MAJOR.MINOR`,
not the NuGet patch or DLL file version) with one or more Bootstrap paths:

```powershell
dynwinrt-codegen generate `
  --winmd-list .\winmd-inputs.txt --ref-list .\winmd-references.txt `
  -o .\app_bindings --winappsdk-version 2.5 `
  --winappsdk-bootstrap-path '.winapp\bin'
python -m pip install .\app_bindings
```

**Call `dynwinrt.init_winappsdk()` explicitly.** The installed `dynwinrt.winappsdk`
entry point supplies the configuration even before you import the bindings.
Bundling does not deploy the Windows App Runtime or prove it is ready.

### Choosing Bootstrap inputs

- **Spec:** Pair `winappsdk_version` with `winappsdk_bootstrap_paths`.
- **Files or directories:** Repeat `--winappsdk-bootstrap-path` to mix them. Directory scans look recursively for `Microsoft.WindowsAppRuntime.Bootstrap.dll` without following directory links or reparse points.
- **Architecture:** DLL headers determine x64 or ARM64. Unsupported directory matches (such as x86) are reported and skipped; explicitly supplied unsupported files fail.
- **Errors:** Unreadable directories, directories without a supported DLL and corrupt or unreadable matches fail the build.
- **Duplicates:** Identical bytes share one DLL and retain all licenses. Different bytes for one architecture fail. Reordering or overlapping inputs does not change the configuration or cache digest.

### Installing and distributing the bundle

- **Project:** `.dynwinrt-winappsdk.json` stays at the root. `[tool.dynwinrt]` records `platform-tags`; both architectures yield `py3-none-win_amd64.win_arm64`.
- **Package:** `_winappsdk.py`, `_winappsdk.json`, notices and unchanged DLLs under `_native/winappsdk/<arch>/` ship together.
- **Discovery:** Wheel and editable installs work from any directory. `sys.path` alone lacks distribution metadata; pass the version and DLL path explicitly instead.
- **PyInstaller:** The `pyinstaller40` `hook-dirs` entry point collects lazy submodules, metadata and native DLLs. Frozen apps resolve via `sys._MEIPASS` and verify SHA-256.
- **Regeneration:** Omitting Bootstrap options preserves the existing configuration, even with `--no-pyi`. Changing the version or DLL bytes requires clean, complete regeneration.

See [bundle validation and licensing](../../../tools/dynwinrt-codegen/README.md#packaged-windows-app-sdk-initialization)
and [runtime initialization](runtime-reference.md#windows-app-sdk-initialization).

## Bundling third-party component DLLs

Repeat `--native-dll-path` (spec: `native_dll_paths`) for WinRT component DLLs
and their dependencies. Supply individual files or directories to scan recursively.

```powershell
dynwinrt-codegen generate --winmd .\Contoso.Widgets.winmd -o .\contoso_bindings `
  --native-dll-path .\bin\x64\Contoso.Widgets.dll `
  --native-dll-path .\bin\arm64\Contoso.Widgets.dll
python -m pip install .\contoso_bindings
```

- **Build:** PE headers select `_native/components/x64/` or `arm64/`. With Bootstrap, wheel tags cover only architectures present in both bundles.
- **Import:** After validating the runtime ABI, `_native_dlls.py` synchronously checks the current architecture's DLLs against SHA-256 digests in `_native_dlls.json`.
- **Registration:** The package calls `dynwinrt.add_component_dll_directory()` automatically. Repeated `register_native_dlls()` calls return the cached `Path`.

## Windows path length

**Shorten the output root first.** Keep your virtual environment short too
(for example `C:\g\venv`). Leave room for pip staging and `site-packages`.

```powershell
dynwinrt-codegen generate --target Windows.Foundation:Uri -o C:\g\generated_uri
Set-Location C:\g
python -m pip install .\generated_uri
python -c "from generated_uri.windows.foundation import Uri; print(Uri)"
```

### Reading the warning

- **Threshold:** At 260 UTF-16 code units, codegen warns once on stderr before publishing. It names the longest final `.py` or `.pyi` path and how much to shorten the root. Generation still succeeds.
- **Measurement:** Relative output resolves from the working directory. The count excludes the `\\?\` prefix, staging paths and terminating NUL (legacy maximum: 259).
- **Preview:** `--dry-run` checks planned paths across all selected namespaces; `--no-pyi` excludes stubs. Neither predicts later build or install paths.

<details>
<summary>Filename limits and direct imports</summary>

- **Names:** The module stem and namespace directories share a budget of 56 UTF-16 units. The 60-unit `.pyi` budget leaves room for optimized bytecode and atomic-write suffixes.
- **Example:** A 130-unit `site-packages` prefix and 16-unit package name fit the legacy limit even with a maximum-width 64-bit temporary identifier.
- **Imports:** Only over-budget stems get a readable prefix and stable type-identity hash. Update direct imports of shortened modules; no long-name aliases are emitted. Public types, namespace exports and short imports stay unchanged.

Deep namespaces are never flattened and may exceed the budget on their own.
The backend reads `src/<import_name>` directly with extended paths when needed,
without `build/` or `.b/` staging. Neither this nor `LongPathsEnabled` guarantees
support in [Python](https://docs.python.org/3.11/using/windows.html#removing-the-max-path-limitation),
pip or mypy. See [Windows long-path requirements](https://learn.microsoft.com/en-us/windows/win32/fileio/maximum-file-path-limitation).

</details>

### Keeping a deep checkout

Use the **same short path** for generation, imports, builds and `python -m mypy --strict .\consumer.py`.
Choose one mapping for the parent checkout, not the generated directory: codegen rejects linked output roots.

| Option | Create | Remove after leaving the mapping |
| --- | --- | --- |
| Junction under an existing `C:\g` | `New-Item -ItemType Junction -Path C:\g\project -Target C:\src\deep\project` | `Remove-Item -LiteralPath C:\g\project` |
| Unused drive letter | `subst.exe R: C:\src\deep\project` | `subst.exe R: /D` |

Remove only your own junction or mapping. Never recursively delete the target.

## Upgrading from older versions

### Producer version and regeneration

**Regenerate the entire selection** in a fresh or cleaned, codegen-owned directory
after changing the generator, metadata, SDK or references. Rebuild and reinstall
with the matching runtime and stubs.

- **Stamp:** `.dynwinrt-generator.json` records layout, import identity and the exact `generator_version`, including preview suffixes. This is not the distribution, dependency or inventory schema version.
- **Incremental builds:** A matching stamp allows incremental generation. New directories and handwritten content need no stamp. Use fresh output for unversioned development changes that the stamp cannot detect.
- **Shared interfaces:** Use a clean output directory and regenerate the full selection before changing `--raw-object-returns` for a shared interface or replacing it with a class. Switching to `--no-pyi` must regenerate every class that uses shared members because those classes need inline definitions once the stubs are removed. Conflicting appends leave the existing package unchanged.
- **Mismatch:** A missing, corrupt or different stamp on generated output stops generation before changes, even on downgrade or `--dry-run`. Codegen never migrates incompatible files. Do not edit or delete just the stamp.
- **Editable installs:** Same-path regeneration is atomic. Reinstall after moving or renaming the project, changing package or dependency versions, or changing entry points.
- **Renames:** The next generation moves only recorded package files, checks for conflicts, updates manifests and preserves the type inventory. The old import name gets no alias.

### Upgrading generated WinRT packages

Layout v2 puts each implementation and stub directly in its namespace. Regenerate
the entire selection in a clean output directory; codegen rejects existing v1
WinRT projects rather than leaving stale modules behind. Replace any imports of
internal flat modules such as `generated_uri.windows__foundation__uri` with
`generated_uri.windows.foundation.uri`. The root and namespace imports of `Uri`
remain lazy and resolve to the same class as the per-type import.

For projects from preview.23 and earlier:

- **Regenerate, don't move files.** Old WinRT projects mapped the package to `"."` instead of `src/<import_name>`. Codegen rejects that layout even with a matching version.
- **Prefer installation.** For source-only use, put `<output>/src` on `sys.path` or `PYTHONPATH`, not the output or its parent. This does not enable Bootstrap discovery.
- **Unchanged:** Installed root and namespace imports, install commands, runtime version pins and native ABI.

### Closed-generic stub migration

Closed interfaces now use their full semantic identity, not local names.
Different arguments with colliding short names stay distinct; independently
regenerated packages agree on the same identity. Old and new stubs are
incompatible in both directions. Runtime `.py` code and native IIDs are unchanged.

1. Regenerate **every package exchanging these interfaces**, including classes that implement or require them. Use fresh output and all original selections, metadata and references.
2. Rebuild and reinstall together. Do not append to old stubs, copy individual markers or add fallbacks that could make distinct interfaces interchangeable.
