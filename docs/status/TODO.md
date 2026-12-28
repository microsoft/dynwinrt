# dynwinrt — TODO / Roadmap

Living document as of `3199b7d8`. Newest items first
in each section. Remove shipped items after one release cycle.

## P0 — Release blockers

_None currently. Reserved for crashes on the happy path, data loss, or security issues._

## P1 — Correctness / quality (near-term)

_No open items tracked here._

## P2 — Feature completeness

_No open items tracked here._

## P3 — Developer experience & performance

- [ ] **GUID and Boolean array fast paths (on demand).** WinRT array results
      still convert these elements individually. Add bulk conversion only if
      profiling shows a real workload would benefit.
- [ ] **Python binding follow-ups.** See the [Python checklist](PYTHON_CHECKLIST.md)
      for `winapp` orchestration, repeated Windows App SDK initialization,
      ARM64 WinUI validation, live-object diagnostics, and internal distribution.

## Completed

### Wave 18

- [x] **WinRT struct auto-marshaling.** JS packs or reads a whole struct in one
      native call with `fromFields`, `toFields` or `toStructFields`. `invoke` and
      `invokeAll` accept field arrays or matching structs. Generated JS passes
      arrays for plain-data structs and keeps lifetime scopes for reference fields.
      Python provides `from_fields`, `to_fields` and `to_struct_fields`.
      `invoke` accepts tuples or matching structs directly. Generated Python
      methods and factories pass field tuples and check struct identity on read.

### Preview.27 highlights

- [x] WinRT calls preserve restricted error information before releasing failed
      outputs. JS and Python add desktop HRESULT guidance and expose structured
      diagnostics through `inspectError()` and `inspect_error()`.
- [x] `findWinappsdkBootstrapDll()` and `find_winappsdk_bootstrap_dll()` locate
      restored DLLs without loading them. [Bootstrap initialization](../guides/troubleshooting.md)
      remains explicit.
- [x] JS WinRT `invoke()` / `invokeAll()` and flat Win32 `invoke()` accept plain
      values using the bound parameter types.
- [x] [Classic COM](../guides/windows/classic-com-usage.md) gained late-bound
      dispatch and indexed properties. [Flat Win32](../architecture/flat-win32-contracts.md)
      gained managed tray icons, desktop capture, and fixed-IID COM factories.
- [x] Python static calls combine factory lookup and dispatch. The
      [benchmark analysis](../benchmarks/BENCHMARK_ANALYSIS.md) compares
      representative calls and import times with PyWinRT.

### Runtime and callback guarantees

- [x] [`MethodHandle::invoke_single()`](../../crates/dynwinrt/src/metadata_table/method_handle.rs)
      returns `Option<WinRTValue>` without allocating a result vector on direct
      zero- and one-output paths.
- [x] JS synchronous result delegates use `DelegateThreadingPolicy::OwnerThread`.
      [Direct callbacks](../../bindings/js/src/direct_callback.rs) check
      `TsfnLifecycle` before using the environment; the cleanup hook marks it
      closing and aborts queued dispatch. Cross-thread notifications use a
      bounded queue and propagate enqueue failures.
