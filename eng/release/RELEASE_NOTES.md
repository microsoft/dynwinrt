## Prerelease v0.1.0-preview.26

This preview adds Python Classic COM and Flat Win32 support, unifies COM and Win32 ergonomics across JS/TS and Python, and delivers runtime-backed WinRT shims, tree-shakable JS ESM, performance optimizations, WinRT lifetime and correctness fixes, updated desktop samples, and a troubleshooting guide. These changes are relative to preview.25.

## Packages and installation

- `@microsoft/dynwinrt` / `@microsoft/dynwinrt-codegen` — JavaScript/TypeScript runtime and code generator.
- `dynwinrt` / `dynwinrt-codegen` — Native Python runtime and standalone code generator.

- **Platforms:** Windows x64 and ARM64 (API availability varies by Windows version, SDK, package identity, and hardware).
- **Runtimes:** Node.js 18+ (x64/ARM64); CPython 3.11–3.15 (including 3.14t and 3.15t).
- **Compatibility:** Match JS runtime and codegen versions; generated Python packages require `dynwinrt>=0.1.0rc26,<0.2.0`.

```powershell
npm install @microsoft/dynwinrt@0.1.0-preview.26
npm install -D @microsoft/dynwinrt-codegen@0.1.0-preview.26
python -m pip install --pre "dynwinrt==0.1.0rc26" "dynwinrt-codegen==0.1.0rc26"
```

## Highlights

### Classic COM (JS/TS and Python)

- Add full Python Classic COM support (`dynwinrt.com`, `.abi`, `.unsafe`) with `ComApartment`, structs/unions, owned handles, counted buffers, `VARIANT`/`SAFEARRAY`/`PROPVARIANT`, COM sinks, `asyncio` audio activation, safe and `*Unsafe` v2 `--lang py` codegen, `--emit-wheel` wheels, and `com-census`. ([#296](https://github.com/microsoft/dynwinrt/pull/296), [#298](https://github.com/microsoft/dynwinrt/pull/298), [#301](https://github.com/microsoft/dynwinrt/pull/301), [#302](https://github.com/microsoft/dynwinrt/pull/302), [#304](https://github.com/microsoft/dynwinrt/pull/304), [#305](https://github.com/microsoft/dynwinrt/pull/305), [#306](https://github.com/microsoft/dynwinrt/pull/306), [#312](https://github.com/microsoft/dynwinrt/pull/312), [#334](https://github.com/microsoft/dynwinrt/pull/334))
- Unify JS/TS and Python Classic COM ergonomics: shared Rust raw COM core, JS `@microsoft/dynwinrt/com/abi` split with `using` disposal, typed POD wrappers (`RECT`, `BIND_OPTS`, `RECTArray`) with live sub-views and read-only `cbStruct`, branded Win32 handles, and `*Unsafe` v2 companions on x64/ARM64. ([#334](https://github.com/microsoft/dynwinrt/pull/334))

### Flat Win32 (JS/TS and Python)

- Add full Python Flat Win32 support (`dynwinrt.win32`, `.abi`, `.unsafe`) with an `asyncio` IOCP bridge, `--lang py` codegen, and `--emit-wheel` packaging, achieving JS/TS parity (`9,473 / 18,321` deterministic `win32-census`, `51.71%` across 182 namespaces) on x64/ARM64. ([#337](https://github.com/microsoft/dynwinrt/pull/337), [#340](https://github.com/microsoft/dynwinrt/pull/340), [#344](https://github.com/microsoft/dynwinrt/pull/344), [#345](https://github.com/microsoft/dynwinrt/pull/345), [#346](https://github.com/microsoft/dynwinrt/pull/346))
- Introduce JS `@microsoft/dynwinrt/win32/abi` with `using` disposal, deduplicated layouts, 71,626 `Apis` constants, 522 typed POD wrappers with live sub-views and inline UTF-16/ANSI text accessors, and branded handles/resources. ([#335](https://github.com/microsoft/dynwinrt/pull/335), [#336](https://github.com/microsoft/dynwinrt/pull/336), [#338](https://github.com/microsoft/dynwinrt/pull/338), [#339](https://github.com/microsoft/dynwinrt/pull/339), [#342](https://github.com/microsoft/dynwinrt/pull/342), [#346](https://github.com/microsoft/dynwinrt/pull/346))
- Expand desktop Win32 support with 9 lazy Win32 and 15 lazy GDI+ cleanups (with audited GDI+ contracts and subsystem retention), sentinel handles, generalized IOCP I/O, struct builders (`STARTUPINFO`, DPAPI `CRYPT_INTEGER_BLOB`, `SHELLEXECUTEINFO`), and `FreeWith` string outputs (`SHGetKnownFolderPath`). ([#341](https://github.com/microsoft/dynwinrt/pull/341), [#343](https://github.com/microsoft/dynwinrt/pull/343), [#346](https://github.com/microsoft/dynwinrt/pull/346))

### Runtime-backed WinRT shims and codegen slimming

- Add `@microsoft/dynwinrt/winrt-support/v1` (addon-free on import) and package-local `lifetime.js` shims, shrinking `Uri` `lifetime.js` from ~42.4 KB CJS in `preview.25` to ~2.7 KB CJS / ~1.1 KB ESM (native ESM is new in `preview.26`) with isolated per-package scopes. ([#372](https://github.com/microsoft/dynwinrt/pull/372), [#376](https://github.com/microsoft/dynwinrt/pull/376))
- Add package-bound `dynwinrt._projection_v1`, shrinking Python `Uri` `_runtime.py` from ~38.2 KB in `preview.25` to ~4.0 KB (69 lines) with per-package wrapper identities and class tables. ([#374](https://github.com/microsoft/dynwinrt/pull/374), [#377](https://github.com/microsoft/dynwinrt/pull/377))
- Slim generated JS modules with one package-local `lifetime` binding per CommonJS module and shared temporary ownership helpers. ([#370](https://github.com/microsoft/dynwinrt/pull/370), [#379](https://github.com/microsoft/dynwinrt/pull/379))

### Performance optimizations, JS ESM, and bundling

- Optimize Rust, Node.js, Python, and codegen via lazy cached handles, direct fast paths, a direct UTF-16 `HSTRING` bridge, `QueryInterface` elision, cached generic IIDs, lazy Python `asyncio` imports (~1.65×–1.71× faster cold startup), parallel COM codegen (`com-census` 3.4× faster), and smaller generated JS (`windows_ui_xaml_js` `.js` −37.9%); see the [December 2026 benchmark snapshot](https://github.com/microsoft/dynwinrt/blob/main/docs/benchmarks/BENCHMARK_ANALYSIS.md). ([`d289dfa1`](https://github.com/microsoft/dynwinrt/commit/d289dfa118d50ebe128659347f6883df1259613c), [`9b223380`](https://github.com/microsoft/dynwinrt/commit/9b2233806c58e1212fa3f3a02b625a07e2ed3bc3))
- Add opt-in tree-shakable JS ESM (`--module-format esm`), on-demand `--runtime-classes`, `./runtime` with tree-scoped lifetime scopes (`createChildScope()`), and additive `.d.ts` `WritableProps` interfaces. ([#297](https://github.com/microsoft/dynwinrt/pull/297), [#299](https://github.com/microsoft/dynwinrt/pull/299), [#300](https://github.com/microsoft/dynwinrt/pull/300))

### WinRT correctness, lifetime, teardown, UTF-16, and FillArray fixes

- Fix core array/`FillArray`/`ReceiveArray` panics, `IReference<T>` padding UB and `get_Value`/`QueryInterface` error propagation, canonical `IReference<T>` equality, built-in generic PIID arities, direct `IMapView` construction, and WinRT collection COM ABI and key-equality hardening. ([#349](https://github.com/microsoft/dynwinrt/pull/349), [#355](https://github.com/microsoft/dynwinrt/pull/355), [#359](https://github.com/microsoft/dynwinrt/pull/359))
- Preserve lossless UTF-16 `HSTRING`s across core `PropertyValue`/arrays, JS UTF-16 conversions (plus ECMA-262 `.at()`), and Python string collections/iterators, string map keys, and view-to-view `ObjectValueView` `update()` native-box copies (`object_value_view()` unboxing still decodes lone surrogates to `U+FFFD`); separate Python `IIterable`/`IVector`/`IVectorView` semantics and snapshot aliased `update()` sources. ([#356](https://github.com/microsoft/dynwinrt/pull/356), [#358](https://github.com/microsoft/dynwinrt/pull/358), [#365](https://github.com/microsoft/dynwinrt/pull/365), [#371](https://github.com/microsoft/dynwinrt/pull/371))
- Fix Python `DynWinRTImplementation` apartment init, tick-exact 100ns `WinRTTimeSpan`/`WinRTDateTime` subclass and chained arithmetic, `U8[]` `memoryview` overload guards, lone-surrogate boxing errors, concurrent `asyncio` imports, and async `wait_terminal`/cancellation/scope-close/affinity races. ([#354](https://github.com/microsoft/dynwinrt/pull/354), [#357](https://github.com/microsoft/dynwinrt/pull/357), [#361](https://github.com/microsoft/dynwinrt/pull/361), [#362](https://github.com/microsoft/dynwinrt/pull/362), [#366](https://github.com/microsoft/dynwinrt/pull/366))
- Tighten JS WinRT scope, disposal, and iterator ownership: release temporary call/collection/`IReference`/Win32 pre-start cancel handles, reject released `DynWinRtValue` inputs, track raw owned `Object` returns (struct fields, `--raw-object-returns`, and `InspectableArray` children from generated `IPropertyValue.unbox()` and `objectValueView`) in the active scope and direct `on*`/`once*` callback arguments in the subscription's scope, close and release `IClosable` on `[Symbol.dispose]()`, acquire `IIterable[Symbol.iterator]()` eagerly with early-`return()` cleanup, and roll back unpublished `IIterator.next()` items if `moveNext()` throws. ([#360](https://github.com/microsoft/dynwinrt/pull/360), [#368](https://github.com/microsoft/dynwinrt/pull/368), [#369](https://github.com/microsoft/dynwinrt/pull/369), [#383](https://github.com/microsoft/dynwinrt/pull/383))
- Prevent Node.js and `worker_threads` exit crashes (`0xC0000005`) by borrowing per-thread activation factories, cleaning up reverse-callback arrays/outputs, and weakly tracking and draining remaining JS WinRT owners (disconnecting `DynWinRtImplementation`, `DynWinRtCompositionOwner`, and `DynWinRtElementFactory` callbacks, then releasing payloads in LIFO order) before the final `RoUninitialize()`. ([#367](https://github.com/microsoft/dynwinrt/pull/367), [#373](https://github.com/microsoft/dynwinrt/pull/373), [#375](https://github.com/microsoft/dynwinrt/pull/375), [#384](https://github.com/microsoft/dynwinrt/pull/384))
- Preserve WinMD parameter order in JS/Python forward signatures, distinguish uncounted `FillArray` outputs (`withoutFillCount()` / `without_fill_count()`), and release initialized hidden-tail elements of shortened `FillArray` buffers. ([#378](https://github.com/microsoft/dynwinrt/pull/378))

### Metadata validation, samples, and troubleshooting

- Fail closed with clean CLI errors on malformed WinMD `#Blob`, `GuidAttribute`, `DefaultAttribute`, `InterfaceImpl`, and `TypeSpec` metadata. ([#350](https://github.com/microsoft/dynwinrt/pull/350))
- Modernize JS Flat Win32 samples (DPAPI, piped stdout, `FreeWith` known folders), add a stock-Windows Python Flat Win32 + Classic COM sample, and publish the [troubleshooting guide](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/troubleshooting.md). ([#348](https://github.com/microsoft/dynwinrt/pull/348))

## Upgrade notes

Upgrade runtime and codegen together, delete existing generated directories, and regenerate cleanly (appending to `preview.25` output checks available declarations against `--import-name` but leaves stale modules without newer teardown fixes).

- **Matching runtime for WinRT shims:** Standard JS bindings require `@microsoft/dynwinrt` with `@microsoft/dynwinrt/winrt-support/v1` (custom `--import-name` keeps embedded helpers); Python packages require `dynwinrt>=0.1.0rc26,<0.2.0` (`dynwinrt._projection_v1`, `projection-support-v1`, and `uncounted-fill` when needed).
- **JS `IClosable` disposal and explicit WinRT apartments:** `[Symbol.dispose]()` now closes and releases `this._obj` (`.close()` stays close-only; during `withByteView()`, disposal throws `ERR_WINRT_MEMORY_BUFFER_IN_USE` without releasing the handle so it can be retried afterward). Leaving the final explicit `enterRoApartment()`/`roInitialize()` lease drains and invalidates remaining apartment-owned WinRT handles on that thread (even if re-entered later) and fails closed during synchronous WinRT callbacks, native calls/borrows, byte views, or pending `toPromise()`/`waitTerminal()`/`invokeScheduled()` deliveries (implicit MTA and Classic COM leases are unaffected).
- **Manifest and schema bumps:** Version gates bumped for Classic COM JS v8 / Py v2, `*Unsafe` schema v14, Flat Win32 JS v4 / Py v1, and Win32 policy v2.
- **JS `*Unsafe` v2 companions:** Replaces `preview.25` wrapper classes (such as `UnsafePointee`, `UnsafePointerOutput`) with direct `DynComRawMemory`/`DynComRawPointer` inputs, required trailing options, and imports from `@microsoft/dynwinrt/com/unsafe` (`/com/unsafe/raw` stays an alias); see the [migration cheat sheet](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/classic-com-usage.md#js-unsafe-v1--v2-migration-cheat-sheet).
- **Typed POD factories and `pointerAddress`:** COM and Win32 `create*` POD factories return typed wrappers (`.nativeStruct`/`.native_struct`; read-only `cbStruct`), pointer-bearing non-builder Win32 factories (like `createQOS()`) omit raw `bytes`, and `DynWin32Unsafe.pointerAddress()` / `pointer_address()` reject by-value aggregates.
- **Stricter WinRT input and surrogate validation:** Released `DynWinRtValue` inputs now throw in JS before dispatch (use `null` where supported or a live `DynWinRtValue.nullValue()`). In Python, boxing a `str` with lone UTF-16 surrogates in `to_winrt_object()` or writing via `object_value_view()` raises `UnicodeEncodeError` (typed string accessors, keys, and view-to-view `update()` preserve them; `object_value_view()` unboxing decodes them to `U+FFFD`).
- **Rust `unsafe dynwinrt::map::create_map` and WinMD validation:** `unsafe dynwinrt::map::create_map` now uses strict raw-pointer identity (migrate direct Rust callers needing `IUnknown`/boxed-string equality to `create_map_from_values`; JS/Python unaffected), and malformed WinMD metadata fails closed with CLI errors.
- **PowerShell wheel install:** Expand wildcards explicitly: `python -m pip install (Get-ChildItem .\generated\dist\*.whl).FullName`.

## Known boundaries

- **Bootstrap and WinUI:** Apps must deploy Windows App Runtime, release WinAppSDK objects before `shutdown()`, and meet redistribution terms; `Microsoft.UI.Interop` requires `Microsoft.Internal.FrameworkUdk.dll` via Bootstrap or package identity.
- **Async notifications:** `AsyncEventScope` requires a running asyncio loop on its owning thread (no cross-thread marshalling, WinUI pump integration, or synchronous-return/deferral support).
- **Overrides, byte views, and Electron:** Composable `[Overridable]` callbacks and JS full-signature delegates are synchronous and owner-thread-only (JS overrides need explicit disposal). JS `withByteView()` fails closed under Electron's V8 sandbox (use `toBuffer()` for `IBuffer`), and packaged Electron apps must unpack `.node` and `_native/**/*.dll` via `asarUnpack`.
- **Free-threaded Python:** On 3.14t/3.15t, import `dynwinrt` and generated modules on the main thread first; `RoApartment` and `projected_lifetime_scope()` are thread-local, and safe Win32 counted-buffer builders require exact `bytes` (or a `bytes`-backed read-only `memoryview`).
- **Experimental APIs:** Classic COM, flat Win32 (JS/TS and Python), and WinUI hosting remain experimental; flat Win32 is unsupported on 32-bit (`i686`), and live / ARM64 WinUI validation remains limited.
- **Collection producers:** Validated scalars, POD structs, and `HSTRING`/COM structs work on x64, ARM64, and i686; empty structs, arrays/open generics, and zero-IID interface fields fail closed ([Python](https://github.com/microsoft/dynwinrt/blob/main/bindings/py/README.md#creating-winrt-collections), [JavaScript](https://github.com/microsoft/dynwinrt/blob/main/bindings/js/README.md#creating-winrt-collections)).
- **Paths and embedded Python:** Keep generated-project paths short ([Windows path-length limits](https://github.com/microsoft/dynwinrt/blob/main/tools/dynwinrt-codegen/python/README.md#windows-path-length)). Embedded hosts must stop callbacks, drain in-flight work, and call `shutdown_python_callbacks()` before finalizing Python.

Details: [Python runtime](https://github.com/microsoft/dynwinrt/blob/main/bindings/py/README.md), [JavaScript runtime](https://github.com/microsoft/dynwinrt/blob/main/bindings/js/README.md), [code generator](https://github.com/microsoft/dynwinrt/blob/main/tools/dynwinrt-codegen/README.md), [Classic COM guide](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/classic-com-usage.md), [Flat Win32 architecture](https://github.com/microsoft/dynwinrt/blob/main/docs/architecture/flat-win32-contracts.md), [troubleshooting guide](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/troubleshooting.md), and [README](https://github.com/microsoft/dynwinrt#readme).
