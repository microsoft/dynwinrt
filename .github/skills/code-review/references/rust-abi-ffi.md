# Rust ABI, FFI safety & COM/WinRT lifecycle

Load this reference when a diff touches `crates/dynwinrt/src/`, `unsafe` Rust,
`libffi`, Classic COM, WinRT interface implementations/delegates, COM/WinRT
apartments, threading, async lifecycle, or host C-API / N-API native bridges.

Related docs:
[`classic-com-abi`](../../classic-com-abi/SKILL.md),
[`classic-com-support.md`](../../../../docs/architecture/classic-com-support.md),
[`classic-com-raw-unsafe.md`](../../../../docs/architecture/classic-com-raw-unsafe.md),
[`classic-com-generated-unsafe.md`](../../../../docs/architecture/classic-com-generated-unsafe.md),
[`classic-com-contract-evidence-registry.md`](../../../../docs/architecture/classic-com-contract-evidence-registry.md),
[`winrt-collections.md`](../../../../docs/architecture/winrt-collections.md),
[`winrt-interface-implementations.md`](../../../../docs/architecture/winrt-interface-implementations.md).

## `unsafe` Rust, FFI memory safety & cross-arch ABI (`x64` / `i686` / `arm64`)

- **FFI panic & unwind safety:** Never panic or unwind across `extern "system"`
  or host FFI boundaries; convert failures into HRESULTs or language errors.
- **Checked numeric, duration & size conversions:** Guard host-supplied numbers
  (timeouts, indices, lengths, capacities) with checked arithmetic and
  conversions (e.g., `Duration::try_from_secs_f64`, `Instant::checked_add`)
  before allocation or pointer arithmetic.
- **`libffi` call storage, `MaybeUninit` padding & LLP64 return slots:** Verify
  argument/result storage outlives the `libffi` call, struct alignment/packing
  match the Windows ABI, and inline FFI struct buffers use aligned
  `[MaybeUninit<u8>; N]` (never `[u8; N]`) so uninitialized native padding stays
  valid across Rust moves/clones. Derive writable FFI output pointers via `&mut`
  (`ptr::from_mut`/`as_mut_ptr`) only *after* placing slots in stationary
  storage, keeping FFI argument lvalues separate so `cif.call` never mutates
  through a live `&` borrow. Flag raw `libffi_sys::ffi_call` writing into
  `&mut libffi_sys::ffi_sarg` / `ffi_arg`: on 64-bit Windows (LLP64), `c_long`
  is 4 bytes while libffi writes an 8-byte (`usize`) register slot for smaller
  integer returns, causing a 4-byte stack overrun (`0xc0000409` under `/GS` in
  release); require `libffi::low::call` / `cif.call` (`MaybeUninit<usize>`).
- **Structured buffer descriptor validation:** When parsing host-supplied
  structured formats (e.g., PEP 3118 `T{...}`), propagate enclosing
  byte-order/packing mode (`@` vs `<`/`=`) into nested structs and treat
  standard/packed (`<`/`=`) fields and structs as alignment `1` rather than
  natural alignment, preventing false matches against naturally aligned native
  WinRT/COM structs or `@`-only codes (`n`/`N`) in standard mode.
- **Raw pointer provenance & slice invariants:** Derive interior raw pointers
  only *after* `Box::into_raw` (never retain `&mut` or raw pointers across a
  `Box` move), verify `slice::from_raw_parts` byte/element lengths satisfy
  `<= isize::MAX` (especially `u32 -> usize` on `i686`), and zero the
  uninitialized `[old_size..new_size]` tail of grown Win32/COM allocations
  (`IMalloc::Realloc` / `HeapReAlloc` without `HEAP_ZERO_MEMORY`) before
  exposing via `slice::from_raw_parts` (avoiding UB and heap disclosure).
- **`Send` / `Sync` safety proofs:** Audit manual `unsafe impl Send/Sync` and
  raw-pointer wrappers for thread affinity, aliasing, and drop-thread invariants.
- **Cross-architecture portability & direct-dispatch parity (`x64` / `i686` /
  `arm64`):** Check `i686` `stdcall` calling conventions and pointer-width
  assumptions (`usize` vs `u32`/`u64`, truncation/sign extension). On custom
  direct-dispatch fast paths (`Direct*`), verify x64/ARM64/x86 `stdcall`
  width/register parity (`i64`/`u64`, by-value `GUID`, float args),
  parameter-order guards (`out_is_last`), and TLS `IErrorInfo` capture strictly
  before failed-output `Release`. `if cfg!(target_pointer_width = "64")` still
  typechecks both branches on `i686`—use `#[cfg(target_pointer_width = ...)]`
  for 64-bit `usize` literals, including inside `#[cfg(test)]` (missed by plain
  `cargo check --target i686-pc-windows-msvc`).
- **Host C-API slot error contracts & finalization portability:** Raw C-API
  slots (e.g., CPython `bf_getbuffer`) must initialize required output fields
  (such as `view->obj = NULL`) before *every* early return/failure path rather
  than assuming caller zero-initialization. On Windows CPython 3.11–3.15,
  `Py_IsFinalizing()` requires `Py_3_13+` and `_Py_IsFinalizing` is not exported
  from `python311.lib`/`python312.lib`; teardown quarantine paths (e.g.,
  `bf_releasebuffer`, COM handle drops) need an `atexit`-driven flag.
- **N-API native class identity:** Handwritten bridges must use tag-checked
  `native_class_ref::with_ref` / `with_mut`, never JavaScript `instanceof`,
  constructor names, or unguarded `napi_unwrap`.
- **Core-driven invalidation epochs:** When host bindings retain input
  pointee/buffer owners for native aggregates, prune retained owners strictly
  from core per-field invalidation epochs (not root pointer type or global call
  completion) so read-only inputs sharing an output struct layout (e.g., DPAPI
  `CRYPT_INTEGER_BLOB`) never suffer UAF on reuse and partial-prepare failures
  stay exact.
- **IOCP & handle-sentinel discipline:** Never hold registry locks across
  blocking OS syscalls; keep IOCP handles open until after all workers join
  (bounded wait + wake); distinguish `INVALID_SOCKET` (`usize::MAX`, socket `0`
  is valid) from `INVALID_HANDLE_VALUE` / `NULL`; and do not mark
  `pending_teardown` on `WSANOTINITIALISED` (`10093`).

## COM / WinRT threading, apartments & async lifecycle

- **Owner-thread invariants:** Non-agile COM/WinRT calls and releases
  (`GetResults()`, `SetCompleted`, `Cancel()`) run on the owning apartment
  thread across all async shapes (`IAsyncAction`, `IAsyncOperation<T>`,
  `*WithProgress`) and both WinUI and non-WinUI STAs. When a binding downgrades
  a handle to non-agile (e.g., a mutable collection whose COM wrapper answers
  `QI(IAgileObject)`), derived views (`cast()` / `QI` / `GetView` / `First`)
  must not re-upgrade agility back to `true` via a fresh `IAgileObject` probe.
- **COM aggregation outer agility & self-release pins:** Non-agile aggregated
  outers (`agile == false`) must explicitly reject `IAgileObject` and `IMarshal`
  with `E_NOINTERFACE` instead of forwarding to `inner` (preventing agile inners
  from leaking agility). Every outer forwarding to `inner` (both override-hosting
  `DynamicOuter` and no-override `GenericOuter`) must pin a strong reference
  across dispatch and `IInspectable`/`QueryInterface` forwarding to prevent
  mid-call self-release UAF.
- **Implicit MTA & `depth == 0` gates:** With implicit MTA leaving
  `managed_apartment_depth() == 0` by default, audit `depth > 0` gates so
  zero-boilerplate and external-apartment callers never fall back to
  `owner = None` or lose non-agile owner checks and post-finalization
  quarantine.
- **Composite ownership tokens & shutdown gates:** Ownership tokens (e.g.,
  `NativeOwner`) must combine thread, OS apartment category
  (`CoGetApartmentType` STA vs MTA), and managed STA epoch so external
  `CoInitializeEx(STA)` / `CoUninitialize()` cannot alias `sta_epoch == 0`; when
  upgrading from `ThreadId` to a composite token, verify every filter, equality
  check, and drain compares the full token rather than downgrading to
  `.thread()`. Never guard cross-runtime completion shutdown with an unlocked
  boolean (e.g., `python_callback_available()` outside the gate), which races
  with `atexit` / `Py_FinalizeEx`.
- **Cooperative cancellation & settled-predicate drain:** `IAsyncInfo::Cancel()`
  is asynchronous: synchronously disable progress callbacks, await native
  terminal completion (with an escape hatch for hung providers), and drain or
  fail closed before `IClosable.close()`, `ProjectedLifetimeScope.close()`,
  `RoApartment` exit, `shutdown_python_callbacks()`, and `atexit`. Where
  teardown (`RoUninitialize`/`CoUninitialize`) or scope disposal prunes
  thread-retained handles (e.g., `retained_cancelled`) and checks an
  unsettled-cancelled guard, both must share one settled predicate (avoiding
  `completion.is_completed()` vs `confirmed_terminal` windows) and never proceed
  while any retained COM reference on that thread remains unpruned.
- **Error-preserving apartment teardown drains:** Every per-thread
  apartment-teardown drain (`drain_com_apartment_*`) that `std::mem::take`s a
  registry batch must re-insert remaining un-drained entries on error rather
  than `?`-short-circuiting and dropping them (which strands
  `tracked_live_handles > 0` and stalls retries on the foreign-drop barrier
  timeout).
- **Locking, `RwLock` caches & callback reentrancy:** Never hold Rust mutexes
  across COM calls (`get_Status`, `put_Completed`, `Release`, `QueryInterface`)
  or host callbacks, and check reentrant callbacks into `wait()`, `close()`, or
  shutdown gates for self-wait deadlocks. In Python COM wrappers, move
  `IUnknown::Release()` and `QueryInterface()` outside internal mutexes and
  inside `detach_native`. When caching parsed metadata behind `RwLock`, drop
  read guards before recursing or acquiring write locks (preventing
  writer-starvation self-deadlock) and never cache partial cycle-in-progress
  entries. Lifecycle managers using `#[pyclass(frozen)]` plus an unlocked
  internal `Mutex` across teardown drains (e.g., `ComApartment`, unlike
  `&mut self` `RoApartment`) need an explicit `closing` / thread-local
  re-entrancy guard so re-entrant `close()` fails closed instead of recursing
  (`RecursionError`), deadlocking on drain barriers, or uninitializing COM
  mid-drain.
- **Callback-capable / thread-affine destructor lock reentrancy:** Never drop
  `Arc<OwnedResource>` or invoke callback-capable cleanup (e.g.,
  `DestroyWindow` / `WM_DESTROY`) while holding aggregate, resource, or host
  mutexes; extract retired owners into a caller-owned `Vec` dropped strictly
  after lock release, fail fast on thread-affine close or exclusive access
  under any active borrow (any thread), and reject callback-capable cleanups as
  owned aggregate output fields.
- **Pure probes & locked paths — zero implicit `windows_core::Error` /
  `IErrorInfo` side effects:** `windows_core::Error::new` and `HRESULT::ok()`
  implicitly invoke `RoOriginateErrorW` + `GetErrorInfo` (mutating TLS
  `IErrorInfo` and triggering COM `Release`). Pure ABI probes and code holding
  internal Rust mutexes must use pure-Rust decoders/error enums and map to
  Windows errors only after unlocking.
- **Core-level synchronization for shared native storage:** GIL detachment
  (`detach_native`) enables true concurrent native execution even on standard
  GIL CPython (3.11–3.13), not just `3.14t`/`3.15t`. Every read, copy, and
  dispatch path over non-thread-safe Win32/OLEAUT32 storage (e.g.,
  `VariantCopy`/`SafeArrayCopy`/`SafeArrayAccessData` mutating
  `SAFEARRAY.cLocks`) must synchronize in the shared core inner (not just one
  host-binding read path), permitting same-thread COM callback reentrancy,
  failing closed cross-thread during active native dispatch, and calling
  `notify_all()` on lock-mode escalation (e.g., `0 -> 1`).
- **FFI panic boundaries, host-safe diagnostics & unwind-guarded drops:**
  Production runtime crates (`crates/dynwinrt`, `bindings/js`, `bindings/py`)
  must contain no raw `eprintln!`/`println!`/`eprint!`/`print!` macros (closed
  `stderr` pipes in GUI/Electron/detached hosts panic inside
  `std::io::stdio::_eprint` and fastfail across FFI); route diagnostics through
  `dynwinrt::diagnostics::stderr_ln!` / `write_stderr_line`. Wrap FFI callbacks
  and callback `Drop`s with `catch_ffi_unwind` / `drop_ffi_unwind` /
  `GuardedDrop` so panicking payloads cannot double-panic out of raw
  `std::panic::catch_unwind`.
- **Repeated & racy lifecycle calls:** Verify double `toPromise()`, double
  `cancel()`, re-await after cancel/error/escape, and `onProgress()` after
  terminal/cancel do not corrupt shared atomic gates or cached results.

For Python GIL detachment, free-threaded Python, Node teardown hooks, handle
ownership rollback, and `ProjectedLifetimeScope` semantics, also read
[`host-bindings.md`](host-bindings.md).
