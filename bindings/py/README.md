# dynwinrt

Call Windows APIs from Python without writing a native extension.
Generate typed packages from Windows metadata and use them with Python
collections, context managers and `asyncio`.

- **WinRT:** Use classes, events, delegates and awaitable operations.
- **Classic COM:** Work with supported interfaces and Automation objects.
- **Flat Win32:** Call supported DLL exports with managed handles and buffers.

## Requirements and installation

Use Windows 10 or 11 on x64 or ARM64 with CPython 3.11 or newer.
For the example, install the Windows SDK so the generator can find
`Windows.winmd`. You don't need the Windows App SDK or a Rust toolchain.

Run these commands in PowerShell with your virtual environment active:

```powershell
python -m pip install --pre dynwinrt dynwinrt-codegen
```

`dynwinrt` is the native runtime. The
[generator](https://pypi.org/project/dynwinrt-codegen/) is only needed to
create or update your bindings. The PyPI generator defaults to Python.
Use `--pre` to include preview releases.

## Quick start

Generate and install a package for the built-in `Windows.Foundation.Uri`
class:

```powershell
dynwinrt-codegen generate --target Windows.Foundation:Uri -o .\generated_uri
python -m pip install .\generated_uri
```

Use a dedicated output directory. Its name determines the Python package
name. Install the directory that contains `pyproject.toml`, not its `src`
subdirectory.

Save this as `example.py` beside `generated_uri`:

```python
from generated_uri.windows.foundation import Uri

uri = Uri("https://example.com/path?q=1")
print(uri.host)
print(uri.combine_uri("next").absolute_uri)
```

Run it:

```powershell
python .\example.py
```

```text
example.com
https://example.com/next
```

Import Windows types from the generated package, not from `dynwinrt`.
Namespace imports follow the Windows metadata hierarchy. Methods and
properties use `snake_case`, and the generator includes `.pyi` type stubs
by default.

Ordinary WinRT calls need no explicit initialization: the runtime uses an implicit
multithreaded apartment (MTA) on first use, and CPython reference counting releases wrappers.
Use `with` to close `IClosable` resources such as streams explicitly.
For deterministic batch cleanup, STA/WinUI threads or worker threads, see
[COM apartments and cleanup](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/runtime-reference.md#com-apartments-and-cleanup).

### Classic COM and flat Win32

For these APIs, supply `Windows.Win32.winmd` from
`Microsoft.Windows.SDK.Win32Metadata` with `--winmd`. Select an interface
for Classic COM or a namespace's `Apis` container for flat Win32.
The generator only exposes safe wrappers for supported signatures with
known ownership and cleanup rules.

- [Classic COM examples](https://github.com/microsoft/dynwinrt/blob/main/samples/python/com/README.md):
  query WMI or create a Shell shortcut.
- [Flat Win32 examples](https://github.com/microsoft/dynwinrt/blob/main/samples/python/win32/README.md):
  combine desktop window APIs with Classic COM.

## Runtime entry points

| Import | Use it for |
| --- | --- |
| `generated_uri.windows.foundation` | Generated WinRT types in this example |
| `dynwinrt` | WinRT initialization, lifetime management and diagnostics |
| `dynwinrt.values` | Explicit boxing and unboxing of WinRT `Object` values |
| `dynwinrt.com` | Classic COM apartments, Automation and managed objects |
| `dynwinrt.win32` | Flat Win32 resources and subsystem initialization |

Generated Classic COM and Win32 wrappers live in the generated package's
`com` and `win32` subpackages. The runtime keeps low-level ABI and unsafe
APIs separate from the application-facing modules.

### Common tasks

Import these helpers from `dynwinrt`:

| Task | API |
| --- | --- |
| Enter an explicit WinRT apartment | `with RoApartment():` |
| Release a group of projected values | `with projected_lifetime_scope():` |
| Release an individual wrapper | `release_projected(value)` |
| Inspect a failure across all three APIs | `inspect_error(exc)` |
| Snapshot live resource counts | `get_runtime_diagnostics()` |
| Initialize the Windows App SDK | `init_winappsdk(major, minor, bootstrap_dll_path=path)` |

Runtime snapshots were added after `0.1.0rc27`. The
[runtime reference](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/runtime-reference.md)
describes the current source, which may be newer than your installed version.

## Documentation

| Guide | Topics |
| --- | --- |
| [AI coding agent skill](https://github.com/microsoft/dynwinrt/blob/main/plugins/dynwinrt/skills/dynwinrt/SKILL.md) | Choose a Windows API, generate bindings and diagnose errors |
| [Python runtime reference](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/runtime-reference.md) | Values, lifetimes, async, callbacks, WinUI and PyInstaller |
| [Generated Python packages](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/generated-packages.md) | Editable installs, wheels, Bootstrap and regeneration |
| [Code generator](https://github.com/microsoft/dynwinrt/blob/main/tools/dynwinrt-codegen/README.md) | Metadata inputs, CLI options and generated output |
| [Classic COM usage](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/classic-com-usage.md) | Activation, interfaces and ownership |
| [Flat Win32 usage](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/flat-win32-usage.md) | Workflow matrix, generated APIs and handle cleanup |
| [Flat Win32 architecture](https://github.com/microsoft/dynwinrt/blob/main/docs/architecture/flat-win32-contracts.md) | Supported DLL exports and resource contracts |
| [Troubleshooting](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/troubleshooting.md) | Metadata, apartments, Bootstrap and wheel installation |
| [Samples](https://github.com/microsoft/dynwinrt/blob/main/samples/python/README.md) | Runnable Python projects |
| [Changelog](https://github.com/microsoft/dynwinrt/blob/main/eng/release/RELEASE_NOTES.md) | Release notes and upgrade instructions |

## Platform support

Each Windows architecture has one `cp311-abi3` wheel for standard CPython
(tested on 3.11 through 3.15). Free-threaded CPython 3.14t and 3.15t use
separate, version-specific wheels. Pip selects the matching wheel automatically.
Individual APIs may need a newer Windows version, package identity, hardware
or additional components. WinUI hosting, Classic COM and flat Win32 support
are experimental.

## License

[MIT](https://github.com/microsoft/dynwinrt/blob/main/LICENSE)
