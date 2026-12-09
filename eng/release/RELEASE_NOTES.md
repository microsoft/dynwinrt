## Prerelease v0.1.0-preview.25

This preview adds CPython 3.15 and free-threaded 3.14t/3.15t support, zero-dependency fast Python packaging, high-level WinRT ergonomics (runtime-class auto-projection, `Object` auto-boxing, and Python sub-interface acceptance), complete WinRT delegate signatures, generalized composable subclassing, ABI-safe struct and scalar collection producers, zero-copy buffer views, Desktop/WinUI interop, Electron ASAR and bundler support, faster batch codegen, and core WinRT and Classic COM hardening. These changes are relative to preview.24.

## Packages and installation

- `@microsoft/dynwinrt` - JavaScript/TypeScript runtime.
- `@microsoft/dynwinrt-codegen` - JavaScript/TypeScript code generator.
- `dynwinrt` - Native Python runtime.
- `dynwinrt-codegen` - Standalone Python code generator.

- **Runtime platforms:** Windows x64 and ARM64.
- **JavaScript version:** Node.js 18 or later (x64 and ARM64).
- **Python version:** CPython 3.11–3.15 (including free-threaded 3.14t and 3.15t) for the runtime and generated bindings.
- **API availability:** Depends on the Windows version, installed SDK components, package identity, and hardware.
- **Package versions:** Use matching runtime and codegen versions for JavaScript/TypeScript; generated Python packages declare a compatible `dynwinrt>=0.1.0rc25,<0.2.0` runtime ABI range.
- **Upgrade cleanup:** Clean old generated bindings before using the new version.

Installation commands for this preview, once published:

```powershell
npm install @microsoft/dynwinrt@0.1.0-preview.25
npm install -D @microsoft/dynwinrt-codegen@0.1.0-preview.25
python -m pip install --pre "dynwinrt==0.1.0rc25" "dynwinrt-codegen==0.1.0rc25"
```

## Highlights

### Python 3.15, free-threaded 3.14t/3.15t, packaging, and deployment

- Add CPython 3.15 and free-threaded CPython 3.14t/3.15t (`gil_used = false`) wheels, `pyinstaller40` hooks for frozen apps, and registration-free component DLL bundling via `--native-dll-path` and `add_component_dll_directory()`. ([#259](https://github.com/microsoft/dynwinrt/pull/259))
- Decouple generated Python packages from exact runtime patch versions with a compatible `dynwinrt` ABI range and import-time contract validation, replace `setuptools` with a zero-dependency stdlib PEP 517/PEP 660 backend (`_dynwinrt_build.py`) plus `--emit-wheel`, and reduce generated package size. ([#260](https://github.com/microsoft/dynwinrt/pull/260))

### High-level WinRT ergonomics (JS/TS and Python)

- **JavaScript/TypeScript:** Add dynamic runtime-class auto-projection via `GetRuntimeClassName()` for `Object` and unsealed base-class returns (for example `XamlReader.load(xaml) as StackPanel` and `window.content as StackPanel`), unambiguous `WinRtAutoBoxable` inputs on `Object` positions (`button.content = 'Save'`), `.unbox()` on `DynWinRtValue` and generated `IPropertyValue`, high-level `WinRtObject` (`@deprecated DynWinRtObject`), variadic null-safe `releaseProjected()`, flattened `IVector`/`IMap` members on `IObservableVector`/`IObservableMap`, callback-friendly `on<Event>` overloads, and non-enumerable reverse name lookup on non-flag enums. ([#289](https://github.com/microsoft/dynwinrt/pull/289))
- **Python:** Flatten interface `required_interfaces` and transitive identity markers (eliminating `.as_interface(...)` for sub-interfaces such as `IRandomAccessStreamWithContentType` → `IRandomAccessStream`), add dynamic runtime-class auto-projection on `Object` and unsealed base-class returns, unambiguous `Object` auto-boxing, `.unbox()` on `DynWinRTValue` and generated `IPropertyValue` (plus projected wrapper support in `unbox_object()`), and full `IVector`/`IMap` stub inheritance with `.as_map()` on `IObservableVector`/`IObservableMap`. ([#290](https://github.com/microsoft/dynwinrt/pull/290))

### WinRT language ergonomics and runtime completeness

- Support complete WinRT delegate `Invoke` signatures (arbitrary parameters, structs, GUIDs, return values, explicit outputs, and pass/fill/receive arrays) across Rust, Node.js, and Python, and project supported delegates returned by forward WinRT APIs directly as callable views. ([#241](https://github.com/microsoft/dynwinrt/pull/241), [#253](https://github.com/microsoft/dynwinrt/pull/253))
- Generalize WinRT composable subclassing, protected constructors, and full-signature `[Overridable]` virtual methods with `super` base dispatch and deterministic disposal across Rust, Python, and JavaScript/TypeScript, preserving flat-class TypeScript subtyping across WinRT hierarchies. ([#265](https://github.com/microsoft/dynwinrt/pull/265), [#273](https://github.com/microsoft/dynwinrt/pull/273), [#285](https://github.com/microsoft/dynwinrt/pull/285))
- Implement ABI-safe WinRT collection producers (`IVector`, `IVectorView`, `IObservableVector`, `IMap`, `IMapView`) for validated POD structs, non-POD structs containing `HSTRING` or COM references, and top-level scalars (`f32`, `f64`, `GUID`, and x86 `i64`/`u64`) across x64, ARM64, and i686. ([#258](https://github.com/microsoft/dynwinrt/pull/258), closes [#161](https://github.com/microsoft/dynwinrt/issues/161))
- Add contiguous blittable array storage, zero-copy `IBuffer` and `IMemoryBuffer` views (`memoryview` and PEP 3118 `DynWinRTArray` buffers in Python; scoped `withByteView()` in JavaScript/TypeScript), scalar TypedArray and `Uint8Array` `IBuffer` inputs, and pure-struct namespace generation. ([#251](https://github.com/microsoft/dynwinrt/pull/251), [#266](https://github.com/microsoft/dynwinrt/pull/266), [#267](https://github.com/microsoft/dynwinrt/pull/267), [#268](https://github.com/microsoft/dynwinrt/pull/268), [#274](https://github.com/microsoft/dynwinrt/pull/274))
- Make WinRT apartment initialization and lifetime scopes optional by default via lazy implicit MTA, drain cancelled async operations before close and apartment teardown, and run JS async `GetResults` on the owning JS thread. ([#244](https://github.com/microsoft/dynwinrt/pull/244), [#250](https://github.com/microsoft/dynwinrt/pull/250), [#252](https://github.com/microsoft/dynwinrt/pull/252))
- Add JS/TS explicit `Object` boxing and unboxing (`toWinrtObject()`, `unboxObject()`, `objectValueView()`), nullable `.d.ts` declarations, structured `.hresult` errors, `[Symbol.dispose]()`, `AsyncLocalStorage` lifetime scopes, and JS runtime/codegen hardening. ([#263](https://github.com/microsoft/dynwinrt/pull/263), [#264](https://github.com/microsoft/dynwinrt/pull/264), [#267](https://github.com/microsoft/dynwinrt/pull/267), [#269](https://github.com/microsoft/dynwinrt/pull/269), [#279](https://github.com/microsoft/dynwinrt/pull/279))
- Release the Python GIL across synchronous WinRT calls, add tick-exact 100ns `WinRTDateTime`/`WinRTTimeSpan` sentinels, project `IPropertySet` mappings, `IntFlag(boundary=KEEP)`, struct `__match_args__`/`__replace__`, and PEP 702 `@deprecated`, and harden Pyright/`mypy 2.4.1` typing and free-threaded container concurrency. ([#249](https://github.com/microsoft/dynwinrt/pull/249), [#268](https://github.com/microsoft/dynwinrt/pull/268), [#281](https://github.com/microsoft/dynwinrt/pull/281))

### Desktop and WinUI interop, Electron ASAR, and bundler support

- Add `IInitializeWithWindow`, `Microsoft.UI.Interop` handle/ID conversions (`WindowId`, `DisplayId`, `IconId`), full `MddBootstrapInitialize2` options with the Win32 `PACKAGE_VERSION` ABI fix, and refcounted `shutdown()` / scoped bootstrap contexts across Rust, Python, and JavaScript/TypeScript. ([#272](https://github.com/microsoft/dynwinrt/pull/272))
- Share generated JS WinRT implementation helpers through `lifetime.js`, add JS `--native-dll-path` and `addComponentDllDirectory()`, and improve Electron `.asar.unpacked` resolution and static-getter CommonJS barrels for bundlers. ([#275](https://github.com/microsoft/dynwinrt/pull/275), closes [#182](https://github.com/microsoft/dynwinrt/issues/182))

### Codegen speed and batch CLI

- Speed up `dynwinrt-codegen` by 9×–25× on large WinUI workloads via shared metadata sessions, `O(1)` XML doc lookup, and deterministic parallel generation for JS/TS and Python. ([#276](https://github.com/microsoft/dynwinrt/pull/276))
- Replace full-tree incremental copies with an `O(Changed)` delta/overlay `OutputTransaction` and add single-invocation multi-target batch generation via repeatable `--namespace` and JSON `--spec` manifests. ([#284](https://github.com/microsoft/dynwinrt/pull/284))

### Core WinRT and Classic COM hardening

- Replace production stdout/stderr print macros with centralized infallible stderr diagnostics across the Rust, Node.js, and Python runtimes and harden WinRT/N-API FFI callback panic and teardown guards to prevent `0xc0000409` fastfail crashes in GUI hosts when `stderr` is a broken pipe or closed/invalidated OS handle (`EBADF` / `ERROR_BROKEN_PIPE` / `ERROR_INVALID_HANDLE`).
- Fix x86 `Application.OnLaunched` ABI stack handling, enforce apartment affinity on non-agile weak references, eliminate nested-struct `SRWLOCK` deadlocks, and implement `IPropertyValue` on `DynamicReference` in core Rust WinRT. ([#278](https://github.com/microsoft/dynwinrt/pull/278))
- Harden Classic COM core and JS N-API runtime with configurable `CLSCTX` activation, `IErrorInfo` capture, RAII `ComApartment` / `enterComApartment()` leases, structured `.hresult` errors, `[Symbol.dispose]()`, stricter input validation, and unref'd sink cleanup TSFNs. ([#262](https://github.com/microsoft/dynwinrt/pull/262), [#282](https://github.com/microsoft/dynwinrt/pull/282))
- Decouple language-neutral Classic COM IR, deduplicate generated JS helpers (`com/_com_runtime.js`) and canonical POD modules, add `ShellLink` coclass support, and switch safe `com/index.js` barrels to static `require()` thunks for bundlers. ([#280](https://github.com/microsoft/dynwinrt/pull/280))

## Upgrade notes

Upgrade runtime and codegen together, then regenerate and reinstall all bindings.

- **Python runtime ABI and packaging:** Generated Python packages now declare a compatible `dynwinrt>=0.1.0rc25,<0.2.0` floor with import-time ABI contract validation and use `_dynwinrt_build.py` instead of `setuptools`; XML docstrings move to `.pyi` stubs by default (pass `--no-pyi` for runtime `.py` docstrings). Out-of-range `DateTime` unboxing now returns `WinRTDateTime` (`out_of_range=True`) instead of raising `OverflowError`, and regenerated Python composable overrides (`measure_override`/`arrange_override`) use `Size` structs instead of tuples.
- **Forward delegate returns:** Supported delegates returned by forward WinRT APIs now project directly as callable views in both Python and JS/TS instead of raw handles; invoke them directly and release via `release_projected()` / `releaseProjected()` or a lifetime scope.
- **Object auto-boxing and runtime-class auto-projection:** Unambiguous `Object` inputs now auto-box directly (`WinRtAutoBoxable` in JS/TS; `str`, `bool`, `UUID`, `WinGUID`, timezone-aware `datetime`, `timedelta`, `bytes`/`bytearray`/`memoryview`, and `dynwinrt.values` tags/typed arrays/geometry in Python), while bare numbers (`number`/`bigint` in JS/TS; `int`/`float` in Python) still require explicit `PropertyType` or `dynwinrt.values` tags. `Object` and unsealed base-class returns auto-project to concrete generated runtime classes by default (leaving boxed `IPropertyValue` payloads and ungenerated classes raw); pass the deprecated `--raw-object-returns` flag when migrating legacy code that calls `.release()` directly on raw `Object` returns or depends on pre-W6 base-class `instanceof`, or switch to `releaseProjected(...)` / `Type.from(...)` / `isinstance(...)`. When pruning generated JS bindings before bundling (such as with `esbuild`), prune deleted modules from `_runtime_classes.js` alongside `index.js`.
- **JS/TS composable structural typing:** Explicitly annotating `const x: ComposableClass = new ComposableClass()` types `x` as the structural public view without composable-only `.dispose()` or `[Symbol.dispose]()`; use inferred `const x = new ComposableClass()` or `ComposableClass.Composable` for `.dispose()` / `using`, or `releaseProjected(x)` for structurally typed views.
- **JS/TS strict contracts and lifecycle:** Nullable SDK/`Try*` returns include `| null`, `roInitialize()` throws on incompatible apartment modes (`RPC_E_CHANGED_MODE`), synchronous void delegates reject `async`/generator callbacks, and `ProjectedLifetimeScope.dispose()` fails closed while cancelled async work is still draining (use `await scope.disposeAsync()`).
- **Classic COM manifest v6:** The Classic COM generation manifest increased from version 5 to version 6 (adding `com/_com_runtime.js` and canonical POD modules); delete existing manifest-v5 output directories and regenerate cleanly.
- **Classic COM runtime hooks and strict validation:** `DynCom.createTestHwnd()` is gated behind the `test-hooks` Cargo feature and absent from production `@microsoft/dynwinrt/com/unsafe` builds (use Win32 `CreateWindowExW`/`DestroyWindow` instead). Classic COM apartment-mode, numeric (`char16`, `f32`, slot/struct fields), embedded `\0` string-pointer, `SharedArrayBuffer`/detached-buffer, and `async`/generator sink-callback validation now throws immediately instead of coercing, and COM sink exceptions propagate failing HRESULTs and diagnostics (`takeError()` / `takeSinkError()`) instead of calling `napi_fatal_exception`.

## Known boundaries

- **Bootstrap and WinUI interop:** Bundled DLLs do not install Windows App Runtime; apps using Bootstrap must handle Runtime deployment, release active WinAppSDK objects before `shutdown()`, and meet SDK redistribution requirements. `Microsoft.UI.Interop` handle/ID helpers require `Microsoft.Internal.FrameworkUdk.dll` via Bootstrap or package identity.
- **Async notifications:** `AsyncEventScope` requires a running asyncio loop on its owning thread; it does not provide cross-thread marshalling, WinUI pump integration, or synchronous-return/deferral support.
- **Composable overrides and zero-copy views:** Composable `[Overridable]` callbacks and JS full-signature delegates are synchronous and owner-thread-only, and JS composable overrides require explicit disposal (`dispose()` / `using`). JS `withByteView()` requires external `ArrayBuffer` support and fails closed under Electron's V8 sandbox (`napi_no_external_buffers_allowed`; use `toBuffer()` for `IBuffer`), and packaged Electron apps must unpack `.node` and `_native/**/*.dll` via `asarUnpack`.
- **Free-threaded Python:** On CPython 3.14t/3.15t, import `dynwinrt` and generated modules on the main thread before spawning worker threads; explicit `RoApartment` and `projected_lifetime_scope()` remain thread-local.
- **Experimental APIs:** Classic COM, flat Win32, and WinUI hosting remain experimental; Python targets WinRT only, and live WinUI / native ARM64 WinUI validation remains limited.
- **Collection producers:** Validated scalars, POD structs, and `HSTRING`/COM-bearing structs are supported across x64, ARM64, and i686; empty structs, arrays/open generics, and zero-IID interface fields remain rejected. See the [Python](https://github.com/microsoft/dynwinrt/blob/main/bindings/py/README.md#creating-winrt-collections) and [JavaScript](https://github.com/microsoft/dynwinrt/blob/main/bindings/js/README.md#creating-winrt-collections) support tables.
- **Windows paths:** Keep generated-project and environment paths short; [Windows path-length limits](https://github.com/microsoft/dynwinrt/blob/main/tools/dynwinrt-codegen/python/README.md#windows-path-length) still apply.
- **Embedded hosts:** Stop new callbacks, drain in-flight work, then call `shutdown_python_callbacks()` before finalizing Python.

Details: [Python runtime guide](https://github.com/microsoft/dynwinrt/blob/main/bindings/py/README.md), [JavaScript runtime guide](https://github.com/microsoft/dynwinrt/blob/main/bindings/js/README.md), [code generator guide](https://github.com/microsoft/dynwinrt/blob/main/tools/dynwinrt-codegen/README.md), [Classic COM usage guide](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/classic-com-usage.md), and [project README](https://github.com/microsoft/dynwinrt#readme).
