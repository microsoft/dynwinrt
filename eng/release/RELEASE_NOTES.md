## Prerelease v0.1.0-preview.29

Standard CPython 3.11+ now shares one runtime wheel per Windows architecture. Free-threaded CPython 3.14t and 3.15t keep version-specific wheels. Compared with preview.28, this preview also shrinks generated Python WinRT packages, speeds up WinRT value boxing and Flat Win32 calls, and fixes TypeScript declarations for Node ESM imports. **Regenerate existing Python WinRT packages in a clean directory** when upgrading the generator.

## Packages and installation

- `@microsoft/dynwinrt` / `@microsoft/dynwinrt-codegen` — JavaScript/TypeScript runtime and code generator.
- `dynwinrt` / `dynwinrt-codegen` — Native Python runtime and standalone code generator.

- **Platforms:** Windows x64 and ARM64 (API availability varies by Windows version, SDK, package identity, and hardware).
- **Runtimes:** Node.js 18+ (x64/ARM64); standard CPython 3.11+ (tested on 3.11–3.15) and free-threaded CPython 3.14t and 3.15t.
- **Compatibility:** Match JS runtime and codegen versions; generated Python packages require `dynwinrt>=0.1.0rc29,<0.2.0`.

```powershell
npm install @microsoft/dynwinrt@0.1.0-preview.29
npm install -D @microsoft/dynwinrt-codegen@0.1.0-preview.29
python -m pip install --pre "dynwinrt==0.1.0rc29" "dynwinrt-codegen==0.1.0rc29"
```

## Highlights

### Python runtime wheels ([#472](https://github.com/microsoft/dynwinrt/pull/472))

For standard CPython 3.11+, pip selects the `cp311-abi3` wheel for your architecture (`win_amd64` or `win_arm64`). Free-threaded builds still use version-specific wheels. The release drops from 16 wheels to eight, including both `dynwinrt-codegen` wheels. Release tests still cover CPython 3.11–3.15, 3.14t, and 3.15t on both architectures. The runtime and newly generated Python packages declare `Requires-Python: >=3.11`.

Release verification checks that each `abi3` wheel contains `dynwinrt/dynwinrt.pyd` for the tagged architecture and that the extension imports `python3.dll` without a version-specific Python DLL.

### Smaller Python WinRT packages

In the [Windows.UI.Xaml.Controls benchmark](https://github.com/microsoft/dynwinrt/pull/466), the generator produced 5,786 files instead of 11,396 (−49.2%). Python `.py` source shrank from 55.10 MB to 37.27 MB (−32.4%), and median generation time fell by about half, from 21.61 s to 10.76 s.

- **One module per type.** Layout v2 writes implementations and stubs directly to public namespace paths such as `src/<pkg>/windows/foundation/uri.py` and `uri.pyi`, replacing flat double-underscore modules and duplicate forwarding files. When a lowercase type and a submodule share a name, `importlib` no longer overwrites the exported type, regardless of import order. ([#464](https://github.com/microsoft/dynwinrt/pull/464))
- **Shared interface members.** With stubs enabled, runtime classes reuse methods, properties, and events from `_dynwinrt_cast_mixin` descriptors in `required_interfaces` priority order. Each descriptor dispatches through the declaring interface's IID without changing Python inheritance. Default-interface calls stay direct. ([#465](https://github.com/microsoft/dynwinrt/pull/465))

### Faster WinRT boxing and Flat Win32 calls

- **WinRT `PropertyValue`.** A shared check lets JS and Python skip `GetRuntimeClassName` for 37 `IPropertyValueStatics` factories known to return value boxes, including primitives, structs, and arrays. `CreateInspectable` and `CreateInspectableArray` retain dynamic projection. Null handling and lifetime tracking are unchanged. Median call time fell about 25%–31% for Python `PropertyValue.create_int32`, `create_double`, and `create_string`, and 19%–21% for their JS CommonJS equivalents. ([#468](https://github.com/microsoft/dynwinrt/pull/468))
- **Flat Win32 scalars and borrowed handles.** The generator and runtime share `CallContract::guarantees_scalar_return` to check that every outcome delivers a value or borrowed handle. JS `plan.invokeScalar` accepts up to two non-nullable scalar inputs and returns `number`, `bigint`, `boolean`, or `void` without boxing a result object. Python `plan.invoke_wide_int` returns an `int` for `i64`, `u64`, or borrowed `handle` results. Neither path takes ownership of handles. ([#467](https://github.com/microsoft/dynwinrt/pull/467))

In Windows x64 release benchmarks, JS `getTickCount64()`, `getCurrentProcess()`, `getCurrentThread()`, `isProcessorFeaturePresent()`, `getSystemMetrics()`, and `mapVirtualKeyW()` ran 4.4×–14.3× faster. Python `get_tick_count64()`, `get_current_process()`, and `get_current_thread()` ran 2.3×–2.4× faster. Results vary by host and call.

### TypeScript, generation receipts, and diagnostics ([#469](https://github.com/microsoft/dynwinrt/pull/469))

- Generated Flat Win32 and Classic COM `index.mjs` entry points now have matching `index.d.mts` declarations, so explicit Node ESM imports type-check under strict TypeScript `NodeNext`. Empty safe COM indexes declare `export {};` to remain modules.
- JS and Python `generate --json` receipts now list all four synchronous Flat Win32 enumeration snapshots in `exports[]`: `EnumWindows`, `EnumChildWindows`, `EnumThreadWindows`, and `EnumDisplayMonitors`.
- The [dynwinrt plugin](https://github.com/microsoft/dynwinrt/tree/main/plugins/dynwinrt) clarifies v1 `--spec` examples, lifetime counters, missing-file errors, constant discovery, and the difference between `inspect` status `safe-complete` and receipt status `safe_complete`.

## Upgrade notes

- **Python WinRT layout v2:** Regenerate the full selection in a clean directory. Codegen rejects incremental writes to v1 WinRT projects, even partial copies retaining a WinRT inventory or `src/<import_name>`. Native-only Classic COM or Flat Win32 v1 projects with a matching generator version can still add WinRT. Replace internal imports such as `generated_uri.windows__foundation__uri` with `generated_uri.windows.foundation.uri`. Public root and namespace imports are unchanged. See [generated Python packages](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/generated-packages.md).
- **Shared interfaces:** Start clean before replacing a shared interface provider with a class or changing its `--raw-object-returns` setting. When switching to `--no-pyi`, regenerate every class using shared descriptors so source-based type checkers see the members inline. Codegen rejects conflicting updates before changing any files.
- **First import:** Loading shared interfaces at class definition time can slow the first import of multi-interface XAML classes. For example, with cached bytecode, median `Button` import time in a fresh CPython process rose from 163 ms to 220 ms.
- **Runtime compatibility:** The Python WinRT layout and shared descriptors require no change to the generated bindings' runtime contract. Regenerate wrappers to use the new fast paths. [Flat Win32](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/flat-win32-usage.md) wrappers check for `invokeScalar` or `invoke_wide_int` before dispatch and fall back on older runtimes without retrying failed calls.
- **Class registration errors:** For Classic COM `REGDB_E_CLASSNOTREG` (`0x80040154`), check server registration under `HKCR\CLSID` and make sure an in-process server matches the process architecture. JS and Python error messages and `inspectError` / `inspect_error` now give this guidance even for detached COM calls. WinRT keeps its Windows App SDK guidance.

## Known boundaries

- **Bootstrap and WinUI:** Bootstrap DLL discovery is opt-in, not part of initialization. Deploy the Windows App Runtime, release WinAppSDK objects before `shutdown()`, and meet redistribution terms. `Microsoft.UI.Interop` requires `Microsoft.Internal.FrameworkUdk.dll` via Bootstrap or package identity.
- **Callbacks:** JS full-signature delegates and implementations are owner-thread-only. Background void notifications queue up to 1,024 pending calls per delegate; a full or closing queue returns `E_FAIL`. Python `agile=True` applies to standalone `DynWinRTImplementation.create()`, not generated `.implement()` or the objects passed to callbacks.
- **Electron and SEA:** `withByteView()` fails closed under Electron's V8 sandbox (use `toBuffer()` for `IBuffer`). Unpack `.node` and `_native/**/*.dll` via `asarUnpack`. SEA requires the matching native addon on disk.
- **Python:** On 3.14t/3.15t, import `dynwinrt` and generated modules on the main thread first. `RoApartment` and `projected_lifetime_scope()` are thread-local. Embedded hosts must stop callbacks, drain in-flight work, and call `shutdown_python_callbacks()` before finalizing Python.
- **Experimental APIs:** Classic COM, Flat Win32, and WinUI hosting remain experimental. Flat Win32 is unsupported on 32-bit (`i686`).

Details: [Python runtime](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/runtime-reference.md), [JavaScript runtime](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/node/runtime-reference.md), [code generator](https://github.com/microsoft/dynwinrt/blob/main/tools/dynwinrt-codegen/README.md), [Classic COM guide](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/classic-com-usage.md), [Flat Win32 architecture](https://github.com/microsoft/dynwinrt/blob/main/docs/architecture/flat-win32-contracts.md), [troubleshooting guide](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/troubleshooting.md), and [README](https://github.com/microsoft/dynwinrt#readme).
