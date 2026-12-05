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
       internal/tail padding, using `HSTRING` content equality, COM pointer
       identity equality, integer/enum/GUID byte equality, and numerical
       equality for `f32`/`f64` where `+0.0 == -0.0` and `NaN != NaN` without
       normalizing stored bits).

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
   - Out-pointer arguments are checked against null (`E_POINTER`).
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

## Safety boundary for metadata-free `unsafe` constructors

The low-level Rust constructors `create_vector`, `create_value_vector`, and
`create_map` remain `unsafe` with their existing documented contracts and
packed-byte comparison. Checked Rust, JavaScript, and Python callers use
`create_vector_from_values` and `create_map_from_values`.

## Platform verification

The Build workflow's `test-native-collections` matrix executes optimized
(`--release`) collection, element-plan, vtable-cache, and callback regressions
on native hosts for all three Windows targets:
- `x86_64-pc-windows-msvc` on `windows-latest` (`X64`)
- `i686-pc-windows-msvc` on `windows-latest` (`X64`, WOW64)
- `aarch64-pc-windows-msvc` on `windows-11-arm` (`Arm64`)
