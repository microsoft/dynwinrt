# WinRT Dynamic Collection Producers

`dynwinrt` dynamically implements WinRT's `IIterable<T>`, `IVector<T>`,
`IVectorView<T>`, `IObservableVector<T>`, `IIterator<T>`, `IMap<K, V>`,
`IMapView<K, V>`, and `IKeyValuePair<K, V>` COM interfaces so Rust, JavaScript,
and Python callers can pass constructed collections to Windows Runtime APIs.

## Three-layer architecture

The collection producer runtime is shared by `vector.rs` and `map.rs` and
separated into three layers:

1. **Metadata-compiled element descriptor (`ElementSpec` in `collection_element.rs`)**
   - `ElementPlan` compiles a `TypeHandle` into an immutable `ElementSpec` that
     holds **no** `Arc<MetadataTable>`, allowing collections, snapshots, and
     iterators to outlive the `MetadataTable` that created them.
   - Validation enforces:
     - closed WinRT signature (`try_closed_signature_string_kind`),
     - exact complete IID sets (`VectorIids`: 6 IIDs; `MapIids`: 5 IIDs),
     - recursive natural layout (checked field offsets, total size, power-of-two
       alignment, nesting depth <= 64, rejecting empty structs and unsupported
       fields such as arrays or open generics),
     - exact `TypeHandle` identity for struct inputs and typed enums.
   - `ElementSpec` precompiles:
     - `layout: Layout` (native size and alignment, with stride equal to `layout.size()`),
     - `abi`: `WordFastPath` for single-word integers, `bool`, `Char16`, enums,
       `HRESULT`, `HSTRING`, COM references, and target-verified single-word
       non-HFA POD structs; or `LibffiByValue` for top-level `f32`/`f64`/`GUID`,
       x86 `i64`/`u64`, ARM64 HFAs, multi-word/odd-size/indirect POD structs,
       and all non-POD structs recursively containing `HSTRING` and/or COM
       references,
     - `owned_fields: Arc<[OwnedFieldOp]>` (flat offset table for recursive
       `HSTRING` and COM reference fields; empty for POD types),
     - `eq_fields: Arc<[EqFieldOp]>` (flat leaf comparison table ignoring
       internal/tail padding, using `HSTRING` content equality, `IReference<T>`
       boxed value equality, canonical COM `IUnknown` identity plus boxed
       `IPropertyValue` string equivalence for non-`IReference` COM slots,
       integer/enum/GUID byte equality, and numerical equality for `f32`/`f64`
       where `+0.0 == -0.0` and `NaN != NaN` without normalizing stored bits).

2. **Contiguous aligned storage (`AlignedElementBuffer` and `ElementStorage`)**
   - `WordFastPath` elements stay on the zero-overhead `Vec<usize>` fast path.
   - `LibffiByValue` elements (both POD and non-POD structs) are stored in a
     single contiguous `Layout`-aligned byte buffer (`AlignedElementBuffer`,
     stride = `layout.size()`).
   - Creating an N-element vector performs one allocation; creating an N-entry
     map uses parallel `keys` and `values` buffers (one allocation per side).
   - POD snapshots (`GetView`/`First`) and bulk operations (`GetMany`/`ReplaceAll`)
     use single contiguous copies at native element stride. Non-POD structs
     perform field-aware `WindowsDuplicateString`/`WindowsDeleteString` and COM
     `AddRef`/`Release` across every read, write, snapshot, iterator, bulk, and
     `Drop` path with partial-failure rollback and zeroing of failed outputs.
   - Input validation (`ElementPlan`) validates exact `TypeHandle` identity and
     runs `QueryInterface` on non-null COM fields inside structs so stored
     pointers always match their declared interface IIDs.
   - Displaced and removed elements are extracted into RAII `OwnedElement`
     handles and released outside the collection mutex. `Mutex<ElementStorage>`
     drops its inner storage unconditionally even if the mutex was poisoned.
   - Mutating `SingleThreadedVector` entrypoints retain the COM owner across the
     entire operation (including observer callbacks and handler destruction).
   - Every COM ABI entrypoint validates `this` and all output/required pointer
     arguments before dereferencing or mutating state, returning `E_POINTER`
     without panicking.
   - Duplicate keys during map construction match `IMap::Insert` equality: the
     last value wins while preserving the first key's field bits and position.

3. **Shared `native_callback` closure vtable factory (`collection_vtables.rs`)**
   - Reuses `native_callback.rs` (system calling convention including
     `FFI_STDCALL` on i686, centralized `catch_unwind` -> `E_FAIL`, no
     `MetadataTable` retained in global caches).
   - `VectorVtables` caches immutable vtables with libffi closures only for the
     6 by-value slots (`IVector::{IndexOf, SetAt, InsertAt, Append}`, live
     `IVectorView::IndexOf`, snapshot `IVectorView::IndexOf`) when `T` uses
     `LibffiByValue`.
   - `MapVtables` caches immutable vtables with closures only for the needed
     by-value slots (`IMap::{Lookup, HasKey, Insert, Remove}`,
     `IMapView::{Lookup, HasKey}`). When `K` uses `WordFastPath` and only `V`
     uses `LibffiByValue`, only `IMap::Insert` uses a closure; `IKeyValuePair`
     getters use pointer out-parameters and need no closures.
   - Vtable caches are keyed by `CallbackAbiType` (which encodes closed struct
     signatures and sizes), ensuring same-size structs with distinct field ABIs
     (for example `{ f64, f64 }` vs `{ u64, u64 }`) never collide.

## Key and element equality contract

All WinRT collection lookups and searches (`IVector::IndexOf`, live and
snapshot `IVectorView::IndexOf`, `IMap::{Lookup, HasKey, Insert, Remove}`,
`IMapView::{Lookup, HasKey}`, `MapKeyIndex`, and `create_map_from_values`
duplicate-key coalescing) enforce one unified equality contract in
`collection_element.rs`:

- **Scalars, enums, `HRESULT`, `GUID`**: semantic value equality. Floating-point
  leaves (`f32`, `f64`) follow IEEE 754 numerical equality (`+0.0 == -0.0`,
  `NaN != NaN`) without normalizing stored bit patterns.
- **`HSTRING`**: content equality over UTF-16 code units (null handle equals
  the empty string; embedded NULs are preserved; case-sensitive).
- **Structs**: recursive field-by-field equality over semantic leaf fields
  (`EqFieldOp`), ignoring internal and tail padding bytes.
- **Nullable value types (`Windows.Foundation.IReference<T>`)** — both as
  top-level collection elements/keys (`IVector<IReference<T>>`,
  `IVectorView<IReference<T>>`, `IMap<IReference<T>, V>`,
  `IMapView<IReference<T>, V>`) and recursively as struct fields:
  1. `ElementPlan` recognizes `IReference<T>` (`PIID = 61c17706-2d65-11e0-9ae8-d48564015472`,
     arity 1) and compiles an immutable `IReferenceValueSpec` containing the
     closed `IReference<T>` IID and `T`'s compiled `ElementSpec` (retaining no
     `Arc<MetadataTable>`).
  2. Two null `IReference<T>` pointers compare equal (`None == None`); null and
     non-null never compare equal (so `None != box(0)` and `None != box("")`).
  3. Non-null `IReference<T>` instances are queried for `IReference<T>` and
     unboxed via vtable slot 6 (`get_Value(this, out: *mut T) -> HRESULT`)
     strictly outside collection mutexes (under `ActiveComProbeGuard`
     reentrancy protection, with zero `windows_core::Error` / TLS `IErrorInfo`
     side effects). Because `get_Value` always writes through an indirect
     pointer, the same slot-6 probe works identically across x64, ARM64, and
     i686 for every WinRT type `T` (primitives, `HSTRING`, `GUID`, enums,
     `DateTime`/`TimeSpan`/`Point`/`Size`/`Rect`, and arbitrary POD or non-POD
     structs, including both Windows `PropertyValue` and `DynamicReference`).
  4. Extracted payloads are stored in `ComObjectIdentity` as an immutable
     `Arc<OwnedIReferenceValue>` (so snapshot cloning under lock is an O(1),
     infallible `Arc::clone` that never triggers `Release` under lock) and
     compared purely in memory using `T`'s `ElementSpec` equality—including
     IEEE 754 float semantics (`+0.0 == -0.0`, and `NaN != NaN` even for the
     exact same raw `IReference<f32>`/`IReference<f64>` pointer), `HSTRING`
     content equality, and padding-ignoring struct comparison.
  5. Non-null pointers in an `IReference<T>` slot fail closed when
     `QueryInterface(IReference<T>)` fails (or returns `S_OK` with a null
     pointer, mapped to `E_NOINTERFACE`) or when `IReference<T>::get_Value`
     returns an error `HRESULT`: the error is propagated from collection
     constructors, mutators, and lookup methods without mutating the
     collection, so a transient probe failure can never degrade identity and
     create duplicate keys in `IMap<IReference<T>, V>`. When an identical raw
     pointer is already stored in the collection, lookups and in-place
     replacements (`HasKey`, `Lookup`, `Remove`, `IndexOf`, `Insert`
     replacement) reuse its cached `ComObjectIdentity` without re-invoking
     `QueryInterface` or `get_Value`, whereas an uncached pointer or a distinct
     interface pointer on the same object runs the probe and propagates any
     failure.
  6. `IReference<T>` keys remain excluded from `MapKeyIndex` (matching COM key
     slots) so lookup and insertion semantics never diverge.
- **Non-`IReference` COM interface / `Object` (`IInspectable`) elements, map
  keys, and struct fields** (`ComObjectIdentity` / `com_objects_equal`):
  1. **Fast path**: identical raw pointers (including both null) compare equal
     with no COM calls.
  2. **Null mismatch**: null and non-null never compare equal.
  3. **Canonical COM `IUnknown` identity**: both pointers are queried for
     `IID_IUnknown`; if both succeed and return the same canonical `IUnknown`
     address, they compare equal (so distinct interface pointers or tear-offs
     for the same WinRT object compare equal per COM identity rules).
  4. **Explicit boxed `IPropertyValue` string equivalence**: two distinct
     `IPropertyValue` objects whose `Type()` is `PropertyType::String` compare
     equal when their `HSTRING` payloads match. This supports XAML
     `ResourceDictionary` (`IMap<Object, Object>`) lookups where callers supply
     freshly boxed string keys. Non-string boxed `IPropertyValue` instances
     (such as `PropertyType::UInt64` or `PropertyType::Int32`) passed to an
     untyped `Object` slot remain unchanged and compare only by canonical COM
     identity.
  5. **Panic-free and lock-free equality probes (reentrancy-safe)**: COM
     identity, `IReference<T>::get_Value`, and boxed-string probes
     (`QueryInterface`, `get_Value`, `IPropertyValue::Type`/`GetString`, and
     their temporary `Release`s) execute strictly outside `me.items` /
     `me.entries` mutexes—eagerly at write staging (`Append`, `SetAt`,
     `InsertAt`, `ReplaceAll`, `IMap::Insert`, and collection construction) and
     at search needle preparation (`IndexOf`, `Lookup`, `HasKey`, `Remove`)—while
     retaining the collection owner across external probes and using raw vtable
     queries without `windows_core::Error` / TLS `IErrorInfo` side effects.
     Pre-resolved `ComObjectIdentity` entries are stored in a flat
     `ElementStorage` sidecar (empty / zero-allocation when
     `com_eq_field_count == 0` or untracked such as `IMap` values and
     iterators) so locked equality searches perform only pure in-memory
     comparisons and never deadlock if a COM object's `QueryInterface` or
     `get_Value` re-enters the live collection. (Output-cloning paths such as
     `GetAt`, `Lookup`, `GetMany`, `First`, and `GetView` still `AddRef`
     returned or snapshotted COM elements under lock.)
- **Direct read-only `IMapView<K, V>` construction**:
  `create_map_view_from_values` and `create_map_view_value_from_values` share
  the exact same validation, duplicate-key coalescing, and equality pipeline as
  `create_map_from_values`, constructing an immutable `SingleThreadedMapView`
  directly in one step without creating or cloning an intermediate
  `SingleThreadedMap`.
- **Hash index consistency (`MapKeyIndex`)**: `ElementSpec::supports_map_hash_index`
  enables `MapKeyIndex` (> 16 entries) only for value-hashable scalar, `GUID`,
  and `HSTRING` keys (hashing `-0.0` as `+0.0` and omitting `NaN` keys from
  buckets). COM pointer / `Object` / `IReference<T>` keys (`WordKind::Object`
  and `EqFieldKind::ComPointer`) are explicitly excluded from `MapKeyIndex` so
  raw-pointer hashing can never diverge from `IReference<T>` value equality,
  canonical `IUnknown` identity, or boxed `IPropertyValue` string equality.

## Panic-free COM ABI contract

Every `extern "system"` vtable entrypoint across `IUnknown` (`QueryInterface`,
`AddRef`, `Release`), `IInspectable` (`GetIids`, `GetRuntimeClassName`,
`GetTrustLevel`), `IIterable`, `IIterator`, `IVector`, `IVectorView`,
`IObservableVector`, `IVectorChangedEventArgs`, `IMap`, `IMapView`,
`IKeyValuePair`, and libffi by-value dispatch paths enforces:

- Null `this` or null output/required pointers (including `items_out` when
  `capacity > 0`, `values` when `count > 0`, `handler` in `add_vector_changed`,
  and `iid`/`ppv` in `QueryInterface`) return `E_POINTER` before dereferencing
  or mutating collection state.
- `QueryInterface` zeroes `*ppv` whenever `ppv` is non-null before returning
  `E_POINTER` or `E_NOINTERFACE`.
- `AddRef` and `Release` return `0` without dereferencing if `this` is null.
- Internal COM pointer helpers (`com_to_usize`, `com_usize_addref_out`) and
  array COM read/clone paths never call `.unwrap()` on `IUnknown::from_raw_borrowed`,
  propagating `E_UNEXPECTED` instead of panicking across FFI.

## Safety boundary for metadata-free `unsafe` constructors

The low-level Rust constructors `create_vector`, `create_value_vector`, and
`create_map` remain `unsafe` metadata-free entrypoints: `create_value_vector`
uses packed-byte comparison, and `create_map` now matches `create_vector` by
comparing COM pointers strictly by raw pointer identity without invoking
`QueryInterface` or `IPropertyValue` (whereas previously `create_map` performed
ad-hoc boxed-string matching). Direct Rust callers needing canonical `IUnknown`
identity or boxed `IPropertyValue` string key equality should migrate to
`create_vector_from_values` and `create_map_from_values` (which are already
used by the JavaScript, Python, and checked Rust paths).

## Platform verification

The Build workflow's `test-native-collections` matrix executes optimized
(`--release`) collection, element-plan, vtable-cache, and callback regressions
on native hosts for all three Windows targets:
- `x86_64-pc-windows-msvc` on `windows-latest` (`X64`)
- `i686-pc-windows-msvc` on `windows-latest` (`X64`, WOW64)
- `aarch64-pc-windows-msvc` on `windows-11-arm` (`Arm64`)
