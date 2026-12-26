## Prerelease v0.1.0-preview.27

This preview adds desktop Win32 notifications, screenshots, and COM factories, expands Classic COM Automation, fixes Node.js exit crashes when mixing COM and WinRT, speeds up Python WinRT calls, and adds metadata discovery and JSON reports to codegen. These changes are relative to preview.26.

## Packages and installation

- `@microsoft/dynwinrt` / `@microsoft/dynwinrt-codegen` — JavaScript/TypeScript runtime and code generator.
- `dynwinrt` / `dynwinrt-codegen` — Native Python runtime and standalone code generator.

- **Platforms:** Windows x64 and ARM64 (API availability varies by Windows version, SDK, package identity, and hardware).
- **Runtimes:** Node.js 18+ (x64/ARM64); CPython 3.11–3.15 (including 3.14t and 3.15t).
- **Compatibility:** Match JS runtime and codegen versions; generated Python packages require `dynwinrt>=0.1.0rc27,<0.2.0`.

```powershell
npm install @microsoft/dynwinrt@0.1.0-preview.27
npm install -D @microsoft/dynwinrt-codegen@0.1.0-preview.27
python -m pip install --pre "dynwinrt==0.1.0rc27" "dynwinrt-codegen==0.1.0rc27"
```

## Highlights

### Flat Win32 (JS/TS and Python)

- Receive desktop notifications and global hotkeys through `DynWin32MessageWindow`, a hidden window with its own message pump and bounded queue. Add managed tray icons, owned popup menus, and matching JS and Python tray samples. ([#387](https://github.com/microsoft/dynwinrt/pull/387), [#389](https://github.com/microsoft/dynwinrt/pull/389), [#393](https://github.com/microsoft/dynwinrt/pull/393), [#392](https://github.com/microsoft/dynwinrt/pull/392), [#394](https://github.com/microsoft/dynwinrt/pull/394))
- Enumerate processes with owned Toolhelp snapshots and await `ConnectNamedPipe` and `ReadDirectoryChangesW` through IOCP. Collect bounded snapshots from `EnumWindows`, `EnumChildWindows`, `EnumThreadWindows`, and `EnumDisplayMonitors` without supplying callbacks. ([#388](https://github.com/microsoft/dynwinrt/pull/388), [#396](https://github.com/microsoft/dynwinrt/pull/396))
- Draw offscreen with GDI+ graphics contexts that retain their parent image. Capture screenshots with scoped `selectBitmap` and `readBitmapBgra`, and export PNGs with GDI+. ([#390](https://github.com/microsoft/dynwinrt/pull/390), [#398](https://github.com/microsoft/dynwinrt/pull/398))
- Return owned Classic COM references from fixed-IID factories for streams, bind contexts, monikers, Shell items, Direct2D, DirectWrite, and Media Foundation. ([#397](https://github.com/microsoft/dynwinrt/pull/397), [#405](https://github.com/microsoft/dynwinrt/pull/405))
- Read, replace, and clear Unicode clipboard text and use Windows DPAPI (`protectData` / `unprotectData`) without codegen. Add synchronous owner-thread callbacks to the unsafe Win32 APIs. ([#395](https://github.com/microsoft/dynwinrt/pull/395), [#415](https://github.com/microsoft/dynwinrt/pull/415), [#419](https://github.com/microsoft/dynwinrt/pull/419))
- Deduplicate generated call plans, reducing raw `Apis.js` (−31.1%) and `apis.py` (−35.0%) size across the 182 namespaces measured in [#400](https://github.com/microsoft/dynwinrt/pull/400). The current [deterministic `win32-census`](https://github.com/microsoft/dynwinrt/blob/main/docs/architecture/flat-win32-contracts.md) covers `9,521 / 18,321` exports (`51.97%` across 183 namespaces) with Win32 metadata `71.0.14-preview`.

### Classic COM (JS/TS and Python)

- Select `clsctx` when activating generated JS coclasses, access the running object table with `getRunningObjectTable`, and bind monikers with `coGetObject`. Add JS `COM_APARTMENT_STA` / `COM_APARTMENT_MTA` constants and document apartment modes and cleanup. ([#403](https://github.com/microsoft/dynwinrt/pull/403), [#427](https://github.com/microsoft/dynwinrt/pull/427))
- Call Automation members by name and access indexed properties with `DynComDispatch`. Add `VT_DATE`, `VT_CY`, `VT_DECIMAL`, `VT_ERROR`, and `missing()`, and validate ownership of `[out] VARIANT*` results. ([#406](https://github.com/microsoft/dynwinrt/pull/406), [#408](https://github.com/microsoft/dynwinrt/pull/408))
- Support owned `TYMED_FILE` and `TYMED_ISTREAM` media in `STGMEDIUM` and expand typed `PROPVARIANT` vector readers. ([#409](https://github.com/microsoft/dynwinrt/pull/409))
- Share projection helpers through `@microsoft/dynwinrt/com-support/v1` and `dynwinrt.com._projection_v1`. Add live UI Automation and WMI tests and six standalone [JS](https://github.com/microsoft/dynwinrt/tree/main/samples/js/com) and [Python](https://github.com/microsoft/dynwinrt/tree/main/samples/python/com) samples covering desktop inspection, system information, and Shell shortcuts. ([#399](https://github.com/microsoft/dynwinrt/pull/399), [#407](https://github.com/microsoft/dynwinrt/pull/407))

### WinRT reliability, desktop interop, and performance

- Preserve WinRT call errors through output cleanup, make teardown safe under reentrancy, and prevent Node.js exit crashes (`0xC0000005`) after WinRT calls inside Classic COM apartments. ([#411](https://github.com/microsoft/dynwinrt/pull/411), [#429](https://github.com/microsoft/dynwinrt/pull/429))
- Add desktop HRESULT hints, opt-in WinAppSDK Bootstrap DLL discovery, and `inspectError` / `inspect_error` for structured WinRT, Classic COM, and Win32 errors. ([#412](https://github.com/microsoft/dynwinrt/pull/412), [#420](https://github.com/microsoft/dynwinrt/pull/420))
- Bridge desktop `I*Interop` APIs for capture, sharing, media controls, and window handles. Obtain an independently owned native value with `unwrapNativeValue` / `unwrap_native_value`. ([#414](https://github.com/microsoft/dynwinrt/pull/414))
- Load the native addon beside a Node.js single executable (SEA), keep the native loader out of `winrt-support-v1.cjs` bundles when only `@microsoft/dynwinrt` is external, and strip Rust raw-string delimiters from generated declaration JSDoc. ([#416](https://github.com/microsoft/dynwinrt/pull/416), [#426](https://github.com/microsoft/dynwinrt/pull/426), [#427](https://github.com/microsoft/dynwinrt/pull/427))
- Accept plain JS arguments in low-level WinRT and Win32 invoke calls and projected wrappers in `withByteView()`. Allow opt-in agile Python WinRT implementations and verify Node delegate queue backpressure and recovery. ([#418](https://github.com/microsoft/dynwinrt/pull/418), [#427](https://github.com/microsoft/dynwinrt/pull/427), [#417](https://github.com/microsoft/dynwinrt/pull/417))
- Speed up Python `release_projected()` and wrapper tracking in Rust. Fuse factory lookup and dispatch for generated statics and non-composable constructors with `DynWinRTFactoryMethodHandle`. ([#424](https://github.com/microsoft/dynwinrt/pull/424), [#425](https://github.com/microsoft/dynwinrt/pull/425))

### Codegen discovery, JSON receipts, docs, and benchmarks

- Discover metadata with `search` and `inspect`, generate from multiple WinMD files with `--spec` or repeat `--target`, and automate generation with `capabilities --json` and `generate --json` / `--manifest`. The npm CLI forwards capability flags and reports its package version. ([#413](https://github.com/microsoft/dynwinrt/pull/413), [#420](https://github.com/microsoft/dynwinrt/pull/420), [#426](https://github.com/microsoft/dynwinrt/pull/426))
- Simplify the README `Uri` Quick Start and separate runtime and codegen benchmarks, including [same-host PyWinRT v3 and v4 comparisons](https://github.com/microsoft/dynwinrt/blob/main/docs/benchmarks/BENCHMARK_ANALYSIS.md). ([#402](https://github.com/microsoft/dynwinrt/pull/402), [#422](https://github.com/microsoft/dynwinrt/pull/422))

## Upgrade notes

Upgrade runtime and codegen together, delete existing generated directories, and regenerate cleanly.

- **Matching runtime:** Regenerated standard Classic COM packages need `@microsoft/dynwinrt/com-support/v1` or `dynwinrt.com._projection_v1`. Custom JS `--import-name` packages keep inline helpers. Older Flat Win32 runtimes reject the v4 `retain-parent` effect and the v3 `owned-com` tag.
- **JS runtime-only upgrades:** Existing WinRT `Uri` bindings from `preview.19` through `preview.26` work without regeneration. Regenerate `preview.18` and earlier output (including `preview.17`): `runtimeClass` now expects a type rather than a bare IID. Custom `dist/` copy scripts must include the `.mjs` support files for ESM.
- **JS apartments:** Explicit COM and WinRT leases on a thread now share one WinRT lifetime. The last exit clears cached factories and invalidates remaining apartment-owned WinRT handles, even after re-entry. Release Classic COM objects yourself, finish callbacks and byte views, and await pending deliveries before leaving. Pair `initializeCom()` with `coUninitialize()` and `roInitialize()` with `roUninitialize()`; implicit MTA calls are unaffected.
- **Menus and bitmaps:** `DestroyMenu` consumes a managed `HMENU`; `CreateWindowExA/W` and `SetMenu` accept only raw menu handles or null. `GdipCreateBitmapFromHBITMAP` requires a managed, never-selected bitmap and a null palette. Copy captured pixels to a fresh bitmap first.
- **COM outputs:** Optional `InvokeEx.pvarRes` no longer passes safe `[out] VARIANT*` validation, removing `IDispatchEx`, `IIE70DispatchEx`, and `IIE80DispatchEx` from complete safe generation (`5,718 / 7,929` interfaces, `72.12%`). Final release of an owned `TYMED_FILE` deletes the file; transfer only disposable files you own.
- **Rust queries:** `WinRTValue::query_interface` now accepts `ComQuerySource`. Pass `&ComObject` directly to preserve subsystem retention, or specify `x.cast::<IUnknown>()` when Rust can no longer infer the cast target.
- **Python dispatch:** `release_projected()` is now a PyO3 built-in. Existing bindings work on the new wheel; new WinRT bindings can fall back to an explicit factory on compatible v1 wheels without `bind_factory`. This does not relax the generated package dependency floor.
- **PowerShell wheel install:** Expand wildcards explicitly: `python -m pip install (Get-ChildItem .\generated\dist\*.whl).FullName`.

## Known boundaries

- **Bootstrap and WinUI:** Bootstrap DLL discovery is opt-in, not part of initialization. Deploy the Windows App Runtime, release WinAppSDK objects before `shutdown()`, and meet redistribution terms. `Microsoft.UI.Interop` requires `Microsoft.Internal.FrameworkUdk.dll` via Bootstrap or package identity.
- **Callbacks:** JS full-signature delegates and implementations are owner-thread-only. Background void notifications queue up to 1,024 pending calls per delegate; a full or closing queue returns `E_FAIL`. Python `agile=True` applies to standalone `DynWinRTImplementation.create()`, not generated `.implement()` or the objects passed to callbacks.
- **Electron and SEA:** `withByteView()` fails closed under Electron's V8 sandbox (use `toBuffer()` for `IBuffer`). Unpack `.node` and `_native/**/*.dll` via `asarUnpack`. SEA requires the matching native addon on disk.
- **Python:** On 3.14t/3.15t, import `dynwinrt` and generated modules on the main thread first. `RoApartment` and `projected_lifetime_scope()` are thread-local. Embedded hosts must stop callbacks, drain in-flight work, and call `shutdown_python_callbacks()` before finalizing Python.
- **Experimental APIs:** Classic COM, Flat Win32, and WinUI hosting remain experimental. Flat Win32 is unsupported on 32-bit (`i686`); census figures measure generation, not live API availability.

Details: [Python runtime](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/runtime-reference.md), [JavaScript runtime](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/node/runtime-reference.md), [code generator](https://github.com/microsoft/dynwinrt/blob/main/tools/dynwinrt-codegen/README.md), [Classic COM guide](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/classic-com-usage.md), [Flat Win32 architecture](https://github.com/microsoft/dynwinrt/blob/main/docs/architecture/flat-win32-contracts.md), [troubleshooting guide](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/troubleshooting.md), and [README](https://github.com/microsoft/dynwinrt#readme).
