# dynwinrt — TODO / Roadmap

Living document as of Wave 22 (`main` at `5c864b8f`). Newest items first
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
      for `winapp` orchestration, interactive ARM64 WinUI validation, and
      internal wheel distribution.

## Completed

### Wave 22

- [x] **[Codegen CLI](../../tools/dynwinrt-codegen/README.md).** Added
      `--version` / `-V` and `-o` for `--output`. `generate --help` groups
      options and top-level help hides internal census commands. npm defaults
      to `js` and rejects `py`; PyPI defaults to `py` and rejects `js`.
      Cargo supports both and defaults to `js`.
- [x] **Metadata and packaging.** Repeat `--winmd` and `--ref` for multiple
      inputs; canonical paths are deduplicated. `search` accepts `--lang`.
      Read-only `search` and `inspect` accept `--folder` and can fall back to
      `DYNWINRT_WIN32_WINMD` for COM and Win32; `generate` cannot. Version 1
      `--spec` files can set stub, wheel, Windows App SDK, and native DLL defaults.

### Wave 21

- [x] **[Flat Win32](../guides/windows/flat-win32-usage.md).** Safe projections
      cover 9,524 / 18,321 eligible exports across 183 namespaces, including
      `GetCurrentProcess`, `GetCurrentThread`, and `GetThreadDescription`.
      The [census](../architecture/flat-win32-contracts.md) reports typed
      `OmissionCode` reasons. CI checks JS/Python parity across all 222 namespaces
      with eligible exports.

### Wave 20

- [x] **[Classic COM](../architecture/classic-com-support.md).** JS and Python
      generate complete safe bindings for 5,699 / 7,929 eligible interfaces.
      Coverage includes every method on `IUIAutomation` through `IUIAutomation6`,
      WMI queries, WIC metadata readers and writers, and Shell `IShellItem2`.
- [x] **Teardown and documentation.** WinRT, Classic COM, and flat Win32 E2E
      runners compare live-owner counts after teardown with their baselines.
      Shorter npm and PyPI READMEs link to detailed guides. Markdown-only PRs
      no longer trigger the [coverage workflow](../../.github/workflows/coverage.yml).

### Wave 19

- [x] **Runtime diagnostics and lifetime.** `getRuntimeDiagnostics()` and
      `get_runtime_diagnostics()` report live owners across WinRT, Classic COM,
      and flat Win32. JS drains Classic COM owners before final apartment exit.
      Python shares compatible Windows App SDK bootstrap calls and rejects
      conflicting settings.
- [x] **WinRT performance.** JS factory handles combine lookup and dispatch.
      Python uses fast paths for object-returning getters and caches return
      types lazily.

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
