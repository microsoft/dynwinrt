# dynwinrt-codegen

**Generate typed Python bindings for Windows Runtime (WinRT) APIs from `.winmd`
metadata.**

`dynwinrt-codegen` reads the metadata shipped by the Windows SDK, WinAppSDK, and
other Windows components. It emits Python modules that use
[`dynwinrt`](https://github.com/microsoft/dynwinrt/blob/main/bindings/py/README.md) to invoke those APIs at runtime.
The generated API uses Python naming, values, collections, type annotations, and
asyncio-compatible operations.

## Why use this?

Calling a WinRT API without an existing Python projection normally requires a
native extension or handwritten metadata, COM ABI, and marshaling code.
`dynwinrt-codegen` derives that information from `.winmd` files and generates:

- Python classes with snake_case properties and methods
- type-checked overloads and `.pyi` type stubs
- asyncio-compatible WinRT operations
- Python-native collections, GUIDs, dates, times, and byte arrays
- enums, structs, delegates, and event helpers
- a zero-dependency PEP 517 / PEP 660 package manifest with a compatible `dynwinrt` ABI range and import-time contract check

The generator is a standalone Windows executable. Installing or running it does
not require Cargo or Rust.

## Install and generate

The PyPI package defaults to Python (`--lang py` is optional) for generation,
search, and inspection. For JavaScript and TypeScript, install
[`@microsoft/dynwinrt-codegen`](https://github.com/microsoft/dynwinrt/blob/main/tools/dynwinrt-codegen/npm/README.md) from npm instead.

```powershell
python -m pip install --pre dynwinrt-codegen

# Generate one Windows SDK class.
dynwinrt-codegen generate `
  --namespace Windows.Foundation `
  --class-name Uri `
  --output .\generated_uri

# Install the generated package (zero build dependencies; works offline) and a compatible dynwinrt runtime.
python -m pip install .\generated_uri
```

The generated package can then be imported normally:

```python
from generated_uri.windows.foundation import Uri

uri = Uri("https://example.com/path")
print(uri.host)
```

Ordinary WinRT calls lazily initialize an implicit multithreaded apartment
(MTA) and release wrappers via CPython reference counting (use `with` for
`IClosable` resources). When you need STA initialization (such as WinUI 3) or
deterministic bulk cleanup before an apartment exits, opt in to
`with RoApartment(...), projected_lifetime_scope():`. Inside an active
`projected_lifetime_scope()`, the runtime also tracks raw native `DynWinRTValue`
results from generated factories and methods (for example,
`PropertyValue.create_uint32(8080)`), releasing them before the scope exits.

## CLI options

| Option | Description |
|---|---|
| `--winmd PATH[;PATH...]` | Metadata file paths. Sibling `.winmd` files are discovered automatically. The Windows SDK is auto-detected when no input supplies `Windows.*` metadata. |
| `--winmd-list FILE` | Newline-separated metadata paths to emit; blank lines and `#` comments are ignored. |
| `--folder DIR` | Load every `.winmd` file directly inside a directory. |
| `--namespace NS` | Generate one namespace. Without it, generate all non-`Windows.*` namespaces in the input. |
| `--class-name NAME[,NAME...]` | Generate specific classes or public interfaces. Use fully qualified names, or unqualified names together with `--namespace`. |
| `--ref PATH[;PATH...]` | Metadata used only for type resolution. Sibling discovery is disabled for references. |
| `--ref-list FILE` | Newline-separated reference metadata paths; blank lines and `#` comments are ignored. |
| `--output DIR` | Dedicated codegen-owned output directory (default `./generated`). Existing contents may be replaced or removed. |
| `--dry-run` | Validate metadata and dependencies without writing files. |
| `--pyi` | Explicitly request the default Python type stubs; retained for compatibility. |
| `--no-pyi` | Omit `.pyi` files and the `py.typed` marker. |
| `--emit-wheel` | Also emit a ready-to-install PEP 427 `.whl` archive under `<output>/dist/` directly without invoking a Python build frontend. |
| `--winappsdk-version MAJOR.MINOR` | Stable SDK product version, such as `2.5`, not a NuGet servicing version. Requires `--winappsdk-bootstrap-path`. |
| `--winappsdk-bootstrap-path PATH` | Bootstrap DLL file or recursively searched directory; repeat for multiple inputs. Requires `--winappsdk-version`. |
| `--native-dll-path PATH` | Third-party WinRT component DLL file or recursively searched directory to bundle in generated Python packages; repeat for multiple inputs. Architecture (x64/arm64) comes from each PE header. |

Run `dynwinrt-codegen generate --help` for the complete command reference.

### More examples

Generate two classes from the Windows SDK:

```powershell
dynwinrt-codegen generate `
  --namespace Windows.Storage `
  --class-name StorageFile,StorageFolder `
  --output .\storage_bindings
```

Generate all non-system namespaces from a restored metadata folder:

```powershell
dynwinrt-codegen generate `
  --folder C:\path\to\metadata `
  --output .\component_bindings
```

Use explicit reference metadata for a reproducible generation:

```powershell
dynwinrt-codegen generate `
  --winmd-list .\winmd-inputs.txt `
  --ref-list .\winmd-references.txt `
  --output .\component_bindings
```

Validate a request without changing its output directory:

```powershell
dynwinrt-codegen generate `
  --folder C:\path\to\metadata `
  --output .\component_bindings `
  --dry-run
```

## Generated packages and upgrades

`--output` is an installable project. Keep handwritten files outside it.
For development, use `python -m pip install -e .\generated_uri`.
When changing generator versions, regenerate the complete selection in a
fresh directory and reinstall it with a compatible runtime.

See [generated Python packages](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/generated-packages.md)
for the layout, wheel builds, stub migration and Windows path limits.
For unpackaged Windows App SDK apps, see
[bundling Bootstrap](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/generated-packages.md#windows-app-sdk-configuration)
and [runtime initialization](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/runtime-reference.md#windows-app-sdk-initialization).

## Platform and limitations

- The standalone generator has `py3-none-win_amd64` and
  `py3-none-win_arm64` wheels for Python 3.8+.
- Generated bindings and the `dynwinrt` runtime require CPython 3.11–3.15
  (including free-threaded 3.14t and 3.15t) on Windows x64 or ARM64.
- Python generation supports WinRT metadata as well as experimental Classic COM
  (`dynwinrt.com`, isolated under `com/`) and contract-driven flat Win32
  DLL-export generation (`dynwinrt.win32`, isolated under `win32/`) from
  `Windows.Win32.winmd` (including `--emit-wheel`).
- Some APIs require their Windows component, package identity, or framework
  bootstrap to be present at runtime.

## Links

- [`dynwinrt` runtime](https://github.com/microsoft/dynwinrt/blob/main/bindings/py/README.md)
- [Python runtime documentation](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/runtime-reference.md)
- [Project overview](https://github.com/microsoft/dynwinrt/blob/main/README.md)

## License

[MIT](https://github.com/microsoft/dynwinrt/blob/main/LICENSE)
