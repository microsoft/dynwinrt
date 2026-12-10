# Host bindings, ownership & ergonomics

Load this reference when a diff touches `bindings/js/`, `bindings/py/`,
`crates/dynwinrt/src/system_helpers.rs`, handle ownership, lifetime scopes,
error handling, WinAppSDK bootstrap, or public host-facing APIs and samples.

Related docs:
[`javascript-binding-internals.md`](../../../../docs/architecture/javascript-binding-internals.md),
[`lazy-system-helpers.md`](../../../../docs/architecture/lazy-system-helpers.md),
[`rust-abi-ffi.md`](rust-abi-ffi.md).

## Python & Node runtime lifecycle

- **Python GIL detachment & TOCTOU safety:** Before releasing the GIL
  (`py.detach` / `detach_native`), drop `PyRef`/`PyRefMut` borrows (or use
  `#[pyclass(frozen)]`) and never retain slices/pointers into mutable Python
  buffers (`bytearray` / `memoryview`); after re-acquiring the GIL, re-check
  lifecycle and shutdown gates (e.g., `ensure_python_callbacks_open()`,
  execution state) that may have changed while detached. Never replace an
  exclusive `&mut self` across `Python::detach` with an unguarded
  `try_borrow()` clone -> detach -> `try_borrow_mut()` whole-object `replace` +
  `drop(old)`—concurrent mutations can lose updates or drop a foreign thread's
  non-agile COM object on the wrong apartment; hold an explicit in-flight
  mutation lease (e.g., `DynWinRTImplementation::with_native`) or re-validate
  generation/ownership before commit. Audit indirect COM `QueryInterface` /
  `IAgileObject` callers (collection, array, and struct coercion/probing) as
  well as direct method calls for GIL deadlocks.
- **Free-threaded Python (`gil_used = false`) & Node teardown lifecycle:** Under
  free-threaded Python (3.13t/3.14t/3.15t), module/class-level lazy caches,
  generated registries, and shared mutable `#[pyclass]` or Python state are no
  longer serialized by the GIL and require explicit synchronization. For
  `PyCapsule` interop (`PyCapsule_New` / `PyCapsule_SetName`), verify any
  heap-allocated `CString` backing a custom `capsule->name` strictly outlives
  the `PyCapsule` object (`capsule_dealloc`) and is never freed early on
  `adopt=True`—CPython does not copy capsule names, and under free-threaded
  `3.14t`/`3.15t` even pure-Python `repr(cap)` (`capsule_repr`) reads
  `capsule->name` concurrently without holding Rust locks (UAF). In Node
  bindings, verify long-lived TSFNs use `weak`/unref semantics where appropriate
  so they do not keep the event loop alive, and register
  `napi_add_env_cleanup_hook` for worker/env teardown. In JS N-API factories
  that register controllers in thread-local env cleanup maps (`ENVIRONMENTS` /
  `COM_SINK_ENVIRONMENTS`), register the env cleanup hook in LIFO order before
  allocating callback refs and insert the live handle into the env map only
  after `into_instance(env)` and `attach_symbol_dispose` succeed
  (disposing/disconnecting on failure).
- **Host↔Rust GC cycles & post-apartment drops:** Trace host↔Rust retention
  cycles (e.g., Python exception `__traceback__` -> frame locals -> `#[pyclass]`
  `Arc` -> `Py<PyAny>` without `__traverse__`/`__clear__`), which leak COM
  references permanently and can drop `IUnknown` after `RoUninitialize()`. Every
  Rust owner holding COM pointers must join apartment tracking or release
  explicitly in `finally`.
- **Per-scope isolation:** Per-scope cleanup (e.g., `ProjectedLifetimeScope`)
  must not scan thread-global state in a way that disrupts unrelated concurrent
  tasks on the same event loop.

## Ownership, handles, error handling & fail-closed rollback

- **Deterministic release of temporaries:** Release temporary outer array handles
  (prefer `arrayValues()` over `asArray().toValues()`), cast intermediates, and
  failed projections deterministically on both success and error rather than
  leaving them to GC.
- **Error-safe rollback:** Partial-construction rollback and trailing-element
  cleanup loops must guard every `.release()` so cleanup failures neither mask
  the primary error nor abort releasing remaining handles.
- **Independent wrapper lifetimes:** Releasing a raw wrapper (e.g.,
  `DynWinRTValue`) must not disable an independently wrapped projection sharing
  the same native state.
- **Post-call bookkeeping parity across fast paths:** Whenever post-call
  ownership or parent-lifetime bookkeeping (such as `memory_buffer_parent`
  attachment on `IMemoryBuffer::CreateReference`) is added to
  `DynWinRTMethodHandle::invoke` / `invoke_all`, audit fast-path entrypoints
  (`get_obj`, `invoke_i32`, `invoke_hstring`, `invoke_scheduled`) so fast paths
  do not bypass the attachment.
- **`ProjectedLifetimeScope` tracking atomicity, isolation & untrack sync:**
  Populate all native handles and fields on a wrapper before registering it with
  `ProjectedLifetimeScope` so partial initialization or tracking failures cannot
  leak; isolate independently owned long-lived handles (e.g.,
  `DynWinRtImplementationHandle.value`) and self-managed internal temporaries
  (e.g., transient `MapView` snapshots) via `withoutProjectedLifetimeScope`; and
  ensure deterministic early release always untracks from active scopes (e.g.,
  via `releaseProjected`, never bare `_obj.release()`). In JS
  `ProjectedLifetimeScope.run()` + `disposeAsync()`, check for self-wait across
  the active `AsyncLocalStorage` `runEntry` ancestor chain so
  `scope.run(async () => await scope.disposeAsync())` (or awaiting a managed
  ancestor's `disposeAsync()`) fails closed instead of deadlocking forever.
- **Borrowed vs owned discipline:** Never promote borrowed pointers or handles
  into owned wrappers without explicit ownership transfer, and never double-free
  transferred resources.
- **No silent error swallowing or over-broad error remapping:** Scrutinize
  `let _ = ...`, catch-all error handlers, and broad remaps (such as
  `Err(_) => TypeError`) that discard `HRESULT`, `GetLastError()`, or cleanup
  failures—or disguise released-handle, COM `HRESULT`, or property-getter
  failures as generic type errors—where the underlying error must propagate or
  fail closed.
- **Explicit WinAppSDK bootstrap:** Keep bootstrap DLL selection explicit
  (`bootstrap_dll_path` or `WINAPPSDK_BOOTSTRAP_DLL_PATH`); never auto-discover
  paths, and return errors instead of panicking on missing paths, invalid
  versions, or DLL/export failures.

## Consumer ergonomics & idiomatic host style (advisory trade-off check)

- Evaluate new or changed public APIs, generated projections, and samples from
  an end-user perspective—not as a rigid blocker when ABI safety requires
  explicitness, but as a deliberate design trade-off.
- Prefer low-boilerplate defaults (e.g., implicit MTA, opt-in scopes, actionable
  errors) and idiomatic host conventions:
  - **Python:** `snake_case`, native `list`/`dict`/`bytes`/`UUID`/`datetime`/`None`,
    standard protocols (`Sequence`/`MutableMapping`/`Awaitable`/`with` context
    managers and the buffer protocol), and clean `.pyi` typing.
  - **JavaScript / TypeScript:** `camelCase`, `Promise`, `Buffer`/`Uint8Array`,
    plain arrays/`Map`/object literals, and `using`/`Symbol.dispose`.
- Surface avoidable caller friction or un-Pythonic/un-idiomatic APIs as **Low**
  (or **Medium** when ergonomics create common caller footguns), clearly
  distinguished from blocking safety or correctness defects.
