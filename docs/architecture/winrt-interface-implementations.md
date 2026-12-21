# Standalone WinRT interface implementations

The WinRT implementation facility creates real, independently constructible
`IInspectable` objects from runtime metadata. JavaScript and Python implement
their methods. It does not require a composable WinUI base, an aggregated inner
object, a per-interface native adapter, or activation registration.

## Planning and dispatch

```text
WinRT InterfaceMeta + MethodMeta
  -> shared, validated WinRT implementation projection
  -> generated typed handler adapters and interface descriptors
  -> WinRtImplementationPlan
  -> immutable IInspectable identity and independent interface views
  -> private native_callback static thunks / cached libffi closures
  -> synchronous language callback under the selected threading policy
  -> prepared, owned outputs
  -> native caller
```

`crates/dynwinrt/src/winrt_implementation/plan.rs` consumes WinRT
`MethodSignature` descriptions, not Classic COM contracts. The signature
facade exposes only WinRT input, output, and fill-array directions. The first
interface method is slot **6**, after all six IUnknown/IInspectable methods.
Methods must be contiguous, and the plan records their full parameter
expansion and output order before an object can be published.

Required WinRT interfaces are separate QueryInterface views. Their methods
are not appended to a derived interface, and incompatible vtable prefixes are
never aliased. The whole-object plan rejects absent requirements, cycles,
duplicate interface IIDs, reserved infrastructure IIDs, invalid slots, and
unsupported types. The public interface set and every view's vtable are frozen
for the object's entire lifetime.

The existing outbound WinRT and Classic COM planners remain independent.
Private scalar-validation, array-element identity rules, and native callback
storage are shared where their contracts are identical. The WinRT host never
registers its methods in the Classic COM registry.

Outbound WinRT `MetadataTable::register_interface` uses the IID as its identity,
not the supplied display name. Independently generated packages can register
interfaces with the same short name and different IIDs without sharing method
tables. Different names for the same IID share the existing table; repeated
method registration retains the originally published method and its slot.
Callers must still supply the same metadata contract in vtable order for a
given IID. Interface names are not inserted into the private name index used
for structs, enums, and runtime classes, so an interface cannot alias or replace
one of those named types. JavaScript and Python use this same core registry;
generated public names and the separate Classic COM registry are unchanged.

Registered method parameter types must belong to the destination
`MetadataTable`. Passing a foreign-table parameter to `TypeHandle::add_method`
panics before changing or locking the method table, even for a duplicate method
name. The signature's constructor table may differ when every actual parameter
is local; zero-parameter signatures are also accepted. Standalone
`MethodSignature::build` calls retain their existing cross-table behavior.

The registry stores local type kinds and immutable prepared ABI plans, not
owning parameter handles. Each external `MethodHandle` binds those kinds to
strong type handles once at lookup and keeps its registry alive, including for
zero-parameter methods. Clones share the bound method; separate lookups share
the prepared plan. Calls do not rebuild the CIF or hold a registry lock.
Public type handles, signatures, and typed results retain their normal strong
ownership. An independent registry and its prepared plans can therefore be
released after the last external owner drops, without an internal reference
cycle. The JavaScript and Python global registry lifetime is unchanged.

## Native object model

The canonical identity is an IInspectable-rooted allocation. Every interface
view has its own immutable vtable and a pointer to that allocation. All views
share a single atomic reference count. QueryInterface for IUnknown or
IInspectable returns the canonical identity regardless of the source view.

GetIids allocates the actual implemented public IID list with CoTaskMemAlloc;
the caller owns that allocation. GetRuntimeClassName returns an owned HSTRING
for the supplied descriptive name, or an empty string when none was supplied.
This name does not make a class activatable. GetTrustLevel returns BaseTrust.

The private identity adapter maps each native `+1` to one `Arc<Host>` strong
reference and implements native weak references using `Weak<Host>`. Upgrading
a weak reference is atomically synchronized with final destruction. Its
temporary pin and ordinary native Release use the same Arc destruction path,
including when QueryInterface rejects an IID. No state lock is held across
QueryInterface, final destruction, or callback-resource cleanup. This avoids
depending on the pinned windows-core internal weak refcount's temporary
decrement to trigger destruction of this separately allocated dynamic host.

Native weak references expire after the last strong reference is released.
IWeakReferenceSource is infrastructure, not a user-supplied interface plan.
By default the target host is owner-thread-bound (`WinRtThreadingPolicy::OwnerThread`) and
does not expose IAgileObject or a free-threaded marshaler. Its native
weak-reference object is likewise apartment-bound (`WeakReferencePolicy::ApartmentBound`):
it does not expose IAgileObject or a free-threaded marshaler, and foreign-thread
`Resolve` calls fail closed with `RPC_E_WRONG_THREAD` before upgrading
`Weak<Host>`. With `WinRtThreadingPolicy::Agile`, every view forwards QI to the
canonical identity, which exposes `IAgileObject` and the free-threaded marshaler
(`IMarshal`). Its `WeakReferencePolicy::Agile` weak reference also exposes both
interfaces and permits foreign-thread `Resolve`.

## Threading and lifetime

### Native-Thread Callbacks & Threading Matrix

| API | Entry from a native background thread |
| --- | --- |
| JS `DynWinRtDelegate.create()` (void notifications) | Asynchronous `ManagedTsfn` delivery on the JS event loop; `E_FAIL` if full or closing. |
| JS `createWithSignature()` (results/out parameters) and `.implement()` | Owner thread only. |
| Python delegates and `DynWinRTImplementation.create(..., agile=True)` | Synchronous interpreter entry on the caller, acquiring the GIL where enabled. |
| Python generated `.implement()` and `agile=False` (default) | Owner thread only. |

`OwnerThread` rejects foreign `to_value()` and method calls with
`RPC_E_WRONG_THREAD` before language entry. `Agile` permits both, without
serializing concurrent handlers or moving captured objects between apartments.
Identity, reference counting,
IInspectable metadata queries, and weak-reference operations do not enter
the language runtime.

Each method invocation acquires an extra native reference before accessing its
dispatch plan. It also snapshots the callback outside the callback-state
mutex. Reentrant disposal or the caller's final Release cannot destroy an
executing callback's object, plan, or language roots.

Dynamic libffi closures use the existing process-lifetime signature/slot cache.
Their executable pages cannot be freed by a final reentrant Release. Common
no-argument and pointer-only signatures use static thunks. If the process
cannot allocate executable closure memory for another supported signature,
creation fails before publishing any interface.

The owner/controller holds one native reference. Releasing or collecting it
does not disconnect independently retained native references. Explicit
`dispose` disconnects callbacks object-wide and drops the controller's
reference. Already-dispatched callbacks may finish, including returning their
fully validated outputs; later calls return `RO_E_CLOSED`.

Generated `implement` factories now wrap that unchanged low-level controller
in a language-neutral-in-semantics typed management facade. Its lazy `.value`
caches one owning primary QI view, rather than performing QI on every access.
Facade release clears its primary view and controller reference; disposal first
disconnects the native object. Neither path can recreate the primary view.
Independent-view helpers accept either facade or low-level controller.
Python outbound method handles retain their receiver natively without keeping
a PyO3 borrow across callback entry, so disposing the primary view from inside
its own callback remains valid.

Common Python reverse-conversion helpers live once in each generated package's
`_runtime.py`, shared by its interface modules. They are ordinary measured
generated code, not excluded coverage support. Method-specific ABI plans and
typed conversions remain with their interface.

Python declarations, annotations, imports, and conversion helpers share a
module-local symbol mapping keyed by canonical `TypeIdentity` and symbol role.
Self-class and self-interface references use the actual local declaration;
foreign class `Like` and identity markers import the defining module's symbol
and alias it to the consuming module's reference name. Owning class, `Like`,
and identity declarations keep their public names; conflicting foreign imports
or inline required-interface views receive identity-qualified aliases. Each
role is allocated independently, so aliasing an imported class does not rename
its noncolliding `Like` or identity import. Handler, delegate, array,
and result-dictionary conversions use the same mapping as ordinary members.
Self-import filtering distinguishes namespaces, kinds, and named versus closed
generic types, so `IBox<String>` cannot hide a distinct named `IBox_String`.

Struct modules retain their public `pack_*`, `unpack_*`, and `*_TYPE` names.
When different struct names normalize to the same helper name (for example,
`URLValue` and `UrlValue`), consumers import those helpers under distinct
identity-qualified aliases. Standalone interface and runtime-class modules keep
noncolliding embedded struct class names. When an embedded type conflicts with
an owning declaration or another visible type role, its declaration, annotations,
nested defaults, and forward/reverse conversions use the same allocated name;
native struct descriptors retain the original metadata identity.
Standalone struct modules retain aliases for imported fields. The existing
fail-closed guard for identical raw struct names in one closure remains.
The allocator also compares helpers with actual local and imported type/marker
symbols, not unrelated types elsewhere in the package. If a foreign type
collides with an owning struct's public helper or type constant, the foreign
import is aliased instead; the struct's isolated public API stays unchanged.
Actual native registration variables also participate in module allocation:
the interface registration, or a class's default/factory/static/required
registrations and its activation factory only when emitted. Registration
declarations and invocation sites read the same symbol roles, independently of
type aliases, so neither an existing helper nor a newly qualified helper alias
can overwrite a registration object.
Internal support imports use the same module-local reserved symbols and yield
to metadata names. The Object-input protocol keeps `_DynWinRTObject` when free,
otherwise takes the first available `_DynWinRTObject_2`, `_DynWinRTObject_3`, etc.
Both `.py` and `.pyi` imports and Object-input annotations read that allocated
support role, including array and collection inputs. Only symbols visible in
the module participate; metadata declarations, public exports, and native
descriptor identities are not renamed to make room for the protocol.
Enum declarations, namespace exports, defaults, and runtime conversions use the
same projected name, including named/closed-generic collisions; native enum
descriptors continue to use the original metadata identity.

Language bindings additionally gate dispatch on their environment/interpreter
lifetime. Callback roots belong to the native object, not merely the original
language wrapper. Shutdown disconnects language callback state before its
resources become unavailable. No synchronous callback is approximated by a
fire-and-forget thread-safe-function notification.

Explicit disposal is also the deterministic escape hatch for a handler that
strongly retains its own native object. Native references are external GC roots:
tracing them as ordinary language-only edges could collect an object that a
native consumer still owns. Python's GC integration is consequently
conservative in the presence of independently retained native references.
See the public guide for the binding-specific ownership rules.

The Python public implementation-view helper deliberately bypasses the
ordinary wrapper-identity cache, not the native initializer or projected
lifetime tracking. Thus two same-IID views have independently releasable QI
references, while ordinary `from_value` calls retain their existing identity
behavior.

Generated Node event registration releases the creator's delegate reference
and its call-local value after the native event source retains its own
reference. This prevents an unsubscribe closure's shared lexical environment
from keeping a removed delegate's referenced TSFN alive. It neither globally
unrefs callbacks nor changes cross-thread delegate dispatch.

### Shared delegate reverse calls

Complete delegate creation reuses the private `MethodPlan` and value marshaller
from interface implementations, not an IInspectable interface registration.
Delegates remain IUnknown-rooted, with exactly one `Invoke` at slot 3. Metadata
constructors are identification markers, never native vtable entries. Delegate
type descriptors retain `delegate(IID)` identity when used as generic arguments.
Native descriptors also preserve `Char16` (`c2`) versus `UInt16` (`u2`) when
computing a closed IID; their shared 16-bit value storage is not a type identity.

The shared dispatcher initializes outputs before checking thread/lifetime
policy, retains borrowed inputs, prepares every output before publishing any,
and pins the native object until an invocation finishes. Existing scalar
notification fast paths remain; extended signatures use cached libffi closures.
There is no global two-parameter limit.

Generated delegate factories and `NameFromValue` views share the validated
reverse-call projection: named multi-output results, capacity inputs for fill
arrays, and explicit native ownership. Python result delegates are agile
callbacks with interpreter/GIL guards. Node result delegates are owner-thread
only, while input-only notification delegates preserve queued foreign-thread
delivery. Neither language implicitly implements native async interfaces from
coroutines or promises. Forward methods, properties, out parameters, arrays,
generic collections, and async results project supported delegate outputs into
callable views directly (consuming the temporary raw handle, tracking the view
in the active projected lifetime scope, and preserving `._obj` COM identity);
unknown or unsupported delegate contracts fail closed to raw native values (or
language null). `NameFromValue` remains available for borrowing raw handles
explicitly. Reverse interface handlers keep their callable arguments.
The JS bridge borrows managed references for marshalling. The native forward
plan queries the required IID for a call-local pin; the reverse plan queries
it when preparing an owned output. Neither direction needs a second,
GC-owned `QueryInterface` result in the generated wrapper.

For delegate values containing managed references (scalar references, arrays,
and structs), the JS-to-native boundary accepts borrowed element/field lists at
signature-declared array and struct slots so JS allocates no intermediate owning
native array or struct wrappers. Rust owns the materialized array or struct and
drops partial conversions on error. In the other direction, generated interface
handlers, overrides, and delegates split owned arrays and structs into independent
handles and release the original handle whenever projection acquires a distinct
view or unboxes a value.
A projection failure rolls back every undelivered handle across all slots; once
delivered, the callback or caller may retain them. This does not consume arrays
or structs passed to the low-level API by user code or change legacy
notification element types.

## Value and output ownership

Generated Node implementations, overrides, and result delegates record fresh
output boxes and carriers at construction, never by comparing them with handler
values. The shared native output reader runs the result array's non-enumerable
cleanup hook after capture, even if a later slot fails. JS rolls back incomplete
results before publication. Direct descriptor calls return live values; nested
temporaries copied into native containers are released after that copy.

Incoming native interface pointers and HSTRINGs are borrowed. The reverse
marshaller retains or duplicates them before invoking user code, including
references in structs and arrays. The callback may retain these managed
values without retaining a pointer into the caller's stack or array buffer.

WinRT array directions have distinct plans:

| Direction | Native ABI | Callback contract |
| --- | --- | --- |
| Input/pass array | `UINT32 length, T* data` | Owned managed array of input elements |
| Output/receive array | `UINT32* length, T** data` | Owned array result; allocation uses CoTaskMem |
| Fill array | `UINT32 capacity, T* data` | Capacity input and exactly that many result elements |

Forward calls keep WinMD declaration order, with the return slot last. A
`UInt32` return on a fill method limits the visible array to the smaller of
the count and capacity. The caller releases any initialized strings, objects,
or managed struct fields beyond that prefix before returning the array.
For compatibility, low-level signatures treat a trailing `UInt32` output as
the count by default. When it is ordinary data, use `withoutFillCount()`
(JavaScript) or `without_fill_count()` (Python/Rust) on the signature.
Generated bindings mark ordinary UInt32 outputs even when they precede a
fill, so older runtimes that scan backwards for a count reject the signature
instead of truncating the buffer. The SDK's
[`IXboxLiveDeviceAddress.GetSnapshotAsBytes`](https://learn.microsoft.com/uwp/api/windows.networking.xboxlive.xboxlivedeviceaddress.getsnapshotasbytes)
uses an explicit `bytesWritten` count rather than a return slot. Its projected
tuple contains both the trimmed bytes and the count.

Before dispatch, every supplied output location is initialized, including
output lengths, pointers, structs, and fill buffers. Null required storage
returns `E_POINTER`; zero-length arrays may have null data pointers. Byte-size
multiplication is checked against the target's address width.

All outputs are prepared before any is published. Preparation validates exact
struct/enum identity, established scalar/array aliases, array element values,
and the requested interface IID. It acquires owned interface references,
duplicates strings, and constructs zero-initialized, allocator-correct array
buffers. Prepared values are RAII-owned, so a later failed output conversion
releases all earlier preparation.

Publication only transfers already-prepared ownership. It does not run a
handler or QueryInterface halfway through a multi-output result. Strings are
owned HSTRINGs, references transfer a `+1`, and receive arrays transfer both
their element ownership and their CoTaskMem allocation. Structs retain their
exact metadata layout on 32-bit and 64-bit targets.

Language exceptions and Rust panics become failing HRESULTs and never
successful placeholder values. The controller retains a contextual diagnostic
containing the interface, slot, HRESULT, and message. Python additionally uses
its unraisable-exception convention at the native callback boundary.

## Boundaries

Generic interface implementations, uninstantiated generic types, nested
arrays, unknown layouts, ABI-only pointer/out-value descriptors, asynchronous
language handlers, and synchronous cross-thread dispatch to JavaScript are outside this
release. Existing closed generic, delegate, nullable-reference, and native
async **values** can cross supported method contracts; this does not enable
user-defined generic implementations or automatic awaiting.

The Python binding rejects subinterpreters because its existing GIL attachment
path targets the main interpreter. Node callback state is scoped to its N-API
environment. These language-runtime gates supplement the native threading
policy rather than replacing it.

The generated descriptor is a complete metadata contract, not permission to
invent an IID or substitute an unrelated vtable. Low-level descriptor
construction is intended for tools and complete, ABI-correct fixtures.

IBackgroundTask is an application of this same machinery. Windows triggering,
CLSID activation, COM server hosting, package identity/deployment, and task
registration are separate concerns and are not performed by this facility.

See [the Node.js and Python usage guide](../guides/windows/winrt-interface-implementations.md).

## Independent-package registration regression

`tests\e2e\registration_identity_test.ps1` separately generates
`Windows.UI.Xaml.Data.INotifyPropertyChanged` and
`Microsoft.UI.Xaml.Data.INotifyPropertyChanged` in JavaScript and Python.
It runs each package alone and both package orders in fresh processes. Each
case creates a generated implementation, subscribes and unsubscribes through
the native interface, and deterministically releases the retained delegate
view and implementation owner. No XAML activation or bootstrap DLL is needed.

Run it against built bindings and codegen, with an installed Python runtime
and an existing WinAppSDK metadata reference list (one absolute path per line):

```powershell
.\tests\e2e\registration_identity_test.ps1 `
    -WinuiWinmd <path-to-Microsoft.UI.Xaml.winmd> -RefList <winmd-list.txt> `
    -Python <python-with-dynwinrt.exe>
```

`-Codegen` and `-JsRuntime` select alternate built artifacts. The script never
restores metadata or installs tools; generated packages and a JSON process
report remain under `tests\e2e\e2e_generated\registration_identity`.
