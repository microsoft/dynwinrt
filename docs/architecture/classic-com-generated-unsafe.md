# Generated High-Level Unsafe COM Companions

This document defines how dynwinrt-codegen exposes metadata-derived Classic COM
methods that cannot satisfy the complete safe projection contract but can be
executed through the semantic-unsafe or raw-ABI runtime.

## Decision

The ordinary `generate` command performs capability classification
automatically. Users do not select a `raw` projection mode and do not need to
know the classification before generation.

Codegen emits the highest supported API level under a distinct public identity:

```text
safe complete              -> IFoo
unsafe outbound companion  -> IFooUnsafe
manual-contract method     -> IFooUnsafe + required strategies
runtime blocked method     -> support report only
```

Unsafe output is never substituted for a safe symbol with the same name. Safe
generation never imports or falls back to raw APIs.

## Why this builds on Phase 1

The completed raw Phase 1 implementation supplies:

- aligned owned and bounded external memory;
- pointer slots and pointer depths through caller storage;
- natural C-POD struct/union descriptors;
- outbound by-value, pointer, Out, InOut, and direct-return ABI;
- managed/raw COM reference transitions;
- explicit standard cleanup operations; and
- x64/i686 MSVC C ABI evidence.

Generated unsafe companions hide interface registration, IID, inheritance,
absolute slots, calling convention, architecture selection, and signature
construction. They do not remove the caller's responsibility for any fact that
metadata does not contain.

## Output layout (JS & Python)

JavaScript (`--lang js`, manifest version **8**, support schema **14**):

```text
generated/
└── com/
    ├── .dynwinrt-com-manifest.json      # version: 8
    ├── _com_runtime.js
    ├── index.js / index.mjs / index.d.ts
    ├── windows/win32/ui/shell/
    │   ├── ITaskbarList3.js
    │   └── ITaskbarList3.d.ts
    └── unsafe/
        ├── windows/win32/ai/machine-learning/win-ml/
        │   ├── IWinMLEvaluationContextUnsafe.js
        │   └── IWinMLEvaluationContextUnsafe.d.ts
        ├── index.js / index.mjs / index.d.ts
        ├── runtime.js / runtime.d.ts
        ├── package.json
        └── support.json                 # schemaVersion: 14
```

Python (`--lang py`, manifest version **2**, support schema **14**):

```text
generated/
├── pyproject.toml                       # PEP 517 metadata when --emit-wheel is enabled
└── com/
    ├── .dynwinrt-com-py-manifest.json   # version: 2
    ├── py.typed
    ├── _com_runtime.py / _com_runtime.pyi
    ├── __init__.py / __init__.pyi       # safe exports only (never exports *Unsafe)
    ├── windows/win32/...
    └── unsafe/
        ├── __init__.py / __init__.pyi   # PEP 562 lazy index (public runtime types + unique *Unsafe)
        ├── _runtime.py / _runtime.pyi   # PointerOutput, HandleOutput, InterfaceReplacement,
        │                                # UnsafeOwnedPointer, UnsafeOwnedMemoryView,
        │                                # UnsafeInterfaceReplacementResult, UnsafeFailureOutput,
        │                                # UnsafeFailedHandle, DynComUnsafeError,
        │                                # DynComUnsafeExceptionGroup
        ├── support.json                 # schemaVersion: 14 (included in PEP 517 wheel RECORD)
        └── windows/win32/ai/machine-learning/win_ml/
            ├── __init__.py / __init__.pyi
            ├── i_win_ml_evaluation_context_unsafe.py
            └── i_win_ml_evaluation_context_unsafe.pyi
```

Rules:

- `generated/com/index.{js,mjs,d.ts}` and `generated/com/__init__.{py,pyi}` export only safe classes and values.
- `generated/com/unsafe/index.{js,mjs,d.ts}` and `generated/com/unsafe/__init__.{py,pyi}` export only `*Unsafe` companions and v2 unsafe runtime types.
- Safe generated modules import `@microsoft/dynwinrt/com/abi` (JS) or `dynwinrt.com` + `dynwinrt.com.abi` (Python); unsafe companions import `@microsoft/dynwinrt/com/unsafe` (JS) or `dynwinrt.com.unsafe` (Python).
- The WinRT roots (`@microsoft/dynwinrt`, `dynwinrt`) and Tier-1 safe COM surfaces (`@microsoft/dynwinrt/com`, `dynwinrt.com`) remain free of unsafe companion symbols.
- Both JS and Python companions are rendered from the same language-neutral IR in `tools/dynwinrt-codegen/src/codegen/com/unsafe_ir/{mod,plan}.rs` (`javascript.rs` and `python.rs` serialize validated plans without inferring ABI semantics).
- Wave 8 classifier fixes (`effective_pointer_depth >= 2` for `PWSTR*`/`LPVOID*` outputs, eliminating `nested_pointer_lifetime` leakage on 1-field Win32 handle structs, and modeling direct pointer/handle returns) eliminate all unmodeled raw fallbacks (`unmodeledManualContract` / legacy `UnsafeRawCall` = 0 across pinned Win32Metadata 71.0.14-preview).
- a safe-complete interface does not need a duplicate unsafe companion unless a
  future explicit diagnostic feature requests one.
- safe and unsafe module paths use the same lowercase/kebab (JS) or snake_case (Python) namespace mapping
  as canonical WinRT output. Class names preserve their metadata spelling.
- generated imports are relative between canonical modules. The safe root
  barrel omits ambiguous short exports while both deep modules remain
  available.
- In Python `--emit-wheel`, `com/unsafe/support.json` is automatically packaged in the wheel `RECORD` (accessible via `importlib.resources.files(...)`), and `IFooUnsafe.support` embeds an immutable `MappingProxyType` snapshot. `--no-pyi` removes both safe and `com/unsafe/**/*.pyi` stubs.

## Class and method naming

The unsafe boundary is carried by the module path and class suffix:

```js
import { IWinMLEvaluationContextUnsafe } from "./generated/com/unsafe/index.js";
```

Methods keep their natural projected names:

```js
context.getValueByName(...);
```

Parameter names retain their metadata spelling apart from identifier sanitization
and escaping JavaScript reserved or strict-mode restricted binding names (for
example, `var` becomes `var_`). Generation rejects transformed parameter collisions
and clashes with generated implementation bindings instead of emitting ambiguous
arguments. JavaScript argument expressions and TypeScript declarations use the
same escaped names.

Do not emit a class without the `Unsafe` suffix for an unsafe projection. Method names
need an `Unsafe` suffix only if safe and unsafe methods are ever placed on the
same class; the preferred design keeps them in separate companion classes.

`Contoso.A.IFoo` and `Contoso.B.IFoo` therefore generate:

```text
com/unsafe/contoso/a/IFooUnsafe.js
com/unsafe/contoso/b/IFooUnsafe.js
```

If an unsafe class short name is globally unique in `support.json`, the unsafe
barrel exports it. If multiple namespaces use that short name, the barrel omits
the ambiguous export and consumers use the deep module path. Incremental
generation recomputes uniqueness from all retained support entries, so either
generation order converges to identical barrels. Removing one root restores
the remaining unique short export.

Every executable method declaration includes `@unsafe` documentation.
Non-executable methods and their exact classifier reasons remain visible in
`support.json`.

## Classification

Codegen uses the same capability classifier as `com-capability-census`.

Runtime aggregate descriptors use the architecture keys `x86`, `x64`, and `arm64`.
Census and support-report target keys remain `i686`, `x64`, and `arm64`; this
serialization boundary does not change the native layouts or target capabilities.

### Safe complete

The complete inherited interface passes the existing safe semantic projection.
Generate the existing safe class and no unsafe replacement.

PR4 resolves previously rejected overload groups only after every member has a
fully validated normal COM call plan. Colliding JavaScript arity/shapes or
projected buffers receive explicit
`<camelName>AtSlot<absoluteVtableSlot>` names for every member, with no
ambiguous unsuffixed method. Existing distinguishable dispatch stays
unchanged; collisions with projected members and synthesized/dynamic-IID/
non-normal groups still fail closed. Renderers consume the selected IR names
without guessing runtime types or native semantics.

This promotes 24 raw-metadata-complete interfaces, bringing complete safe
coverage to **5,721 / 7,929** and leaving **2,208** incomplete interfaces.
Promoted interfaces receive no duplicate unsafe companion. Native ABI,
conversion, lifetime, and raw-runtime capabilities remain unchanged, and
PR3's copy-only facades remain excluded from complete safe coverage.
Already-supported safe output remains byte-identical, so PR4 needs no
additional manifest version.

### Raw metadata complete

Metadata contains every fact needed to express the outbound ABI through Phase 1
raw primitives. Generate an executable `*Unsafe` companion without requiring a
user contract.

The companion may still require:

- a COM object acquired by another API;
- execution in the current valid apartment;
- caller-created native storage; or
- explicit cleanup after the call.

These requirements are represented in the method signature and documentation.

### Raw manual contract

The outbound ABI can be executed, but metadata does not prove one or more of:

- output ownership;
- allocator or cleanup;
- count/capacity/actual relationship;
- handle ownership;
- typed interface InOut old/new ownership and replacement semantics;
- opaque pointee meaning;
- nested pointer lifetime; or
- externally supplied pointee storage.

Stage 2 emits these methods only with direct validated inputs and strongly typed
required trailing option objects. Missing facts are never filled with a guessed
default.

Examples:

```ts
// Direct pointee / counted-buffer inputs + required trailing output options matching each SDK contract
ctx.bindValue(descriptorMemory);
const bindingDesc = ctx.getValueByName(nameMemory, { ownership: 'borrowed' });
using ownedStr = shellItem2.getString(pkeyMemory, { ownership: 'coTaskMem' });
using propStore = shellItem2.getPropertyStore(0, iidPropStoreMemory, { ownership: 'com', as: IPropertyStore });
const dxgiParent = dxgiObject.getParent(iidFactoryMemory, { ownership: 'com', iid: IID_IDXGIFactory });
using bitmap = extractImage.extract({ cleanup: 'deleteObject' });
// ID3DX11FFT::ForwardTransform uses a caller-supplied *ppOutputBuffer UAV unchanged
using replaced = fft.forwardTransform(inputUav, { owner: outputUavOwner, mode: 'unchanged' });
```

Each parameter requirement is derived independently from the shared classifier.
Every portable manual-contract parameter resolves to a closed strategy plan
(pointee, counted buffer, pointer output, handle output, or interface
replacement); IID, slot, signature, registration, and native argument ordering
remain generated.

### Raw runtime blocked

Do not emit an executable method when the current target cannot express its ABI.
Record the method and blocker in `support.json`.

An interface may receive a partial outbound unsafe companion containing only
callable methods. Partial companions are never used to implement a COM
interface.

## Call versus implementation

Outbound calls may be generated per method because invoking one known vtable
slot does not require the runtime to execute other slots.

JavaScript COM implementation requires a complete contiguous callback vtable:

```text
outbound unsafe call  -> method-level capability is allowed
interface implement   -> complete interface validation remains mandatory
```

Generated unsafe companions do not add raw callback implementation.

## Generated API shape

An unsafe companion wraps an existing managed native value:

```ts
export declare class IWinMLEvaluationContextUnsafe extends _ComDisposableBase {
  private constructor();

  static from(
    value: DynWinRtValue | { readonly nativeValue: DynWinRtValue },
  ): IWinMLEvaluationContextUnsafe;
  static readonly iid: WinGuid;
  static readonly support: UnsafeInterfaceSupport;
  readonly nativeValue: DynWinRtValue;

  release(): void;
  dispose(): void;
  /** @unsafe Manual outbound ABI. Missing facts: external_pointee_storage, pointee_missing_layout. Required contracts: pDescriptor:pointee. */
  bindValue(pDescriptor: DynComRawMemory | DynComRawPointer): void;
  /** @unsafe Manual outbound ABI. Missing facts: external_pointee_storage, missing_allocator, missing_output_ownership, pointee_missing_layout. Required contracts: pDescriptor:pointerOutput. */
  getValueByName<
    const O extends PointerOutputOption<'raw' | 'borrowed' | 'coTaskMem' | 'bstr' | 'localAlloc' | 'globalAlloc' | 'safeArray' | 'com'>
  >(
    Name: DynComRawMemory | DynComRawPointer,
    options: O,
  ): PointerOutputResult<O>;
  /** @unsafe Metadata-complete outbound ABI. */
  clear(): void;
}
```

The implementation internally owns:

- interface registration;
- method signature construction;
- architecture-specific aggregate descriptors;
- native argument conversion; and
- invocation of the correct absolute slot.

Scalar, Boolean, `bigint`, GUID, enum, BSTR, and HSTRING inputs use their exact
natural projections where available. Pointer-shaped caller storage is
`DynComRawMemory | DynComRawPointer`; by-value aggregates remain branded
`DynWinRtValue` values created by the Phase 1 layout API. Native argument order
is preserved. Out and InOut slots remain caller-visible even when HRESULT
failure throws.

Native `isize` and `usize` are distinct generated conversions. Inputs require
`bigint` and use `DynCom.isize()` / `DynCom.usize()`. Direct results use
`DynCom.toIsizeBigint()` / `DynCom.toUsizeBigint()`, which accept only I32/U32
on i686 and I64/U64 on 64-bit targets. Generated code never converts a
pointer-width value through a JavaScript `number`.

`from()` performs QueryInterface and owns the resulting `+1`. `release()` is
deterministic and idempotent; finalization remains a fallback. The companion
does not silently adopt or clean up caller-owned raw slots.

## Generated strategy runtime

Every unsafe package contains shared, byte-identical `runtime.js` and
`runtime.d.ts` (importing `@microsoft/dynwinrt/com/unsafe`). The unsafe
CJS/ESM/declaration barrels export only the v2 result owners and option/result
types (all legacy v1 strategy wrapper classes such as `UnsafePointee`,
`UnsafeCountedBuffer`, `UnsafeRawCall`, `UnsafePointerOutput`,
`UnsafeHandleOutput`, and `UnsafeInterfaceReplacement` are removed):

- `UnsafeOwnedPointer` — owns CoTaskMem, BSTR, LocalAlloc, GlobalAlloc, and
  SAFEARRAY pointer outputs, exposes `.pointer`, `.ownership`, `.released`,
  `.view(size, alignment)`, `.release()`, `.dispose()`, and `[Symbol.dispose]()`;
- `UnsafeOwnedHandle` — dedicated owner for Win32 handle outputs
  (`closeHandle`, `destroyIcon`, `deleteObject`, `regCloseKey`, `deleteDC`,
  `destroyMenu`), exposes `.pointer`, `.value`, `.cleanup`, `.released`,
  `.release()`, `.dispose()`, and `[Symbol.dispose]()` with **no `.view()`** so
  kernel handles cannot be dereferenced as memory;
- `UnsafeInterfaceReplacementResult` — owns the surviving `previous` and
  `current` `DynComRawOwnedComPointer` handles from an inline interface
  replacement and implements `.release()`, `.dispose()`, and `[Symbol.dispose]()`;
- `PointerOutputOption<Allowed>`, `DirectPointerOutputOption<Allowed>`,
  `HandleOutputOption<Allowed>`, `DirectHandleOutputOption<Allowed>`,
  `PointerOutputResult<O>`, `HandleOutputResult<O>`,
  `InterfaceReplacementOption`, and `UnsafeFailureOutput` TypeScript types.

Every generated `*Unsafe` companion class also implements `release()`,
`dispose()`, and `[Symbol.dispose]()` for deterministic `using` cleanup.

All result owner constructors are private, and there are no guessed allocator
or handle-cleanup defaults. Single pointer/handle outputs (parameter or direct
native return) take a required trailing options object strictly constrained by
the method's allowed ownership or cleanup modes (`{ ownership: ... }` or
`{ cleanup: ... }`, plus optional `slot` / `nullable` and COM `iid` or
`as: SafeClass`), with distributive `PointerOutputResult<O>` /
`HandleOutputResult<O>` inference for both literal options and widened union
variables. Multi-output methods accept `{ outputs: { [paramName]: Option } }`
and return a frozen named result object. Inline `InOut IFoo**` interface
replacements accept `{ owner, mode: 'consumesOld' | 'preservesOld' | 'unchanged', iid?, slot? }`
(defaulting `iid` to the exact metadata IID).

Strategy state is held only in module-private `WeakMap`s. Result owner
instances, public prototypes, and constructors are frozen. Runtime option
parsing performs a single-read snapshot over own keys on plain objects
(`Object.prototype` or `null`), rejecting prototype pollution, non-plain
objects, unrecognized keys, throwing getters, missing options, and disallowed
modes before native dispatch. Generated calls use private branded
prepare/span/finish/failure helpers that are not exported through public
barrels or declarations. Preparation returns an empty frozen opaque record; a
second private `WeakMap` associates that record with the real state. Internal
CommonJS helper properties are non-writable and non-configurable, and
companions capture those verified functions at module load. Production runtime
output contains no finalizer or owner test hooks; tests request a separate
test-only rendering.

Required pointee/count/output/replacement parameters resolve their native
pointer before invocation and reject literal `null`, `DynComRawPointer.null()`,
zero addresses, released storage, undersized pointer slots, and misaligned
pointer slots. Parameters admit `null` only when metadata proves `Optional`.

Every generated pointee or counted-buffer requirement records its native `in`,
`out`, or `inout` direction, metadata nullability, optional `NativeArrayInfo`
`CountConst` element count (`fixedElementCount`), and target-specific pointee
size/alignment when the layout is known. `In` pointee parameters accept
`DynComRawMemory | DynComRawPointer` directly. Writable `Out`/`InOut` pointee
and counted-buffer parameters require live bounded `DynComRawMemory`; known
layouts enforce minimum size (`N * sizeof(T)` for `CountConst = N`) and
alignment, while an unknown layout uses the caller's complete bounded memory
range as its explicit writable span.

Preparation also returns exact writable native spans using checked `bigint`
address arithmetic. Generated invocation rejects duplicate or overlapping
output, handle, replacement, counted-buffer, count, and actual-length storage
before dispatch, including writable pointees and aliases made through separate
bounded views. Ordinary writable raw/count slots in a manual method receive
private preparation records too, so they participate in the same overlap
graph without changing their public declaration.

Pointer and handle output options zero and prepare an exact pointer-sized
slot, validate required/null results, and consume once. A COM-owned output
requires either a native `WinGuid` (`iid`) or a registered generated safe COM
projection constructor (`as: SafeClass`, which resolves the exact IID via
`__comProjectionIid` and projects via `projectAs`). Result extraction first
uses `borrowComPointer` (QueryInterface) without consuming the output slot,
then clears the slot and immediately releases the callee-transferred `+1`
before invoking `projectAs` so a throwing projection cannot leak COM references.
An IID mismatch therefore leaves the original output available for exact
transaction cleanup. CoTaskMem, BSTR, LocalAlloc, GlobalAlloc, and SAFEARRAY
results return an `UnsafeOwnedPointer`; `closeHandle`, `destroyIcon`,
`deleteObject`, `regCloseKey`, `deleteDC`, and `destroyMenu` results return an
`UnsafeOwnedHandle`. Raw and borrowed results return an unowned
`DynComRawPointer`.

Generated methods wrap invocation in a cleanup boundary. If native HRESULT
handling throws after writing a dirty output, every prepared output runs its
selected failure cleanup in reverse order before the original error is
rethrown. If cleanup also fails, an `AggregateError` contains both failures.
Option/mode mismatches and invalid inputs fail before native dispatch.

The raw runtime tracks dispatch via single-use `DynComRawTransferDispatch` and
`TransferReceipt`-bound `__transferForDispatch` / `__rollbackTransfer` /
`__invokeAllTrackedTransfer` at the core call boundary immediately after all
target and argument validation and immediately before the native executor.
Generated code does not infer dispatch from a JavaScript call attempt. This
distinguishes a pre-dispatch validation failure, which rolls back a
`consumesOld` transfer on the caller's exact `DynComRawOwnedComPointer` in
place, from an HRESULT or conversion failure after native code ran.

Invocation and result extraction are one transaction. Direct conversion and
every output finish occur under the same rollback boundary. A first, middle,
or last extraction failure cleans all unfinished dirty outputs and releases
already extracted managed COM values, owned pointers/handles, and replacement
results in reverse order. Raw/borrowed extracted pointers remain caller-owned
and are attached to the thrown error rather than silently released.

`raw` and `borrowed` dirty failure pointers—as well as any dirty output whose
automatic cleanup throws in `failOutput` or multi-output `__releaseExtracted`
(where `ownedFinalizer` is disarmed on handoff to prevent double-free)—are
attached to the thrown error (and `AggregateError` when present) as a frozen
`unsafeOutputs` array of `UnsafeFailureOutput` objects exposing `parameter`,
`mode`, `address`, `claimed`, and one-shot `take(): DynComRawPointer` (with no
reusable `.pointer` property; calling `take()` twice throws). Automatic cleanup
modes clean dirty failure output automatically when cleanup succeeds.

`UnsafeOwnedPointer` and `UnsafeOwnedHandle` use private cleanup state plus
`FinalizationRegistry` as a fallback for abandoned native owners. Explicit
`release()` unregisters only after successful cleanup; failure keeps the owner
retryable. Finalizers cannot throw, so a cleanup failure there is conservatively
leaked rather than retried with unknown partial effects.
`UnsafeOwnedPointer.view(size, alignment)` anchors the owning
`UnsafeOwnedPointer` in a module-private `WeakMap` while views remain reachable
and registers a `DynComRawMemoryInvalidator` (`Weak<RawAllocation>` +
`RawStorageProbe`) on the owner; a `closing` guard blocks re-entrant
`view()`/`pointer`/`release()` calls while `release()` or finalization
invalidates every view and derived `view().pointer(0)` allocation via
`RawAllocation::invalidate_external_if_unleased` before freeing native memory
(refusing invalidation if any active `RawInvocationLease` still pins the
backing storage). Managed COM values continue to use their existing
apartment-aware native owners and are never registered with this finalizer.

Inline interface replacement uses receipt-bound
`__transferForDispatch` / `__rollbackTransfer` and
`DynComRawOwnedComPointer.assumeTransferred`. The caller explicitly asserts
`consumesOld`, `preservesOld`, or `unchanged` behavior; the result owns exactly
the surviving old/new references and releases each at most once. A generated
parameter uses this contract only when its own classifier reason is exactly
`missing_interface_replacement_contract` and its ABI shape is an InOut
`IFoo**`. Exact method evidence may suppress that reason only when it records
the old/new ownership semantics. Ordinary `IFoo*`, typed Out parameters, deeper
pointers, and interface parameters on methods manual for unrelated reasons
retain their native pointer depth.
`consumesOld` transfer is the last activation phase. If a later pre-dispatch
check fails, activated replacements roll back in reverse order in place on the
caller's original `DynComRawOwnedComPointer`, zero the slot, and remain
retryable; callee-consumed reconciliation begins only after the core dispatch
marker is set, and `finishReplacement` always QI-verifies non-null
`consumesOld` outputs even across heap address reuse.
`preservesOld` and `unchanged` calls retain a private independent `+1` through
native dispatch. Reentrant JavaScript release therefore becomes logically
visible without allowing the native method to observe a freed object; if the
original owner was released, the retained reference moves into the successful
replacement result.

The same `DynComRawOwnedComPointer` object cannot back two prepared replacement
slots in any mode. Validation rejects consumes/consumes, preserves/unchanged,
and mixed aliases before any slot write or owner transfer. Callers must create
one independent `+1` owner per native slot with
`DynComRawOwnedComPointer.addRef` or `queryInterface`.

Counted-buffer validation (including `CountConst = N` minimum byte size and
alignment enforcement) is likewise selected only when that exact parameter has
a counted-buffer or `missing_count_relation` contract, without altering
unrelated pointer parameters.

`IWbemServices` was promoted out of this unsafe layer after its seven
mode-selected methods acquired exact conditional-output contracts. The safe
projection exposes `{ mode: "sync" | "semisync" }`, hides `pCtx`, registers
native outputs with `addOptionalOut`, and returns the selected owned managed
COM value. Once every inherited method has a closed semantic plan, the safe
class replaces the companion rather than duplicating it.

### Python `*Unsafe` companion runtime (`com/unsafe/_runtime.py`)

Python companions mirror the exact same v2 transaction and safety guarantees
with idiomatic Python APIs:

- **Entrypoint & lifetime**: `IFooUnsafe.from_value(value)` performs QI and
  returns an independently owned wrapper implementing `release()` and
  `__enter__`/`__exit__`, plus read-only `IFooUnsafe.support`
  (`MappingProxyType`).
- **Single & multi-output options**: single pointer/handle outputs use required
  keyword-only `ownership=` / `cleanup=` (plus optional `nullable=`, `slot=`,
  and `iid=` or `as_type=` for `ownership="com"`). Multi-output methods accept
  `PointerOutput` / `HandleOutput` descriptors per output parameter and return a
  typed `NamedTuple`.
- **Owners & anchored views**: pointer outputs return `UnsafeOwnedPointer`
  (backed by `weakref.finalize` on a cycle-free state object, with
  `DynComRawApartmentGuard` gating apartment-sensitive SAFEARRAY cleanup),
  whose `.view(size, alignment)` returns an anchored `UnsafeOwnedMemoryView`
  invalidated on owner release/finalization via
  `RawAllocation::invalidate_external_if_unleased`. Owned handle outputs return
  the unified `DynComOwnedHandle` (all 6 `OwnedHandleCleanup` kinds).
- **Interface replacement**: `InterfaceReplacement(owner, mode="consumes_old" | "preserves_old" | "unchanged", iid=..., slot=...)`
  uses `DynComRaw._create_dispatch_state()` (`AtomicU8`) and
  `DynComRaw._rollback_transfer(...)` for pre-dispatch in-place rollback,
  returning `UnsafeInterfaceReplacementResult` (`previous`, `current`, `with`).
- **Failure outputs**: dirty unowned or failed-cleanup outputs are attached to
  `DynComUnsafeError(OSError)` (preserving `.winerror`) or
  `DynComUnsafeExceptionGroup(ExceptionGroup)` as `.unsafe_outputs`
  (one-shot `UnsafeFailureOutput.take()`) and `.failed_handles` (one-shot
  `UnsafeFailedHandle.take() -> DynComOwnedHandle`).

## Registration

The current chained API remains the lowest-level escape hatch:

```js
DynComUnsafe.registerIUnknownInterface(name, iid).addMethodAt(
  slot,
  methodName,
  signature,
);
```

Generated code may initially emit this form. The preferred runtime evolution is
an atomic descriptor API:

```js
DynComUnsafe.registerRawInterface({
  name,
  iid,
  root,
  metadata,
  methods,
});
```

Atomic registration must:

- validate every included slot before publication;
- reject duplicate or conflicting slots;
- reject an incompatible registration for an existing IID;
- freeze published descriptors;
- retain metadata and signature fingerprints; and
- publish no partial interface after an error.

## Metadata and signature fingerprints

Every generated unsafe companion records:

- every emission, reference, auto-detected, and sibling winmd actually loaded;
- basename, package/version where known, and SHA-256 for each file;
- a deterministic metadata-set SHA-256 over the sorted, deduplicated file
  identities;
- the defining file when one exact TypeDef owner can be identified;
- interface IID;
- declaring IID for each method;
- absolute vtable slot; and
- a canonical native signature hash.

Stage 1 has no user-supplied contracts. Fingerprints make generated support
reports and stale artifacts auditable; Stage 2 contracts can use them for
explicit drift rejection.

No local absolute path is serialized. If the defining file cannot be
identified uniquely, `definingFile` is `null` and the complete metadata set is
still recorded rather than attributing the interface to the first command-line
path.

## Support manifest

Generation emits `generated/com/unsafe/support.json`:

```json
{
  "schemaVersion": 14,
  "interfaces": [
    {
      "schemaVersion": 14,
      "metadata": {
        "setSha256": "...",
        "files": ["..."],
        "definingFile": {
          "file": "Windows.Win32.winmd",
          "package": "Microsoft.Windows.SDK.Win32Metadata",
          "version": "71.0.14-preview",
          "sha256": "..."
        }
      },
      "interfaceName": "Windows.Win32.AI.MachineLearning.WinML.IWinMLEvaluationContext",
      "interfaceIid": "95848f9e-583d-4054-af12-916387cd8426",
      "root": "IUnknown",
      "baseIids": [],
      "unsafeClass": "IWinMLEvaluationContextUnsafe",
      "modulePath": "windows/win32/ai/machine-learning/win-ml/IWinMLEvaluationContextUnsafe",
      "methods": [
        {
          "name": "BindValue",
          "projectedName": "bindValue",
          "declaringIid": "95848f9e-583d-4054-af12-916387cd8426",
          "absoluteSlot": 3,
          "signatureFingerprint": "...",
          "status": "manual_contract_required",
          "reasons": ["..."],
          "strategyRequirements": ["..."],
          "targets": {
            "x64": {
              "classification": "manual_contract_required"
            }
          }
        }
      ]
    }
  ]
}
```

The manifest is deterministic, metadata-pinned, and generated from the same
classifier as the capability census.

## Command behavior

The command line remains unchanged:

```powershell
dynwinrt-codegen generate `
  --winmd Windows.Win32.winmd `
  --namespace Windows.Win32.System.Wmi `
  --class-name IWbemServices `
  --output generated
```

Package import names remain unchanged. A relative `--import-name` is interpreted
from `generated/com/` and rebased for each canonical safe module, unsafe
companion, and shared unsafe runtime file.

Possible outcomes:

| Result                                      | Exit behavior                               |
| ------------------------------------------- | ------------------------------------------- |
| Safe class emitted                          | Success                                     |
| At least one callable unsafe method emitted | Success, with an explicit unsafe summary    |
| Only support report emitted                 | Report is committed, then the command fails |

`--dry-run` reports safe, unsafe metadata-complete, manual-contract, and blocked
method counts and exact reasons without writing files. A report-only dry run
also returns nonzero.

Example output:

```text
[dry-run] Would generate IWinMLEvaluationContextUnsafe (metadata-complete: 1, manual: 2, blocked: 0)
[dry-run] Report-only MFASYNCRESULTUnsafe {"metadataComplete":0,"manual":0,"blocked":5,"reasons":["missing_interface_iid"]}
```

Report-only generation transactionally merges `support.json`, removes only
stale callable files owned by that interface root, emits no class `.js` or
`.d.ts`, finalizes package metadata, and then returns the documented nonzero
result.

## Unified locking and output transaction

Every non-dry generation acquires the same exclusive OS-backed lock for its
output root before migration, snapshot, cleanup, projection output, or
manifest/barrel/package changes. This includes WinRT-only, safe COM, unsafe
COM, mixed, report-only, and Python generation. Python does not share a
language package with JavaScript by design, but using the same lock prevents
two commands pointed at the same filesystem root from racing.

The lock file is a sibling of the replaceable output directory, so replacing
the root cannot change the locked inode. Closing or crashing the process
releases the kernel lock; the persistent file is not a stale `create_new`
sentinel. Contention is retried for up to 120 seconds and then reported as a
generation error.

The complete existing output is copied to a sibling stage directory while the
lock is held. All affected root files, the entire `com` subtree, support and
generation manifests, barrels, package files, cleanup, and validation happen
only in that stage. Commit renames the old root to a backup and the completed
stage to the final path. Successful stage-to-final publication is the commit
point. Failures before publication restore the untouched backup; after
publication the complete new final root is authoritative and is never replaced
with a backup whose cleanup may have partially succeeded.

Snapshot uses `symlink_metadata` plus Windows reparse attributes before any
directory decision. Supported file symlinks, directory symlinks, and junctions
are recorded by validated relative path and are never traversed or copied.
After the old root is renamed to backup, commit moves each retained link
directory entry itself from backup into stage; this preserves its target
without requiring symlink recreation or developer-mode privileges. A failure
while moving links or before publication moves them back in reverse order
before restoring the backup. After publication, the links are part of the
authoritative final root. If a terminal sharing violation prevents link
rollback, both owner-marked stage and backup are preserved; neither the
incomplete backup nor stranded link entries are deleted, and the next locked
run retries recovery.

Backup cleanup failure is a nonfatal warning. It retains the new committed root
and any orphan backup residue. The next generation retries deterministic
residue cleanup while holding the same output lock. Recovery handles:

- an old final root with no residue;
- an owner-marked final plus stage before the first rename, which keeps the old
  final and discards the abandoned stage;
- stage plus backup with no final between the two publication renames, which
  moves retained links back and restores the untouched backup;
- an owner-marked final plus backup after publication, which keeps the new
  final and removes only backup residue;
- backup-only interruption, which restores the owned backup;
- stage-only interruption, which discards the never-published stage; and
- invalid ownership markers, multiple nonces, or ambiguous residue
  combinations, which fail closed.

Stage and backup cleanup recursively inspects entries without following
reparses. Link entries are removed with
`remove_file`/`remove_dir`; their targets, including targets outside the output
root, are never deleted. Reparse entries that `std::fs::read_link` cannot
identify as supported filesystem links fail closed.

## Windows path identity and retained ownership

All generated and retained COM paths use one canonical Windows key: validated
ASCII segments, `/` normalization, and ASCII case folding. Validation rejects
absolute/rooted paths, drive or ADS colons, NUL, empty/`.`/`..` segments,
trailing dots/spaces, and Windows device names (`CON`, `PRN`, `AUX`, `NUL`,
`CLOCK$`, `CONIN$`, `CONOUT$`, `COM1`-`COM9`, and `LPT1`-`LPT9`), including
device names with extensions.

Retained schema-14 `modulePath` is never trusted. Codegen rederives it from the
validated qualified interface identity and exact `<Interface>Unsafe` class
name, requires an exact match, and then checks the case-insensitive path key.
Case-only namespaces or type names therefore fail instead of aliasing on
Windows.

JS manifest v8 (`COM_MANIFEST_VERSION = 8`) and Python manifest v2
(`COM_PY_MANIFEST_VERSION = 2`) record canonical safe and unsafe paths alongside
support schema v14 (`UNSAFE_SUPPORT_SCHEMA_VERSION = 14`). Manifest or support
schema mismatches fail closed; version upgrades require deleting and
regenerating the complete bindings output rather than migrating files in place.

Before overwriting a staged path owned by any manifest root outside the current
update set, codegen requires the retained and planned path identities to match,
requires the staged file to exist, and byte-compares its contents. Shared
ownership is admitted only for the exact same public path and bytes; different
content, missing files, case aliases, traversal, or reserved names abort before
publication and leave the prior root and manifest unchanged.

Unmanaged retained links use the same canonical Windows path key. A link is
rejected if it aliases another link by case, conflicts with a generated stage
file or descendant, overlaps manifest ownership, or uses transaction
lock/residue naming. Ordinary parent directories required to contain a link
remain allowed.

## Compatibility invariants

- Existing generated COM classes, declarations, and root barrel symbols retain
  their public names; their deep module paths intentionally move to canonical
  namespace directories.
- Version-mismatched output is rejected instead of producing a mixed flat and
  canonical layout.
- Unsafe symbols never appear in a safe barrel or safe declaration file.
- Existing WinRT generation is unchanged.
- Existing Classic COM safe generation never changes a class into an unsafe
  class with the same name.
- A generated unsafe companion never claims complete-interface implementation
  support.
- Regenerating one root updates only files owned by that root.
- Concurrent processes targeting the same output serialize the complete
  incremental merge, including successful classes and report-only entries.
- The entire output root is replaced transactionally. COM is never published
  before COM barrels and package metadata are ready.

## Validation

Required tests include:

1. unchanged safe snapshots and package boundaries;
2. automatic raw-metadata-complete companion generation;
3. manual-contract and blocked methods omitted and reported;
4. partial outbound companions containing only metadata-complete methods;
5. metadata/signature fingerprint drift;
6. duplicate IID/slot registration;
7. CJS, ESM, and `.d.ts` output;
8. no unsafe symbol leakage;
9. x64 and i686 live raw calls;
10. ARM64 compile/gate behavior;
11. deterministic support manifest generation; and
12. complete safe COM and WinRT regression suites; and
13. actual Node resolution of mixed WinRT, COM barrel, and unsafe canonical
    package exports.

The generated-artifact integration fixture combines safe WMI, IDataObject, and
IAudioClient projections with an unsafe WinML companion.
The complete seven-method WMI conditional-output family executes through a
complete official `IWbemServices_Vtbl`. ABI-correct `IWbemClassObject` and
`IWbemCallResult` tear-offs expose canonical IUnknown identity and shared
reference counting; the fixture calls methods on both returned interfaces. It
also probes unimplemented slots 7 and 25, validates sync/semisync OptionalOut
selection, no-output sync calls, `ExecMethod` multi-input calls, native-null
context, failure cleanup, CJS, ESM, and emitted declarations without requiring
a live WMI service.

The same fixture invokes generated `IThumbnailProvider.getThumbnail()` against
a fake COM object that returns a real HBITMAP. It validates transfer into
`DynComOwnedHandle`, explicit `DeleteObject` release, idempotence, and COM
reference balance; a Rust regression separately covers the Drop path.

The unsafe portion uses official
`IWinMLEvaluationContextUnsafe::bindValue` and `getValueByName` vtable slots.
It covers CoTaskMem/BSTR/Local/Global dirty failure cleanup, COM-owned output
cleanup, required/nullable output, strategy mismatch before dispatch, one-shot
reuse, handle/raw/count strategies, and all three interface-replacement modes.

## Rollout plan

### Stage 1

- Generate `*Unsafe` companions for `raw_metadata_complete` methods.
- Hide all manual registration details.
- Emit deterministic support manifests.

Stage 1 is implemented. A method is executable only when the shared classifier
reports `raw_metadata_complete` for x64, i686, and ARM64; this keeps one
generated package deterministic across target machines. If safe projection
fails and no method meets that rule, generation publishes only the support
report and then fails without a partial class. Missing/zero interface IID,
unsupported root, and non-addressable identity blockers are applied to every
method before selection, so generated code can never evaluate
`WinGuid.parse('')`. Runtime registration still uses the existing immutable
chained interface API internally.

### Stage 2

Stage 2 is implemented:

- `raw_manual_contract` methods are executable with required closed strategy
  arguments;
- parameter requirements come from the same per-target classifier analysis;
- runtime-blocked methods remain omitted;
- support schema 14 records every parameter index/name, strategy type, exact
  reason, native direction/nullability, `fixedElementCount` (`CountConst`),
  allowed ownership/cleanup modes, and known target pointee layouts; and
- a raw pointer is never substituted for missing ownership.

For official 71.0.14-preview metadata (after Wave 8's 1-field handle-struct
classifier fix and the InOut audit), **1,433 of 1,437** x64 manual-contract interfaces have at
least one portable executable generated high-level method. **1,432** have an
executable manual method, one retains only metadata-complete methods, and four
have no portable executable method because every candidate is blocked on
another generated target. There are **6,063** portable executable manual
methods, **0** remaining portable manual-classified methods omitted, and
**1,161** cross-target runtime-blocked methods still omitted (verified by
`official_stage2_coverage_is_exact`, with zero `unmodeledManualContract` /
legacy `UnsafeRawCall` fallbacks across both JS and Python targets).

### Stage 3

- Add atomic `registerRawInterface`.
- Add more dedicated high-level resource wrappers.
- Move audited manual contracts into the safe semantic registry where possible.
