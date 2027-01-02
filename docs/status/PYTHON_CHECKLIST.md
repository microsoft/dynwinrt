# Python readiness checklist

Status on `main` (`5c864b8f`). The `dynwinrt` runtime and
standalone `dynwinrt-codegen` command are published on PyPI for Windows x64
and ARM64.

See [`docs/guides/python/python-ui-ecosystem.md`](../guides/python/python-ui-ecosystem.md) for research on
Python UI frameworks, static pywinrt adoption, real integrations, and the value
of a dynamic projection.

## Target states

- **Data API preview (shipped):** a clean machine can install wheels and generated
  bindings, then call supported Windows SDK APIs without Rust, Node.js, or a
  source checkout.
- **Data API release (in progress):** generated APIs follow normal Python semantics for
  typing, async, events, collections, errors, and lifecycle.
- **WinUI preview (x64 validated):** Python can bootstrap the Windows App SDK,
  enter an STA, construct composable WinUI classes, and load Fluent resources.
  The native ARM64 Hello World teardown regression was
  [fixed and verified](https://github.com/microsoft/dynwinrt/pull/156).
  The full interactive application suite is a separate check.

## Verified baseline

- [x] The PyO3 runtime builds on Windows ARM64.
- [x] Generated `Windows.Foundation.Uri` bindings import and call real WinRT
      APIs on ARM64.
- [x] Python generation emits `.py` implementations.
- [x] `--lang py` emits `.pyi`, `__init__.pyi`, and `py.typed` by default.
- [x] The [generated WinRT E2E suite](../../tests/e2e/e2e_specs.json) contains
      58 enabled specs and 120 checks after the Python runner's language filters.
- [x] Runtime primitives exist for arrays, structs, delegates, events,
      cancellation, progress callbacks, vectors, and maps.
- [x] Python snapshots cover `Uri`, `StringMap`, `DeviceWatcher`, and
      `CompositionColorBrush` implementations and stubs, plus the `DataWriter`
      implementation.

## P0: generated package correctness

- [x] Replace eager cross-module runtime imports with cycle-safe lazy
      resolution.
- [x] Keep referenced types visible to static type checkers through
      `TYPE_CHECKING` imports.
- [x] Model WinRT runtime-class and interface compatibility structurally in
      input annotations without changing runtime inheritance.
- [x] Add an import regression for a real cyclic graph such as
      `Windows.Data.Xml.Dom.XmlDocument`.
- [x] Organize output by WinRT namespace instead of one flat short-name
      namespace.
- [x] Derive Python symbols, implementation modules, facade modules, and stable
      path hashes from a namespace- and kind-preserving semantic type identity,
      including recursively closed generic arguments.
- [x] Derive closed generic interface Protocol markers from that full semantic
      identity, not local projection aliases, so independently generated packages
      agree only on the same closure even when methods do not use its arguments.
- [x] Keep same-short-name types available through their namespace modules,
      omit ambiguous root exports, and use deterministic qualified aliases in
      consumer modules instead of selecting a short-name ABI implicitly.
- [x] Pass an immutable Python projection context through generation and
      rendering instead of installing thread-local module-layout state.
- [x] Detect and reject namespace/type filename collisions.
- [x] Add stage/swap generation and remove stale Python output.
- [x] Emit a [Python package manifest](../guides/python/generated-packages.md)
      with a compatible `dynwinrt` version range.
- [x] Emit one canonical module and Python class per WinRT struct instead of
      duplicating incompatible struct classes in every consumer module.
- [x] Make root and namespace exports lazy, keep ABI helpers in type-specific
      facades, and expose only Python types from public package indexes.

## P0: runtime and generated API agreement

- [x] Ship a `.pyi` and `py.typed` marker for the `dynwinrt` extension.
- [x] Return declared enum members as generated `IntEnum` instances while
      preserving unknown values as integers.
- [x] Use `invoke_all()` for arbitrary multiple-out methods.
- [x] Add Python E2E for `IVector.IndexOf` and other multiple-out methods.
- [x] Project `IReference<T>` return positions as `T | None`.
- [x] Accept `T | None` in `IReference<T>` input positions.
- [x] Project null reference returns and reference-array elements as `T | None`
      consistently in runtime code and stubs.
- [x] Project `IReference<T>` struct fields as native `T | None` on reads while
      accepting native values, `None`, and legacy wrappers on writes.
- [x] Preserve the full `UInt32` / `UInt64` range when converting to Python
      integers.
- [x] Check generated stubs and consumers with `mypy --strict` and strict
      `pyright`, including collection overrides and cross-module struct arguments.

## P0: async semantics

- [x] Return a Python awaitable instead of blocking inside generated async
      methods.
- [x] Integrate WinRT completion with an `asyncio` event loop.
- [x] Propagate Python cancellation to `IAsyncInfo.Cancel`.
- [x] Expose progress without forcing generated wrappers to call `.wait()`.
- [x] Keep an explicit blocking API for scripts and non-async hosts.
- [x] Reject blocking waits from an STA when they could deadlock.

## P0: CI and distribution

- [x] Execute all tests under `bindings/py/tests` in CI.
- [x] Build and install wheels before running Python E2E.
- [x] Test one `cp311-abi3` wheel per architecture on standard CPython
      3.11–3.15, plus separate free-threaded 3.14t and 3.15t wheels,
      on x64 and native ARM64 in the
      [release matrix](../../.github/workflows/python-release.yml).
- [x] Remove unverified PyPy metadata.
- [x] Derive Python artifact versions from ordinary `v<version>` release tags,
      inject them only into ephemeral CI workspaces, and attach the complete
      wheel set to the shared JavaScript GitHub release.
- [ ] Publish signed wheels with provenance to an approved internal Python
      feed, distinct from the public PyPI and GitHub release channels.
- [x] Route production PyPI publication through the official 1ES ADO release
      pipeline and Microsoft ESRP identity. `PublishPyPI` is enabled by default
      for tag releases and can be disabled for non-PyPI rehearsals.
- [x] Complete one-time ESRP/PyPI onboarding for `dynwinrt` and
      `dynwinrt-codegen`, including release owners and approvers.
- [x] Provide a Python-native codegen CLI wheel using maturin binary bindings.
- [x] Default the PyPI `dynwinrt-codegen` wheel to `--lang py` and reject
      `--lang js`. Generate installable wheels directly with `--emit-wheel`.
- [x] Accept [version 1 `--spec` packaging defaults](../../tools/dynwinrt-codegen/README.md#generate)
      for `no_pyi`, `emit_wheel`, `winappsdk_version`, `winappsdk_bootstrap_paths`,
      and `native_dll_paths`.
- [x] Add clean, isolated wheel consumers that import/call stock WinRT and run
      codegen with Cargo/Rust unavailable.

## P1: Python-native behavior

- [x] Map HRESULT failures to `OSError` with a stable `.winerror`.
- [x] Include restricted WinRT error information when available.
- [x] Surface Python callback failures instead of returning unconditional
      success to WinRT.
- [x] Document callback threads and require explicit event unsubscription.
- [x] Preserve token-based `on_*` / `off_*` compatibility and provide
      idempotent `subscribe_*` and reentrancy-safe `once_*` helpers.
- [x] Convert delegate callback arguments to typed projected Python values
      derived from each delegate's `Invoke` signature, for events, callback
      parameters, and delegate-typed properties.
- [x] Implement Python collection protocols for iterable, vector, and map
      projections.
- [x] Accept normal Python sequences, mappings, bytes, UUIDs, datetimes, and
      timedeltas where the WinRT signature permits them.
- [x] Emit `IntFlag` for flags enums.
- [x] Add overload-aware runtime dispatch and `typing.overload` stubs.
- [x] Generate idiomatic constructors such as `Uri(...)` while retaining an
      internal wrapper path for returned native objects.
- [x] Expose `project_as(value, Type)` for typed, non-consuming projection of
      raw `Object`/`IInspectable` values to RuntimeClasses, matching JavaScript
      `projectAs`; use `as_interface()` / interface `from_value()` for QI views.
- [x] Convert boxed `Object` values explicitly with
      `unbox_object(raw, preserve_type=...)` and
      `to_winrt_object(value, property_type=...)`, covering every
      `PropertyType` with a payload; generated `Object` positions stay native.
- [x] Offer `dynwinrt.values.object_value_view(map)`, an opt-in live view that
      converts the values of maps that QueryInterface confirms as
      `IMap`/`IMapView<String or Guid, Object>`; `view.raw` stays native.
      JavaScript exposes the equivalent `objectValueView(map)`.
- [x] Declare non-suppressing runtime and generated context managers as
      `Literal[False]`.
- [x] Replace deprecated PyO3 automatic `FromPyObject` behavior explicitly.
- [x] Document COM apartment ownership and provide a balanced context manager.

## P1: tooling and documentation

- [ ] Integrate Python binding generation into `winapp` configuration or a
      dedicated orchestration command. The [Python samples](../../samples/python/README.md)
      currently pair `winapp restore` with separate generation scripts.
- [x] Generate package names and imports consistently across Windows SDK,
      Windows App SDK, and custom WinMD namespaces.
- [x] Add runnable samples for files, notifications, imaging, async, events,
      collections, and custom WinMD consumption.
- [x] Document generated-code version compatibility with `dynwinrt`.
- [x] Add troubleshooting for metadata, apartment, bootstrap, architecture,
      and wheel compatibility failures — see
      [`docs/guides/troubleshooting.md`](../guides/troubleshooting.md).
- [x] Add progress-callback tests for worker-thread delivery and operations
      that complete concurrently with callback registration.

## WinUI milestone

- [x] Project public composable `__init__` overloads without requiring the
      ABI-only `outer` parameter. The low-level factory method remains available
      for parity and still exposes its raw ABI shape.
- [x] Keep protected composable constructors out of generated Python
      `__init__` overloads.
- [x] Make WinMD activation/composition metadata the constructor boundary:
      system-returned and protected-composition classes retain native wrapping
      but reject public construction and expose no constructible `.pyi` overload.
- [x] Add a reusable outer/inner aggregation host for public composable Python
      subclasses, preserving controlling COM identity and inner ownership.
- [x] Add metadata-driven local overridable-interface vtables for public
      composable subclasses, including native-invoked FrameworkElement
      measure/arrange/template callbacks and fail-closed ABI validation.
- [x] Register arbitrary Python runtime-class names and compose them into the
      XAML metadata-provider chain so custom types can be instantiated by name
      from XAML markup.
- [x] Make repeated `init_winappsdk()` calls share one bootstrap with independent
      Python leases. Reject conflicting versions, tags, minimum versions,
      options, and explicit DLL selections until shutdown.
- [x] Support non-bundled bootstrap DLLs via `bootstrap_dll_path` or
      `WINAPPSDK_BOOTSTRAP_DLL_PATH`. After restoring the SDK, callers can
      opt into `find_winappsdk_bootstrap_dll()` to search local restores and
      package caches. It does not download or load the DLL. Bundled packages
      use SHA-256-verified `dynwinrt.winappsdk` entry points. See the
      [bootstrap guide](../guides/troubleshooting.md).
- [x] Expose the selected framework `resources.pri` path.
- [x] Add Python-specific implicit XAML metadata provider generation.
- [x] Generate the specialized `Application.create_with_metadata_provider()`
      and Fluent-resource bootstrap helpers with matching `.pyi` declarations.
- [x] Run `Application.start`, `Application`, `Window`, `Grid`, `Button`, and
      `TextBlock` on an STA in a live x64 WinUI E2E.
- [x] Validate worker-thread and `asyncio` scheduling while the WinUI
      DispatcherQueue owns the UI thread, including a WinRT async completion
      and `try_enqueue` back to the UI thread.
- [x] Add projected lifetime scopes that release UI/COM wrappers before
      apartment teardown.
- [x] Add awaitable DispatcherQueue result/error/priority scheduling helpers.
- [x] Project `IObservableVector<T>` as a mutable Python sequence with typed
      `VectorChanged` events.
- [x] Add a GIL-safe Python `IElementFactory` bridge and live ItemsRepeater
      get/recycle identity coverage.
- [x] Load and validate Fluent Light, Dark, and High Contrast resources.
- [ ] Verify the full application suite on an interactive native ARM64 host
      with the ARM64 Windows App Runtime installed. The
      [manual workflow](../../.github/workflows/winui-arm64.yml) runs the
      [WinUI suite](../../tests/e2e/python_winui_e2e.ps1) on a self-hosted
      runner, not in the standard ARM64 data API job.

## Buffers, delegates, and diagnostics

- [x] Preserve projected object identity where it affects Python semantics.
- [x] Support complete delegate signatures, including more than two parameters,
      returns, explicit outputs, and pass/fill/receive arrays.
- [x] Expose PEP 3118 `memoryview` for supported `DynWinRTArray` elements,
      Classic COM POD arrays, and flat Win32 POD structs.
- [x] Expose writable zero-copy byte views for `IBuffer` (`Length`) and
      `IMemoryBuffer` / `IMemoryBufferReference` (`Capacity`) through
      `memoryview()` on projections and `DynWinRTValue.as_memoryview()` on
      raw values. See [buffer lifetimes](../guides/python/runtime-reference.md#buffers-and-memory-views).
- [x] [Benchmark representative APIs](../../benchmarks/py/bench_vs_pywinrt.py)
      against static and dynamic PyWinRT and publish the
      [comparison](../benchmarks/BENCHMARK_ANALYSIS.md).
- [x] Expose a read-only [snapshot of live owners](../guides/python/runtime-reference.md#inspecting-live-owners)
      across WinRT, Classic COM, and flat Win32 with `get_runtime_diagnostics()`.
      Compare counts against baseline after E2E teardown.

## Classic COM and flat Win32

- [x] Ship [Classic COM](../guides/windows/classic-com-usage.md) through
      `dynwinrt.com`, `dynwinrt.com.abi`, and `dynwinrt.com.unsafe`, including
      typed POD views, branded handles, and late-bound Automation.
- [x] Match the [JS safe-generation baseline](../architecture/classic-com-support.md):
      complete bindings for 5,699 / 7,929 eligible COM interfaces. These include
      `IUIAutomation` through `IUIAutomation6`, WMI `IWbemClassObject`, WIC
      `IWICMetadataReader` and `IWICMetadataWriter`, and Shell `IShellItem2`.
- [x] Ship [flat Win32](../guides/windows/flat-win32-usage.md) through
      `dynwinrt.win32`, `dynwinrt.win32.abi`, and `dynwinrt.win32.unsafe`,
      including managed resources, fixed-IID COM factories, and `asyncio` I/O.
- [x] Safely project 9,524 / 18,321 eligible exports across 183 namespaces.
      Check [JS/Python parity](../architecture/flat-win32-contracts.md) across
      all 222 namespaces with eligible exports, including those with no safe exports.
- [x] Run both generated projections against stock Windows on x64 and native
      ARM64 with `-Lang com-py,win32-py`.
