# Rust ABI, FFI and native lifecycle

## Can an invalid call reach the native slot?

- Start from the exact native type and parameter contract, not the host
  representation. Check pointer depth, direction, nullability, count vs
  capacity, layout, valid outputs and ownership on each return status.
  Apply [classic-com-abi](../../classic-com-abi/SKILL.md) for native ABI work.
- Exercise a valid descriptor and its nearest invalid neighbor through the
  affected direct, libffi, prepared and dynamic paths. Count dispatches with
  ABI-correct slots or a pre-dispatch hook. Rejection must occur **before**
  the call, with the intended error and no mutation or ownership transfer.
- Repeat the same input cold and after a public lookup such as
  `TypeHandle::iid()` warms the cache. A hit does not prove a closed signature.
  Check arity, open arguments, missing or zero required IIDs and nested
  struct fields. Verify a permissive lookup cannot authorize stricter use.
- For WinRT pass, fill and receive arrays, check declared and supplied
  element descriptors even at length zero. Keep exact struct identity and
  documented storage aliases without conflating generic identities. Verify
  slot order and `out_is_last` assumptions against the actual ABI.
- Check `x64`, `i686` and `arm64` where widths or calling conventions matter:
  `stdcall` vs `cdecl` on x86, pointer vs integer widths, floats, GUIDs, homogeneous
  aggregates and by-value vs indirect structs. Compile test code as well as
  production code; `cfg!` still typechecks both branches. Distinguish
  cross-compilation from executing on the target.

## Is every read and write valid?

- Check alignment, packing, stride and field offsets recursively. For PEP 3118
  `T{...}` propagate enclosing byte order and packing; standard-size fields
  do not automatically have native alignment. Check integer conversions,
  durations, allocation products and `isize::MAX` slice limits before use.
- Place slots in stable storage before deriving writable pointers. Derive
  interior pointers after `Box::into_raw`, keep argument lvalues distinct
  from output storage and keep both live through `ffi_call`. Never write
  through a live shared reference.
- Native writes can reintroduce uninitialized padding into a zeroed buffer.
  Use aligned `MaybeUninit` storage. Trace extraction, copies, equality and
  hashing: read initialized fields, never turn an entire padded stride into
  a `usize` or `&[u8]`. Check internal and tail padding with equal fields and
  different padding, plus a changed-field control. Passing tests cannot
  prove that uninitialized bytes were never read.
- On Windows LLP64, `c_long` is 32 bits but a narrow libffi return can
  require a full register. Verify `libffi::low::call` / `cif.call` or
  equivalent correctly sized and aligned return storage. Check grown
  allocations are initialized before exposing new bytes to a host.
- Preserve the native failure before cleanup can change TLS `IErrorInfo`
  or LastError. Validate output ownership independently of success. In
  flat Win32, `FreeWith` is not evidence that a failure output is valid;
  require explicit `ResultContract` evidence before `DiscardOwned`.
- Do not unwind through FFI, including callback destructors. Check
  `catch_ffi_unwind`, `drop_ffi_unwind` or `GuardedDrop` where appropriate.
  Use `dynwinrt::diagnostics` rather than panicking print macros in hosts
  with closed streams. C-API error paths must initialize required fields
  such as `Py_buffer.obj`; check symbol availability on supported hosts.

## Who may call, reenter or release?

- Verify every `unsafe impl Send/Sync` against aliasing, concurrent access,
  thread affinity and the final drop thread. Synchronize shared native
  storage in the core, including apparently read-only copies that mutate
  OLE `SAFEARRAY` lock state. Allow supported same-thread reentry, fail
  closed on conflicting access and wake waiters on lock-mode changes.
- Trace non-agile calls and releases through explicit STA/MTA, implicit MTA
  and externally initialized apartments. Managed depth zero does not imply
  no owner. Compare the full owner token (thread, apartment category and
  managed epoch) through filters, aliases and drains. Derived views must not
  discard affinity imposed by the binding. Check for stale factory reuse
  across apartment teardown and reinitialization (for example, `IBuffer`).
- Non-agile aggregated outers must reject `IAgileObject` and `IMarshal`.
  Pin the outer across forwarding, including `QueryInterface`, so a reentrant
  callback cannot destroy the receiver mid-call.
- Keep callbacks, COM probes, callback-capable destructors and blocking OS
  work out of critical sections. `windows_core::Error::new` and `HRESULT::ok`
  can touch TLS error state and invoke COM; translate pure errors after
  unlocking. Release `RwLock` guards before recursive cache lookup and never
  publish partially constructed entries.
- For aggregate storage, keep leases through native access. Retire owners
  after unlocking, invalidate aliases by the affected field epochs and
  reject thread-affine close under active borrows. Exercise reentry through
  reads, snapshots, dispatch and cleanup, not only writes.

## Can cancellation or shutdown lose work?

- `IAsyncInfo::Cancel` is a request. Check native completion, retained-owner
  pruning and [host delivery](host-bindings.md) separately. Use one settled
  predicate for pruning and teardown. Verify progress stops, outstanding
  work drains or blocks teardown, and any escape for hung providers keeps
  native storage safe.
- Gate shutdown against new callbacks and recursive close. A failed drain
  must preserve unprocessed entries for retry. Exercise scope disposal,
  apartment exit and interpreter finalization with pending work.
- For IOCP, discarding unsubmitted work must return file leases, buffers and
  quota permits immediately. Submitted work keeps OS-owned storage through
  completion; verify retirement when the result is consumed or discarded.
  Cover immediate and queued completion and join workers before closing the port.
- Keep socket and file sentinels distinct; a zero socket can be valid.
  Do not schedule Winsock teardown on `WSANOTINITIALISED`.
