# Classic COM API Support Plan

This document is the user-facing capability map and roadmap for the Classic COM
interface portion of `Windows.Win32.winmd`.

It answers three practical questions:

1. Which COM APIs work today?
2. Which APIs work only for a limited native contract or through an unsafe
   declaration?
3. Which APIs are not currently possible, and what work would unlock them?

For ABI details and implementation architecture, see
[Classic COM support](../architecture/classic-com-support.md). For raw unsafe
design, see
[Classic COM raw unsafe](../architecture/classic-com-raw-unsafe.md). For usage
examples, see the
[Classic COM JavaScript guide](../guides/windows/classic-com-usage.md).
Automatic high-level unsafe companion generation is specified in
[Generated high-level unsafe COM companions](../architecture/classic-com-generated-unsafe.md).

## Current baseline

The current census was produced from
`Microsoft.Windows.SDK.Win32Metadata` **71.0.14-preview**:

```text
Windows.Win32.winmd SHA-256:
B64EE4818A7ED9F9D135038D58C51BD08369184D4D5ED428F20E9DE55DF8121D
```

| Result                                               | Interfaces | Percentage |
| ---------------------------------------------------- | ---------: | ---------: |
| Externally addressable Classic COM interfaces        |      7,929 |       100% |
| Complete safe generation                             |      5,700 |     71.89% |
| Rejected because at least one contract is incomplete |      2,229 |     28.11% |

The denominator contains addressable COM interface identities, not flat Win32
DLL exports. A complete interface means that its full inherited vtable can be
generated without guessing ABI, layout, count relationships, ownership, or
cleanup.

The 5,700 figure is semantic codegen coverage, not a claim that every interface
has a dedicated live Windows test or can be activated on every machine.

### Callee-allocated output audit

Ten interfaces become complete (5,690 → 5,700), with no withdrawals. The
following are absolute slots in SDK 10.0.26100 and the pinned WinMD, including
inherited declarations. All start with `IUnknown` (0–2). Unless noted, inputs
are required and borrowed for the call, outputs use fresh initialized cells,
and failed HRESULTs throw after rollback. A non-null interface output owns +1
(`Release`); BSTR, VARIANT, PROPVARIANT and SAFEARRAY results use `SysFreeString`,
`VariantClear`, `PropVariantClear` and `SafeArrayDestroy` respectively.
Allocated out pointers follow the [COM task allocator rules](https://learn.microsoft.com/windows/win32/com/memory-management-rules).

| Declaration | Audited slots and contracts |
| --- | --- |
| `UIAutomationClient.h` [IUIAutomation](https://learn.microsoft.com/windows/win32/api/uiautomationclient/nn-uiautomationclient-iuiautomation) | 3–4: compare borrowed elements or two `SAFEARRAY(I4)` runtime IDs, return BOOL. 5–12: owned root, HWND, point or focused element; build-cache forms require the cache request. `POINT` is passed by value (two LONGs, size 8, alignment 4 on x86/x64/ARM64). 13–22: create/get walkers, conditions and cache requests, returning owned interfaces. 23–24: property ID, by-value VARIANT and optional method-specific flags, owned condition. 25–31: logical conditions borrow individual pointers, `SAFEARRAY(UNKNOWN)` or counted `IUIAutomationCondition**` inputs at 27/30; counts are signed element counts. |
| `IUIAutomation` events | 32–41: register/remove automation, property, structure and focus handlers or remove all. Only the cache argument may be NULL. 34 takes a PROPERTYID pointer plus signed count; 35 borrows `SAFEARRAY(I4)`. Registration may retain references independently of the caller. |
| `IUIAutomation` conversions and discovery | 42: counted integers to owned `SAFEARRAY(I4)`. [43](https://learn.microsoft.com/windows/win32/api/uiautomationclient/nf-uiautomationclient-iuiautomation-intsafearraytonativearray) and [46](https://learn.microsoft.com/windows/win32/api/uiautomationclient/nf-uiautomationclient-iuiautomation-safearraytorectnativearray): borrowed I4/R8 SAFEARRAY to allocated `int**`/`RECT**` output and signed `int*` count. 44–45: by-value RECT (four LONGs, size 16, alignment 4 on all three targets) or VARIANT to fresh VARIANT or RECT. 47–48: owned proxy entry/mapping. 49–50: owned programmatic-name BSTR. 51–52: independent owned ID and name SAFEARRAYs (I4, BSTR). 53: by-value VARIANT to BOOL. 54–55: owned reserved `IUnknown*`. 56–57: borrowed `IAccessible*`, child ID and, at 57, required cache; owned element. |
| `IUIAutomation2`–[IUIAutomation6](https://learn.microsoft.com/windows/win32/api/uiautomationclient/nn-uiautomationclient-iuiautomation6) | 58–63: BOOL focus and DWORD timeout get/put pairs. 64–69 and 77–78: text edit, changes, notification and active text position handler pairs with nullable cache on add. [66](https://learn.microsoft.com/windows/win32/api/uiautomationclient/nf-uiautomationclient-iuiautomation4-addchangeseventhandler) borrows `int*` change types with a signed count and a resolved handler IID; this does not project the handler's own vtable. 70–72: create an owned group or add/remove a borrowed group on an element. 73–76: recovery and coalescing enum get/put pairs. |
| [IUIAutomationAndCondition](https://learn.microsoft.com/windows/win32/api/uiautomationclient/nf-uiautomationclient-iuiautomationandcondition-getchildrenasnativearray) and [IUIAutomationOrCondition](https://learn.microsoft.com/windows/win32/api/uiautomationclient/nf-uiautomationclient-iuiautomationorcondition-getchildrenasnativearray) | The condition base adds no slots. 3: signed child count. 4: `IUIAutomationCondition***` plus `int*` count; transfer each initialized +1 reference, then `CoTaskMemFree` the table. 5: owned `SAFEARRAY(UNKNOWN)` of conditions, not a task allocation. |
| `ShObjIdl_core.h` [IShellItem](https://learn.microsoft.com/windows/win32/api/shobjidl_core/nn-shobjidl_core-ishellitem) and [IShellItem2](https://learn.microsoft.com/windows/win32/api/shobjidl_core/nn-shobjidl_core-ishellitem2) | 3: nullable bind context, borrowed handler GUID and REFIID, owned selected interface. 4: owned parent. 5: task-allocated display name. 6–7: preserve `S_FALSE` with partial attributes or nonzero comparison. 8–11: owned REFIID-selected `void**` outputs; 9 requires a creation object, 10 borrows `cKeys` PROPERTYKEYs, 11 borrows a key. 12: nullable bind context. 13–20: borrow REFPROPERTYKEY and return PROPVARIANT, GUID, FILETIME, signed integer, [task-allocated PWSTR](https://learn.microsoft.com/windows/win32/api/shobjidl_core/nf-shobjidl_core-ishellitem2-getstring), unsigned 32/64-bit integer or BOOL. |
| `oaidl.h` [IDispatch](https://learn.microsoft.com/windows/win32/api/oaidl/nn-oaidl-idispatch) → `taskschd.h` [IRegisteredTask](https://learn.microsoft.com/windows/win32/api/taskschd/nn-taskschd-iregisteredtask) | 3–4: type info count and owned type info. 5: borrowed OLE names and caller DISPID array share `cNames`. 6: exact `Invoke` plan with DISPPARAMS, optional result, EXCEPINFO and argument error. 7–11: name/path BSTRs, state enum and 16-bit VARIANT_BOOL get/put. 12–13: by-value VARIANT and initially null running-task cell (always requested, may remain null); `RunEx` also takes flags, session ID and nullable user BSTR. 14: zero flags and owned instance collection. 15–18: DATE, LONG result, LONG missed count and DATE. 19–22: owned definition, XML/security BSTRs, borrowed security BSTR plus flags. 23: zero flags; `S_FALSE` means unable to stop instances. [24](https://learn.microsoft.com/windows/win32/api/taskschd/nf-taskschd-iregisteredtask-getruntimes): two borrowed SYSTEMTIME pointers, requested/actual DWORD and task-allocated SYSTEMTIME array. Both `S_OK` and `S_FALSE` publish the returned prefix; the latter signals additional runs. |

Regenerate callers using these interfaces from the safe package instead of
`*Unsafe`. `IShellItem.getAttributes` and `compare` (Python: `get_attributes`
and `compare`) now return `[HRESULT, value]` or `(HRESULT, value)` rather than
discarding the status.

### Automation caller-storage audit

Five interfaces become complete (5,685 → 5,690), with no withdrawals.
The table covers every slot after `IUnknown` against SDK 10.0.26100 and
the pinned WinMD. Ordinary HRESULT failures throw; typed interface outputs
own a reference when non-null. The generated API always requests the
documented optional output cells, never caller-provided mutable storage.

| Declaration | Audited slots and contracts |
| --- | --- |
| `wbemcli.h` [IWbemClassObject](https://learn.microsoft.com/windows/win32/api/wbemcli/nn-wbemcli-iwbemclassobject) | 3, 11, 12, 14–15, 25: qualifier sets, clone and spawn return owned interfaces. 4: `Get` returns a fresh VARIANT, CIM type and flavor. 5: `Put` borrows a VARIANT or passes NULL; specify a nonzero CIM type only to create a null class property, never for an instance. 6: `Delete` preserves `WBEM_S_RESET_TO_DEFAULT`. 7: `GetNames` returns an owned BSTR SAFEARRAY; truth filters require a qualifier name and identity also requires a value. 8–10 and 22–24: begin/next/end for properties and methods. 13, 17, 26: text and origins receive owned BSTRs. 16 and 18 preserve comparison and ancestry success codes. 19–21: get both signature cells (possibly null), borrow nullable signatures for put, delete by name. |
| `wbemcli.h` [IWbemQualifierSet](https://learn.microsoft.com/windows/win32/api/wbemcli/nn-wbemcli-iwbemqualifierset) | 3–6: get a fresh VARIANT and flavor, put a required borrowed value, delete by name, get owned BSTR SAFEARRAY. 7–9: begin/next/end with owned name, VARIANT and flavor. |
| `oaidl.h` [IPropertyBag](https://learn.microsoft.com/windows/win32/api/oaidl/nf-oaidl-ipropertybag-read) | 3: request the native type using an initialized `VT_EMPTY` VARIANT and nullable `IErrorLog`. 4: write a required borrowed VARIANT. Both require the property name. |
| `wincodecsdk.h` [IWICMetadataReader](https://learn.microsoft.com/windows/win32/api/wincodecsdk/nn-wincodecsdk-iwicmetadatareader) and [IWICMetadataWriter](https://learn.microsoft.com/windows/win32/api/wincodecsdk/nn-wincodecsdk-iwicmetadatawriter) | 3–5 and 8: format GUID, owned handler, count, owned enumerator. 6–7: independent empty PROPVARIANT cells for schema/id/value by index or value by key. 9–12: set/remove by key or index. Schema inputs are nullable, key and value inputs required and borrowed. Writer inherits the reader's exact slots. |

Only `S_OK` publishes a WMI enumeration item. `WBEM_S_NO_MORE_DATA`
returns just the status. `SysFreeString`, `VariantClear`, `PropVariantClear`,
`SafeArrayDestroy` and `Release` follow the slot, including rollback.
`IWbemLocator::ConnectServer` now accepts null credentials, locale, authority
and context. Set proxy impersonation only on a trusted service connection.

`IWbemObjectAccess` stays incomplete: slots 28–29 require byte-count and
initialized-range evidence. The inherited `IDispatch` plan cannot describe
`IDispatchEx::InvokeEx` result/exception validity, and `GetNextDispID`
needs `S_FALSE` handling. Unverified derived interfaces do not inherit a
complete-interface audit.

### Caller-array audit

The caller-array audit adds **6** complete projections and withdraws **9**
(5,688 → 5,685). The following checks cover all inherited and declared slots
after `IUnknown` against Windows SDK 10.0.26100. `IWICPalette` was already
complete but now uses exact evidence: `getColors(capacity)` / `get_colors(capacity)`
returns only the `pcActualColors` prefix, not caller-provided storage.

| SDK declarations | Audited contracts |
| --- | --- |
| `d2d1.h`, `d2d1_1.h` | `ID2D1GradientStopCollection` (3–7) and `ID2D1GradientStopCollection1` (through 12): owned factory output, direct count and enum getters, two void copy methods with documented zero-filled excess stops. |
| `d2d1svg.h` | `ID2D1SvgPointCollection` (3–9) and `ID2D1SvgStrokeDashArray` (3–11): inherited factory, possibly null element and owned clone; scalar removal/count, counted updates and exact-range reads. MSVC calls against the SDK confirm `D2D1_SVG_LENGTH` at update/read slots 7/9 and `FLOAT` at 8/10, in reverse order within each C++ overload group. |
| `wbemcli.h` | `IEnumWbemClassObject` (3–7): reset, [timed Next](https://learn.microsoft.com/windows/win32/api/wbemcli/nf-wbemcli-ienumwbemclassobject-next) with mandatory fetched count and owned rows, async sink input, owned clone, timed skip. `Next`, `NextAsync` and `Skip` preserve successful HRESULTs. |
| `tapi3if.h` | `IEnumAddress` (3–6): [Next](https://learn.microsoft.com/windows/win32/api/tapi3if/nf-tapi3if-ienumaddress-next) transfers fetched address references; optional fetched storage may be omitted for one item only. Reset and owned clone use ordinary HRESULTs; [Skip](https://learn.microsoft.com/windows/win32/api/tapi3if/nf-tapi3if-ienumaddress-skip) preserves `S_FALSE`. |

`ID2D1Transform`, `ID2D1ComputeTransform`, `ID2D1DrawTransform` and
`ID2D1SourceTransform` remain incomplete. Direct2D guarantees that the count in
[MapOutputRectToInputRects](https://learn.microsoft.com/windows/win32/api/d2d1effectauthor/nf-d2d1effectauthor-id2d1transform-mapoutputrecttoinputrects)
and [MapInputRectsToOutputRect](https://learn.microsoft.com/windows/win32/api/d2d1effectauthor/nf-d2d1effectauthor-id2d1transform-mapinputrectstooutputrect)
matches the transform's `GetInputCount()`. A caller-supplied capacity cannot
enforce that requirement.

An input capacity alone does not establish the initialized range of an
owning output array. `IMDSPEnumDevice`, `IMDSPEnumStorage`, `IWMDMEnumDevice`,
`IWMDMEnumStorage`, `IJsEnumDebugProperty`, `IDeconstructableConcept`,
`IModelIterator`, `IWbemHiPerfEnum` and `IWbemHiPerfProvider` now remain
incomplete pending an audited range and cleanup contract.

The InOut audit adds **6** exact-registry-dependent interfaces and withdraws
**36** previously complete projections (5,718 → 5,688). Ten passed an
interface pointer where the ABI required another indirection, and 26 accepted
a character count independent of the input storage. Both shapes now fail
closed. A validated counted interface array remains distinct from a single
borrowed interface.

| Audited declarations (Windows SDK 10.0.26100) | Complete projections and contract |
| --- | --- |
| `wincodec.h`, frame slots 3–13 | `IWICBitmapFrameEncode`: caller-owned GUID negotiation, counted color contexts and pixel bytes, borrowed inputs and a +1 metadata writer. |
| `wincodec.h`, transform slots 3–6 and derived slot 7 | `IWICBitmapSourceTransform`, `IWICBitmapSourceTransform2`: bounded pixel output, mutable dimensions and format, BOOL output. The extension takes an input format and a counted array of caller-supplied color contexts, and returns the actual count. |
| `strmif.h`, slots 3–19; `sbe.h`, inherited slots and slot 20 | `IMediaSeeking`, `IStreamBufferMediaSeeking`, `IStreamBufferMediaSeeking2`: scalar/time and GUID inputs/outputs, four preserved success statuses, flag-dependent position pointers. The first derived interface adds no slots; [SetRateEx](https://learn.microsoft.com/previous-versions/ms786788(v=vs.85)) takes two values and returns ordinary success. |

Unverified GUID directions, nullable cookies and output-only scalars do not
become safe merely because storage is available. In particular, `IGameExplorer`,
`IWiaDevMgr` and `ICommandStream` need additional success-status contracts;
`IDirectMusic` and `IDirectMusic8` also need proven null aggregation arguments.
`IBDA_AutoDemodulateEx` and `ITunerCap` still need a proven GUID buffer
capacity/length relationship. Seven `IRTCEnum*` interfaces still need a
fetched-count contract for their owning output arrays.

PR4 promotes **24** previously raw-metadata-complete interfaces by naming
otherwise validated normal overloads explicitly. Every member of a formerly
rejected same-shape/arity or projected-buffer group receives
`<camelName>AtSlot<absoluteVtableSlot>`; the ambiguous unsuffixed method is not
emitted. Existing distinguishable overload dispatch, native ABI/conversion/
lifetime plans, and already-supported generated output remain unchanged.
Alias collisions and synthesized/dynamic-IID/non-normal groups still fail
closed. This needs no further manifest version change and does not turn the
PR3 bounded-copy facades into complete native interface projections.
See [overload usage and limits](../guides/windows/classic-com-usage.md#58-explicit-overload-names).

Reproduce the census with:

```powershell
npx dynwinrt-codegen com-census `
  --winmd C:\path\to\Windows.Win32.winmd `
  --json
```

## How we describe support

| Label           | What users can expect                                                                                                                                                         |
| --------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Verified live   | Generated code has been exercised against a real Windows COM implementation.                                                                                                  |
| Safe generated  | The complete interface passes metadata, ABI, layout, ownership, and cleanup validation. It may still require hardware, software, or an application-specific acquisition path. |
| Semantic unsafe | The caller manually declares a trusted IID and signature while selecting a dynwinrt-managed ownership plan such as COM, BSTR, or CoTaskMem.                                   |
| Raw unsafe      | The caller supplies native memory, pointers, pointer slots, layout, and cleanup. dynwinrt guarantees only ABI execution.                                                      |
| Not supported   | The required calling convention, threading, marshaling, server, or runtime primitive is unavailable.                                                                          |

Safe generation is determined per complete interface and metadata version. A
safe wrapper is not generated from only the methods an application happens to
call, and safe generation never falls back to an unsafe layer.

## APIs users can rely on today

These APIs represent the strongest support level because they combine complete
generation with real runtime coverage.

| Area                 | API examples                                                          | What is covered                                                                                                                                                         |
| -------------------- | --------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| COM fundamentals     | `IUnknown`, `IClassFactory`                                           | Inheritance, QueryInterface, dynamic-IID output, owned `+1` references, class factory acquisition, and server locking.                                                  |
| Memory and streams   | `IMalloc`, `ISequentialStream`, `IStream`                             | Direct scalar/pointer/void returns, allocator identity, byte buffers, actual lengths, seek, `STATSTG`, interface outputs, and failure cleanup.                          |
| Binding and errors   | `IBindCtx`, `ICreateErrorInfo`, `IErrorInfo`                          | Validated POD layout, acquisition helpers, wide strings, BSTR output, thread-local error state, and deterministic release.                                              |
| Shell links          | `IShellLinkW`, `IPersistFile`                                         | Coclass activation, wide strings, enums, nested POD output, persistence interfaces, and QueryInterface views.                                                           |
| Shell UI             | `TaskbarList`, `ITaskbarList3`, `FileOperation`, `FileOpenDialog`     | Coclass construction, inherited slots, HWND input, unsigned flags, `u64`, and option/state round trips.                                                                 |
| Property System      | `IPropertyStore`                                                      | `PROPERTYKEY`, owned PROPVARIANT values, Set/Get/Commit, and cleanup.                                                                                                   |
| Automation core      | `IDispatch`                                                           | `GetIDsOfNames`, natural-order `DISPPARAMS`, optional Invoke outputs, EXCEPINFO, VARIANT results, and HRESULT failure information.                                      |
| Imaging              | `IWICImagingFactory`, `IWICBitmapFrameEncode`                         | Explicit CLSID activation, typed interface outputs, pixel format negotiation, and in-memory PNG encoding.                                                                |
| WinRT interop        | `IDataTransferManagerInterop`, `ISystemMediaTransportControlsInterop` | HWND plus REFIID bridges and owned WinRT interface output.                                                                                                              |
| JavaScript COM sinks | `IFileDialogEvents`, `IDropTarget`                                    | Generated JavaScript implementations, real `Advise`/`Unadvise`, static and libffi callbacks, POD/InOut arguments, multiple interfaces, and canonical IUnknown identity. |

The live Classic COM suite currently contains **19 JS runners** (`-Lang com`)
and **14 Python runners** (`-Lang com-py`) — including Wave 8 cross-language
parity for POD named fields/live sub-views/readonly `cbStruct`, branded Win32
handles (`HWND`/`HICON`/`HBITMAP`), `using`/`with` disposal (including
`DynComDispatchInvokeResult`), and live stock-Windows `*Unsafe` v2 companions
(`IWICBitmapLockUnsafe`, `IWICBitmapEncoderUnsafe`):

```powershell
$env:DYNWINRT_WIN32_WINMD = "C:\path\to\Windows.Win32.winmd"
.\tests\e2e\e2e_test.ps1 -Lang com,com-py
```

## Native contracts supported by the safe generator

An API not named above may still be safe when all of its methods use these
modeled contracts.

| Native contract      | Current support                                                                                                                             |
| -------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| Scalars and enums    | Signed and unsigned integers, floating point, BOOL, HRESULT, pointer-sized values, enums, and flags.                                        |
| GUIDs and interfaces | GUID values, REFIID/REFGUID, typed interface input/output, QueryInterface, dynamic-IID `void**`, and owned `+1` output.                     |
| Native POD structs   | Validated x86, x64, and ARM64 layouts with primitive, enum, GUID, pointer-sized, nested POD, and fixed primitive-array fields.              |
| Native unions        | Tagged, validated pointer-input unions with safe POD fields. By-value, output, nested-owning, and undiscriminated unions are not supported. |
| Strings              | BSTR, HSTRING, supported PWSTR/PSTR inputs and outputs, embedded NUL BSTR values, and matching allocator cleanup.                           |
| Counted buffers      | Typed input buffers, caller-owned output buffers, capacity/actual-length patterns, exact bounded sizing, and known CoTaskMem outputs.       |
| Automation values    | Defined subsets of VARIANT, SAFEARRAY, PROPVARIANT, DISPPARAMS, and EXCEPINFO.                                                              |
| Return conventions   | Ordinary and semantic HRESULT, direct scalar, direct void, and exact registered direct-pointer contracts such as `IMalloc`.                 |
| COM object semantics | Coclass activation, inherited interfaces, `projectAs` QI views of managed values or wrappers, automatic release, and idempotent explicit release. |

The safe `/com` entrypoint exports `projectAs(value, InterfaceClass)`. It
borrows a managed native value or generated wrapper and returns an independent
QueryInterface owner of a registered generated safe COM interface. Raw
pointers and unsafe target classes are rejected.

`IMMDevice` is now safe-complete: `activate(InterfaceClass)` infers the returned
wrapper, fixes `CLSCTX_INPROC_SERVER = 1`, and passes native NULL activation
parameters. The supported targets are `IAudioClient`, `IAudioEndpointVolume`,
`IAudioMeterInformation`, `IAudioSessionManager`, and `IAudioSessionManager2`.
Other/custom targets, async activation, and loopback or other parameterized
activation remain outside this subset. `getId()` returns a string with exact
CoTaskMem cleanup. This uses generated semantic plans and shared runtime
primitives, not per-interface native adapters; the WinRT root is unchanged.
See the [audio endpoint example](../guides/windows/classic-com-usage.md#55-audio-endpoint-activation).

## JavaScript interface implementation

dynwinrt can dynamically implement an interface in JavaScript when:

- the interface is rooted in `IUnknown`;
- its complete inherited vtable is contiguous and validated;
- every callback argument, output, and return value has a completed inbound ABI
  plan;
- output ownership can be prepared under RAII and committed atomically; and
- callbacks execute synchronously on the thread that created the implementation.

Generated implementations support multiple interface views, canonical
`IUnknown` identity, shared reference counting, common-signature static thunks,
dynamic libffi closures, common native values, and failure containment. They do
not provide general cross-apartment callback dispatch, `IInspectable`
implementation, aggregation, or custom marshaling.

## APIs not supported by the safe layer today

| API or family                                              | Current blocker                                                                                      | Raw direction                                                                                     |
| ---------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------- |
| Non-HGLOBAL/device-specific clipboard and drag-and-drop    | `DVTARGETDEVICE` and the remaining `STGMEDIUM` alternatives have distinct layout and release rules. | Opaque aligned storage and explicit type-specific cleanup until each semantic alternative exists. |
| DXGI/D3D `GetPrivateData`                                  | The same payload may be bytes or an AddRef'd interface pointer.                                      | Caller-selected byte storage or pointer slot with explicit adoption.                              |
| Generic typed interface `InOut`                            | Replacing an interface pointer requires explicit old/new reference transfer.                         | Inline `InterfaceReplacement` (`{ owner, mode }` in JS / `InterfaceReplacement(owner, mode=...)` in Python) with one independent `+1` owner per slot and pre-dispatch in-place rollback. |
| Advanced Automation                                        | BYREF VARIANTs, additional alternatives, replacement arrays, and nested ownership are incomplete.    | Raw storage can expose ABI reach; safe support still requires dedicated value and cleanup models. |
| Custom allocators and resource handles                     | The runtime lacks the exact cleanup operation.                                                       | Raw pointer plus explicit cleanup primitive where one exists.                                     |
| Cross-apartment callbacks                                  | JavaScript is tied to its V8 owner thread while COM callbacks can be synchronous on foreign threads. | Not solved by raw ABI; requires marshaling and dispatch architecture.                             |
| COM aggregation, custom marshaling, and registered servers | These change object identity, activation, and process semantics rather than only method ABI.         | Separate architecture work.                                                                       |
| Flat Win32 DLL exports                                     | They are not COM vtable methods.                                                                     | Use the separate [contract-driven Win32 layer](../architecture/flat-win32-contracts.md) for supported exports. |

## How users check a specific API

Run a dry run against the exact metadata version used by the application:

```powershell
npx dynwinrt-codegen generate `
  --winmd C:\path\to\Windows.Win32.winmd `
  --class-name Windows.Win32.System.Com.IStream `
  --output .\generated `
  --dry-run
```

Interpret the result as:

```text
Success = the complete interface is safe generated for this metadata version.
Failure = inspect the diagnostic, then decide whether the missing fact belongs
          in semantic unsafe, raw unsafe, or unsupported architecture work.
```

## Unsafe layers

Both JavaScript (`@microsoft/dynwinrt/com`, `/com/abi`, `/com/unsafe` +
permanent `/com/unsafe/raw` compatibility alias) and Python (`dynwinrt.com`,
`dynwinrt.com.abi`, `dynwinrt.com.unsafe`) share the same 3-layer boundary
backed by `crates/dynwinrt/src/com_raw.rs` and the unified 6-cleanup
`OwnedHandleCleanup`. Safe generated modules import only Tier 1 and Tier 2
(`/com/abi` / `dynwinrt.com.abi`).

Tier 3 (`@microsoft/dynwinrt/com/unsafe` and `dynwinrt.com.unsafe`) hosts both
manual semantic unsafe helpers and raw ABI primitives (`DynComRaw`,
`DynComRawCleanup` with 14 standard cleanups, `DynComRawMemory`,
`DynComRawPointer`, `DynComRawOwnedComPointer`, `DynComRawStructLayout`,
`DynComRawUnionLayout`). Raw primitives do not infer ownership or call cleanup
automatically. Python Phase 4 integrates `DynComRawOwnedComPointer` with
`ForeignComDropQueue`, `ComApartment` drain, `DynComRawApartmentGuard`,
`OwnedComStorage::Raw*` leases, free-threaded `gil_used = false` safety, and
transactional `adopt_owned_handle`. Phase 1A is complete:
nonzero zero-initialized aligned allocations, checked native-endian primitive
and pointer-width access, owner-retaining in-allocation pointers, unowned
external pointers, borrowed conversion into the existing COM invocation path,
and reentrant-release-safe invocation leases.

The first Phase 1B block adds explicitly unsafe bounded external views plus
architecture-specific raw struct and closed C-POD union descriptors. Validated
recursive structs support scalar, GUID, pointer, nested struct, and fixed-array
fields; existing signatures cover by-value input, pointer input, output,
InOut, and direct struct return. External views never free caller memory.
The next block adds retained borrowed managed pointers, dedicated raw +1 COM
owners, atomic managed adoption, explicit detach/transfer, caller-managed
interface InOut reconciliation, and fixed standard cleanup for COM task/local/
global/BSTR/SAFEARRAY/VARIANT/PROPVARIANT/STGMEDIUM/handle/icon/GDI resources.
RawCom invocation leases retain a temporary +1 across every dispatch path;
detached pointers remain RAII-owned until adoption, and slot transfer writes
before disarming ownership.
Closed, fully described recursive unions support by-value input, Out, InOut,
and direct return on x64 and i686. ARM64 classification compiles but remains
runtime-gated pending an executable oracle. Win64 3/5/6/7-byte by-value
aggregates are rejected at the top-level CIF boundary for the bundled libffi
3.5.2 irregular-size argument passing/copy defect; valid naturally laid out
outer aggregates may contain an odd-sized union.

RawOutbound by-value structs additionally require recursive natural C field
offsets, alignment, and final size. Unexplained gaps or inflated tail padding
are rejected; intentional reserved bytes require explicit fixed `u8` fields.
Semantic explicit layouts and raw pointer-only storage are unchanged.

The independent test-only C oracle is compiled by MSVC and executes live on
x64 and i686, covering register/stack positions, register and sret returns,
HFA1/HFA2/HFA4, mixed non-HFA, nested struct/union forms, sentinels, guarded
destination canaries, indirect U16 local-copy mutation, and input
immutability. Core tests additionally guard direct-return storage on both
sides and validate the guards immediately after dispatch; production storage
is unchanged. CI runs the exact test with `test-hooks` on x64 and live i686.
The same C/Rust oracle cross-compiles in CI for ARM64 with `--no-run`, but the
core runtime gate remains until native execution is available. Production
builds omit `test-hooks` and do not compile or link the C oracle. windows-rs
BITS and WHV union types provide additional layout evidence. Phase 1 is
therefore complete only for the documented x64/i686 in-process
current-apartment outbound subset, not cross-platform complete.

The final Phase 1 matrix executes representative raw `GetPrivateData`,
`IsFormatSupported`, `GetData`, and interface-InOut contracts with real fake
vtables. It also covers pointer depth through `T***`, required/nullable
pointers, every struct direction and return, caller/callee buffers, cleanup
failure paths, the managed/raw bridge, and all standard cleanup wrappers.
`IsFormatSupported` includes its real share-mode argument and documented
shared/exclusive output rules. `GetData` uses real `TYMED_HGLOBAL` cleanup both
with and without `pUnkForRelease`. Interface InOut has distinct
consume-old/replace, preserve-old/replace, and unchanged-slot tests.
This demonstrates raw reach only; the named interfaces remain unsafe and
absent from complete safe generation. Phase 1 is complete for the documented
x64/i686 in-process current-apartment outbound subset, with explicit aggregate
and ARM64 gates.

### Generated `*Unsafe` v2 companions (JS & Python)

The ordinary `generate` command (`--lang js` and `--lang py`) reuses the exact
capability-census method classifier after complete safe projection fails.
Both targets consume the shared language-neutral IR in
`codegen/com/unsafe_ir/{mod,plan}.rs` and emit isolated `<Interface>Unsafe`
companions under `generated/com/unsafe/` plus deterministic
`generated/com/unsafe/support.json` (**`UNSAFE_SUPPORT_SCHEMA_VERSION = 14`**,
alongside JS **`COM_MANIFEST_VERSION = 8`** and Python **`COM_PY_MANIFEST_VERSION = 2`**).
Safe barrels (`generated/com/index.*` and `generated/com/__init__.*`) and Tier-1
surfaces never export `*Unsafe` symbols.

Wave 8 v2 replaces legacy v1 wrapper classes (`UnsafePointee`,
`UnsafeCountedBuffer`, `UnsafePointerOutput`, `UnsafeHandleOutput`,
`UnsafeInterfaceReplacement`, `UnsafeRawCall`) with direct pointee and
`CountConst` counted-buffer inputs, required trailing options (JS
`{ ownership }` / `{ cleanup }` / `{ outputs }`) or keyword-only arguments and
`PointerOutput`/`HandleOutput` + `NamedTuple` (Python), inline
`InterfaceReplacement` with pre-dispatch in-place rollback, anchored
lease-checked `UnsafeOwnedPointer.view()`, dedicated JS `UnsafeOwnedHandle` vs
unified Python `DynComOwnedHandle`, one-shot `UnsafeFailureOutput.take()` (and
Python `UnsafeFailedHandle.take()`), `Symbol.dispose`/`using` & `with`
disposal, and Python PEP 562 lazy `com.unsafe` indexing + PEP 517 wheel
`support.json` packaging. Classifier fixes for `effective_pointer_depth >= 2`
(`PWSTR*`/`LPVOID*` outputs), 1-field handle structs (`nested_pointer_lifetime`),
and direct pointer/handle returns eliminate all unmodeled raw fallbacks across
pinned Win32Metadata 71.0.14-preview (`unmodeledManualContract` / legacy
`UnsafeRawCall` = 0).

Pointer-width inputs and direct results remain exact `bigint` values in JS (`int` in Python):
`NativeIsize` uses I32 on i686 and I64 on 64-bit targets; `NativeUsize` uses
U32 on i686 and U64 on 64-bit targets. Empty/zero interface IIDs, unsupported roots, and
non-addressable identities block every method before companion selection.
`MFASYNCRESULT` therefore produces no callable class.

When an interface has no executable method, generation transactionally commits
a schema-14 report containing every blocked/manual method and exact reasons,
emits no class module, and then exits nonzero. The metadata record is a
sorted, deduplicated set of every loaded emission/reference/sibling winmd, with
per-file hashes, a set hash, and an optional exact defining file; it contains no
local paths. Concurrent incremental COM generation is serialized by a
crash-safe OS file lock shared by WinRT-only, COM-only, mixed, report-only,
and Python writers. The complete output root is staged and replaced as one
transaction, covering cleanup, manifest/support, barrels, package files, and
the `com` subtree. Pre-publication failure restores the previous root
byte-for-byte. Successful publication is the commit point; later backup
cleanup failure keeps the complete new root, warns, retains residue, and
retries cleanup on the next locked run. Owner-marked stage/backup residue from
process termination between publication renames is recovered under that same
lock; ambiguous or unowned residue fails closed.

Unmanaged file symlinks, directory symlinks, and junctions inside an existing
output are detected without following reparse targets. Their directory entries
move from backup to stage immediately before publication and move back on
pre-publication rollback. No-follow residue cleanup removes only the links,
never an external target. Case aliases, managed/staged/manifest ownership
conflicts, transaction-residue names, and unsupported reparse tags fail closed.

Safe and unsafe modules use the canonical lowercase/kebab (JS) or snake_case
(Python) namespace layout, for example
`com/windows/win32/ui/shell/ITaskbarList3.js` and
`com/unsafe/windows/win32/ai/machine-learning/win-ml/IWinMLEvaluationContextUnsafe.js`.
The short class name remains `IWinMLEvaluationContextUnsafe`. A short barrel
export is emitted only when globally unique; ambiguous names are available only
through deep modules, and incremental order does not affect the resulting
barrel.

Generated and retained paths share an ASCII case-folded Windows identity.
Traversal, rooted/drive paths, trailing dots/spaces, reserved device names, and
case-only namespace/type collisions fail closed. Existing cross-root shared
ownership additionally requires the staged file to exist and exactly match the
planned bytes before overwrite.

CI also generates real official safe `IWbemServices`, `IDataObject`, and
`IAudioClient` wrappers plus `*Unsafe` companions (including live stock-Windows
`IWICBitmapLockUnsafe` and `IWICBitmapEncoderUnsafe` in both JS and Python E2E).
The WMI test object uses the official `IWbemServices_Vtbl` through slot 25 and
ABI-correct `IWbemClassObject` and `IWbemCallResult` tear-offs with one
canonical IUnknown and shared reference counting.

Generated companions are outbound only. They do not infer output ownership,
provide callbacks or `implement()`, solve acquisition or apartment transfer, or
make raw storage safe.

`IWbemServices::OpenNamespace` is covered by exact direction and ownership
evidence (`[out]`, not InOut) on the safe surface: generated options hide
`pCtx`, enforce exact `lFlags` 0 vs 16 (`WBEM_FLAG_RETURN_IMMEDIATELY`), adopt
the requested non-null `+1`, and release dirty failure output. Generic
interface InOut parameters remain manual `InterfaceReplacement` contracts.

### Safe contract evidence census

Stage 1 of the
[Classic COM contract evidence registry](../architecture/classic-com-contract-evidence-registry.md)
classifies all 5,700 safe-complete interfaces exactly once:

| Evidence class | Interfaces |
| --- | ---: |
| `standard_derived` | 5,305 |
| `exact_registry_dependent` | 395 |

The registry declares 591 selector-specific entries; all 591 match pinned
metadata, 506 distinct entries are consumed by complete safe plans, which contain 887
entry/interface plus 484 family/interface dependencies. They also consume
5,975 metadata-attribute and 26,159 universal COM-rule dependency sets.
Entry/interface dependencies by kind are SAFEARRAY 339, enumerator-next 76,
borrowed-handle 54, ownership 185, parameter-direction 59, bounded-two-call 16,
counted-buffer 39, conditional-output 10, flag-selected-buffer 3, null-input 55,
semantic-HRESULT 27, compound-dispatch 2, borrowed-storage 15, and contextual-effect 7. Complete per-entry status,
per-family rollups, and per-interface entry IDs are retained in the summary
and interface CSV.
These are dependency counts, not net contribution; no ablation claim is made.

The 24 PR4 promotions comprise 23 standard-derived interfaces and one
exact-registry-dependent interface, `IGenericDescriptor2`. Its inherited
`GetBody` reuses an existing slot-6 ownership entry; no registry entries or
distinct safe-consumed entries are added.

Borrowed buffers now have synchronous **owned-copy** transactions for WASAPI
render/capture, STA WIC BGRA8 locks, and linear `IMFMediaBuffer`. Audio requires
observed successful initialization and GetService provenance; external
initialization alone grants no copy capability. Render/capture and linear MF
remain copy-only facades and do not increase the safe-complete census. WIC
preserves its existing native methods and adds a read-copy operation.
Exclusive event-driven render, native-backed JS views, writable external WIC
locks, and general signed-pitch/plane `IMF2DBuffer`/`IMF2DBuffer2` access remain
unsupported. See [the bounded copy contract](../architecture/classic-com-support.md#bounded-borrowed-buffer-copies).

Generic scalar BSTR output/replacement and 24 `STANDARD_NEXT` enumerator
entries remain typed COM standard rules. Eighteen complete safe interfaces
consume the generic enumerator rule.
ISequentialStream `Read`/`Write` and IDispatch `Invoke` are distinct exact
entries with full selectors, fingerprints, and citations.
`IAudioClient::IsFormatSupported` adds an exact shared/exclusive conditional
output contract, while `GetMixFormat` and
`IAudioClient3::GetCurrentSharedModeEnginePeriod` add exact CoTaskMem-owned
variable-format outputs.
The two device-control `Record` methods have separate exact nullable-input
contracts: `null` selects the device default format without allocating a
placeholder WAVEFORMATEX. Other audio-format inputs remain required.
`IMMDevice::Activate` adds an exact IID/slot-3/full-fingerprint activation
contract, and `IMMDevice::GetId` adds a JSON-backed slot-5 CoTaskMem ownership
entry. Both are consumed by the complete safe endpoint plan. The
`com.ownership.v1` family now has 170 registered entries, 119 safe-used
entries, and 125 family/interface dependencies.

The storage-medium contracts also pin `IOleCache::SetData` (including inherited
`IOleCache2` calls) to caller-retained ownership and describe the distinct
`IDataObject::GetCanonicalFormatEtc` success/result semantics.
STGMEDIUM InOut additionally requires the exact caller-allocation-preserving
`IDataObject::GetDataHere` contract. `IWiaDataTransfer::idtGetData` is excluded
from safe support until its distinct file-transfer and filename ownership
semantics are modeled.

The strict embedded registry lives in
`tools/dynwinrt-codegen/contracts/classic-com/`. JSON is the sole source for
seven selector-derived IWbemServices conditional-output contracts and 150
documented output-ownership contracts. Each entry includes its selector,
pre-contract fingerprint, evidence, and validated metadata hash.

An interface available only through an unsafe layer is not described as safe
supported. A wrong IID, slot, signature, pointer depth, layout, count relation,
allocator, or ownership declaration can corrupt memory or crash the process.

## Reproducible raw capability census

For `Microsoft.Windows.SDK.Win32Metadata` 71.0.14-preview
(`Windows.Win32.winmd` SHA-256
`B64EE4818A7ED9F9D135038D58C51BD08369184D4D5ED428F20E9DE55DF8121D`),
the safe census is 5,700 of 7,929 interfaces. The separate outbound raw census
classifies the 2,229 safe-incomplete interfaces as:

| Target | Metadata-complete | Manual contract | Runtime-blocked |
| ------ | ----------------: | --------------: | --------------: |
| x64    |               411 |           1,429 |             389 |
| i686   |               410 |           1,406 |             413 |
| ARM64  |               411 |           1,429 |             389 |

Including safe-complete interfaces, x64 and ARM64 have 6,111
metadata-complete, 1,429 manual, and 389 blocked interfaces. i686 has 6,110
metadata-complete, 1,406 manual, and 413 blocked interfaces.

Wave 8's classifier fix for 1-field Win32 handle structs (preventing spurious
`nested_pointer_lifetime` flags) moved 5 safe-incomplete interfaces from
`raw_manual_contract` to `raw_metadata_complete` on every target (x64/ARM64
388→393, i686 387→392) without altering safe-complete totals (5,721 / 7,929).
Rejecting optional `InvokeEx.pvarRes` without a modeled nullability contract
moves `IDispatchEx`, `IIE70DispatchEx` and `IIE80DispatchEx` to raw metadata
complete on all three architectures.

Pointer-shaped types are analyzed recursively. A missing pointee layout for an
external input pointer is manual-contract; the same missing layout for a
writable/readable `T*` caller-storage contract is runtime-blocked. Thus
`ID2D1Factory` matrix pointers are manual with external pointee storage, while
`ITypeComp` `BINDPTR*` output storage is blocked until its nested anonymous
layout is complete.

Cleanup availability is no longer represented by ambiguous booleans. Per
target, 2,240 interfaces require no cleanup, 4,530 use a Phase 1 standard
cleanup, none use a known external cleanup, and 1,159 have unknown cleanup.
Every missing output ownership/allocator contract has `cleanup_unknown`.
External pointer/callback requirements affect 1,089 x64/ARM64 interfaces and
1,090 i686 interfaces; 6,804 require external acquisition and all 7,929 retain
the current-apartment rule.

For all 5,700 safe-complete interfaces, cleanup is derived from the validated
projected result conversions rather than the raw analyzer. Pure values,
borrowed handles, caller buffers, and plain arrays are `none_required`.
Managed COM/dynamic-IID adoption, BSTR, HSTRING, CoTaskMem, VARIANT,
SAFEARRAY, PROPVARIANT, EXCEPINFO, STATSTG, owning/enumerator arrays, and
allocator wrappers are `standard_supported`. No safe-complete interface has
`cleanup_unknown` or `known_external`.

The ECMA TypeDef table contains 37,310 definitions excluding `<Module>`.
`windows_metadata::Index::all()` exposes 35,146 addressable definitions; the
older 35,055 number belongs to older metadata and is not reused. The category
table is only a 21-category semantic summary, not an exhaustive concrete type
list. Direct signature and recursively expanded occurrence counts are stored
separately. Specialized categories can arise after semantic projection:
`STATSTG` appears as `NativeStruct` in raw metadata, while the exact
`IStream::Stat` contract becomes semantic `StatStg`; therefore the raw
inventory's `StatStg` occurrence count is zero.

The COM-reachable inventory contains 6,924 definitions present in the pinned
file, 170 unresolved anonymous nested records, six external metadata
references, and one system/synthetic identity. External references are
`Windows.Foundation.IPropertyValue`,
`Windows.Graphics.Effects.IGraphicsEffectSource`,
`Windows.UI.Composition.CompositionGraphicsDevice`,
`CompositionTexture`, `Desktop.DesktopWindowTarget`, and
`ICompositionSurface`. Only identities reconciled against an actual pinned
TypeDef row are called `named_metadata_definition`.

Unresolved anonymous unions remain category `Unknown`; the appendix displays
their unique containing-path `identity_key` rather than an ambiguous empty
namespace/name. `NativeUnion = 1` represents the one recognized raw/projected
union occurrence. VARIANT and PROPVARIANT use dedicated semantic categories,
while outer STGMEDIUM-like records may appear as NativeStruct or contain an
unresolved anonymous field.

Retained evidence:

- [compact summary](generated/classic-com-capability-summary.json)
- [compact per-interface support index](generated/classic-com-interface-support.csv)

The support index contains namespace, name, IID, complete-safe state, safe
evidence class, and the first stable blocker/manual reason code. The complete
interface capability matrix, COM-reachable identity inventory, all-TypeDef
inventory, canonical type-shape report, and named-type appendix are generated
on every CI run and uploaded as the `classic-com-capability-report` artifact.
They remain reproducible locally but are not retained in Git. Arrays, detailed
reasons, layout facts, and target states use deterministic JSON cells inside
RFC 4180 CSV. Large JSON duplicates are emitted only with `--large-json`.

Regenerate with:

```powershell
cargo run -p dynwinrt-codegen -- com-capability-census `
  --winmd <Windows.Win32.winmd> `
  --output-dir docs/status/generated
```

The census is outbound-only. It does not count callbacks, servers,
aggregation, cross-apartment marshaling, acquisition, or cleanup convenience
as ABI support. The legacy `com-census --json` output remains unchanged.

## Roadmap

### Now

- Preserve safe generation and the 70%+ complete-interface baseline across both JS and Python (`5,700 / 7,929`).
- Maintain the unified 3-layer COM boundary (`com` / `com/abi` / `com/unsafe`), shared Rust `com_raw` invariants, and cross-language E2E parity (`-Lang com,com-py`).
- Keep safe and raw capability census artifacts byte-identical and separately versioned.

### Next

- Execute the C union ABI oracle on native ARM64 hardware to evaluate lifting the ARM64 by-value union runtime gate.
- Expand authoritative array, allocator, and higher-level semantic ownership contracts where Windows SDK evidence proves them.

### Later

- Expand Automation and native-layout semantic support.
- Design apartment marshaling and agility independently from raw ABI.
- Keep DLL exports in the separate [Win32 contract layer](../architecture/flat-win32-contracts.md);
  COM server support remains independent architecture work.

## Copyable user-facing statement

> dynwinrt supports the Classic COM interface portion of Windows.Win32
> metadata for both JavaScript/TypeScript and Python. With Win32Metadata
> 71.0.14-preview, 5,700 of 7,929 addressable COM interfaces pass complete safe
> generation. Safe symbols never fall back to an unsafe implementation;
> ordinary generation may instead emit an explicitly named `*Unsafe` outbound
> companion under `generated/com/unsafe/` with required explicit ownership,
> cleanup, or replacement options. Experts may also use the isolated
> `@microsoft/dynwinrt/com/unsafe` (JS) or `dynwinrt.com.unsafe` (Python) layer
> for caller-managed native memory, pointers, and layouts. Raw declarations
> guarantee only ABI execution and can corrupt memory or terminate the process
> when used incorrectly.
