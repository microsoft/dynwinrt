# dynwinrt — TODO / Roadmap

Living document. Newest items on top of each section. Items removed once shipped for more than one release cycle.

## P0 — Release blockers

_None currently. Reserved for issues that make v0.1 unshippable (crash on happy path, data loss, security). Existing correctness / robustness work is tracked under P1._

## P1 — Correctness / quality (near-term)

- [x] **Complete native struct collection producers**
      ([#161](https://github.com/microsoft/dynwinrt/issues/161)). Typed vector and
      map factories (`create_vector_from_values` / `create_map_from_values`)
      support all WinRT scalars (including `f32`, `f64`, `GUID`, and x86
      `i686` `i64`/`u64`), `HSTRING`, COM references, and validated POD and
      non-POD structs recursively containing `HSTRING` and/or COM references
      across x64, ARM64, and i686 using `ElementSpec`, contiguous aligned
      storage, field-aware duplication/release with rollback, and cached
      `native_callback` closures (see
      [WinRT dynamic collection producers](../architecture/winrt-collections.md)).

- [x] **WinRT collection bulk element layout**. `IVector`, live and snapshot
      `IVectorView`, and `IIterator.GetMany` use the native element stride, not
      the internal pointer-sized storage stride. `ReplaceAll` reads packed
      value elements at the same native stride. Regression coverage includes
      small integers, enums, structs, HSTRING ownership, and nullable object
      references on x64 and i686.

- [x] **Panic-free WinRT collection entrypoints**. Every internal
      `extern "system"` COM vtable entrypoint across `vector.rs`, `map.rs`,
      and generated `IInspectable` stubs validates `this` and required/output
      pointers before dereferencing or mutating state, returning `E_POINTER`
      without panicking; `com_helpers.rs`, `collection_element.rs`, `map.rs`,
      and `array.rs` replace COM-pointer `.unwrap()` calls with checked
      `Result` errors and partial-failure rollback (see
      [WinRT dynamic collection producers](../architecture/winrt-collections.md)).

- [x] **JS 64-bit integer round trips**. Scalar, array, and struct-field
      boundaries accept range-checked `bigint` or safe integers. Array outputs
      use `bigint[]`, preserving the complete signed and unsigned 64-bit ranges.

- [x] **JS binding: TSFN failure propagation**. Delegate and progress callbacks
      map a failed TSFN queue operation to `E_FAIL` instead of reporting
      `S_OK` for a callback that was not accepted. The binding owns its TSFN
      payload lifecycle, releases rejected and teardown-drained values, uses a
      finite queue, and serializes calls with per-environment cleanup.

- [x] **JS binding: panic-shaped public APIs**. Invalid value conversions,
      raw-pointer access, primitive array conversions, array indexes, and
      struct field accesses now return `napi::Result<T>` errors. Struct fields
      validate type, numeric range, and nested struct identity before entering
      core accessors.

- [x] **Codegen: `extract_iid` fails closed on malformed `GuidAttribute`**.
      WinMD `#Blob`/table preflight and raw `GuidAttribute` decoding require
      exact positional arity (`11`), exact `(U32, U16, U16, U8 x 8)` types,
      zero named arguments, and consistent duplicate rows, returning a
      contextual error instead of zero-filling or panicking while preserving
      `Ok(None)` for unattributed types.

- [x] **Codegen: project concrete generic ancestor interfaces**. Inherited generic
      interfaces are resolved with their concrete arguments, deduplicated by full
      instantiated identity, and covered with `ColorPaletteResources` inheriting
      `IMap<Object, Object>` from `ResourceDictionary`.

- [x] **Named Python XAML custom types**. Process-local registrations are chained
  into the composed `IXamlMetadataProvider`; `XamlReader` activates generated
  Python control subclasses by arbitrary qualified names and preserves native
  overrides/identity. OS activation remains deliberately outside this boundary.

- [x] **Codegen: default-interface lookup fails closed on conflicting or
      broken `DefaultAttribute`**. Default-interface discovery across WinRT
      and Classic COM metadata decodes `[Default]` targets with a fallible
      bounded `TypeSpec` reader and rejects conflicting defaults,
      non-interface targets, wrong generic arity, missing IIDs, and
      unresolved recursive generic arguments with contextual errors instead
      of picking the first hit or falling back silently.

- [x] **Codegen: Python snapshot coverage**. Deterministic `.py` and `.pyi`
      snapshots cover `Windows.Foundation.Uri`,
      `Windows.Storage.Streams.DataWriter`,
      `Windows.Foundation.Collections.StringMap` (parameterized generic
      interfaces, collection mixins, observable map events),
      `Windows.Devices.Enumeration.DeviceWatcher` (event-heavy
      `TypedEventHandler` / `EventRegistrationToken` projection), and
      `Windows.UI.Composition.CompositionColorBrush` (multi-level
      inherited-interface flattening).

- [x] **Rust: unified WinRT collection & map key equality contract**.
      Typed collections (`create_vector_from_values` /
      `create_map_from_values`) enforce one explicit `EqFieldOp` contract:
      `HSTRING` content equality, canonical COM `IUnknown` identity plus
      boxed `IPropertyValue` string equivalence (resolved eagerly outside
      collection mutexes with same-thread reentrancy guards), numeric
      `f32`/`f64` equality, and padding-ignoring struct comparison;
      metadata-free unsafe `create_vector`/`create_map` stay strictly on raw
      pointer identity (see
      [WinRT dynamic collection producers](../architecture/winrt-collections.md)).

- [x] **JS: same-thread delegate N-API status handling**. Global lookup,
      callback invocation, exception inspection/clearing, fatal exception
      forwarding, and handle-scope closure are checked and mapped to a failing
      HRESULT when dispatch cannot complete. Each delegate also carries a
      `napi_async_context`, preserving `async_hooks` and `AsyncLocalStorage`.

## P2 — Feature completeness

- [x] **Contract-driven flat Win32 bindings (JS/TS & Python)**.
      Shared pure-Rust core (`crates/dynwinrt/src/win32*.rs`), language-neutral
      lowering (`codegen/win32/shared/`), 3-layer JS (`@microsoft/dynwinrt/win32{,/abi,/unsafe}`)
      and Python (`dynwinrt.win32{,.abi,.unsafe}`) runtimes, 33 native cleanups
      (including lazy `DestroyMenu` for owned popup menus and 15 GDI+ cleanups
      via `OpaquePointerHandle`), typed POD structs (with PEP 688 `memoryview` in Python),
      branded handle types, data-driven struct builders with `allowedBits`,
      `FreeWith` string outputs, generalized IOCP async file I/O,
      `Shell_NotifyIconW` with `NOTIFYICONDATAW` and owned icon copies,
      GDI+ offscreen drawing with parent-image retention and pixel readback,
      scoped GDI bitmap selection, bounded desktop capture and GDI+ PNG export,
      bounded window and monitor snapshots, eleven fixed-IID Classic COM
      factories including Shell items, Direct2D and DirectWrite, deterministic `win32-census`
      (`9,521 / 18,321`, 51.97%, 523 POD structs, 71,635
      constants across 183 namespaces), and stock-Windows JS + Python E2E
      (`-Lang win32,win32-py`) on x64 and native ARM64.
      See [Win32 architecture and tests](../architecture/flat-win32-contracts.md).

- [x] **Wave 8 Classic COM unified DX & Python Phase 4**.
      Unified 3-layer Classic COM boundary across JS (`@microsoft/dynwinrt/com`,
      `/com/abi`, `/com/unsafe` + `/com/unsafe/raw` alias) and Python
      (`dynwinrt.com`, `dynwinrt.com.abi`, `dynwinrt.com.unsafe`), shared pure-Rust
      `crates/dynwinrt/src/com_raw.rs` + 6-cleanup `OwnedHandleCleanup`, typed
      POD wrappers with live nested/array sub-views and readonly `cbStruct`,
      branded Win32 handle types, JS & Python `*Unsafe` v2 companions
      (`UNSAFE_SUPPORT_SCHEMA_VERSION = 14`, zero unmodeled raw fallbacks),
      and cross-language live stock-Windows E2E parity (`-Lang com,com-py`).
      See [Classic COM usage guide](../guides/windows/classic-com-usage.md).

- [ ] **Struct auto-marshaling**. Users still need `DynWinRtStruct.create()` + `setF64(...)` per field. Codegen generates `_packXxx` helpers for known structs already; the gap is user-defined / ad-hoc structs. Consider generic `pack(schema, obj)`.

- [x] **Python `IReference<T>` as struct field**. Generated structs read native
      `T | None`, accept native values and legacy wrappers, and box through
      `DynWinRTStruct.set_object`; covered by SDK `HttpProgress` and synthetic
      `IReference<Point>`.
- [x] **JS `IReference<T>` as struct field**. Generated structs read native
      `T | null`, accept native values, `null`, and legacy wrappers, and box
      through `DynWinRtStruct.setObject`; covered by SDK `HttpProgress`,
      synthetic `IReference<Point>`, and a runtime object-field round trip.

- [ ] **Guid array / bool array fast paths**. Currently per-element via `.toValues().map(...)`. Add `toGuidVec()` / `toBoolVec()` if any real workload hits these.

## P3 — Developer experience & performance

- [x] **Opt-in WinAppSDK Bootstrap DLL discovery**. `findWinappsdkBootstrapDll`
      and `find_winappsdk_bootstrap_dll` search local restores and package caches
      without loading DLLs. Initialization remains explicit; installed framework
      directories are not scanned.

- [x] **Desktop HRESULT guidance**. JS and Python append remediation hints for
      apartment, thread, package identity and class registration failures while
      preserving the signed HRESULT and Windows description.

- [ ] **JavaScript error message enrichment**. Preserve restricted WinRT error
      information alongside HRESULTs. Python already exposes the signed HRESULT
      through `.winerror` and includes restricted error text when Windows
      provides it.

- [ ] **Value-type inputs to `invoke()`**. `invoke()` currently requires `DynWinRtValue` wrappers per argument (`+~0.6-1.6 µs / arg`). Accept raw JS values (`number`/`string`/`bool`) and dispatch via `in_param_types()` on `MethodHandle`.

- [ ] **Stack-allocated return path**. `Ok(vec![out])` heap-allocates per call. `SmallVec<[WinRTValue; 2]>` for the common single-out shape.

- [ ] **JS binding: raw `Env` lifetime discipline**. The same-thread delegate
      path stores the raw `napi_env` under the assumption that the registering
      thread stays alive. Document and assert thread affinity, or minimize the
      raw environment lifetime.

- [ ] **Python binding follow-ups**. Remaining work is tracked in
      `PYTHON_CHECKLIST.md`: WinApp CLI integration, native ARM64 WinUI E2E,
      zero-copy buffers, and diagnostics.

- [x] **Consolidate troubleshooting docs**. Added one indexed
      [troubleshooting guide](../guides/troubleshooting.md) covering metadata
      discovery and pinned Win32Metadata, COM/WinRT apartments and UI
      threads, Windows App SDK bootstrap and package identity, architecture
      and wheel compatibility, and fail-closed domain boundaries, with
      cross-links from the root, JS, Python, and sample READMEs.

## Completed

Kept for reference; git history is the source of truth. Grouped by area.

### JS binding
- [x] All 13 process-crashing `.unwrap()` on public API paths → `napi::Result` with contextual errors
- [x] `call()` / `callVoid()` removed — `invoke()` is the sole invoke path
- [x] Removed unused `call_0`, `callSingleOut0`, `callSingleOut1`
- [x] `DynWinRtValue` constructors (bool, i8-u64, f32, f64, guid, null) + extractors (toBool, toI64, toF64, toGuid, isNull)
- [x] `DynWinRtType` factories (guid, char16, hresult, delegate, fillArray, iid) + `DynWinRtType.iid()` for parameterized IIDs
- [x] `toNumber()` expanded to Bool, I8, U8, I16, U16, I32, U32, HResult
- [x] `WinGuid.toString()` for cache keys
- [x] Auto value wrapping — `filter.append('.png')` works directly on generated `IVector_String`
- [x] `DynWinRtStruct::setObject` validates field kind and value type and returns
      a contextual N-API error instead of silently ignoring invalid values

### Runtime (crates/dynwinrt)
- [x] `SingleThreadedVector` / `SingleThreadedMap` migrated `RefCell` → `Mutex`; now `Send + Sync + IAgileObject`
- [x] `lock_or!` macro returns HRESULT on poisoning instead of panicking across FFI
- [x] Nested struct recursive Clone/Drop (HString, COM pointers in nested structs)
- [x] `ArrayData::get()` returns `WinRTValue::Null` for null COM elements instead of `IUnknown::from_raw(null)` (UB fix)
- [x] `ArrayData::get_i32()` returns checked `Result<i32>` errors for invalid indices/types across Values and CoTaskMem arrays
- [x] FillArray / ReceiveArray error paths use `ArrayData::drop` for per-element release; `ArrayOutSlot` + `FillArraySlot` have Drop impls
- [x] FillArray `actual_count` clamped to `capacity` (OOB read prevention)
- [x] F32 delegate ABI: separate f32/f64 trampolines for 1- and 2-param delegates
- [x] Vector value-type ABI: `write_item_out` writes only `elem_size` bytes for small value types
- [x] COM vtable panic safety: `lock_or!` + null-checked `from_raw_borrowed` returning HRESULTs
- [x] `WinRTValue::Enum { value, type_handle }` as independent runtime type
- [x] Parameterized type `default_winrt_value` no longer panics
- [x] `AppendOnlyBoxArena` documents and tests its stable-pointer invariant;
      method calls release the arena read guard before native dispatch
- [x] JS HSTRING struct fields use typed core accessors instead of layout casts

### Metadata / codegen
- [x] Struct helpers deduplicated (`generate_struct_helpers`: shared TS interface + pack/unpack)
- [x] Exclusive interfaces flattened via `all_interfaces()` (default + required)
- [x] Parameterized IID matches QI for `IAsyncOperationWithProgress` and async-of-struct-with-enum (enum-in-struct emits `enum(Ns.Name;i4)` in both runtime IID sig and codegen)
- [x] Missing-type warnings + `assert!(!iid.is_empty(), ...)` at generation time
- [x] `StructEntry.name` now `String` (deprecates `define_struct` in favor of `define_named_struct`)
- [x] `strip_generic_arity()` removed from winrt-meta
- [x] Parameterized interfaces (e.g. `IVector<String>`, `IReference<UInt32>`) generated as concrete types from winmd (removed unused `_collections.ts`)
- [x] Auto-detect `Windows.winmd` from `C:\Program Files (x86)\Windows Kits\10\UnionMetadata\`
- [x] Collection methods: IVector / IVectorView / IMap / IMapView / IKeyValuePair / IIterable / IIterator with full methods
- [x] Generated JSDoc includes summaries, parameter descriptions, return
      descriptions, and deprecation text from sibling XML documentation

### Features
- [x] Delegate / event support: COM vtable + napi ThreadsafeFunction in `delegate.rs`; `DynWinRtDelegate.create(iid, paramTypes, callback)`; same-thread synchronous invocation path
- [x] Python `.pyi` type stubs and `py.typed` marker by default with `--lang py`

### Distribution / CI
- [x] Python runtime wheel matrix for CPython 3.11–3.14 on x64/native ARM64,
  standalone `py3-none-win_<arch>` codegen wheels, isolated artifact consumers,
  shared GitHub release assets, and PyPI publication through Microsoft ESRP
- [x] npm prebuilds for `win32-x64-msvc` + `win32-arm64-msvc`
- [x] `.github/workflows/build.yml` validates the Rust runtime, JS/Python
  bindings, codegen, Classic COM coverage, and x64/ARM64 targets
- [x] `winapp init --add-js-bindings` toolchain integration
- [x] `package.json` repository URL corrected to `github.com/microsoft/dynwinrt`
- [x] Cargo.toml files have `authors`, `license`, `description`, `repository`; `bindings/py/pyproject.toml` has authors/license/urls
- [x] Electron benchmark app under `benchmarks/electron/` — full IPC round-trip static vs dynamic

### Cleanup
- [x] `[resolve]` debug `eprintln!` removed from `meta.rs`
- [x] `CLAUDE.md` refreshed (removed `tools/winrt-meta/` path, `--lang ts`; documented IR pipeline + `--pyi`)
- [x] Clippy pass (partial) — remaining redundant-closure / style warnings tracked separately
