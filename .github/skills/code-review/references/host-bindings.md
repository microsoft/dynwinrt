# Host bindings, ownership & ergonomics

Load this reference when a diff touches `bindings/js/`, `bindings/py/`,
`crates/dynwinrt/src/system_helpers.rs`, handle ownership, lifetime scopes,
error handling, WinAppSDK bootstrap, or public host-facing APIs and samples.

Related docs:
[`javascript-binding-internals.md`](../../../../docs/architecture/javascript-binding-internals.md),
[`lazy-system-helpers.md`](../../../../docs/architecture/lazy-system-helpers.md),
[`rust-abi-ffi.md`](rust-abi-ffi.md).

## Python & Node runtime lifecycle

- **Python GIL detachment, finalizer drops & invocation pins:**
  - Before `py.detach` / `detach_native`, drop `PyRef`/`PyRefMut` borrows (or
    use `#[pyclass(frozen)]`), never retain slices/pointers into mutable Python
    buffers (`bytearray` / `memoryview`), and never execute Python dunders or
    coercions while holding internal Rust mutexes.
  - After re-acquiring the GIL, re-check lifecycle and shutdown gates (e.g.,
    `ensure_python_callbacks_open()`, execution state). Never replace an
    exclusive `&mut self` across `Python::detach` with an unguarded
    `try_borrow()` clone -> detach -> `try_borrow_mut()` whole-object `replace`
    + `drop(old)`—hold an explicit in-flight mutation lease (e.g.,
    `DynWinRTImplementation::with_native`) or re-validate generation/ownership
    before commit. Audit indirect COM `QueryInterface` / `IAgileObject` callers
    (collection, array, struct coercion/probing) as well as direct method calls
    for GIL deadlocks.
  - Owner-thread `Drop`/`tp_dealloc`, callback-output rollback, and early `?`
    error paths releasing COM/OLE resources (`Release`/`VariantClear`/
    `PropVariantClear`/`SafeArrayDestroy`) or calling OS-lock-acquiring cleanup
    such as Win32 `FreeLibrary` (DLL loader lock ↔ GIL deadlock) must detach the
    GIL when attached (`PyGILState_Check() != 0`) while keeping Python-backed
    storage (e.g., `PyBackedBytes`) attached. Invocation receiver, argument, and
    apartment pins must stay alive through native output classification and
    ownership publication, and pinned outputs/return values must drop *before*
    releasing the leases/pins that keep their backing storage alive.
- **Free-threaded Python (`gil_used = false`) & C-API lifetimes:** Under
  free-threaded Python (3.13t/3.14t/3.15t), module/class-level lazy caches,
  generated registries, and shared mutable `#[pyclass]` or Python state require
  explicit synchronization. For `PyCapsule` interop (`PyCapsule_New` /
  `PyCapsule_SetName`), any heap-allocated `CString` backing a custom
  `capsule->name` must strictly outlive `capsule_dealloc` and never be freed
  early on `adopt=True`—CPython does not copy capsule names, and under
  `3.14t`/`3.15t` `repr(cap)` (`capsule_repr`) reads `capsule->name`
  concurrently without holding Rust locks (UAF).
- **Free-threaded CPython (`3.14t`/`3.15t`) buffer aliasing:** Relaxed atomic
  loads and root critical sections do not synchronize against concurrent
  sibling `memoryview` writes; require immutable exact-`bytes` backing for
  retained counted-buffer builders.
- **CPython version-dependent eager stdlib side-effects:** Avoid top-level
  `importlib.metadata` (which triggers `email -> socket -> WSAStartup()` on
  CPython 3.11–3.12); verify lazy DLL and subsystem isolation in fresh
  subprocesses across supported Python versions.
- **Node N-API callback lifetimes, env cleanup & Promise/Realm hygiene:**
  Separately track TSFN event-loop ref/unref (`weak`/unref so long-lived TSFNs
  do not keep the event loop alive), JS callback GC strong refs, and native COM
  refs; ensure abandonment paths settle or consume `napi_deferred`. Register
  `napi_add_env_cleanup_hook` in LIFO order before allocating callback refs and
  insert live handles into thread-local env cleanup maps (`ENVIRONMENTS` /
  `COM_SINK_ENVIRONMENTS`) only after `into_instance(env)` and
  `attach_symbol_dispose` succeed (disposing/disconnecting on failure). Avoid
  trusting host-mutated `globalThis.Promise`/`.constructor` or single-realm
  `instanceof Promise`, and verify cross-realm rejected thenables emit no
  spurious `unhandledRejection`.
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

- **Zero-callback container ownership classification:** Classify COM-bearing
  containers with zero COM callbacks and zero TLS `IErrorInfo` side effects,
  balancing both sides: fail closed on unsupported, invalid, or over-budget tags
  (never fail-open to `owner = None`), yet distinguish null interface slots and
  pure-scalar nested containers (via parent-ownership gating and bounded
  pure-ABI inspection) so non-COM round-trips work without COM initialization
  and do not drain on STA exit.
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
  ownership or parent-lifetime bookkeeping (e.g., `memory_buffer_parent`
  attachment on `IMemoryBuffer::CreateReference`) is added to
  `DynWinRTMethodHandle::invoke` / `invoke_all`, audit fast-path entrypoints
  (`get_obj`, `invoke_i32`, `invoke_hstring`, `invoke_scheduled`) so fast paths
  do not bypass it.
- **Zero-`AddRef` borrowed receivers under synchronous host reentrancy:**
  Zero-`AddRef` receiver fast paths (especially in `napi-rs`, where
  `napi_unwrap` does not enforce runtime `&self` vs `&mut self` exclusivity)
  must guard the receiver—not only arguments—against synchronous host
  reentrancy calling `receiver.release()` (via an interior-mutable in-flight
  borrow guard or deferred drop), covering both the native vtable call and any
  post-call raw-pointer bookkeeping (e.g., `attach_memory_buffer_parent`).
- **Complete receiver boundary coverage & interop carrier provenance:** When a
  runtime attaches state/context invariants (e.g., borrowed-copy idle/poison
  state or apartment affinity) to COM/WinRT handles, audit *every* receiver
  boundary (`cast`/`try_cast`, `to_capsule`/`from_capsule`,
  `to_winrt`/`from_winrt`, `set_error_info`, allocators, sink callback
  outputs)—not only `invoke`—and ensure interop carriers (`PyCapsule`,
  cross-layer value bridges, `Clone`, derived `cast()` views) retain that
  provenance instead of stripping it and allowing state laundering.
- **`ProjectedLifetimeScope` tracking atomicity, isolation & untrack sync:**
  Populate all native handles/fields on a wrapper before registering it with
  `ProjectedLifetimeScope` so partial init or tracking failures cannot leak;
  isolate independently owned long-lived handles (e.g.,
  `DynWinRtImplementationHandle.value`) and self-managed internal temporaries
  (e.g., transient `MapView` snapshots) via `withoutProjectedLifetimeScope`; and
  untrack on deterministic early release (e.g., `releaseProjected`, never bare
  `_obj.release()`). In JS `ProjectedLifetimeScope.run()` + `disposeAsync()`,
  check for self-wait across the active `AsyncLocalStorage` `runEntry` ancestor
  chain so `scope.run(async () => await scope.disposeAsync())` (or awaiting a
  managed ancestor's `disposeAsync()`) fails closed instead of deadlocking.
- **Borrowed vs owned discipline:** Never promote borrowed pointers or handles
  into owned wrappers without explicit ownership transfer, and never double-free
  transferred resources.
- **Callback-borrowed raw pointer scoping & lock-held dereference:** Tie raw
  pointers borrowed from native callbacks to an active callback scope
  invalidated on every exit path (normal return and exception), and hold the
  storage lock/lease across the native dereference in pointer-reading helpers
  (`copy_callback_*`) so concurrent `release()` cannot race freed memory.
- **JS & Python TOCTOU / reentrancy hazards:**
  - Capture JS initializer/option properties once into locals before validation
    and native writes (preventing stateful-getter TOCTOU).
  - Normalize Python integer/flag inputs once via exact built-in
    `int.__int__(operator.index(v))` after rejecting `bool` (defeating
    `int`-subclass `__lt__`/`__gt__`/`__and__`/`__int__` spoofing).
  - Forward atomic `expected_length` to `DynWin32.*data_pointer` for both
    counted and fixed-size buffers so `__index__()` shrinkage or free-threaded
    mutation cannot bypass pre-checks.
  - Guard host aggregate storage with non-blocking `try_lock` busy checks
    across *all* public read, write, snapshot, and result paths so synchronous
    native callbacks fail fast instead of deadlocking.
- **No silent error swallowing or over-broad error remapping:** Scrutinize
  `let _ = ...`, catch-all handlers, and broad remaps (`Err(_) => TypeError`)
  that discard `HRESULT`, `GetLastError()`, or cleanup failures—or disguise
  released-handle, COM `HRESULT`, or property-getter failures as generic type
  errors—where the underlying error must propagate or fail closed.
- **Explicit WinAppSDK bootstrap:** Keep bootstrap DLL selection explicit
  (`bootstrap_dll_path` or `WINAPPSDK_BOOTSTRAP_DLL_PATH`); never auto-discover
  paths, and return errors instead of panicking on missing paths, invalid
  versions, or DLL/export failures.

## Consumer ergonomics & idiomatic host style (advisory trade-off check)

- Evaluate new/changed public APIs, generated projections, and samples from an
  end-user perspective—not as a rigid blocker when ABI safety demands
  explicitness, but as a deliberate design trade-off.
- Prefer low-boilerplate defaults (implicit MTA, opt-in scopes, actionable
  errors) and idiomatic conventions: Python (`snake_case`, native
  `list`/`dict`/`bytes`/`UUID`/`datetime`/`None`, `Sequence`/`MutableMapping`/
  `Awaitable`/`with`/buffer protocols, clean `.pyi`) and JS/TS (`camelCase`,
  `Promise`, `Buffer`/`Uint8Array`, plain arrays/`Map`/objects,
  `using`/`Symbol.dispose`).
- Surface avoidable friction or un-idiomatic APIs as **Low** (or **Medium** if
  they create common caller footguns), distinct from blocking safety defects.
