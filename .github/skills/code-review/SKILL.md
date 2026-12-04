---
name: code-review
description: Use when reviewing pull requests, commits, or local diffs in dynwinrt across core Rust, JS/Python bindings, and codegen.
---

# Code review in dynwinrt

Use this skill for PR reviews, commit reviews, and self-reviews in `dynwinrt`.
When a change touches Classic COM, `Windows.Win32.winmd`, native pointers/handles,
or COM codegen, also apply [`classic-com-abi`](../classic-com-abi/SKILL.md).

## Review workflow

1. **Read the actual diff against the base branch**, not just commit titles or PR prose.
   Compare PR description claims, README/architecture docs, and comments against the real implementation.
2. **Trace every changed contract end-to-end** across layers:
   `metadata / TypeMeta -> crates/dynwinrt -> bindings/{js,py} -> codegen project/IR -> renderers (.js/.d.ts/.py/.pyi) -> tests & docs`.
3. **Inspect unmodified callers and sibling sites** when a contract changes (for example,
   overloaded constructors, standalone setters, collection helpers, `project_class` vs
   `project_interface`, and JS vs Python parity).
4. **Check design soundness before details**: challenge narrow special-case patches
   (for example, fixing only void actions or WinUI `DispatcherQueue` when the root cause
   affects all STA/async callers).
5. **Verify CI status down to failing steps** so runner/artifact flakes are distinguished
   from real code regressions.

## High-signal checklist

### 1. COM / WinRT threading, apartments, and async lifecycle
- **Owner-thread invariants:** `GetResults()`, `SetCompleted`, `Cancel()`, and non-agile
  interface calls/releases run on the owning apartment thread across *all* async kinds
  (`IAsyncAction`, `IAsyncOperation<T>`, `*WithProgress`) and both WinUI and non-WinUI STAs.
- **Cancellation & teardown drain:** `IAsyncInfo::Cancel()` is asynchronous. Confirm
  cancellation synchronously disables progress callbacks, awaits native terminal
  completion (with an escape hatch for hung providers), and drains or fails closed before
  `IClosable.close()`, `ProjectedLifetimeScope.close()`, `RoApartment` exit,
  `shutdown_python_callbacks()`, and `atexit`.
- **Scope isolation:** Per-scope cleanup (`ProjectedLifetimeScope`) must not scan
  thread-global state in a way that breaks unrelated concurrent tasks on the same event loop.
- **Locking & reentrancy:** Do not hold Rust mutexes across COM calls (`get_Status`,
  `put_Completed`, `Release`) or Python/JS callbacks. Check reentrant calls from callbacks
  into `wait()`, `close()`, or shutdown gates for self-wait deadlocks.
- **Host↔Rust GC cycles & post-apartment drops:** Trace Python exception `__traceback__`
  -> frame locals -> `#[pyclass]` (`Arc<...>`) -> `Py<PyAny>` cycles. PyO3 classes without
  `__traverse__`/`__clear__` leak COM references permanently and can drop `IUnknown` after
  `RoUninitialize()`. Every Rust owner holding COM pointers must join apartment tracking
  or release explicitly in `finally`.
- **FFI boundary panic safety:** Guard host numeric inputs (timeouts, indices, lengths)
  with checked conversions (`Duration::try_from_secs_f64`, `Instant::checked_add`) so
  out-of-range inputs return language errors instead of panicking across FFI.
- **Repeated / racy calls:** Verify double `toPromise()`, double `cancel()`, re-await
  after cancel/error/escape, and `onProgress()` after terminal/cancel do not corrupt
  shared atomic gates or cached results.

### 2. Ownership, handles, and failure rollback
- **Deterministic release of temporaries:** Outer array `DynWinRtValue` handles (prefer
  `arrayValues()` over `asArray().toValues()`), cast intermediates, and failed projections
  must be released deterministically on both success and failure rather than left to GC.
- **Error-safe rollback:** Cleanup loops (partial-array rollback and trailing unused
  elements) must guard each `.release()` so cleanup failures neither mask the original
  exception nor abort releasing remaining handles.
- **Shared state across wrappers:** Releasing a raw `DynWinRTValue` must not disable an
  independently wrapped projection sharing the same native operation state.

### 3. ABI validation & backend parity
- **Unified validation:** Fast paths and general paths (for example `DynamicDelegate` vs
  `SignatureDelegate`) must enforce identical IID validation (rejecting `GUID::zeroed()`
  and reserved COM/WinRT host IIDs), null handling, and slot diagnostics (`output N` vs
  `argument N`).
- **Fail closed consistently:** Every projection site must gate helper emission on the
  same capability check (`supported_delegate_name` / `is_callable_delegate`) and fall
  back cleanly to raw values without emitting unresolved imports or broken helper calls.

### 4. Codegen, `.d.ts` / `.pyi` typing, and runtime fidelity
- **All input surfaces stay in sync:** When changing how a type is accepted, audit:
  1. instance & static methods;
  2. paired & standalone property setters;
  3. event subscriptions (`on*`, `once*`, `subscribe_*`);
  4. unambiguous *and* same-arity overloaded constructors;
  5. collection helpers (`create`, `indexOf`, `set`) *and* container-typed method/setter
     parameters (`T[]`, `IVector<T>`, `IMap<K, V>`) plus their `dts_only` / `TYPE_CHECKING` imports;
  6. runtime `wrap_arg` / `vector_item_wrap_expr` null handling for `Parameterized` / `Delegate` / `Object`.
- **Nominal branding & TS inference:** Phantom brands (such as `__dynwinrt_delegate`)
  must be required (never optional `?`) so plain `{ _obj }` objects and unbranded views
  cannot satisfy `Omit<Callable, never>`. Verify contextual arrow-function inference and
  negative `@ts-expect-error` checks under `tsc --strict`.
- **Declaration vs runtime parity:** `.d.ts` and `.pyi` types (including inline struct
  types on void notifications) must match actual runtime values delivered by marshaling,
  with no missing imports, unused runtime `require()`s, or circular top-level imports.

### 5. Validation & documentation accuracy
- Confirm tests exercise real strict typecheckers (`tsc --strict`, `mypy --strict`,
  `stubtest`) and native boundaries—not only substring assertions on generated text.
- Confirm README, architecture docs, and PR descriptions accurately match runtime
  behavior (especially failure modes, escape hatches, and legacy compatibility rules).

## Reporting format

- Group findings by severity (**High**, **Medium**, **Low**); skip trivial style nits.
- For each finding, cite exact `path:line`, explain the concrete failure scenario or
  invariant violation, and recommend a clean design-level fix.
- Report CI status accurately (separating infrastructure flakes from code issues) and
  end with a clear merge verdict.
