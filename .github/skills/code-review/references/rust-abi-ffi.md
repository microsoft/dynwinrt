# Rust ABI, FFI safety & COM/WinRT lifecycle

Load this reference when a diff touches `crates/dynwinrt/src/`, `unsafe` Rust,
`libffi`, Classic COM, WinRT interface implementations/delegates, COM/WinRT
apartments, threading, async lifecycle, or host C-API / N-API native bridges.

Related docs:
[`classic-com-abi`](../../classic-com-abi/SKILL.md),
[`classic-com-support.md`](../../../../docs/architecture/classic-com-support.md),
[`classic-com-raw-unsafe.md`](../../../../docs/architecture/classic-com-raw-unsafe.md),
[`classic-com-contract-evidence-registry.md`](../../../../docs/architecture/classic-com-contract-evidence-registry.md),
[`winrt-interface-implementations.md`](../../../../docs/architecture/winrt-interface-implementations.md).

## `unsafe` Rust, FFI memory safety & cross-arch ABI (`x64` / `i686` / `arm64`)

- **FFI panic & unwind safety:** Never panic or unwind across `extern "system"`
  or host FFI boundaries; convert failures into HRESULTs or language errors.
- **Checked numeric, duration & size conversions:** Guard host-supplied numbers
  (timeouts, indices, lengths, capacities) with checked arithmetic and
  conversions (e.g., `Duration::try_from_secs_f64`, `Instant::checked_add`)
  before allocation or pointer arithmetic.
- **`libffi` call storage, native layout & structured buffers:** Verify
  argument/result storage outlives the `libffi` invocation, struct alignment
  and packing match the native Windows ABI, and mutable/shared pointer aliasing
  rules hold. Flag any raw `libffi_sys::ffi_call` writing into
  `&mut libffi_sys::ffi_sarg` / `ffi_arg`: on 64-bit Windows (LLP64), `c_long`
  is 4 bytes while libffi writes an 8-byte (`usize`) register slot for integer
  returns smaller than `usize`, causing a 4-byte stack buffer overrun
  (`0xc0000409` under `/GS` in release builds); require `libffi::low::call` /
  `cif.call` (which use `MaybeUninit<usize>`). When parsing or validating
  host-supplied structured buffer descriptors (e.g., PEP 3118 `T{...}`),
  propagate enclosing byte-order/packing mode (`@` vs `<`/`=`) into nested
  structs and treat standard/packed (`<`/`=`) fields and structs as alignment
  `1` rather than natural alignment, so mixed packed/native formats cannot
  false-match naturally aligned native WinRT/COM struct layouts or accept
  `@`-only codes (`n`/`N`) in standard mode.
- **Raw pointer provenance & slice invariants:** Derive interior raw pointers
  only *after* `Box::into_raw` (never retain `&mut` or raw pointers across a
  `Box` move), verify `slice::from_raw_parts` byte and element lengths satisfy
  `<= isize::MAX` (especially `u32 -> usize` conversions on 32-bit `i686`), and
  zero the uninitialized `[old_size..new_size]` tail of grown Win32/COM
  allocations (`IMalloc::Realloc` / `HeapReAlloc` without `HEAP_ZERO_MEMORY`)
  before exposing it via `slice::from_raw_parts` (avoiding Rust UB and heap
  disclosure).
- **`Send` / `Sync` safety proofs:** Audit manual `unsafe impl Send/Sync` and
  raw-pointer wrappers for thread affinity, aliasing, and drop-thread invariants.
- **Cross-architecture portability (`x64` / `i686` / `arm64`):** Check `i686`
  `stdcall` calling conventions and pointer-width assumptions (`usize` vs
  `u32`/`u64`, pointer/handle truncation or sign extension). Remember that
  `if cfg!(target_pointer_width = "64")` still typechecks both branches on
  `i686`—use `#[cfg(target_pointer_width = ...)]` for 64-bit `usize` literals
  (including inside `#[cfg(test)]`, which plain
  `cargo check --target i686-pc-windows-msvc` misses).
- **Host C-API slot error contracts & finalization portability:** Verify raw
  C-API slots (e.g., CPython `bf_getbuffer`) initialize required output fields
  (such as `view->obj = NULL`) before *every* early return or failure path
  rather than assuming callers zero-initialize output structs. On Windows
  CPython 3.11–3.15, `Py_IsFinalizing()` is only available under `Py_3_13+` and
  `_Py_IsFinalizing` is not exported from `python311.lib`/`python312.lib`;
  teardown/release quarantine paths (such as `bf_releasebuffer` and COM handle
  drops) that must survive interpreter finalization need an `atexit`-driven
  finalization flag rather than relying solely on `Py_IsFinalizing()` or
  linking `_Py_IsFinalizing`.
- **N-API native class identity:** Handwritten bridges must use tag-checked
  `native_class_ref::with_ref` / `with_mut`, never JavaScript `instanceof`,
  constructor names, or unguarded `napi_unwrap`.

## COM / WinRT threading, apartments & async lifecycle

- **Owner-thread invariants:** Non-agile COM/WinRT calls and releases—including
  `GetResults()`, `SetCompleted`, and `Cancel()`—run on the owning apartment
  thread across all async shapes (`IAsyncAction`, `IAsyncOperation<T>`,
  `*WithProgress`) and both WinUI and non-WinUI STAs. When a binding
  intentionally downgrades a handle to non-agile (e.g., a mutable collection
  whose underlying COM wrapper answers `QI(IAgileObject)`), verify derived
  views (`cast()` / `QI` / `GetView` / `First`) cannot silently re-upgrade
  agility back to `true` via a fresh `IAgileObject` probe.
- **COM aggregation outer agility & self-release pin consistency:** When an
  aggregated COM outer is non-agile (`agile == false`), its `QueryInterface`
  must explicitly reject `IAgileObject` and `IMarshal` with `E_NOINTERFACE`
  rather than forwarding to `inner` (otherwise an agile inner leaks agility and
  defeats apartment-bound ownership/weak-ref checks). Verify every outer
  implementation that forwards to `inner` (both override-hosting `DynamicOuter`
  and no-override `GenericOuter`) consistently pins a strong reference across
  dispatch and `IInspectable`/`QueryInterface` forwarding to prevent mid-call
  self-release UAF.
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
  `shutdown_python_callbacks()`, and `atexit`. When final apartment teardown
  (`RoUninitialize`/`CoUninitialize`) or scope disposal both prunes
  thread-retained COM handles (e.g., `retained_cancelled`) and checks an
  unsettled-cancelled guard, verify both use the exact same settled predicate
  (avoiding windows where `completion.is_completed()` flips before
  `on_complete` updates `confirmed_terminal`) and that teardown cannot proceed
  while any retained COM reference on that thread remains unpruned (prune after
  or re-check retained emptiness before `RoUninitialize`). Every per-thread
  apartment-teardown drain (`drain_com_apartment_*`) that `std::mem::take`s a
  registry batch must re-insert remaining un-drained entries on error rather
  than `?`-short-circuiting and dropping them (which strands
  `tracked_live_handles > 0` and stalls retries on the foreign-drop barrier
  timeout).
- **Locking & callback reentrancy:** Never hold Rust mutexes across COM calls
  (`get_Status`, `put_Completed`, `Release`) or host callbacks, and check
  reentrant calls from callbacks into `wait()`, `close()`, or shutdown gates for
  self-wait deadlocks. In Python COM wrappers, verify `IUnknown::Release()` and
  `QueryInterface()` are never invoked while holding an internal `Mutex` or the
  Python GIL—move COM drops and QI outside locks and inside `detach_native`
  (e.g., `take_com_list`, `from_interface_array`, `malloc_realloc`,
  `malloc_get_size`). When a lifecycle manager (such as `ComApartment`) uses
  `#[pyclass(frozen)]` plus an internal `Mutex` unlocked across teardown/drain
  callbacks (unlike `&mut self` `RoApartment`, which gets PyO3's automatic
  `Already borrowed` guard), require an explicit `closing` / thread-local
  re-entrancy guard before invoking teardown drains so re-entrant `close()`
  fails closed instead of recursing (`RecursionError`), deadlocking on drain
  barriers, or uninitializing COM mid-drain.
- **FFI panic boundaries, host-safe diagnostics & unwind-guarded drops:**
  Verify runtime production crates (`crates/dynwinrt`, `bindings/js`,
  `bindings/py`) contain no raw `eprintln!`/`println!`/`eprint!`/`print!`
  macros—broken or closed `stderr` pipes in GUI/Electron/detached hosts panic
  inside `std::io::stdio::_eprint` and fastfail across FFI boundaries; route
  diagnostics through `dynwinrt::diagnostics::stderr_ln!` / `write_stderr_line`.
  Wrap FFI callbacks and callback `Drop`s with `catch_ffi_unwind` /
  `drop_ffi_unwind` / `GuardedDrop` so panicking panic payloads cannot
  double-panic out of raw `std::panic::catch_unwind`.
- **Repeated & racy lifecycle calls:** Verify double `toPromise()`, double
  `cancel()`, re-await after cancel/error/escape, and `onProgress()` after
  terminal/cancel do not corrupt shared atomic gates or cached results.

For Python GIL detachment, free-threaded Python, Node teardown hooks, handle
ownership rollback, and `ProjectedLifetimeScope` semantics, also read
[`host-bindings.md`](host-bindings.md).
