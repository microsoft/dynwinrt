# Classic COM advanced reference

Start with the [usage guide](classic-com-usage.md) for installation, discovery
and runnable examples. After metadata setup, set `$winmd = $env:DYNWINRT_WIN32_WINMD`
in PowerShell. The snippets assume you've generated the types they import
and entered a COM apartment unless the snippet does so itself.

| Task | Reference |
| --- | --- |
| Regenerate or upgrade | [Manifests](#regenerating-bindings) · [Generated `*Unsafe` companions](#generated-unsafe-v2-companions) · [v1 to v2 migration](#javascript-migration-from-v1-to-v2) |
| Use generated classes | [Activation and QueryInterface](#calling-generated-classes) · [WinRT interop](#winrt-interop-interfaces) · [Event sinks](#implementing-generated-com-event-sinks) |
| Work with audio and buffers | [Endpoint activation](#audio-endpoint-activation) · [One-shot activation](#native-one-shot-audio-activation) · [Borrowed storage](#borrowed-native-storage-use-owned-copies) |
| Read a signature | [Overloads](#explicit-overload-names) · [Mutable pointers](#mutable-scalar-and-guid-pointers) · [POD and handles](#javascript-projections-of-common-native-types) |
| Manage values | [Ownership](#lifetime-and-ownership) · [GUIDs](#complete-guid-type-reference) · [Automation](#automation-values) |
| Declare a native call | [Handwritten ABI](#handwritten-abi-with-comunsafe) · [Pointer cleanup](#pointer-output-and-cleanup) · [Raw memory](#raw-memory-bounded-external-views-and-aggregate-layouts) |
| Look up host behavior | [Python COM](#python-classic-com) · [Errors](#error-handling) · [FAQ](#frequently-asked-questions) |

## Regenerating bindings

Use separate JS and Python output roots. Check these versions before reusing
an existing directory:

- JS COM manifest (`generated/com/.dynwinrt-com-manifest.json`): **`COM_MANIFEST_VERSION = 8`**
- Python COM manifest (`generated/com/.dynwinrt-com-py-manifest.json`): **`COM_PY_MANIFEST_VERSION = 2`**
- Unsafe companion support manifest (`generated/com/unsafe/support.json`): **`UNSAFE_SUPPORT_SCHEMA_VERSION = 14`**

Within the same manifest and schema versions, regenerating a root removes files
it no longer owns while preserving files shared with other roots. Across version
upgrades, codegen fails closed before writing: delete the existing generated
bindings directory and completely regenerate all selected roots with the
matching updated runtime and codegen. There is no in-place migration: do not
edit manifest/schema versions, regenerate only one old root, or mix old and new
generated classes.

## Generated `*Unsafe` v2 companions

The ordinary `generate` command has no unsafe opt-in flag in either `--lang js`
or `--lang py`. If complete safe projection fails but one or more methods are
`raw_metadata_complete` or `raw_manual_contract`, codegen emits an isolated
namespace-qualified companion under `generated/com/unsafe/` and records every
method in `generated/com/unsafe/support.json` (schema version **14**):

```powershell
# JavaScript / TypeScript
npx dynwinrt-codegen generate `
  --winmd $winmd `
  --namespace Windows.Win32.AI.MachineLearning.WinML `
  --class-name IWinMLEvaluationContext `
  --output .\generated

# Python (add --emit-wheel to include com/unsafe/support.json in a PEP 517 wheel)
dynwinrt-codegen generate `
  --winmd $winmd `
  --namespace Windows.Win32.AI.MachineLearning.WinML `
  --class-name IWinMLEvaluationContext `
  --emit-wheel `
  --output .\generated_py
```

Safe barrels (`generated/com/index.{js,mjs,d.ts}` and `generated/com/__init__.{py,pyi}`)
never export `*Unsafe` companions. Short barrel exports in
`generated/com/unsafe/` (PEP 562 lazy `__init__.py` in Python) are emitted only
while the `*Unsafe` short class name is globally unique; if two namespaces
contain `IFoo`, import their canonical deep modules instead:

```js
import { IFooUnsafe as FooA } from "./generated/com/unsafe/contoso/a/IFooUnsafe.js";
import { IFooUnsafe as FooB } from "./generated/com/unsafe/contoso/b/IFooUnsafe.js";
```

In Python, `IFooUnsafe.support` exposes a read-only `MappingProxyType` snapshot
without touching disk, and when packaged with `--emit-wheel`, `com/unsafe/support.json`
is included in the wheel `RECORD` and readable through
`importlib.resources.files("com.unsafe").joinpath("support.json")`.

### Direct pointee, `CountConst` buffer, and required output options

`*Unsafe` v2 removes all legacy wrapper classes (`UnsafePointee`,
`UnsafeCountedBuffer`, `UnsafePointerOutput`, `UnsafeHandleOutput`,
`UnsafeInterfaceReplacement`, `UnsafeRawCall`). Instead:

- **Direct pointee inputs**: `In` pointee parameters accept `DynComRawMemory | DynComRawPointer` directly (nullable only when metadata proves `Optional`). Writable `Out`/`InOut` pointees require live bounded `DynComRawMemory` (or `UnsafeOwnedMemoryView` in Python) and enforce known per-target size/alignment plus writable-span overlap checks before dispatch.
- **`CountConst` counted buffers**: parameters lacking a dynamic count parameter directly accept bounded `DynComRawMemory` (nullable only when optional); when metadata supplies `NativeArrayInfo(CountConst = N)`, generated code enforces `minByteSize = N * sizeof(T)` and alignment before dispatch.
- **Single pointer/handle outputs**: JS takes a required trailing options object (`{ ownership: ... }` or `{ cleanup: ... }`, plus optional `nullable`, `slot`, and `iid` / `as: SafeClass` for `ownership: 'com'`); Python takes required keyword-only arguments (`ownership=...` or `cleanup=...`, plus optional `nullable=`, `slot=`, and `iid=` / `as_type=` for `ownership="com"`). Allowed modes are statically constrained per parameter.
- **Multi-output methods**: JS takes `{ outputs: { [paramName]: Option } }` and returns a frozen named object; Python takes per-parameter `PointerOutput` / `HandleOutput` descriptors and returns a typed `NamedTuple` (supporting both attribute and unpacking access).

JavaScript / TypeScript v2 examples:

```ts
import { DynComRawMemory, WinGuid } from "@microsoft/dynwinrt/com/unsafe";
import { projectAs } from "@microsoft/dynwinrt/com";
import {
  IWinMLEvaluationContextUnsafe,
  IDXGIObjectUnsafe,
  ID3DX11FFTUnsafe,
  IExtractImageUnsafe,
  IExtractIconWUnsafe,
  IStillImageWUnsafe,
} from "./generated/com/unsafe/index.js";
import { IShellItem2 } from "./generated/com/index.js";

const IID_IDXGIFactory = WinGuid.parse("7b7166ec-21c7-44ae-b21a-c9ae321ae369");

// 1. Direct pointee input + borrowed pointer output (`WINML_BINDING_DESC*` owned by context)
{
  using ctx = IWinMLEvaluationContextUnsafe.from(existingContextValue);
  using descriptor = DynComRawMemory.allocate(descriptorSize, descriptorAlignment);
  ctx.bindValue(descriptor);

  // GetValueByName returns a context-owned WINML_BINDING_DESC* -> borrowed DynComRawPointer
  const bindingDesc = ctx.getValueByName(nameStorage, { ownership: "borrowed" });
  void bindingDesc;
}

// 2. Use the safe Shell projection for a PROPERTYKEY and an owned PWSTR.
{
  using shellItem2 = projectAs(existingShellItem2, IShellItem2);
  const name = shellItem2.getString(fileNameKey); // decoded and freed with CoTaskMemFree

  // COM-owned output validated by explicit IID (`IDXGIObject::GetParent` -> managed DynWinRtValue)
  using dxgiObj = IDXGIObjectUnsafe.from(existingDxgiObject);
  const parentFactory = dxgiObj.getParent(iidFactoryMemory, {
    ownership: "com",
    iid: IID_IDXGIFactory,
  });
  try {
    void [name, parentFactory];
  } finally {
    parentFactory.release();
  }
}

// 3. Owned Win32 handle output -> UnsafeOwnedHandle (no .view() method!)
{
  using extractImage = IExtractImageUnsafe.from(existingExtractImage);
  using bitmap = extractImage.extract({ cleanup: "deleteObject" });
  console.log(bitmap.value, bitmap.cleanup); // bigint handle bits + 'deleteObject'
}

// 4. Multi-output method -> { outputs: { ... } } returning a frozen named object
{
  using extractIcon = IExtractIconWUnsafe.from(existingExtractIcon);
  const iconSizes = (16 << 16) | 32; // HIWORD = 16px small, LOWORD = 32px large
  const icons = extractIcon.extract(iconFilePathStorage, 0, iconSizes, {
    outputs: {
      phiconLarge: { cleanup: "destroyIcon", nullable: true },
      phiconSmall: { cleanup: "destroyIcon", nullable: true },
    },
  });
  using largeIcon = icons.phiconLarge;
  using smallIcon = icons.phiconSmall;
  void [largeIcon?.value, smallIcon?.value];
}

// 5. CountConst counted buffer -> direct bounded DynComRawMemory (no wrapper class)
stillImage.getSTILaunchInformation(deviceNameStorage, eventCodeStorage, eventNameStorage);
```

Python v2 examples:

```python
from contextlib import ExitStack
from dynwinrt import WinGUID
from dynwinrt.com import DynComOwnedHandle, project_as
from dynwinrt.com.unsafe import DynComRawMemory
from generated_py.com import IShellItem2
from generated_py.com.unsafe import (
    HandleOutput,
    ID3DX11FFTUnsafe,
    IDXGIObjectUnsafe,
    IExtractIconWUnsafe,
    IExtractImageUnsafe,
    IWinMLEvaluationContextUnsafe,
)

IID_IDXGI_FACTORY = WinGUID.parse("7b7166ec-21c7-44ae-b21a-c9ae321ae369")

# 1. Direct pointee input + borrowed pointer output (`WINML_BINDING_DESC*` owned by context)
with (
    IWinMLEvaluationContextUnsafe.from_value(existing_context_value) as ctx,
    DynComRawMemory.allocate(descriptor_size, descriptor_alignment) as descriptor,
):
    ctx.bind_value(descriptor)
    binding_desc = ctx.get_value_by_name(name_storage, ownership="borrowed")
    _ = binding_desc

# 2. Use the safe Shell projection for a PROPERTYKEY and an owned PWSTR.
with project_as(existing_shell_item2, IShellItem2) as shell_item_2:
    name = shell_item_2.get_string(file_name_key)  # decoded and freed with CoTaskMemFree

with IDXGIObjectUnsafe.from_value(existing_dxgi_object) as dxgi_obj:
    # COM-owned output validated by explicit IID -> managed DynComValue
    with dxgi_obj.get_parent(
        iid_factory_memory,
        ownership="com",
        iid=IID_IDXGI_FACTORY,
    ) as parent_factory:
        _ = parent_factory

# 3. Owned handle output -> unified DynComOwnedHandle (same type as safe COM & adopt_owned_handle)
with IExtractImageUnsafe.from_value(existing_extract_image) as extract_image:
    with extract_image.extract(cleanup="DeleteObject") as bitmap:
        assert isinstance(bitmap, DynComOwnedHandle)
        print(bitmap.value, bitmap.cleanup_kind)

# 4. Multi-output method -> keyword-only HandleOutput descriptors returning a typed NamedTuple
with (
    ExitStack() as stack,
    IExtractIconWUnsafe.from_value(existing_extract_icon) as extract_icon,
):
    icon_sizes = (16 << 16) | 32  # HIWORD = 16px small, LOWORD = 32px large
    res = extract_icon.extract(
        icon_file_path_storage,
        0,
        icon_sizes,
        phicon_large=HandleOutput.owned("DestroyIcon", nullable=True),
        phicon_small=HandleOutput.owned("DestroyIcon", nullable=True),
    )
    phicon_large, phicon_small = res  # NamedTuple supports unpacking & res.phicon_large
    if phicon_large is not None:
        stack.enter_context(phicon_large)
    if phicon_small is not None:
        stack.enter_context(phicon_small)
```

### `UnsafeOwnedPointer`, JS `UnsafeOwnedHandle` vs Python `DynComOwnedHandle`, and `InterfaceReplacement`

- **`UnsafeOwnedPointer`** (JS and Python): owns `coTaskMem`/`co_task_mem`, `bstr`, `localAlloc`/`local_alloc`, `globalAlloc`/`global_alloc`, and `safeArray`/`safe_array` outputs. Calling `.view(size, alignment)` creates a bounded external view anchored to the owner (`DynComRawMemory` tracked by `DynComRawMemoryInvalidator` + `RawStorageProbe` in JS; `UnsafeOwnedMemoryView` in Python). Releasing or finalizing the owner invalidates every derived view and pointer via `RawAllocation::invalidate_external_if_unleased` before freeing native memory (refusing invalidation if an active native invocation lease still pins the storage). Explicit `release()` is idempotent and remains retryable if native cleanup fails.
- **Owned handle outputs**: JS returns dedicated **`UnsafeOwnedHandle`** (`.value`, `.pointer`, `.cleanup`, `.released`, `.release()`, `dispose()`, `[Symbol.dispose]()`, deliberately **no `.view()`** so Win32 handles cannot be dereferenced as memory), supporting all 6 Win32 handle cleanups (`closeHandle`, `destroyIcon`, `deleteObject`, `regCloseKey`, `deleteDC`, `destroyMenu`). Python returns the unified **`DynComOwnedHandle`** (`"CloseHandle"`, `"DestroyIcon"`, `"DeleteObject"`, `"RegCloseKey"`, `"DeleteDC"`, `"DestroyMenu"`).
- **`InterfaceReplacement` with pre-dispatch in-place rollback**: emitted only for `missing_interface_replacement_contract` on exact `InOut IFoo**` parameters (`iid` defaults to the exact metadata IID). Because `InterfaceReplacement` writes `owner.pointer()` into the native slot before dispatch, use it only for APIs whose documented `[in, out]` contract accepts a pre-populated interface pointer — do **not** pass an initialized `IPropertyBag2*` via `InterfaceReplacement` to live `IWICBitmapEncoder::CreateNewFrame`, whose Win32 contract requires `NULL` (opt out) or a pointer to `NULL` (invoke that slot via raw `DynComUnsafe` + `DynComRawMemory` for live calls). Pass one independent `+1` `DynComRawOwnedComPointer` per replacement slot (aliasing one owner across two slots is rejected before dispatch), and match `mode` to the callee's documented contract:
  - Use `unchanged` when the callee uses the caller's incoming `+1` and leaves the slot unchanged (for example, `ID3DX11FFT::ForwardTransform` when `*ppOutputBuffer` is a caller-supplied `ID3D11UnorderedAccessView*`).
  - Use `preservesOld` / `preserves_old` when the callee replaces the slot with a new `+1` without releasing the caller's incoming `+1` (`result.previous` retains and releases the old `+1`; `result.current` owns the new `+1`).
  - Use `consumesOld` / `consumes_old` **only** when the callee is documented to release the incoming `+1` reference before replacing the slot. If any pre-dispatch check fails before the core native dispatch boundary, the runtime rolls back the transfer **in place** on the caller's exact `DynComRawOwnedComPointer`, zeroes the slot, and leaves it live and retryable.

```ts
// JavaScript / TypeScript — ID3DX11FFT::ForwardTransform accepts a caller-supplied
// ID3D11UnorderedAccessView* in *ppOutputBuffer and leaves the slot unchanged.
using fft = ID3DX11FFTUnsafe.from(existingFft);
using outputUavOwner = DynComRawOwnedComPointer.addRef(existingOutputUav);
using result = fft.forwardTransform(existingInputUav, {
  owner: outputUavOwner,
  mode: "unchanged",
});
// result.current owns the surviving +1 reference.
```

```python
# Python — ID3DX11FFT::ForwardTransform accepts a caller-supplied
# ID3D11UnorderedAccessView* in *ppOutputBuffer and leaves the slot unchanged.
with (
    ID3DX11FFTUnsafe.from_value(existing_fft) as fft,
    DynComRawOwnedComPointer.add_ref(existing_output_uav) as output_uav_owner,
    fft.forward_transform(
        existing_input_uav,
        InterfaceReplacement(output_uav_owner, mode="unchanged"),
    ) as result,
):
    _ = result.current
```

### Failure recovery: one-shot `UnsafeFailureOutput.take()` & Python `UnsafeFailedHandle.take()`

If a native call fails after writing dirty outputs, automatic cleanup modes
clean dirty outputs in reverse order. Any `raw`/`borrowed` dirty pointer — or
any owned output whose cleanup threw — is attached to the thrown error as a
read-only `unsafeOutputs` / `unsafe_outputs` sequence of **`UnsafeFailureOutput`**
records exposing `parameter`, `mode`, `address`, `claimed`, and one-shot
**`take(): DynComRawPointer`** (there is no reusable `.pointer` property;
calling `take()` twice throws):

```ts
// JavaScript / TypeScript
try {
  hostMalloc.alloc(size, criticality, { ownership: "raw" });
} catch (error) {
  for (const out of (error as DynComUnsafeError).unsafeOutputs ?? []) {
    const rawPtr = out.take(); // One-shot; calling out.take() again throws.
    // Reconcile according to the API's authoritative allocator contract.
    void rawPtr;
  }
  throw error;
}
```

In Python, failure outputs are carried on **`DynComUnsafeError`** (subclass of
`OSError`, preserving `.winerror`) or **`DynComUnsafeExceptionGroup`**
(subclass of `ExceptionGroup`, raised when cleanup also fails). When an owned
handle cleanup fails during multi-output rollback, the surviving retryable
`DynComOwnedHandle` is transferred once through **`error.failed_handles`**
(`UnsafeFailedHandle.take() -> DynComOwnedHandle`, single-use so no second
finalizer can double-close the handle):

```python
from generated_py.com.unsafe import DynComUnsafeError, DynComUnsafeExceptionGroup

try:
    host_malloc.alloc(size, criticality, ownership="raw")
except (DynComUnsafeError, DynComUnsafeExceptionGroup) as err:
    for out in err.unsafe_outputs:
        raw_ptr = out.take()  # One-shot DynComRawPointer
    for failed_handle in err.failed_handles:
        owned_handle = failed_handle.take()  # One-shot retryable DynComOwnedHandle
    raise
```

### JavaScript migration from v1 to v2

| Legacy v1 (schema ≤ 12, removed) | Current v2 (schema 14, JS manifest 8) |
| --- | --- |
| `UnsafePointee.required(mem)` / `UnsafePointee.nullable(ptr)` | Pass `mem` (or `ptr` / `null` for `In` optional) directly |
| `UnsafeCountedBuffer.required(mem)` / `.nullable(mem)` | Pass bounded `DynComRawMemory` (or `null` when optional) directly (`CountConst` min size checked automatically) |
| `UnsafePointerOutput.coTaskMem()` / `.bstr()` / `.localAlloc()` / `.globalAlloc()` / `.safeArray()` | Trailing `{ ownership: 'coTaskMem' \| 'bstr' \| 'localAlloc' \| 'globalAlloc' \| 'safeArray' }` → `UnsafeOwnedPointer` |
| `UnsafePointerOutput.comOwned(iid)` | Trailing `{ ownership: 'com', iid }` or `{ ownership: 'com', as: SafeInterfaceClass }` |
| `UnsafePointerOutput.borrowed()` / `.rawResponsibility()` | Trailing `{ ownership: 'borrowed' \| 'raw' }` → `DynComRawPointer` |
| Multiple output strategies in positional slots | Trailing `{ outputs: { paramA: { ownership: ... }, paramB: { cleanup: ... } } }` → frozen named object |
| `UnsafeHandleOutput.deleteObject()` / `.closeHandle()` / `.destroyIcon()` | Trailing `{ cleanup: 'deleteObject' \| 'closeHandle' \| 'destroyIcon' \| 'regCloseKey' \| 'deleteDC' \| 'destroyMenu' \| 'borrowed' \| 'raw' }` → `UnsafeOwnedHandle` (or `DynComRawPointer`) |
| `UnsafeInterfaceReplacement.consumesOld(owner, iid)` | Inline `{ owner, mode: 'consumesOld' \| 'preservesOld' \| 'unchanged', iid?, slot? }` → `UnsafeInterfaceReplacementResult` |
| `UnsafeRawCall.acknowledge()` / `UnsafeRawCall.value(...)` | **Removed** (zero unmodeled raw fallbacks across pinned Win32Metadata 71.0.14-preview) |
| `output.takeFailurePointer()` / `error.unsafeOutputs[i].pointer` | One-shot `error.unsafeOutputs[i].take()` |
| Imports from `@microsoft/dynwinrt/com/unsafe/raw` | `@microsoft/dynwinrt/com/unsafe` (`/com/unsafe/raw` remains a permanent re-export alias) |

Other safe promotions remain unchanged:
- Audio format negotiation (`IMMDevice.activate(IAudioClient)`, `DynComAudioFormat.pcm()`) and `IWbemServices` (`openNamespace("child", { mode: "sync" | "semisync" })`) are on the safe surface.
- `IMDSPDeviceControl` / `IWMDMDeviceControl` `record(null)` remains an exact nullable safe contract; `IAudioClient.initialize` and `isFormatSupported` remain required.
- `IDXGIObjectUnsafe.getPrivateData` retains caller-owned storage because metadata cannot distinguish byte payloads from AddRef'd interfaces.
- Native pointer-width `isize`/`usize` inputs and direct returns remain exact `bigint` in JS (`int` in Python).

### Support reports and output transactions

If an interface has no executable method, codegen still commits
`generated/com/unsafe/support.json` with every reason, emits no companion class,
and exits nonzero. `--dry-run` prints the same structured counts/reasons but
writes nothing. The report fingerprints the complete loaded metadata set, not
only the first `--winmd` path. Every non-dry command targeting the same output
uses one OS-backed lock, including WinRT-only, COM-only, mixed, report-only,
and Python commands. The complete output root is staged and committed as one
transaction, so root barrels/package files and the `com` subtree cannot expose
different generations. Python and JavaScript remain separate package formats
and should normally use different output roots.

Publication of the complete staged root is the commit point. If later backup
cleanup fails, codegen keeps the new output, reports a warning, and retries the
orphan cleanup on the next locked run. It never restores a potentially partial
backup over a complete final root.

Ordinary unmanaged file symlinks, directory symlinks, and Windows junctions
inside an existing generated package are retained without traversing their
targets. Codegen moves each link entry through backup and stage during commit;
rollback moves it back. Cleanup removes only link entries, so an external
target such as `node_modules/@microsoft/dynwinrt` is never copied, rewritten,
or recursively deleted. Unsupported reparse tags and links colliding with
generated or manifest-owned paths fail closed.

Generated and retained unsafe paths are validated with Windows
case-insensitive ASCII identity rules. Case-only namespace/type collisions,
traversal, rooted paths, trailing dots/spaces, and reserved device names fail
generation. A path already shared with another manifest root can be reused
only when the staged file exists and its bytes match exactly.

### Customize the runtime path

For development repositories or packaging scenarios, specify:

```powershell
npx dynwinrt-codegen generate `
  --winmd $winmd `
  --namespace Windows.Win32.UI.Shell `
  --class-name TaskbarList `
  --import-name ../runtime/com.js `
  --output .\generated
```

The default package name `@microsoft/dynwinrt` (or `@microsoft/dynwinrt/com`) maps to:
- `@microsoft/dynwinrt/com/abi` in safe generated `.js` files;
- `@microsoft/dynwinrt/com` in safe generated `.d.ts` declaration files; and
- `@microsoft/dynwinrt/com/unsafe` in generated `*Unsafe` companions and `unsafe/runtime.{js,d.ts}`.

When a custom path has the exact basename `com.js`, `com-abi.js`, `com-unsafe.js`,
or `com-unsafe-raw.js`, codegen converts between the exact tier basenames as
appropriate (`com.js` → `com-abi.js` for safe `.js` and `com-unsafe.js` for
`*Unsafe` modules). It does not guess or rewrite any other custom module name.

## Calling generated classes

### Coclass activation

```js
import { enterComApartment } from "@microsoft/dynwinrt/com";
import { TaskbarList, TBPFLAG } from "./generated/com/index.js";

using apartment = enterComApartment(0);

const taskbar = new TaskbarList();
try {
  taskbar.hrInit();
  taskbar.setProgressState(hwnd, TBPFLAG.TBPF_NORMAL);
  taskbar.setProgressValue(hwnd, 30n, 100n);
} finally {
  taskbar.release();
}
```

Public constructors are generated only for coclasses whose primary interface can be determined conservatively from
metadata. Interface classes cannot be instantiated directly with `new`.

### QueryInterface views

```js
import { projectAs } from "@microsoft/dynwinrt/com";
import { TaskbarList, ITaskbarList3 } from "./generated/com/index.js";

const taskbar = new TaskbarList();
try {
  const v3 = projectAs(taskbar, ITaskbarList3);
  try {
    // v3 owns an independent +1 reference returned by the actual QueryInterface call.
  } finally {
    v3.release();
  }

  const optional = taskbar.tryAs(ITaskbarList3);
  optional?.release();

  console.log(taskbar.supports(ITaskbarList3));
} finally {
  taskbar.release();
}
```

`projectAs(value, InterfaceClass)` is exported by the runtime
`@microsoft/dynwinrt/com` entrypoint. It accepts a managed native COM value or a
generated wrapper, borrows the source, and performs a real QueryInterface,
returning an independently owned wrapper with its TypeScript type inferred
from `InterfaceClass`. Release the result independently; the source is not
consumed, even when projecting to the same interface.

The private registry rejects unregistered or generated `*Unsafe` target
classes. Numeric addresses, Buffers, native `RawPtr` values, and raw unsafe
pointer owners are not accepted as sources. Generated safe modules register
their descriptors through private `/com/abi` helpers (and `dynwinrt.com.abi` in
Python); generated `IMMDevice.activate(InterfaceClass)` obtains its target
descriptor from that same registry. Applications use `projectAs`, not descriptor
registration or arbitrary IID/signature pairs. Existing generated `.as(...)`
paths are unchanged.

Differences:

| Method                     | Behavior                                                                         |
| -------------------------- | -------------------------------------------------------------------------------- |
| `projectAs(value, InterfaceClass)` | Queries a borrowed managed value or wrapper into a separately owned safe wrapper; throws if unsupported |
| `as(InterfaceClass)`       | Throws if the IID is not supported                                               |
| `tryAs(InterfaceClass)`    | Returns `null` for `E_NOINTERFACE`                                               |
| `supports(InterfaceClass)` | Queries and immediately releases the temporary reference, then returns a Boolean |

### WinRT interop interfaces

Some Classic COM interfaces provide access to WinRT objects, such as `IDataTransferManagerInterop`. The generator
creates a safe `create()` method:

```js
import { enterComApartment } from "@microsoft/dynwinrt/com";
import { IDataTransferManagerInterop } from "./generated/com/windows/win32/ui/shell/IDataTransferManagerInterop.js";

using apartment = enterComApartment(1);

const interop = IDataTransferManagerInterop.create();
try {
  const manager = interop.getForWindow(hwnd);
  try {
    // The return value is a managed DynWinRtValue. Pass it to APIs that accept
    // this WinRT/COM interface, or cast it by using the exact IID.
    console.log(manager.isNull()); // false
  } finally {
    manager.release();
  }
} finally {
  interop.release();
}
```

### Implementing generated COM event sinks

Codegen emits `static implement()` only when an interface is
`IUnknown`-rooted and every method in its complete inherited vtable maps to
the validated callback ABI subset. For example, `IFileDialogEvents` can be
implemented by synchronous JavaScript handlers:

```js
import { enterComApartment } from "@microsoft/dynwinrt/com";
import {
  FDE_OVERWRITE_RESPONSE,
  FileOpenDialog,
  IFileDialogEvents,
  FDE_SHAREVIOLATION_RESPONSE,
} from "./generated/com/index.js";

using apartment = enterComApartment(0); // File dialogs and their event sink use this STA thread.

using dialog = new FileOpenDialog();
using events = IFileDialogEvents.implement({
  onFileOk(fileDialog) {
    console.log("File accepted", fileDialog.isNull());
    return 0; // S_OK; another successful HRESULT such as S_FALSE is also allowed.
  },
  onFolderChanging() {},
  onFolderChange() {},
  onSelectionChange() {},
  onShareViolation(_fileDialog, _item) {
    return FDE_SHAREVIOLATION_RESPONSE.FDESVR_REFUSE;
    // To return an explicit HRESULT too: return [hresult, response].
  },
  onTypeChange() {},
  onOverwrite() {
    return FDE_OVERWRITE_RESPONSE.FDEOR_DEFAULT;
  },
});

const cookie = dialog.advise(events.nativeValue);
try {
  dialog.show(hwnd);
} finally {
  dialog.unadvise(cookie);
}
```

`nativeValue` is a borrowed bridge for generated COM input parameters. Do not
release it separately; release the generated sink wrapper after every source
has been unadvised.

Multiple generated interfaces can share one COM identity. Use
`implementation()` for every additional interface and call `as()` to obtain a
QueryInterface view:

```js
const object = IPrimary.implement(
  primaryHandlers,
  ISecondary.implementation(secondaryHandlers),
);
const secondary = object.as(ISecondary);

secondary.release();
object.release();
```

The generated implementation boundary is:

- one or more generated `IUnknown`-rooted interfaces, including validated
  single-inheritance/base-IID chains;
- every generated handler must be provided; dynwinrt never invents semantic
  callback defaults;
- HRESULT, semantic HRESULT, `void`, and direct scalar returns;
- scalar, enum, GUID/REFGUID, handle, COM-interface In/Out, BSTR/HSTRING,
  borrowed NUL-terminated strings, POD value/pointer, basic InOut, and plain
  counted-buffer contracts with known capacity/count/allocator semantics;
- static thunks for common signatures and dynamic libffi closures for the
  remaining validated signatures;
- synchronous handlers on the creating thread only; Promises are unsupported;
- cleanup TSFNs are unref'd and do not keep an otherwise idle Node.js event
  loop alive; explicit `release()` remains deterministic early release;
- a wrong-thread HRESULT method returns `RPC_E_WRONG_THREAD` without entering
  JS; direct-return methods return a zero value and `void` methods do nothing.

If any method contains an unmodeled Automation/union/ownership/allocator
contract, codegen omits `implement()` for the entire interface. Cross-apartment
JavaScript dispatch, connection-point helpers, COM aggregation, custom
marshaling, and COM server registration remain unsupported. The native-only
one-shot completion in [audio activation](#native-one-shot-audio-activation)
does not relax these JavaScript callback restrictions.

### Audio endpoint activation

Generate the endpoint coclass, device interface, and requested target:

```powershell
npx dynwinrt-codegen generate `
  --winmd $winmd `
  --namespace Windows.Win32.Media.Audio `
  --class-name "MMDeviceEnumerator,IMMDevice,IAudioClient" `
  --output .\generated
```

```js
import { DynComAudioFormat, enterComApartment, projectAs } from "@microsoft/dynwinrt/com";
import { IAudioClient, IMMDevice, MMDeviceEnumerator } from "./generated/com/index.js";

using apartment = enterComApartment(1);
const enumerator = new MMDeviceEnumerator();
let endpointValue, device, audio;
try {
  endpointValue = enumerator.getDefaultAudioEndpoint(0, 0); // eRender, eConsole
  device = projectAs(endpointValue, IMMDevice);
  audio = device.activate(IAudioClient); // inferred IAudioClient, owned independently
  const pcm = DynComAudioFormat.pcm(2, 48_000, 16);
  const [status, closest] = audio.isFormatSupported(0, pcm); // shared mode
  console.log(device.getId(), status, closest);
} finally {
  audio?.release();
  device?.release();
  endpointValue?.release();
  enumerator.release();
}
```

This requires running Windows audio services and a default render endpoint.
`IMMDevice` is safe-complete, but its generated `activate(InterfaceClass)`
deliberately fixes `CLSCTX_INPROC_SERVER = 1` and passes native NULL for
activation parameters. The target must be a registered generated safe class
for exactly one of `IAudioClient`, `IAudioEndpointVolume`,
`IAudioMeterInformation`, `IAudioSessionManager`, or `IAudioSessionManager2`.
Generate and import whichever target the application needs. Other/custom
targets and loopback or other parameterized activation remain outside this
synchronous subset. The separate bounded async entry point is described below.

The five targets are named, cited records in
`tools/dynwinrt-codegen/src/com_activation_registry.rs`, each carrying the
in-process/native-NULL/owned-interface conditions of this method contract.
This is the current projection policy, not an exhaustive Windows activation
list. Registering activation evidence does not establish a target wrapper's
complete safe support or guarantee that a device implements the requested IID.
This registry migration preserves the existing five targets and generated API.

`getId()` returns a natural string and frees the native CoTaskMem allocation.
The existing safe `IAudioClient`/`IAudioClient2`/`IAudioClient3` format methods,
including `getMixFormat()`, and the exact nullable device-control `record()`
contracts remain unchanged. This path uses validated generated contracts and
shared runtime primitives, not per-interface native adapters; the WinRT root
entrypoint is unchanged.

### Native one-shot audio activation

Generate the DLL-export consumer, which also validates and emits both supported
result interface classes:

```powershell
npx dynwinrt-codegen generate `
  --winmd $winmd `
  --namespace Windows.Win32.Media.Audio `
  --class-name ActivateAudioInterfaceAsync `
  --output .\generated `
  --dry-run
# Remove --dry-run to write the bindings.
```

```js
import { enterComApartment } from "@microsoft/dynwinrt/com";
import {
  activateAudioInterfaceAsync,
  IAudioEndpointVolume,
} from "./generated/com/index.js";

using apartment = enterComApartment(0); // Choose the caller's apartment before starting activation.
const volume = await activateAudioInterfaceAsync(
  renderDeviceInterfacePath, // e.g. an audio-render ID from MediaDevice
  IAudioEndpointVolume,
);
try {
  console.log(volume.getChannelCount()); // No recording or volume changes.
} finally {
  volume.release();
}
```

`activateAudioInterfaceAsync(path, GeneratedInterfaceClass): Promise<T>` is
available only in the generated COM modules, not the WinRT npm root. The
target must be the registered safe `IAudioClient` or `IAudioEndpointVolume`
class. A successful result has independent owned lifetime and uses the same
`projectAs` registry as synchronous COM acquisition.

The start runs immediately on the calling/owner apartment; it is **not**
moved to an MTA worker to evade Windows consent or UI-thread requirements.
[Microsoft documents UI-thread consent requirements and explicitly safe
render-device activations](https://learn.microsoft.com/en-us/windows/win32/api/mmdeviceapi/nf-mmdeviceapi-activateaudiointerfaceasync).
`enterComApartment(0)` alone does not provide an application UI thread or a consent
window. Applications must select the correct thread and device path.

This first subset always passes native NULL for `activationParams`. Extra
arguments, custom `PROPVARIANT`/loopback blobs, unregistered or unsupported
target classes, and embedded NUL in the device path are rejected. There is no
generic DLL-export, callback scheduling, aggregation, or cancellation API.
Dropping a Promise is **not** OS cancellation. At most 256 native completions
may be pending per Node environment; pending work keeps its dispatcher alive
until completion or environment teardown.

Windows invokes a private native-only completion signal, not a JavaScript
handler. The original operation and result stay on the owner thread.
Ordinary generated `implement()`/`implementation()` callbacks still reject
foreign-thread calls with `RPC_E_WRONG_THREAD`.

Errors distinguish `stage: "start"` (export HRESULT), `"result"` (outer
`GetActivateResult` HRESULT or a NULL-success contract violation),
`"activation"` (inner activation HRESULT), and `"projection"` (result QI).
Native HRESULT failures preserve the signed numeric `hresult` property and
hexadecimal value in the message. Written owned outputs are released on both
HRESULT failure paths. Two successful HRESULTs with a NULL interface reject
instead of resolving an empty wrapper.

Run deterministic fake-export/FTM/apartment/lifecycle coverage with
`npm run test:native-completion` in `bindings\js`, with
`DYNWINRT_WIN32_WINMD` set. It does not access an audio device or microphone.
An optional live smoke is enabled by `DYNWINRT_TEST_AUDIO_RENDER=1`. It requires
a default speaker endpoint and only activates `IAudioEndpointVolume` and reads
its channel count; it does not record audio, access a microphone, or modify
endpoint settings.

### Borrowed native storage: use owned copies

Generate the Audio client and copy receivers together. After upgrading across
manifest/schema versions (currently JS COM manifest **8**, Python COM manifest
**2**, borrowed-descriptor version **2**, and unsafe support schema **14**),
delete the old generated output and regenerate it in full; do not combine old
audio initialization wrappers with new copy facades.

```powershell
npx dynwinrt-codegen generate --winmd $winmd `
  --target "Windows.Win32.Media.Audio:IAudioClient,IAudioRenderClient,IAudioCaptureClient" `
  --target Windows.Win32.Graphics.Imaging:IWICBitmap `
  --target Windows.Win32.Media.MediaFoundation:IMFMediaBuffer -o .\generated
```

Audio requires the format from an **observed successful initialization**.
For a managed `IAudioClient` obtained through endpoint or one-shot activation:

```js
import { projectAs } from "@microsoft/dynwinrt/com";
import { IAudioRenderClient } from "./generated/com/index.js";

const format = client.getMixFormat();
// GetMixFormat alone is not proof. This actual successful call records the
// exact format passed to Initialize, including when conversion flags are used.
client.initialize(0, 0, 200000n, 0n, format, null);

const nativeService = client.getService(IAudioRenderClient.IID.toString());
try {
  using render = projectAs(nativeService, IAudioRenderClient);
  render.writeSilence(client.getBufferSize()); // e.g. prefill before Start
  // render.writeFramesCopy(ownedPcmBytes); // whole initialized-format frames
} finally {
  nativeService.release();
}
```

Copies need no caller block alignment or lifetime assertion. Services retain
their correct originating client/context even after its wrapper is released.
QI/projectAs aliases share the gate and failure state. An externally initialized
client without an observed initialization is rejected; there is no
`assumeInitialized` or attach-format escape hatch.

| Receiver | API | Owned result / restriction |
| --- | --- | --- |
| `IAudioRenderClient` | `writeFramesCopy(Buffer \| Uint8Array)` | Derives whole frames from bytes; native capacity is authoritative. |
| `IAudioRenderClient` | `writeSilence(frames)` | Uses native SILENT semantics; zero requests do not acquire. Exclusive event-driven render is unsupported. |
| `IAudioCaptureClient` | `readPacketCopy()` | `null` for empty, or a packet with `kind`, `frames`, `flags`, `timestampsValid`, optional timestamps and owned `data`. Silent packets have no data Buffer. |
| `IWICBitmap` | `readLockedBgra8Copy({x,y,width,height})` | STA-only, native 32bpp BGRA, packed owned `data` plus native `width`/`height`. Padding is not copied. |
| `IMFMediaBuffer` | `readCopy()` / `replaceCopy(data)` | Linear storage only; use native current/max lengths and always Unlock. |

WIC and MF accept already acquired managed interface values through `projectAs`;
this feature does not add arbitrary DLL exports or new acquisition factories.
WIC's existing owned-lock acquisition remains available, but an arbitrary lock
does not acquire byte-access or writable rights through the copy API.

These operations are synchronous, with a 64 MiB per-operation safety cap.
No JS callback runs within a transaction, and no native address/backing store is
returned. SharedArrayBuffer and detached inputs are rejected before acquisition.
Cleanup failure throws, discards copy results and permanently poisons the
shared context; it is not retried by a finalizer. Writes may have taken effect
before a later error, so do not assume transactional rollback.

A busy or poisoned object also cannot be passed to another COM object's method.
The same rule applies to aliases and supported interface-bearing containers:
an array built before a cleanup failure is checked again when used, and
releasing the original wrapper does not clear state retained by that array.
Release managed holders normally after a failure; do not try to reuse the
object through `IMFSample.addBuffer()` or another input path.

Render/capture and MF are intentionally copy-only facades, not complete native
interfaces. General `IMF2DBuffer`/`IMF2DBuffer2` pitch/plane access and writable
external WIC locks are not supported. See the
[exact lifecycle/evidence contract](../../architecture/classic-com-support.md#bounded-borrowed-buffer-copies)
for supported formats, HRESULT handling, and validation.

### Explicit overload names

Overloads that codegen can distinguish by JavaScript arity or shape keep
their ordinary names. For validated **normal COM methods** whose JavaScript
signatures collide or use projected buffers, every member of the group receives
`<camelName>AtSlot<absoluteVtableSlot>`; there is no ambiguous unsuffixed method
and no extra slot argument to pass.

For example, generate `Windows.Win32.Graphics.Direct2D.ID2D1Device1` and inspect
its `.d.ts`. Its two inherited `CreateDeviceContext` slots become distinct
`createDeviceContextAtSlot...` methods instead of `createDeviceContext`.
Schematically, where `N` and `M` mean the actual absolute metadata slots:

```text
createDeviceContextAtSlotN(options)
createDeviceContextAtSlotM(options)
```

Use the exact name and typed signature from the generated declaration for the
native overload you need. These deterministic names preserve the native slot,
arguments, result conversion, and lifetime contract; changing JavaScript
values is not a way to select an absent unsuffixed method.

Alias collisions with actual projected member names fail closed.
Synthesized, dynamic-IID, and other non-normal groups still reject, as do
incomplete ABI or ownership contracts. This is not a universal overload
parser. Follow the [regeneration rules](#regenerating-bindings) when upgrading
older output.

### Mutable scalar and GUID pointers

Pass the initial value of an `[in, out]` scalar or GUID, not a pointer. The
generated method returns the updated value in output order. For example,
`frame.setPixelFormat(format)` returns a `WinGuid` and
`frame.set_pixel_format(format)` returns a `WinGUID`. Both accept a GUID
string or the corresponding GUID object. Use the returned format because
the encoder may negotiate a different one.

Nullable slots still take an argument. For `IMediaSeeking::SetPositions`,
`seeking.setPositions(null, 0, 42n, 1)` in JS or
`seeking.set_positions(None, 0, 42, 1)` in Python passes a native `NULL` for
the current position. The result is `[status, null, stop]` in JS or
`(status, None, stop)` in Python. The first value preserves the success
HRESULT, including `S_FALSE` (1) for no position change. The time slots
contain their input values unless the callee updates them. JS also accepts
explicit `undefined`. Zero is a real value with writable storage. Positioning
or requesting `AM_SEEKING_ReturnTime` requires a non-null slot for that time.

`isUsingTimeFormat` and `isFormatSupported` return `S_OK` (0) for yes and
`S_FALSE` (1) for no; compare explicitly rather than testing truthiness.
`checkCapabilities` returns the status followed by the updated capability mask.

## JavaScript projections of common native types

| Native semantics                  | JavaScript/TypeScript                                                 |
| --------------------------------- | --------------------------------------------------------------------- |
| `BOOL` / `VARIANT_BOOL`           | `boolean`; Automation true uses the native value `-1`                 |
| 8-, 16-, and 32-bit integers      | `number`                                                              |
| 64-bit integers                   | `bigint`                                                              |
| `float` / `double`                | `number`                                                              |
| By-value `GUID`                   | Usually projected as a GUID string; the raw ABI uses `WinGuid` values |
| IID/CLSID constants               | `WinGuid` or a CLSID string; see the GUID section                     |
| `BSTR`                            | `string`; embedded NUL characters are supported                       |
| NUL-terminated `PWSTR` / `PCWSTR` | `string`; correctly encoded byte storage can also be used             |
| Borrowed handles such as `HWND`   | Branded `DynComHandle<Tag>` (`HWND`, `HICON`, `HBITMAP`, ...); Python `NewType` handles |
| COM interface output              | Generated interface wrapper or managed `DynWinRtValue` / `DynComValue` |
| Multiple output parameters        | Tuple, such as `[string, number]`                                     |
| POD struct                        | Typed wrapper class (e.g. `RECT`, `BIND_OPTS`) with named field accessors & `.nativeStruct` / `.native_struct` |
| POD struct array                  | Typed array wrapper (e.g. `RECTArray`) with live sub-views & `.nativeArray` / `.native_array` |
| `VARIANT`                         | `DynComVariant`                                                       |
| `SAFEARRAY`                       | `DynComSafeArray`                                                     |
| `PROPVARIANT`                     | `DynComPropVariant`                                                   |

### COM POD named field accessors and live sub-views

Generated Classic COM POD structs and struct arrays emit typed wrapper classes
with architecture-accurate named field accessors in both JavaScript/TypeScript
and Python:

```ts
// JavaScript / TypeScript
import { BIND_OPTS, RECT, RECTArray, WIN32_FIND_DATAW } from "./generated/com/index.js";

{
  using rect = new RECT({ left: 10, top: 20, right: 110, bottom: 220 });
  rect.right = 150;
  const raw = rect.nativeStruct; // underlying DynComNativeStruct escape hatch

  // Live array sub-views mutate backing array storage in place
  using rects = new RECTArray(2);
  rects.at(0).left = 42;
  console.log(rects.at(0).left, rects.nativeArray.count); // 42, 2

  // Live nested struct sub-views mutate parent storage in place
  using fd = new WIN32_FIND_DATAW();
  fd.ftCreationTime.dwLowDateTime = 0x12345678;

  // Size-header fields such as BIND_OPTS.cbStruct are initialized and read-only
  using opts = new BIND_OPTS({ grfFlags: 1 });
  console.log(opts.cbStruct); // 16 (wrapper setter absent; nativeStruct.setField rejected)
  void raw;
}
```

```python
# Python
import sys
from generated_py.com import BIND_OPTS, RECT, RECTArray, WIN32_FIND_DATAW

with RECT(left=10, top=20, right=110, bottom=220) as rect:
    rect.right = 150
    raw_struct = rect.native_struct  # DynComNativeStruct escape hatch

with RECTArray(2) as rects:
    rects[0].left = 42  # live sub-view mutates backing array in place
    assert rects[0].left == 42
    raw_arr = rects.native_array  # DynComNativeStructArray escape hatch

    # Python 3.12+ PEP 688 zero-copy buffer protocol (tracks active_buffer_exports)
    if sys.version_info >= (3, 12):
        with memoryview(rects) as mv:
            assert rects.active_buffer_exports == 1

with WIN32_FIND_DATAW() as fd:
    fd.ft_creation_time.dw_low_date_time = 0x12345678  # live nested sub-view

with BIND_OPTS(grf_flags=1) as opts:
    assert opts.cb_struct == opts.byte_size == 16  # read-only on wrapper & native_struct
```

`create*` / `create_*` factories and raw `Buffer`/`bytes` construction remain
supported, and `from_native` / `_fromNative` enforce exact nominal layout
identity (rejecting cross-layout swaps such as passing `BIND_OPTS.nativeStruct`
where `RECT` is expected).

### Branded Win32 handle types

Both projections brand Win32 handle aliases so distinct handle kinds cannot be
accidentally interchanged during static type-checking:

- **JavaScript / TypeScript** (`@microsoft/dynwinrt/com`):
  - Nominal anti-widening types `DynComHandle<Tag>` and `DynComHandleInput<Tag>` across all 35 classified Win32 handle aliases (`HWND`, `HICON`, `HBITMAP`, `HDC`, `HKEY`, `HMENU`, `HMONITOR`, `HMODULE`, `HINSTANCE`, `HGDIOBJ`, `HANDLE`, etc.). Unbranded `bigint | number` literals remain accepted, while a different branded handle such as `HICON` or `HBITMAP` is rejected at `HWND` positions.
  - `HwndInput = DynComHandleInput<'HWND'> | Buffer | Uint8Array` accepts Electron `BrowserWindow.getNativeWindowHandle()` buffers **exclusively for `HWND` inputs**; non-`HWND` handles reject buffers at both compile time and runtime.
  - `HgdiobjInput` accepts GDI subtypes (`HGDIOBJ | HBITMAP | HBRUSH | HFONT | HPEN | HRGN | HPALETTE`); `HmoduleInput` accepts `HMODULE | HINSTANCE`.
  - Explicit runtime branding helpers: `asHwnd(value: HwndInput): HWND` and `asHandle<Tag>(value: bigint | number): DynComHandle<Tag>` (`asHandle` rejects `Buffer`/`Uint8Array`).
  - Owned handle wrappers carry their handle tag: `DynComOwnedHandle<Tag>` (e.g. `DynComOwnedHandle<'HBITMAP'>.value` has type `HBITMAP`).
- **Python** (`dynwinrt.com`):
  - Zero-overhead `typing.NewType` handle aliases (`HWND`, `HICON`, `HBITMAP`, `HDC`, `HKEY`, `HMENU`, `HMONITOR`, `HGDIOBJ`, `HANDLE`, etc.) enforced by `mypy --strict` and `pyright` (wrap raw integers explicitly with `HWND(raw_int)`).
  - Generic `DynComOwnedHandle[HBITMAP]` (covariant `int` type parameter defaulting to `int`) carries the exact branded handle type on `.value`.

Generated COM parameters for metadata-declared UInt32 flags accept either
unsigned numbers or signed 32-bit bit patterns from JavaScript bitwise
operators. For example, `FOS_SUPPORTSTREAMABLEITEMS | FOS_FORCEFILESYSTEM`
is normalized to `0x80000040` before calling `IFileDialog.setOptions`.
The same conversion applies to enum InOut inputs and callback outputs.
Fractions, non-numbers, and values outside `-2147483648..4294967295` are
rejected before dispatch. Plain UInt32 and non-flags enum inputs remain
unsigned-only, and the low-level `DynCom.u32()` factory remains strict.

Do not treat every pointer as a Buffer:

- The **contents** of a handle Buffer represent the handle bits.
- A data-pointer Buffer passes the **address** of its backing store.
- A string Buffer must satisfy the encoding, alignment, and terminator requirements.
- A COM interface must be a managed reference and cannot be replaced by a Buffer.
- Safe generated data and string pointers reject arbitrary numeric addresses.
  Numeric addresses are available only through the explicit `/com/unsafe`
  pointer APIs. Numeric handle values remain supported because the value is
  the handle itself rather than a dereferenced address.

## Lifetime and ownership

### COM interfaces

The following sources return a managed `+1` reference:

- `CoCreateInstance`;
- `CoGetClassObject`;
- `CoGetMalloc`;
- `CreateErrorInfo` and a successful `GetErrorInfo`;
- `QueryInterface`;
- `projectAs(value, InterfaceClass)` and generated `IMMDevice.activate(InterfaceClass)`;
- a validated interface out parameter;
- the QI result returned by `DynComUnsafe.borrowComPointer()`.

Wrapper objects eventually call `Release` automatically, but deterministic
release at a known boundary is recommended. All generated safe COM wrappers,
POD struct/array wrappers, `*Unsafe` companions, `UnsafeOwnedPointer`,
`UnsafeOwnedHandle`, `UnsafeInterfaceReplacementResult`, and native COM
resource classes (`DynComApartment`, `DynComAllocation`,
`DynComDispatchInvokeResult`, `DynComDispatchParams`, `DynComExcepInfo`,
`DynComNativeStruct`, `DynComNativeStructArray`, `DynComNativeUnion`,
`DynComOwnedHandle`, `DynComPropVariant`, `DynComRawMemory`,
`DynComRawOwnedComPointer`, `DynComSafeArray`, `DynComSink`, `DynComStatStg`,
`DynComVariant`) support deterministic `using` / `[Symbol.dispose]()` in
JavaScript (Node 24+ / TypeScript 5.2+) and `with` context managers in Python:

```js
{
  using object = new TaskbarList();
  // Automatically released on block exit (or use try/finally + object.release()).
}
```

```python
with TaskbarList() as obj:
    # Automatically released on block exit.
    ...
```

You can call `release()` more than once, but do not call any other member after releasing the object.

### String and Automation ownership

The runtime uses the matching cleanup function specified by the validated contract:

| Allocation/ownership | Cleanup               |
| -------------------- | --------------------- |
| COM `+1`             | `Release`             |
| BSTR                 | `SysFreeString`       |
| HSTRING              | `WindowsDeleteString` |
| CoTaskMem            | `CoTaskMemFree`       |
| VARIANT              | `VariantClear`        |
| SAFEARRAY            | `SafeArrayDestroy`    |
| PROPVARIANT          | `PropVariantClear`    |

Safe codegen rejects the entire interface when the allocator is ambiguous.

## Complete GUID type reference

### Relationship between GUID, IID, CLSID, and REFIID

All four use an underlying 128-bit GUID, but they have different semantics:

| Name   | Meaning                                              |
| ------ | ---------------------------------------------------- |
| GUID   | General-purpose 128-bit identifier                   |
| IID    | Identity of a COM interface                          |
| CLSID  | Identity of a COM coclass                            |
| REFIID | Native ABI pointer to a read-only IID: `const GUID*` |

Do not interchange these concepts merely because they have the same binary layout. For example, a CLSID cannot
replace the IID required by `QueryInterface`.

### `WinGuid` and `WinGUID`

```ts
import { WinGuid, type WinGUID } from "@microsoft/dynwinrt/com";

const iid: WinGUID = WinGuid.parse("00000000-0000-0000-c000-000000000046");

console.log(iid.toString());
```

In TypeScript, `WinGUID` is an alias for `WinGuid`:

```ts
export type WinGUID = WinGuid;
```

In Python, import `WinGUID` from `dynwinrt` and call `WinGUID.parse(text)`.

API:

| API                   | Description                                  |
| --------------------- | -------------------------------------------- |
| `WinGuid.parse(text)` | Validates and creates a GUID                 |
| `guid.toString()`     | Returns the canonical hyphenated GUID string |

Always use the canonical format:

```text
xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx
```

GUID comparison is case-insensitive for hexadecimal digits under COM semantics. To compare GUIDs, compare their
canonical strings:

```js
const equal = left.toString().toLowerCase() === right.toString().toLowerCase();
```

Invalid input throws immediately:

```js
WinGuid.parse("not-a-guid"); // Error: Invalid GUID
```

### Generated IID constants

Each generated interface exports a strongly typed IID:

```ts
import { IID_ITaskbarList3, ITaskbarList3 } from "./generated/com/index.js";

// IID_ITaskbarList3: WinGuid
console.log(IID_ITaskbarList3.toString());

// The IID on the class descriptor identifies the same interface.
console.log(ITaskbarList3.IID.toString());
```

Generated code uses this IID internally to:

- register the interface vtable;
- call QueryInterface;
- validate interface out parameters;
- process dynamic-IID output;
- generate `as()` / `tryAs()` / `supports()`.

### CLSID

A generated coclass usually exports its CLSID as a string:

```js
import { CLSID_TaskbarList, TaskbarList } from "./generated/com/index.js";

console.log(CLSID_TaskbarList);
const value = new TaskbarList(); // The safe wrapper calls CoCreateInstance internally.
value.release();
```

Generated JavaScript and Python coclasses accept an optional nonzero `clsctx`.
Omitting it selects in-process activation. For a registered local server pass
`DynComClsCtx.LocalServer` (JavaScript) or `CLSCTX_LOCAL_SERVER` (Python).

In an initialized COM apartment, `getRunningObjectTable()` returns a managed
value for projection as `IRunningObjectTable`. Revoke each registration by
cookie in `finally`. `coGetObject(displayName, iid)` binds a trusted moniker
with default options, for example `coGetObject("clsid:00021401-0000-0000-C000-000000000046", IClassFactory.IID)`.
This class moniker returns the ShellLink factory, not a ShellLink instance.
Binding can launch a server, not just look one up. Release both results when
done. The Python equivalents `get_running_object_table()` and
`co_get_object(display_name, iid)` support `with`.

For a handwritten unsafe call, `coCreateInstance()` accepts a CLSID string and an IID:

```js
import { DynComUnsafe, WinGuid } from "@microsoft/dynwinrt/com/unsafe";

const CLSID_FileOperation = "3ad05575-8857-4850-9277-11b85bdb8e09";
const IID_IFileOperation = WinGuid.parse(
  "947aab5f-0a5c-4c13-b4d6-4bf7836fc9f8",
);

const object = DynComUnsafe.coCreateInstance(
  CLSID_FileOperation,
  IID_IFileOperation,
);
object.release();
```

`DynCom.coGetClassObject(clsid, iid)`, `DynCom.coGetMalloc()`, and
`DynCom.createErrorInfo()` expose the corresponding stock COM acquisition
paths to generated unsafe wrappers. `DynCom.getErrorInfo()` returns `null`
when the current logical thread has no error object and consumes a stored
object when one exists.

IMalloc returns opaque `DynComAllocation` values only under the exact
`IMalloc` IID/slot/signature contract. Each value retains its originating
allocator and rejects forged or stale addresses. `free()`, `realloc()`, and
`getSize()` require that allocator identity; `didAlloc()` only borrows a live
allocation for inspection, as COM permits probing memory from another
allocator. `free()` and successful `realloc()` consume the old value;
`release()` provides deterministic cleanup.

### A by-value GUID is not a REFIID

A by-value GUID:

```js
const value = DynCom.guid(iid);
const type = DynCom.guidType();
```

A REFIID is a `const GUID*`:

```js
const riid = DynComUnsafe.iidPointer(iid);
```

Select the representation that matches the native signature. Treating a by-value GUID as a REFIID, or a REFIID as
a by-value GUID, changes the ABI argument layout. Safe codegen distinguishes them from metadata. For a handwritten
unsafe ABI, the caller is responsible for preserving this distinction.

## Automation values

In an initialized COM apartment, pass a managed value or generated `IDispatch`
wrapper to `DynComDispatch`. The helper queries its own reference, so closing
it does not close the source. For a `Scripting.Dictionary` named `source`:

```js
import { DynComDispatch } from "@microsoft/dynwinrt/com";
using dict = new DynComDispatch(source);
dict.put("Item", "hello", "key");
using item = dict.get("Item", "key");
console.log(item?.toStringValue()); // hello
```

```python
from dynwinrt.com import DynComDispatch

with DynComDispatch(source) as d:
    d.put("Item", "hello", "key")
    item = d.get("Item", "key")
    if item is not None:
        with item:
            print(item.to_str())  # hello
```

`getDispId` / `get_disp_id` resolves a name with LCID 0. `call` invokes a
method; `get` reads a property. Both return caller-owned variants (including
`VT_EMPTY`) or `null` / `None`. Release even ignored results. `put` and
`putRef` / `put_ref` take the value before any indices and return nothing.
Use a dispatch helper for `VT_DISPATCH` or a managed COM value for `VT_UNKNOWN`.
Strings become BSTRs, booleans become `VT_BOOL`, and nullish inputs become
`VT_EMPTY`. JS numbers use signed 32-bit integers when possible and doubles
otherwise; Python uses signed 32-bit `int` and double `float`. Pass explicit
variants for other tags, including `DynComVariant.missing()` for an omitted
argument. Variants and SAFEARRAYs are borrowed. Failed invocations retain
`hresult`, argument error (`argErr` / `arg_err`) and EXCEPINFO snapshots
(`excepInfo` / `excep_info`) without requiring cleanup of the exception.

These value types are available from the safe `/com` entry point:

```js
import {
  DynComVariant,
  DynComSafeArray,
  DynComPropVariant,
  WinGuid,
} from "@microsoft/dynwinrt/com";

const variant = DynComVariant.bstr("hello");
const array = DynComSafeArray.i32([1, 2, 3]);
const property = DynComPropVariant.guid(
  WinGuid.parse("00000000-0000-0000-c000-000000000046"),
);

try {
  // Pass these values to generated methods.
} finally {
  variant.release();
  array.release();
  property.release();
}
```

For multi-value properties such as `System.Keywords`, use
`DynComPropVariant.stringVector(["one", "two"])` and `toStrings()` in JS,
or `DynComPropVariant.from_str_vector(["one", "two"])` and `to_str_vector()`
in Python. Empty vectors retain their element type. LPWSTR elements cannot
contain NUL. Use the matching numeric, boolean, GUID or FILETIME vector
constructor rather than a SAFEARRAY.

For `IDataObject`, match `DynComFormatEtc.stream()` or `.file()` to the medium.
`DynComStgMedium.fromStream(value)` (`from_stream` in Python) queries a managed
COM object for `IStream`. `toStream()` / `to_stream()` returns a separate owned
reference. Release both on the owning thread before leaving the apartment.
`SetData` borrows the medium; `GetDataHere` still requires HGLOBAL.

**Only transfer disposable files.** `DynComStgMedium.fromOwnedFile(path)` /
`from_owned_file(path)` takes an absolute path, not a copy of its contents.
Final release (including garbage collection) asks Windows to **delete the file
at that path**. Do not reuse or replace it while the medium is live. Reading
`filePath()` / `file_path` does not transfer ownership.

A SAFEARRAY can preserve nonzero and negative lower bounds:

```js
using matrix = DynComSafeArray.i32(
  [1, 2, 3, 4],
  [
    { lowerBound: -2, length: 2 },
    { lowerBound: 5, length: 2 },
  ],
);
```

## Handwritten ABI with `com/unsafe`

### When to use it

Use this API only when all the following conditions are satisfied:

1. Safe codegen has failed closed.
2. You have the exact native interface IID.
3. You have verified the complete inheritance chain and absolute vtable slot.
4. You have verified every parameter's type, pointer depth, direction, and nullability.
5. You have verified every array's count/capacity/actual-length relationship.
6. You have verified the return convention.
7. You have verified the ownership and cleanup contract for every output.

### Complete example

The following example manually declares `IFileOperation::SetOperationFlags`. It demonstrates how to write an unsafe
ABI declaration. Production applications should prefer the generated `FileOperation`.

```js
import { enterComApartment } from "@microsoft/dynwinrt/com";
import {
  DynCom,
  DynComMethodSig,
  DynComUnsafe,
  WinGuid,
} from "@microsoft/dynwinrt/com/unsafe";

using apartment = enterComApartment(1);

const CLSID_FileOperation = "3ad05575-8857-4850-9277-11b85bdb8e09";
const IID_IFileOperation = WinGuid.parse(
  "947aab5f-0a5c-4c13-b4d6-4bf7836fc9f8",
);

const IFileOperation = DynComUnsafe.registerIUnknownInterface(
  "Windows.Win32.UI.Shell.IFileOperation",
  IID_IFileOperation,
)
  // IUnknown occupies slots 0–2; the absolute slot for IFileOperation::SetOperationFlags is 5.
  .addMethodAt(
    5,
    "SetOperationFlags",
    new DynComMethodSig().addIn(DynCom.u32Type()),
  );

const object = DynComUnsafe.coCreateInstance(
  CLSID_FileOperation,
  IID_IFileOperation,
);

try {
  const FOF_NO_UI = 0x0614;
  IFileOperation.method(5).invoke(object, [DynCom.u32(FOF_NO_UI)]);
} finally {
  object.release();
}
```

`DynComUnsafeInterface` intentionally does not provide `addMethod()`. You must use `addMethodAt()` and specify the
exact absolute vtable slot.

For calls with no output values, the raw `DynComMethodHandle.invoke()` currently returns a placeholder
`DynWinRtValue` whose value is `0`, rather than JavaScript `undefined`. Ignore that return value as shown in the
preceding example. Higher-level generated bindings naturally project such HRESULT methods as `void`.

### Parameter direction

```js
const signature = new DynComMethodSig()
  .addIn(inputType)
  .addOut(outputType)
  .addInOut(replacementType);
```

Available builders:

| Builder                                 | Native semantics                                                |
| --------------------------------------- | --------------------------------------------------------------- |
| `addIn(type)`                           | `[in]`                                                          |
| `addOut(type)`                          | Required `[out]`                                                |
| `addOptionalOut(type)`                  | Nullable `[out]`                                                |
| `addInOut(type)`                        | Required `[in, out]` storage                                    |
| `addNullableInOut(type)`                | Nullable scalar, GUID, or validated native POD pointer storage   |
| `returns(type)`                         | Direct native return value                                      |
| `returnsVoid()`                         | Native `void` return                                            |
| `preserveHresult()`                     | Preserves a successful HRESULT as a semantic result             |
| `preserveEnumeratorNextHresult()`       | Preserves enumerator `S_OK`/`S_FALSE` for the default slot 3    |
| `preserveEnumeratorNextHresultAt(slot)` | Preserves an enumerator HRESULT for the specified absolute slot |

By default, a standard HRESULT method throws for a failing HRESULT and returns its projected result on success.

### Counted buffers

```js
new DynComMethodSig().addInputBuffer(
  DynCom.u8Type(),
  countParamIndex,
  actualLengthParamIndex,
  true, // The count is in bytes.
);
```

Related APIs:

| API                        | Purpose                                           |
| -------------------------- | ------------------------------------------------- |
| `addInputBuffer`           | Caller-provided input array                       |
| `addCallerOutputBuffer`    | Caller allocates capacity; callee writes output   |
| `addEnumeratorNextBuffer`  | Standard enumerator capacity/fetched relationship |
| `addCoTaskMemOutputBuffer` | Callee allocates with CoTaskMem                   |
| `addInputStringArray`      | Borrowed array of string pointers                 |

All parameter indexes refer to the native parameter list, not to JavaScript parameter indexes after hidden
parameters have been removed.

A standard enumerator must also declare its HRESULT semantics. For example, `IEnumGUID::Next`:

```js
const next = new DynComMethodSig()
  .addIn(DynCom.u32Type())
  .addEnumeratorNextBuffer(DynCom.guidType(), 0, 2)
  .addOptionalOut(DynCom.u32Type())
  .preserveEnumeratorNextHresult();
```

Use `preserveEnumeratorNextHresultAt(slot)` for an exact interface whose `Next` method is not in the default slot 3.
Without this return convention, the runtime rejects an EnumeratorNext buffer.

### Pointer output and cleanup

Select the type explicitly:

| Type                         | Semantics                                                      |
| ---------------------------- | -------------------------------------------------------------- |
| `unclassifiedPointerType()`  | Returns raw bits only; does not release or automatically adopt |
| `borrowedHandleOutputType()` | Borrowed HWND/handle bits; no cleanup                          |
| `ownedComOutputType()`       | Output transfers a COM `+1`; failure paths call `Release`      |
| `coTaskMemOutputType()`      | Calls `CoTaskMemFree`                                          |
| `bstrOutputType()`           | Calls `SysFreeString`                                          |

Do not map an unknown allocator arbitrarily to the closest available type.

### External COM pointers

Borrow a pointer and obtain a new managed reference through QI:

```js
const managed = DynComUnsafe.borrowComPointer(pointerBits, iid);
try {
  // managed owns an independent +1 reference.
} finally {
  managed.release();
}
```

Consume a `+1` reference that the caller already owns:

```js
const managed = DynComUnsafe.adoptOwnedComPointer(pointerBits, iid);
```

Differences:

| API                    | Input ownership             | Behavior                                                        |
| ---------------------- | --------------------------- | --------------------------------------------------------------- |
| `borrowComPointer`     | Caller retains ownership    | Calls QueryInterface and returns a new `+1`                     |
| `adoptOwnedComPointer` | Transfers one existing `+1` | Consumes the reference whether IID validation succeeds or fails |

Both APIs accept only explicit `bigint` or safe-integer pointer bits. They reject Buffer/Uint8Array backing
addresses to prevent ambiguity between the contents of a Buffer and the address of a Buffer.

### Raw memory, bounded external views, and aggregate layouts

Use the raw APIs on `@microsoft/dynwinrt/com/unsafe` (or its permanent
`@microsoft/dynwinrt/com/unsafe/raw` compatibility alias; `dynwinrt.com.unsafe`
in Python) only after verifying the native header, complete vtable, layout,
pointer depth, and lifetime rules. For a native `T**` or unclassified InOut
parameter, allocate the pointer slot yourself and declare the ABI argument as
the existing pointer type:

```js
import {
  DynComMethodSig,
  DynComRaw,
  DynComRawCleanup,
  DynComRawMemory,
  DynComRawOwnedComPointer,
  DynComRawPointer,
  DynComUnsafe,
} from "@microsoft/dynwinrt/com/unsafe";

const rawInterface = DynComUnsafe.registerIUnknownInterface(
  name,
  iid,
).addMethodAt(
  absoluteSlot,
  "ReplacePointer",
  new DynComMethodSig().addIn(DynComUnsafe.unclassifiedPointerType()),
);

const pointerSize = DynComRaw.pointerSize();
const slot = DynComRawMemory.allocate(pointerSize, pointerSize);
slot.writePointer(0, DynComRawPointer.null());

try {
  rawInterface.method(absoluteSlot).invoke(object, [slot.pointer().toValue()]);
  const replacement = slot.readPointer(0); // Unowned pointer bits.
  console.log(replacement.address);
  // Apply the exact documented AddRef/free/Release contract yourself.
} finally {
  slot.release(); // Idempotent; retained child pointers now reject new use.
}
```

`DynComRawMemory` is zero-initialized, nonzero-sized, explicitly aligned, and
thread-bound. Its byte, integer, floating-point, pointer-width, and pointer
slot accessors check conversion, overflow, bounds, and release state. Numeric
fields use Windows native endianness; 64-bit and pointer-width integer slots
use `bigint`. `release()` becomes logically visible immediately. If a
synchronous native call reenters JavaScript and releases memory already leased
by that call, physical deallocation waits only until the call returns; all new
access and nested dispatch attempts fail.

`DynComRawPointer.fromAddress(bits)` creates an unowned external pointer that
can be passed to a native call or inspected as an address. The pointer itself
cannot be dereferenced or offset. To create a bounded view explicitly:

```js
const view = DynComRawMemory.fromUnsafePointer(pointer, byteLength, alignment);
try {
  console.log(view.readU32(0));
} finally {
  view.release(); // Never frees the caller-owned external bytes.
}
```

`fromUnsafeAddress` and `fromUnsafePointer` require a byte length and alignment
and apply the ordinary checked memory APIs. The caller still guarantees that
the external range is real, writable where used, and live for every access and
call. A forged or stale address can terminate the process.

`readPointer()` returns an unowned pointer, while `writePointer()` copies only
bits and never transfers ownership. A raw pointer's `toValue()` is borrowed
provenance and cannot be adopted as COM, CoTaskMem, or BSTR output.

For completed architecture-specific POD facts, use
`DynComRawStructLayout.fromDescriptor(json)`. Its `byValueType()` works with
`addIn`, `addOut`, `addInOut`, and `returns`; `pointerType()` describes an
already pointer-shaped input. `createValue()` and `readValueBytes()` preserve
the descriptor's exact qualified identity. A closed raw union descriptor marks
each architecture layout `complete: true`; `byValueType()` then supports input,
Out, InOut, and direct return on x64/i686. Returned bytes have no inferred
active member; `assertActiveField(value, name)` is an explicit caller
interpretation. Top-level Win64 3/5/6/7-byte by-value aggregates and ARM64
union runtime calls remain gated as documented in the raw architecture guide.

For managed/raw interface transitions, use a dedicated owner:

```js
const owner = DynComRawOwnedComPointer.queryInterface(managed, iid);
try {
  slot.writePointer(0, owner.pointer()); // Borrowed while owner remains live.
  method.invoke(object, [slot.pointer().toValue()]);
} finally {
  owner.release();
}
```

`addRef(managed)` creates an independent raw +1, and `owner.retain()` creates
another independent +1 for the same raw interface pointer. `intoManaged(iid?)`
atomically consumes it, including on IID mismatch. `detach()` moves the +1
into an RAII detached pointer; dropping an unused detached pointer releases it.
`adoptTransferred()` moves that retained +1 without AddRef.

For interface InOut, record the old address and call `owner.transferTo(slot)`.
The slot write is validated before ownership is disarmed. A returned external
slot pointer is not directly adoptable: the caller must use the explicitly
unsafe `assumeTransferred()` assertion after verifying that the method returned
one owned +1. Old/new reconciliation remains caller-managed. If the callee
consumed the old reference, do not release the recorded old address; if it
preserved the old reference while replacing the slot, release that old +1
separately; if the slot is unchanged, adopt the single +1 only once.
Every owner created with `assumeTransferred()` must then be explicitly
released, converted with `intoManaged()`, or transferred again.

Standard cleanup is available only through accurately named
`DynComRawCleanup` methods: `coTaskMemFree`, `localFree`, `globalFree`,
`sysFreeString`, `safeArrayDestroy`, `variantClear`, `propVariantClear`,
`releaseStgMedium`, `closeHandle`, `destroyIcon`, `deleteObject`,
`regCloseKey`, `destroyMenu`, and `deleteDC` (matching snake_case methods in
Python `dynwinrt.com.unsafe.DynComRawCleanup`). Pointer cleanups take resource
values; aggregate cleanups take bounded storage. Failures are thrown, and a
successful pointer cleanup consumes that pointer object. Duplicating raw bits
can still cause double cleanup.

An incorrect address, layout, vtable slot, signature, allocator, or reference
count can corrupt memory or terminate the process. The raw API does not make
`IDataObject`/`STGMEDIUM`, resource unions, custom cleanup, interface
replacement, or cross-thread callbacks safe. Safe generated code never imports
or falls back to it; only the explicitly named `*Unsafe` companions do.

## Error handling

### HRESULT

A standard failing HRESULT becomes a JavaScript exception:

```js
try {
  object.someMethod();
} catch (error) {
  console.error(error);
}
```

Safe generated bindings preserve successful HRESULT values such as `S_FALSE` only when metadata or an exact
registry entry establishes that multiple success values are semantically meaningful. A handwritten unsafe ABI can
call `preserveHresult()` explicitly; the caller is then responsible for interpreting successful status codes
correctly.

### Generation failures

Common causes include:

- unknown pointer ownership or allocator;
- incomplete native struct or union layout;
- an unsupported callback or sink;
- an array without a count/actual-length relationship;
- an ambiguous SAFEARRAY/VARIANT/PROPVARIANT element type;
- an unresolved interface IID or inheritance chain;
- unmodeled `STGMEDIUM`, complex union, or resource lifetime.

These errors define a safety boundary and should not be bypassed with type assertions. Use `/com/unsafe` only after
verifying the complete native ABI.

## Frequently asked questions

### Can I pass a GUID string directly to a runtime API that requires an IID?

No. `registerIUnknownInterface()`, `interfaceType()`, and similar APIs require a `WinGuid`. Call `WinGuid.parse()`
first. Parameters explicitly typed as a CLSID `string` are the exception.

### Why isn't `IID_*` an ordinary string?

The runtime requires a value that has already been parsed, validated, and stored in native GUID layout. Call
`.toString()` for logging or serialization.

### Can I use a random UUID as an IID?

Only when you implement and control the corresponding COM interface. When calling an existing Windows interface,
the IID must exactly match the interface definition.

### Why doesn't `WinGuid` expose public fields?

It is an opaque value object for a native GUID. Hiding its fields prevents JavaScript numeric-precision, byte-order,
and structure-layout errors.

### Why doesn't the default `/com` entry point export `DynComMethodSig`?

Handwritten signatures, vtable slots, and pointer cleanup are unsafe ABI operations. Safe generated code uses
`/com/unsafe` internally, while applications see only validated, high-level methods.

### Can Classic COM call ordinary Win32 DLL functions?

Not through the COM entrypoint. Flat DLL exports such as `CreateFileW`,
Registry APIs, and GDI APIs are not COM vtables. Generate their `Apis`
containers and use `@microsoft/dynwinrt/win32` for supported exports.
See the [Win32 generation guide](../../../tools/dynwinrt-codegen/README.md#contract-driven-flat-win32)
and [native contract boundary](../../architecture/flat-win32-contracts.md).

## Python Classic COM

Python Classic COM uses the same validated semantic IR and fail-closed contract
registry as JavaScript, with a clean three-layer runtime package boundary while
keeping the root `dynwinrt` module strictly WinRT-only:

| Python module | Responsibility |
| --- | --- |
| `dynwinrt` | Public WinRT API; contains zero Classic COM symbols |
| `dynwinrt.com` | Safe user-facing COM API: `ComApartment`, `initialize_com` / `uninitialize_com`, `COINIT_*` / `CLSCTX_*`, `project_as`, `get_error_info`, `activate_audio_interface_async`, `to_capsule` / `from_capsule`, `from_winrt` / `to_winrt`, and managed value/result/handle types (`DynComNativeStruct`, `DynComNativeStructArray`, `DynComNativeUnion`, `DynComOwnedHandle`, `DynComAllocation`, `DynComVariant`, `DynComSafeArrayBound`, `DynComSafeArray`, `DynComPropVariant`, `DynComDispatchParams`, `DynComExcepInfo`, `DynComDispatchInvokeResult`, `DynComStatStg`, `DynComFormatEtc`, `DynComStgMedium`, `DynComAudioFormat`, `DynComCapturePacketCopy`, `DynComBitmapCopy`, `DynComSinkHandle`). Never imports `dynwinrt.com.unsafe`. |
| `dynwinrt.com.abi` | Low-level dynamic COM ABI & codegen plumbing: `DynComType`, `DynComMethodSig`, `DynComInterface`, `DynComMethodHandle`, `DynComValue`, `DynComBorrowedCopyPlan`, `DynComAsync`, `co_create_instance`, `co_get_class_object`, `co_get_malloc`, `create_error_info`, `get_error_info`, `set_error_info`, `malloc_alloc`, `malloc_get_size`, `malloc_realloc`, `create_sink_handle`, `create_object_handle`, `copy_callback_wide_string`, `copy_callback_ansi_string`, `copy_callback_guid`, `copy_callback_bstr`, `register_projection`, and `projection_iid`. Safe generated Python COM modules import only `dynwinrt.com` and `dynwinrt.com.abi` (never `dynwinrt.com.unsafe`). |
| `dynwinrt.com.unsafe` | Explicit ownership adoption (`adopt_owned_handle`, `adopt_owned_com_pointer`), borrowing (`borrow_com_pointer`), raw memory, layout and cleanup primitives used by `*Unsafe` companions. |

With the [metadata setup from the usage guide](classic-com-usage.md#4-generate-safe-bindings-with-codegen),
check the Python projection before generating `.py` + `.pyi` modules in a
separate Python project.
`--lang py` is optional on PyPI and required for these commands with a Cargo
workspace build:

```powershell
dynwinrt-codegen search IFileDialogEvents --kind com
dynwinrt-codegen inspect Windows.Win32.UI.Shell.IFileDialogEvents
dynwinrt-codegen generate --winmd $winmd `
  --target "Windows.Win32.UI.Shell:FileOpenDialog,IFileDialogEvents" `
  --target Windows.Win32.System.Ole:IDropTarget `
  --target Windows.Win32.Graphics.Imaging:IWICBitmap `
  --target "Windows.Win32.Media.Audio:IAudioClient,IAudioRenderClient,IAudioCaptureClient,ActivateAudioInterfaceAsync" `
  --target Windows.Win32.Media.MediaFoundation:IMFMediaBuffer -o .\generated
python -m pip install -e .\generated
```

Key Python COM conventions:

- **Apartments & lifecycle**: prefer `with ComApartment(COINIT_APARTMENTTHREADED):`
  (or `COINIT_MULTITHREADED`) and `with` blocks on generated COM wrappers for
  deterministic release on the owning apartment thread.
- **Sinks (`implement()` / `implementation()`)**: generated callback interfaces
  expose `@classmethod implement(handlers, *additional)` and
  `@classmethod implementation(handlers)` along with a typed
  `<Interface>Handlers` `Protocol` (and matching dict handler typing). Pass
  generated sink wrappers directly to COM methods such as `dialog.advise(events)`,
  query composed interfaces with `target.as_interface(OtherInterface)`, and
  inspect/disconnect lifecycle via `events.sink_handle` (or `with` exit).
  Callbacks must be synchronous; `async def` and coroutine/awaitable return
  values are rejected.
- **Borrowed-copy transactions & `ContextEffect`**: `IAudioClient` / `2` / `3`
  automatically record `with_context_effect(...)` provenance, `IWICBitmap`
  exposes `read_locked_bgra8_copy(x, y, width, height) -> DynComBitmapCopy`,
  and copy-only facades expose `IAudioRenderClient.write_frames_copy(data)` /
  `write_silence(frames)`, `IAudioCaptureClient.read_packet_copy()`, and
  `IMFMediaBuffer.read_copy()` / `replace_copy(data)`.
- **Native one-shot audio activation**: generating
  `Windows.Win32.Media.Audio.ActivateAudioInterfaceAsync` emits
  `activate_audio_interface_async(device_interface_path: str, interface_class: type[T]) -> asyncio.Future[T]`
  (exported from `com` alongside `IAudioClient` and `IAudioEndpointVolume`).

## Additional resources

- [Classic COM support scope and architecture](../../architecture/classic-com-support.md)
- [Generated companions](../../architecture/classic-com-generated-unsafe.md) and [raw ABI contracts](../../architecture/classic-com-raw-unsafe.md)
- [Microsoft COM documentation](https://learn.microsoft.com/windows/win32/com/component-object-model--com--portal)
- [COM interface rules](https://learn.microsoft.com/windows/win32/com/com-interface-rules)
- [COM error handling](https://learn.microsoft.com/windows/win32/com/error-handling-in-com)
