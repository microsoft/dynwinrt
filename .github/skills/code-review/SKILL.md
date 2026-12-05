---
name: code-review
description: Use when reviewing pull requests, commits, or local diffs in dynwinrt across core Rust, JS/Python bindings, codegen, and release/CI tooling.
---

# Code review in dynwinrt

Use this skill for PR reviews, commit reviews, and self-reviews in `dynwinrt`.

**Anti-anchoring rule:** The checklist below is a floor, not a ceiling. Inspect
the changed files first, load every matching architecture doc or skill from the
routing table, and derive review invariants directly from the actual diff rather
than forcing every change through recent bug patterns.

## Subsystem routing

| Changed area | Read before reviewing |
| --- | --- |
| Classic COM (`crates/dynwinrt/src/com*.rs`, `bindings/js/src/com*.rs`, `tools/dynwinrt-codegen/src/codegen/com/`) | [`classic-com-abi`](../classic-com-abi/SKILL.md), [`classic-com-support.md`](../../../docs/architecture/classic-com-support.md), [`classic-com-raw-unsafe.md`](../../../docs/architecture/classic-com-raw-unsafe.md) & [`classic-com-contract-evidence-registry.md`](../../../docs/architecture/classic-com-contract-evidence-registry.md) |
| Flat Win32 (`crates/dynwinrt/src/win32*.rs`, `bindings/js/src/win32*.rs`, `tools/dynwinrt-codegen/src/codegen/win32/`) | [`flat-win32-contracts.md`](../../../docs/architecture/flat-win32-contracts.md) |
| WinRT interface implementations & delegates (`winrt_implementation/`, `delegate*.rs`, `native_callback.rs`) | [`winrt-interface-implementations.md`](../../../docs/architecture/winrt-interface-implementations.md) |
| JS N-API internals & lazy system helpers (`bindings/js/src/`, `crates/dynwinrt/src/system_helpers.rs`) | [`javascript-binding-internals.md`](../../../docs/architecture/javascript-binding-internals.md) & [`lazy-system-helpers.md`](../../../docs/architecture/lazy-system-helpers.md) |
| CI, packaging & release (`eng/`, `.github/workflows/`, `bindings/*/scripts/`) | Artifact, wheel, PE import-table, and `classify_changes.py` contracts |

## Review workflow

1. **Read the actual diff against the base branch**, not just commit titles or PR
   prose. Compare PR description claims, README/architecture docs, and comments
   against the real implementation.
2. **Route to subsystem docs first** and derive the invariants that the changed
   code must uphold.
3. **Trace every changed contract end-to-end** across layers:
   `metadata / TypeMeta -> crates/dynwinrt -> bindings/{js,py} -> codegen project/IR -> renderers (.js/.d.ts/.py/.pyi) -> tests & docs`.
4. **Inspect unmodified callers and sibling sites** whenever a contract changes
   (for example, overloaded constructors, standalone setters, collection helpers,
   `project_class` vs `project_interface`, and JS vs Python parity).
5. **Audit re-reviews and rebases as fresh risk surfaces:** Review fix-up
   commits on subsequent rounds with full rigor (fixes often introduce new
   concurrency or ownership bugs), and when a PR rebases across concurrent
   `main` changes, inspect the intersection of their invariants (e.g., GIL
   detachment × buffer protocol, implicit MTA × async drain).
6. **Challenge design soundness before details** and inspect CI status down to
   individual failing steps so infrastructure/artifact flakes are separated from
   real regressions.

## High-signal checklist

### 1. Architecture, design & layer boundaries
- **Root-cause fixes over special-case patches:** Challenge narrow workarounds
  (e.g., fixing only void actions or WinUI `DispatcherQueue` when the root cause
  affects all async/STA callers).
- **Subsystem separation:** Keep WinRT, Classic COM, and Flat Win32 semantic
  models, contract registries, and entrypoints separate; the `@microsoft/dynwinrt`
  root entrypoint stays WinRT-only.
- **IR vs renderer boundary:** Native ABI semantics and contract validation live
  in the core and projection IR layers; renderers consume validated IR and must
  not infer ABI rules.
- **Fail closed on incomplete contracts:** Reject unsupported shapes or fall back
  cleanly to raw handles whenever metadata, layout, or ownership contracts are
  incomplete.
- **Backward compatibility & public surface:** Check for unintended breaking
  changes to public runtime APIs, subpath exports, generated module layouts, or
  error semantics.
- **Consumer ergonomics & idiomatic host style (advisory trade-off check):**
  Evaluate new or changed public APIs, generated projections, and samples from
  an end-user perspective—not as a rigid blocker when ABI safety requires
  explicitness, but as a deliberate design trade-off. Prefer low-boilerplate
  defaults (e.g., implicit MTA, opt-in scopes, actionable errors) and idiomatic
  host conventions: Pythonic style in Python (`snake_case`, native
  `list`/`dict`/`bytes`/`UUID`/`datetime`/`None`, standard protocols such as
  `Sequence`/`MutableMapping`/`Awaitable`/`with` context managers and the
  buffer protocol, clean `.pyi` typing) and idiomatic JS/TS in Node
  (`camelCase`, `Promise`, `Buffer`/`Uint8Array`, plain arrays/`Map`/object
  literals, `using`/`Symbol.dispose`). Surface avoidable caller friction or
  un-Pythonic/un-idiomatic APIs as **Low** (or **Medium** when ergonomics
  create common caller footguns), clearly distinguished from blocking
  safety/correctness defects.

### 2. `unsafe` Rust, FFI memory safety & cross-arch ABI (`x64` / `i686` / `arm64`)
- **FFI panic & unwind safety:** Never panic or unwind across `extern "system"`
  or host FFI boundaries; convert failures into HRESULTs or language errors.
- **Checked numeric, duration & size conversions:** Guard host-supplied numbers
  (timeouts, indices, lengths, capacities) with checked arithmetic and
  conversions (e.g., `Duration::try_from_secs_f64`, `Instant::checked_add`)
  before allocation or pointer arithmetic.
- **`libffi` call storage & native layout:** Verify argument/result storage
  outlives the `libffi` invocation, struct alignment and packing match the native
  Windows ABI, and mutable/shared pointer aliasing rules hold.
- **Raw pointer provenance & slice invariants:** Derive interior raw pointers
  only *after* `Box::into_raw` (never retain `&mut` or raw pointers across a
  `Box` move), and verify `slice::from_raw_parts` byte and element lengths
  satisfy `<= isize::MAX` (especially `u32 -> usize` conversions on 32-bit
  `i686`).
- **`Send` / `Sync` safety proofs:** Audit manual `unsafe impl Send/Sync` and
  raw-pointer wrappers for thread affinity, aliasing, and drop-thread invariants.
- **Cross-architecture portability (`x64` / `i686` / `arm64`):** Check `i686`
  `stdcall` calling conventions and pointer-width assumptions (`usize` vs
  `u32`/`u64`, pointer/handle truncation or sign extension).
- **Host C-API slot error contracts:** Verify raw C-API slots (e.g., CPython
  `bf_getbuffer`) initialize required output fields (such as `view->obj = NULL`)
  before *every* early return or failure path rather than assuming callers
  zero-initialize output structs.
- **N-API native class identity:** Handwritten bridges must use tag-checked
  `native_class_ref::with_ref` / `with_mut`, never JavaScript `instanceof`,
  constructor names, or unguarded `napi_unwrap`.

### 3. COM / WinRT threading, apartments & async lifecycle
- **Owner-thread invariants:** Non-agile COM/WinRT calls and releases—including
  `GetResults()`, `SetCompleted`, and `Cancel()`—run on the owning apartment
  thread across all async shapes (`IAsyncAction`, `IAsyncOperation<T>`,
  `*WithProgress`) and both WinUI and non-WinUI STAs. When a binding
  intentionally downgrades a handle to non-agile (e.g., a mutable collection
  whose underlying COM wrapper answers `QI(IAgileObject)`), verify derived
  views (`cast()` / `QI` / `GetView` / `First`) cannot silently re-upgrade
  agility back to `true` via a fresh `IAgileObject` probe.
- **Apartment identity, implicit MTA & shutdown gates:** With implicit MTA
  leaving `managed_apartment_depth() == 0` by default, audit `depth > 0` gates
  (e.g., `callback_native_argument`, tracking fast paths) so zero-boilerplate
  and external-apartment callers never fall back to `owner = None` or lose
  non-agile owner checks and post-finalization quarantine. Ownership tokens
  (e.g., `NativeOwner`) must combine thread, OS apartment category
  (`CoGetApartmentType` STA vs MTA), and managed STA epoch so external
  `CoInitializeEx(STA)` / `CoUninitialize()` transitions cannot alias
  `sta_epoch == 0` across MTA↔STA boundaries; when upgrading from a single key
  (`ThreadId`) to a composite token, verify every filter, equality check, and
  drain path compares the full token rather than downgrading to a single field
  (such as `.thread()`). Never guard cross-runtime async completion shutdown
  with an unlocked boolean check (e.g., `python_callback_available()` outside
  the callback gate), which races with `atexit` / `Py_FinalizeEx`.
- **Cooperative cancellation & teardown drain:** `IAsyncInfo::Cancel()` is
  asynchronous. Confirm cancellation synchronously disables progress callbacks,
  awaits native terminal completion (with an escape hatch for hung providers),
  and drains or fails closed before `IClosable.close()`,
  `ProjectedLifetimeScope.close()`, `RoApartment` exit,
  `shutdown_python_callbacks()`, and `atexit`.
- **Per-scope isolation:** Per-scope cleanup (e.g., `ProjectedLifetimeScope`)
  must not scan thread-global state in a way that disrupts unrelated concurrent
  tasks on the same event loop.
- **Locking & callback reentrancy:** Never hold Rust mutexes across COM calls
  (`get_Status`, `put_Completed`, `Release`) or host callbacks, and check
  reentrant calls from callbacks into `wait()`, `close()`, or shutdown gates for
  self-wait deadlocks.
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
- **Host↔Rust GC cycles & post-apartment drops:** Trace host↔Rust retention
  cycles (e.g., Python exception `__traceback__` -> frame locals -> `#[pyclass]`
  `Arc` -> `Py<PyAny>` without `__traverse__`/`__clear__`), which leak COM
  references permanently and can drop `IUnknown` after `RoUninitialize()`. Every
  Rust owner holding COM pointers must join apartment tracking or release
  explicitly in `finally`.
- **Repeated & racy lifecycle calls:** Verify double `toPromise()`, double
  `cancel()`, re-await after cancel/error/escape, and `onProgress()` after
  terminal/cancel do not corrupt shared atomic gates or cached results.

### 4. Ownership, handles, error handling & fail-closed rollback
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

### 5. Type identity, validation parity & codegen fidelity
- **Unified validation across paths:** Fast paths and general paths (e.g.,
  `DynamicDelegate` vs `SignatureDelegate`) must enforce identical IID validation
  (rejecting `GUID::zeroed()` and reserved COM/WinRT host IIDs), null handling,
  and slot diagnostics (`output N` vs `argument N`). Ensure a narrow fast-path
  guard cannot silently fall through into a looser slow path that accepts
  invalid inputs or diverges in error type or behavior across entrypoints.
- **Core WinRT type invariants:**
  - Parameterized IID signatures preserve distinct type identities (e.g.,
    `Char16` `c2` vs `UInt16` `u2`).
  - Manual interface registrations keep contiguous WinMD vtable slots starting
    at `6` and acquire separate QI views across interfaces.
  - `CollectionElementPlan` applies producer ABI/ownership limits when creating
    collections without over-restricting Windows-returned collections.
  - `IReference<T>` projects natively while `Object` positions stay raw with
    explicit boxing/unboxing (never guessing a WinRT type).
  - `IBuffer` creation uses call-local factories rather than static caches that
    break across apartment teardown.
- **Flat Win32 contracts:** Preserve Flat Win32's separate contract registry,
  `GetLastError()` / status-return contracts, and synchronized resource leases
  and consuming-call semantics.
- **Codegen surface parity:** When changing how a type is accepted or projected,
  audit every surface: instance & static methods, paired & standalone property
  setters, event subscriptions (`on*`, `once*`, `subscribe_*`), unambiguous &
  same-arity overloaded constructors, collection helpers (`create`, `indexOf`,
  `set`) and container-typed parameters (`T[]`, `IVector<T>`, `IMap<K, V>`),
  `project_class` vs `project_interface`, and JS vs Python parity. Gate helper
  emission on one shared capability check so unsupported types fail closed
  without unresolved imports or broken calls.
- **Nominal branding, null safety & declaration fidelity:** Phantom brands in
  `.d.ts` (e.g., `__dynwinrt_delegate`) must be required (never optional `?`) so
  plain `{ _obj }` objects cannot satisfy branded callables. Verify contextual
  callback inference, null-safe `wrap_arg` / element wrapping (`Parameterized` /
  `Delegate` / `Object`), and exact `.d.ts` / `.pyi` and `dts_only` /
  `TYPE_CHECKING` import parity with runtime values—no missing symbols, unused
  runtime `require()`s, or circular top-level imports.

### 6. Packaging, native imports, `test-hooks` isolation & security
- **Binary & import-table hygiene:** Production `.node` and `.pyd` artifacts
  must not leak `test-hooks` exports or add unintended static/delay PE DLL
  imports; lazy system helpers must load via `LOAD_LIBRARY_SEARCH_SYSTEM32` and
  stay green under `npm run test:imports` and `verify-runtime-artifact.mjs`.
- **Untrusted input boundaries:** Check untrusted buffer lengths, offsets, WinMD
  metadata, and CLI/CI paths against integer overflow, arbitrary pointer
  adoption, and path or command injection.

### 7. Validation, test truthfulness & documentation accuracy
- **Real typecheckers & truthful native tests:** Confirm tests exercise real
  strict typecheckers (`tsc --strict` with `skipLibCheck: false` and no
  `[key: string]: any` or `strict: false` escape hatches in declaration stubs,
  `pyright` strict mode, `mypy --strict`, and `stubtest`), negative fail-closed
  and `@ts-expect-error` checks, and truthful native boundaries (complete
  vtables/QI rather than substring-only checks or silent skips).
- **Fail-closed test gates & environment portability:** When adding or
  tightening `DYNWINRT_REQUIRE_*` gates, tool/metadata resolvers, or E2E
  scripts, verify: (a) explicitly configured tool or metadata paths
  (`DYNWINRT_TSC`, `DYNWINRT_PYRIGHT`, `DYNWINRT_TEST_PYTHON`,
  `DYNWINRT_WINDOWS_WINMD`, `DYNWINRT_WIN32_WINMD`) fail fast even when
  `DYNWINRT_REQUIRE_*` is unset rather than silently skipping; (b) sibling
  tests and companion E2E runners honor pinned metadata env vars and the new
  requirement flags instead of hardcoding machine SDK paths or silently
  returning; and (c) enabling a local type-check gate neither introduces hidden
  network or internal-proxy dependencies (such as unisolated `pip install` or
  hardcoded internal registry URLs) nor assumes uniform `.js` vs `.cmd`/`.exe`
  invocation without checking.
- **Apartment-isolated tests:** Tests requiring a truly uninitialized COM
  apartment must run in a separate subprocess because in-process tests may
  retain a process-wide MTA.
- **Documentation & PR accuracy:** Confirm README, architecture docs, and PR
  descriptions match observed runtime behavior, failure modes, escape hatches,
  and compatibility boundaries.

## Reporting format

- Group findings by severity (**High**, **Medium**, **Low**); skip trivial
  formatting nits, and place non-blocking consumer-ergonomics or idiomatic
  Python/JS API suggestions under **Low** (or **Medium** if they invite common
  caller footguns).
- For each finding, cite exact `path:line`, explain the concrete failure mechanism
  or invariant violation, and recommend a clean design-level fix.
- Report CI status accurately down to failing steps (separating infrastructure
  flakes from code defects) and end with a clear merge verdict.
