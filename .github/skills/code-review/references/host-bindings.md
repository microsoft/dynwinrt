# Host bindings and lifetimes

## Who owns each reference when the call ends?

Trace one real call from the caller's input through conversions, dispatch,
result publication and disposal. For each allocation, box, cast, array,
lease and wrapper, identify the borrower, owner, transfer point and release.
Measure before GC: retention until GC and a permanent leak are different.

| Path | Evidence to seek |
| --- | --- |
| Success | Each temporary stays live through its last use and is released exactly once. The result and borrowed inputs remain usable. |
| Later argument, setter or invocation fails | Earlier temporaries unwind, caller-owned objects survive and the original error is preserved. |
| Result wrapping or cleanup fails | Unpublished outputs retire while their backing is pinned. Cleanup continues for other owners; failed explicit release retains what is needed to retry. |
| Scope exit or repeated disposal | Owners outside the scope survive. Observe final reference counts, resource availability or permits, not just a `release()` call. |

- In JS, `DynWinRtValue.cast()` owns a separate `+1` even on an exact-IID
  fast path; `invokeObj` borrows its input. Count **both** the source and
  cast result. Check when `withOwnedInputs` is omitted. Distinguish a fresh
  box from a caller's raw value or `._obj`; read getters once. Prefer
  `arrayValues()` over leaving an intermediate `asArray()` handle alive.
- Keep receiver, argument, apartment and backing-storage pins through native
  output classification and publication. Check fast getters, setters and
  scheduled calls for the same parent links and leases as general invocation.
  Derived pointers and aliases must not outlive the actual allocation.
- Preserve apartment, borrowed-copy and release state through casts, clones,
  capsules, COM/WinRT bridges and callback outputs. Reject expired callback
  borrows. Hold the lease across dereference; never infer ownership from an
  address. Audit both input and receiver access during synchronous reentry.
- Classify COM-bearing containers without callbacks or TLS error side effects.
  Distinguish null references and scalar-only containers from invalid or
  over-budget shapes. Do not silently discard HRESULT, LastError, affinity,
  release, getter or conversion failures.

## Can teardown strand a caller?

- Distinguish cancellation requested, native terminal state, host notification
  and task/promise settlement. Pause between completion and delivery, then
  close the scope or apartment. Verify every waiter settles exactly once or
  teardown fails explicitly and can be retried. A status flag alone is not
  evidence that the host received the result.
- Exercise cancellation before start, while active and after completion when
  supported. Check repeated waits, cancellation and progress registration.
  Use a controlled gate and bounded waits, not scheduler timing. See
  [native cancellation and apartment rules](rust-abi-ffi.md).
- Register only fully initialized projections. Keep long-lived implementation
  handles and self-managed temporaries out of ambient scopes. Use
  `releaseProjected` to untrack JS projections on early release. Test nested
  scopes, unrelated tasks on the same loop and `disposeAsync()` waiting on
  its own or an ancestor's active `run()` callback.
- Check cycles across runtimes, including exception tracebacks retaining
  Python frames through Rust owners. Verify traversal/clearing and ensure
  COM references are released on their owner before apartment teardown.

## Python / PyO3

- Before `py.detach` / `detach_native`, drop `PyRef`/`PyRefMut` borrows and
  snapshot mutable input. Do not run Python coercions under Rust locks.
  After reattachment recheck shutdown and lifecycle state. A detached
  read-modify-write needs a mutation lease or generation check before commit.
- Check indirect QI, agility probes, early errors, callback rollback and
  `Drop`/`tp_dealloc`. Detach for native COM/OLE or loader-lock cleanup when
  attached, but keep Python-backed storage cleanup attached. The GIL does
  not protect native state across detachment.
- Synchronize shared registries and lazy caches on free-threaded builds.
  A root lock does not exclude sibling `memoryview` writers. Require immutable
  exact `bytes` where retained counted buffers depend on immutability. Keep
  `PyCapsule` names alive through deallocation, even after adoption.
- Normalize integer/flag inputs once; reject booleans where required and
  validate the exact integer, not subclass comparisons. Check buffer length
  atomically at native use, including after reentrant `__index__`.
- For `WinRTDateTime` and `WinRTTimeSpan`, compare exact ticks, arithmetic,
  ordering, equality, hash and truthiness, not just formatted output. Test
  reflected operators, subclasses and a spoofed `__class__`. A base method
  can still pass the subclass to a callback such as `tzinfo.utcoffset`;
  check the actual offset, `fold` and value written to WinRT.
- Check cold imports in fresh processes. Avoid eager subsystem initialization
  and reading a partially initialized module during concurrent first use.

## JS / N-API

- Use native class tags and checked `with_ref` / `with_mut` access, not
  `instanceof` or unguarded `napi_unwrap` as native proof. Guard zero-AddRef
  receivers against reentrant `release()` through post-call bookkeeping.
  Retaining a JS buffer does not prevent detachment or resizing.
- Track TSFN event-loop references, JS callback roots and COM owners
  separately. Check LIFO environment cleanup registration before allocating
  callback references, publication after successful wrapping and disposal
  setup, and rollback on failure. Long-lived weak TSFNs must not keep Node
  alive. Abandonment must settle or consume `napi_deferred`.
- Check cross-realm promises, rejected thenables and host-modified constructors
  without relying on single-realm `instanceof` or causing unhandled rejections.

Keep WinAppSDK bootstrap paths explicit and errors actionable. Treat idiomatic
host APIs and reduced boilerplate as advisory unless callers face a concrete
correctness or lifetime problem.
