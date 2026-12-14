# Codegen, type identity & backward compatibility

Load this reference when a diff touches `tools/dynwinrt-codegen/`, projection
contracts, type identity, Flat Win32 contracts, `.d.ts`/`.pyi` generation,
public APIs, or anything affecting existing generated bindings.

Related docs:
[`flat-win32-contracts.md`](../../../../docs/architecture/flat-win32-contracts.md),
[`classic-com-abi`](../../classic-com-abi/SKILL.md),
[`ci-packaging-tests.md`](ci-packaging-tests.md).

## Layer boundaries & existing generated bindings

- **IR vs renderer boundary:** Native ABI semantics and contract validation live
  in the core and projection IR layers; renderers consume validated IR and must
  not infer ABI rules.
- **Safe generated bindings `*.abi` / `*.unsafe` isolation:** Keep safe
  generated bindings strictly isolated from `*.unsafe` modules (routing codegen
  FFI plumbing through `*.abi` or internal runtime subpaths) and enforce an
  automated zero-`unsafe`-import check across generated
  `.py`/`.pyi`/`.js`/`.d.ts` files.
- **Backward compatibility & existing generated bindings:** Apply the
  Compatibility Gate in [`SKILL.md`](../SKILL.md) (baseline: latest supported
  published release and previously shipped generated bindings, not an earlier PR
  commit or unreleased feature branch). Audit JS/TS, Python, Classic COM, and
  Flat Win32 for:
  - *Regeneration & consumer compatibility:* renamed/removed exports, altered
    method/property/constructor signatures, tightened `.d.ts`/`.pyi` types,
    changed module/package layouts or entrypoints, snapshot diffs, and
    incremental regeneration over an existing `--output` directory.
  - *Runtime compatibility with previously generated bindings:* core/binding
    changes must not break bindings from earlier `dynwinrt-codegen` versions via
    removed internal helpers, altered signatures, or behavioral regressions.
  - *Justified vs. unjustified breaks:* justified breaks (real ABI,
    memory-safety, or threading fixes) still document compatibility impact and
    migration steps; flag unjustified churn or avoidable consumer breakage as
    **High** or **Medium** and require compatibility preservation or explicit
    justification.

## Type identity, validation parity & codegen fidelity

- **Unified validation across paths:** Fast and general paths (e.g.,
  `DynamicDelegate` vs `SignatureDelegate`) must enforce identical IID checks
  (rejecting `GUID::zeroed()` and reserved COM/WinRT host IIDs), null handling,
  and slot diagnostics (`output N` vs `argument N`). Ensure narrow fast-path
  guards never fall through into looser slow paths that accept invalid inputs or
  diverge in error type/behavior. When registration-time callback checks reject
  `async`/generator or non-callable handlers, audit every higher-level adapter
  wrapper (`onceXxx` / `createOnceEvent`, legacy event adapters) so an
  unvalidated synchronous outer closure cannot silently defeat registration
  checks.
- **Strict host scalar bounds & shared-carrier subsystem gates:** When
  converting host numbers (such as JS `f64`) to fixed-width integers, `char16`,
  or enums, reject `NaN`/`Infinity`, non-integers, out-of-range values, and
  silent truncation rather than using raw casts. Where WinRT and Classic COM
  share a wrapper (e.g., `DynWinRtValue`), every entrypoint must enforce
  carrier-kind guards so COM-only carriers cannot enter WinRT paths (and vice
  versa).
- **Bidirectional WinRT ABI signature parameter order parity:** Where an
  interface has both a reverse callback plan (interface implementations or
  composable overrides) and a forward outbound registration (`super()` base
  dispatch), both must construct `MethodSignature` in identical metadata
  parameter order for interleaved `In`, `Out`, and `OutFill` parameters instead
  of reordering all `In` before `Out`/`OutFill`.
- **Core WinRT type invariants:**
  - Parameterized IID signatures preserve distinct type identities (`Char16`
    `c2` vs `UInt16` `u2`).
  - Manual interface registrations keep contiguous WinMD vtable slots starting
    at `6` and acquire separate QI views across interfaces.
  - `CollectionElementPlan` enforces producer ABI/ownership limits when creating
    collections without over-restricting Windows-returned collections.
  - `IReference<T>` projects natively while `Object` positions stay raw with
    explicit boxing/unboxing (never guessing a WinRT type).
  - `IBuffer` creation uses call-local factories rather than static caches that
    break across apartment teardown.
- **Full-precision host value-type subclasses:** When a Python binding
  subclasses a CPython C-struct builtin (`datetime`, `timedelta`, e.g., 100ns
  `WinRTDateTime` / `WinRTTimeSpan`), `__eq__`/`__ne__`, ordering
  (`__lt__`/`__le__`/`__gt__`/`__ge__`), `__hash__`, and `__bool__` must all use
  the full-precision representation—never delegate in-range sub-microsecond
  instances to base C-struct comparison or truthiness (breaking
  `a == b => (a - b) == 0`, `bool(non_zero)`, and hash consistency).
- **Flat Win32 contracts:** Preserve Flat Win32's separate contract registry,
  `GetLastError()` / status-return contracts, synchronized resource leases, and
  consuming-call semantics.
- **Un-SAL-annotated Win32 metadata fail-closed policy:** Domains whose
  upstream SDK headers lack SAL array/direction annotations (such as
  `gdiplusflat.h` / `Windows.Win32.Graphics.GdiPlus`) must require explicit,
  fingerprint-pinned audited function contracts
  (`requireExplicitFunctionContract: true`) rather than auto-unlocking pointer
  functions when opaque handles are added.
- **Failure-path result policy discipline:** Never apply blanket
  `on_failure = DiscardOwned` overrides to `FreeWith` outputs; default to
  `ResultPolicy::Undefined` on failure and attach explicit `ResultContract`
  discard evidence only when Microsoft Learn guarantees allocation/cleanup on
  failure (e.g., `SHGetKnownFolderPath`).
- **Codegen surface parity:** When changing how a type is accepted or projected,
  audit all surfaces: instance & static methods, paired & standalone property
  setters, event subscriptions (`on*`, `once*`, `subscribe_*`), unambiguous &
  same-arity overloaded constructors, collection helpers (`create`, `indexOf`,
  `set`) and container-typed parameters (`T[]`, `IVector<T>`, `IMap<K, V>`),
  `project_class` vs `project_interface`, and JS vs Python parity. Gate helper
  emission on one shared capability check so unsupported types fail closed
  without unresolved imports or broken calls.
- **Overload dispatch, classifier & runtime-vs-stub parity:** Audit
  multi-parameter/multi-stage overload dispatchers (exact match ->
  QueryInterface probe -> fallback) so local/trailing peer checks never emit
  broad `typeof === 'object'` fallbacks ahead of deferred QI probes and never
  omit exact checks on the final candidate when earlier candidates use QI
  probes. Verify argument classifiers (`JsArgumentKind`) match the full runtime
  domain accepted by `.d.ts`/`.pyi` and `wrap_arg` (`IReference<T>` `null` and
  wrappers, `Uint8Array`/`Buffer`, `BigInt`/safe integers), and keep overload
  deduplication keys consistent across projection, JS, and declaration
  renderers. For Python runtime vs `.pyi` contract alignment, also verify
  positional-only (`/`) vs keyword parameters, `bool`-before-`SupportsIndex`/
  `__index__` (not bare `isinstance(..., int)`), carrier-method compatibility
  across every `ComType` (e.g., `NativeStructArrayRef` using `len()` rather than
  buffer-only `.buffer_count()`), and no double-unwrapping of runtime results.
- **Nominal branding, null safety & declaration fidelity:** Phantom brands in
  `.d.ts` (e.g., `__dynwinrt_delegate`) must be required (never optional `?`) so
  plain `{ _obj }` objects cannot satisfy branded callables. Verify contextual
  callback inference, null-safe `wrap_arg` / element wrapping (`Parameterized` /
  `Delegate` / `Object`), and exact `.d.ts` / `.pyi` and `dts_only` /
  `TYPE_CHECKING` import parity with runtime values—no missing symbols, unused
  runtime `require()`s, or circular top-level imports (including
  eager-destructured `IID_*` / `*_PARAM_TYPES` cycles).

## Local binding generation & output inspection

- **Generate & inspect real outputs:** Whenever a PR changes
  `tools/dynwinrt-codegen/` or runtime/binding projection contracts affecting
  generated bindings, build `dynwinrt-codegen` from the PR branch (using an
  isolated temporary worktree when reviewing read-only, cleaning it up
  afterward), generate bindings for representative real Windows SDK / Win32 /
  WinAppSDK types, inspect the generated `.js`/`.d.ts`/`.py`/`.pyi` files for
  correctness, imports, ergonomics, and backward compatibility, and run targeted
  typechecks (`tsc --strict`, `mypy --strict`, `pyright`, `stubtest`), Python
  syntax (`ast.parse`), or runtime smoke checks when feasible.
- **JS marker scans & syntax checks:** Scan all generated `.js` files for
  residual `__DWRT_REF__` markers alongside `vm.Script` / `node --check` syntax
  checks (fields like `DelegateWrapInfo::create_function` are already wrapped in
  `ref_marker(...)`, and double-wrapping leaks `__DWRT_REF__(__get_X())__`
  syntax errors on classes with delegate constructor params such as
  `Windows.UI.Xaml.PropertyMetadata`).
- **JS module formats & real bundler checks:** Smoke-load (`require()`)
  generated CommonJS modules in Node (especially newly flattened standalone
  interfaces and event-bearing delegate pairs) watching for circular-dependency
  warnings or top-level eager-destructured `IID_*` / `*_PARAM_TYPES` evaluating
  to `undefined` (e.g., unused `IID_*` imports causing eager bare `require()`
  cycles). When adding opt-in modes (e.g., `--module-format esm`,
  `--runtime-classes on-demand`), verify (a) default CJS output is byte-for-byte
  unchanged vs base, and (b) real bundling/loading
  (`esbuild --bundle --format=esm` + Node) validates `sideEffects`, asset/path
  resolution, zero TDZ/circular-init crashes, zero CJS/marker leaks, and `.d.ts`
  private-helper conflict safety.
- **TypeScript declaration emit (`tsc --declaration`):** When `.d.ts` codegen
  introduces unexported ambient helper declarations (e.g.,
  `declare class __NameComposable`), run `tsc --declaration` (not just
  `--noEmit`) on both non-colliding modules and colliding modules with appended
  `export { Impl as Alias };` lines: explicit `export { ... }` disables implicit
  export of top-level `.d.ts` declarations and breaks downstream
  `"declaration": true` consumers with `TS4094`/`TS4118` on inferred return
  types unless the helper has a type-only export
  (`export type { __NameComposable };`).
- **Strict dual-checker Python stub verification:** Run both
  `mypy --strict --no-site-packages` and `pyright` in `"strict"` mode against
  staged runtime stubs (including `dynwinrt/__init__.pyi`) plus negative
  consumer fixtures (`reportUnnecessaryTypeIgnoreComment: "error"`).
