# dynwinrt-codegen

**Generate typed Python bindings for WinRT, Classic COM and flat Win32
from Windows metadata (`.winmd`).**

The generator creates an installable Python package. Its modules use the
[`dynwinrt` runtime](https://pypi.org/project/dynwinrt/) to call Windows
APIs without requiring you to build a native extension.

WinRT bindings include:

- Classes with `snake_case` properties and methods
- Type annotations, overloads and `.pyi` stubs
- `asyncio`-compatible operations
- Python collections, GUIDs, dates, times and byte arrays
- Enums, structs, delegates and event helpers

## Install and generate

The PyPI CLI targets Python only. It defaults to Python for `generate`,
`search` and `inspect`, so `--lang py` is optional. For JavaScript and
TypeScript, use [@microsoft/dynwinrt-codegen on npm](https://www.npmjs.com/package/@microsoft/dynwinrt-codegen).

Use CPython 3.11–3.15 on Windows x64 or ARM64. Install the Windows SDK so
the generator can find `Windows.winmd`. Run these commands in PowerShell
with your virtual environment active:

```powershell
python -m pip install --pre dynwinrt-codegen
dynwinrt-codegen generate --target Windows.Foundation:Uri -o .\generated_uri
python -m pip install .\generated_uri
```

Installing the generated package also installs a compatible `dynwinrt`
runtime. The output directory name determines the Python package name.
Run this example to print `example.com`:

```python
from generated_uri.windows.foundation import Uri

uri = Uri("https://example.com/path")
print(uri.host)
```

## Discover and select APIs

Find a type with `search`, then use its exact metadata name with `inspect`:

```powershell
dynwinrt-codegen search Uri --namespace Windows.Foundation
dynwinrt-codegen inspect Windows.Foundation.Uri
```

Repeat `--target` to mix individual types and whole namespaces in one package:

```powershell
dynwinrt-codegen generate `
  --target Windows.Foundation:Uri,PropertyValue `
  --target Windows.Data.Json -o .\bindings
```

To reuse the same selection, save it as `targets.json`:

```json
{
  "version": 1,
  "namespaces": ["Windows.Data.Json"],
  "classes": ["Windows.Foundation.Uri", "Windows.Foundation.PropertyValue"]
}
```

```powershell
dynwinrt-codegen generate --spec .\targets.json --output .\bindings
```

## CLI options

| Option | Description |
|---|---|
| `--target SPEC` | Repeat `Namespace` or `Namespace:Class1,Class2` to generate a batch. |
| `--spec FILE` | Read a version 1 JSON selection and optional generation settings. |
| `--namespace NS` | Select whole namespaces. Repeat or separate names with commas. |
| `--class-name NAME[,NAME...]` | Select types or `Apis` containers by full name. Use at most one `--namespace`, required for short names. |
| `--winmd PATH` | Repeat for multiple metadata inputs. The generator also discovers sibling `.winmd` files. |
| `--folder DIR` | Load the `.winmd` files directly inside a directory. |
| `--ref PATH` | Repeat for additional metadata used only to resolve dependencies. |
| `-o DIR`, `--output DIR` | Set the generated project directory (default `.\generated`). |
| `--dry-run` | Validate the request without publishing output. |
| `--no-pyi` | Omit `.pyi` files and the `py.typed` marker. |
| `--emit-wheel` | Also write an installable wheel under `<output>/dist/`. |
| `--version`, `-V` | Run `dynwinrt-codegen -V` without a subcommand to print the installed version. |

Choose one selection style: `--target`, `--spec`, or the
`--namespace` / `--class-name` flags. Run `dynwinrt-codegen generate --help`
for all generation options.

## Classic COM and flat Win32

For these experimental bindings, set `DYNWINRT_WIN32_WINMD` to the full
path of `Windows.Win32.winmd` from `Microsoft.Windows.SDK.Win32Metadata`.
Select an interface for Classic COM or a namespace's `Apis` container for
DLL exports. For example, generate registry functions:

```powershell
dynwinrt-codegen generate `
  --winmd $env:DYNWINRT_WIN32_WINMD `
  --class-name Windows.Win32.System.Registry.Apis `
  -o .\registry
```

- [Classic COM](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/classic-com-usage.md)
  wrappers live in the `com` subpackage and use `dynwinrt.com`.
- [Flat Win32](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/flat-win32-usage.md)
  wrappers live in the `win32` subpackage and use `dynwinrt.win32`.

Safe wrappers require validated native signatures, ownership and cleanup
rules. Check the generator diagnostics for unsupported APIs.

## Generated packages and upgrades

Use a dedicated output directory. The generator can replace or remove files
there, so keep handwritten code outside it. Install the directory containing
`pyproject.toml`, not its `src` subdirectory.
For development, use `python -m pip install -e .\generated_uri`.
When changing generator versions, regenerate the complete selection in a
fresh directory and reinstall it with a compatible runtime.

See [generated Python packages](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/generated-packages.md)
for the layout, wheel builds, stub migration and Windows path limits.
For unpackaged Windows App SDK apps, see
[bundling Bootstrap](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/generated-packages.md#windows-app-sdk-configuration)
and [runtime initialization](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/runtime-reference.md#windows-app-sdk-initialization).

## Platform and limitations

- The standalone generator has Windows x64 and ARM64 wheels for Python 3.8+.
  You don't need Cargo or Rust.
- Generated bindings and the `dynwinrt` runtime require CPython 3.11–3.15
  (including free-threaded 3.14t and 3.15t) on Windows x64 or ARM64.
- Some APIs require their Windows component, package identity, or framework
  bootstrap to be present at runtime.

## Links

- [`dynwinrt` runtime on PyPI](https://pypi.org/project/dynwinrt/)
- [Generator CLI reference](https://github.com/microsoft/dynwinrt/blob/main/tools/dynwinrt-codegen/README.md)
- [Python runtime documentation](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/runtime-reference.md)
- [Project overview](https://github.com/microsoft/dynwinrt/blob/main/README.md)

## License

[MIT](https://github.com/microsoft/dynwinrt/blob/main/LICENSE)
