# Classic COM from JavaScript, TypeScript and Python

Use generated Classic COM bindings to create Windows objects, query their
interfaces and call methods by name. For standalone DLL exports such as
`CreateFileW`, use the [Flat Win32 guide](flat-win32-usage.md) instead.

[Choose a workflow](#3-everyday-classic-com-workflows) ·
[Generate bindings](#4-generate-safe-bindings-with-codegen) ·
[Run the examples](#5-run-the-examples) ·
[Advanced reference](classic-com-advanced.md)

## 1. Choose a layer

Start with generated classes and the safe COM runtime. The package roots
provide shared diagnostics, not COM activation or method signatures.

| Use | JavaScript / TypeScript | Python |
| --- | --- | --- |
| Apartments, interface views, handles and Automation values | `@microsoft/dynwinrt/com` | `dynwinrt.com` |
| ABI helpers for generated code and explicit activation by CLSID | `@microsoft/dynwinrt/com/abi` | `dynwinrt.com.abi` |
| Handwritten native signatures, raw memory and manual ownership | `@microsoft/dynwinrt/com/unsafe` | `dynwinrt.com.unsafe` |

Safe generated code never imports the unsafe layer. You don't need to
describe vtable slots or pass native addresses to use a generated class.

## 2. Install the runtime and generator

Use matching runtime and codegen releases. Pick one setup per project:

```powershell
# Node.js / Electron
npm install @microsoft/dynwinrt
npm install --save-dev @microsoft/dynwinrt-codegen
npx dynwinrt-codegen --version
```

```powershell
# Python, in your active virtual environment
python -m pip install dynwinrt dynwinrt-codegen
dynwinrt-codegen -V
```

Follow the [metadata setup](../troubleshooting.md#1-metadata-discovery-and-pinned-win32metadata)
to set `$env:DYNWINRT_WIN32_WINMD` to the full path of `Windows.Win32.winmd`.
The Windows SDK's WinRT `Windows.winmd` is a different file.

## 3. Everyday Classic COM workflows

The [Node samples](../../../samples/js/com/) and [Python samples](../../../samples/python/com/)
include setup scripts. The linked E2E runners show additional calls and
assertions using the repository's generated bindings.

| Task | Start with | JavaScript | Python |
| --- | --- | --- | --- |
| Save a Shell shortcut | `ShellLink` and `IPersistFile` | [Sample](../../../samples/js/com/shell-shortcut.mjs) | [Sample](../../../samples/python/com/shell_shortcut.py) |
| Read Shell item properties | `IShellItem2` and `PROPERTYKEY` | [Runner](../../../tests/e2e/runners/com/property-store.mjs) | [Runner](../../../tests/e2e/runners/com_py/property_store.py) |
| Inspect UI elements | `IUIAutomation` through `IUIAutomation6`, including And/Or conditions | [Sample](../../../samples/js/com/uia-inspector.mjs) | [Sample](../../../samples/python/com/uia_inspector.py) |
| Query WMI | `IWbemServices`, `IEnumWbemClassObject` and `IWbemClassObject` | [Sample](../../../samples/js/com/wmi-system-info.mjs) | [Sample](../../../samples/python/com/wmi_system_info.py) |
| Read WIC metadata or encode an image | `IWICMetadataReader`, `IWICMetadataWriter`, `IWICBitmapFrameEncode` | [Encoding](../../../tests/e2e/runners/com/wic-imaging-factory.mjs) | [Encoding](../../../tests/e2e/runners/com_py/wic_imaging_factory.py) |
| Open an audio endpoint | `IMMDevice.activate` or one-shot activation | [Endpoint](classic-com-advanced.md#audio-endpoint-activation) | [Runner](../../../tests/e2e/runners/com_py/audio_completion.py) |
| Call an Automation server by name | `IDispatch` and `DynComDispatch` | [Runner](../../../tests/e2e/runners/com/automation-scripting.mjs) | [Runner](../../../tests/e2e/runners/com_py/automation_scripting.py) |
| Get a WinRT object for a window | `IDataTransferManagerInterop` | [Runner](../../../tests/e2e/runners/com/dtm.mjs) | [Runner](../../../tests/e2e/runners/com_py/winrt_interop.py) |

**Preview coverage:** With `Microsoft.Windows.SDK.Win32Metadata` 71.0.14-preview,
**5,699 / 7,929** eligible interfaces are [safe-complete](../../architecture/classic-com-support.md)
in both languages. This includes `IShellItem2`, the UI Automation interfaces
above, `IUIAutomationAndCondition`, `IUIAutomationOrCondition`, the two WMI
class-object interfaces and the listed WIC interfaces.

Check each interface separately. The WIC runners use a safe frame encoder
but explicitly import `IWICBitmapEncoderUnsafe`. For a full inventory, see
the [coverage diagnostics](../troubleshooting.md#checking-whether-a-com-interface-or-win32-function-is-supported-before-generating).

## 4. Generate safe bindings with codegen

### 4.1 Discover the interface

Use `search` for a partial name, then `inspect` for the exact name. Both
read `DYNWINRT_WIN32_WINMD` when you omit `--winmd` and `--folder`.

```powershell
# npm: JavaScript and TypeScript declarations
npx dynwinrt-codegen search TaskbarList --kind com
npx dynwinrt-codegen inspect Windows.Win32.UI.Shell.ITaskbarList3

# PyPI: Python
dynwinrt-codegen search TaskbarList --kind com
dynwinrt-codegen inspect Windows.Win32.UI.Shell.ITaskbarList3
```

`TaskbarList` is the class you create. `ITaskbarList3` is an interface you
can request from it. Look for `safe-complete` in the projection status.

npm defaults to `js` and PyPI to `py`, each the only language it supports.
Cargo workspace builds support both and default to `js`; add `--lang py`
for Python discovery and generation.

### 4.2 Generate both examples

`generate` **never** reads `DYNWINRT_WIN32_WINMD` implicitly. Pass the file
explicitly. Repeat `--winmd` for more inputs and `--target` for more
namespaces. Quote comma-separated selections in PowerShell.

**JavaScript / TypeScript**

```powershell
npx dynwinrt-codegen generate --winmd $env:DYNWINRT_WIN32_WINMD `
  --target "Windows.Win32.UI.Shell:TaskbarList,ITaskbarList3" `
  --target Windows.Win32.System.Com:IDispatch -o .\generated
```

**Python**

```powershell
dynwinrt-codegen generate --winmd $env:DYNWINRT_WIN32_WINMD `
  --target "Windows.Win32.UI.Shell:TaskbarList,ITaskbarList3" `
  --target Windows.Win32.System.Com:IDispatch -o .\generated
```

Use separate output directories for the two languages. The examples import
from the local `generated/com/` tree. To distribute the Python bindings, add
`--emit-wheel` and [install the package](../python/generated-packages.md#generated-output).

Add `--dry-run` to preview either selection without writing files. A successful
exit alone doesn't mean every interface has a complete safe projection.

### 4.3 Automatic generated `*Unsafe` v2 companions (JS & Python)

When safe projection fails but some methods have complete raw contracts,
codegen writes a separate `*Unsafe` class under `generated/com/unsafe/`.
Check `support.json` there for each method's status. No flag is required,
and the safe entry point never exports these classes.

**When safe projection isn't enough:** read the
[companion options and migration guide](classic-com-advanced.md#generated-unsafe-v2-companions)
before importing one. Use a [handwritten ABI](classic-com-advanced.md#handwritten-abi-with-comunsafe)
only if you can independently verify the native signature, lifetime and cleanup.

## 5. Run the examples

Save each snippet beside `generated/`. Use Node.js 24+ for `using` and an
`.mjs` file, or run the Python file in the environment from section 2.
Run each example in a fresh process on Windows.
The JS imports use `index.js` so TypeScript can resolve `index.d.ts` with
`NodeNext`. JavaScript also has an ESM entry point, `index.mjs`.

### 5.1 Activate a coclass and query an interface

`TaskbarList` needs the Windows desktop shell. This example initializes the
taskbar interface without changing a window or requiring a window handle.

**JavaScript** — `node .\taskbar.mjs`

```js
import { getRuntimeDiagnostics } from "@microsoft/dynwinrt";
import { COM_APARTMENT_STA, enterComApartment } from "@microsoft/dynwinrt/com";
import { ITaskbarList3, TaskbarList } from "./generated/com/index.js";

const before = getRuntimeDiagnostics().com;
{
  using apartment = enterComApartment(COM_APARTMENT_STA);
  using taskbar = new TaskbarList();
  using view = taskbar.as(ITaskbarList3);
  view.hrInit();
}
console.log("Reference change:", getRuntimeDiagnostics().com.references - before.references);
```

**Python** — `python .\taskbar.py`

```python
from dynwinrt import get_runtime_diagnostics
from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment
from generated.com import ITaskbarList3, TaskbarList

before = get_runtime_diagnostics().com
with (
    ComApartment(COINIT_APARTMENTTHREADED),
    TaskbarList() as taskbar,
    taskbar.as_interface(ITaskbarList3) as view,
):
    view.hr_init()
print("Reference change:", get_runtime_diagnostics().com.references - before.references)
```

Expect `Reference change: 0` in an otherwise idle process. `QueryInterface`
returns an independently owned view. Both examples close the view first,
then the original object, then the apartment, even if `HrInit` fails.

### 5.2 Call Scripting.Dictionary by name

Late-bound Automation needs only the generated `IDispatch` interface, not
a generated dictionary class. The ABI helper activates the registered server
by CLSID. `DynComDispatch` then looks up property names at runtime.

**JavaScript** — `node .\dictionary.mjs`

```js
import { DynComDispatch, enterComApartment } from "@microsoft/dynwinrt/com";
import { DynCom } from "@microsoft/dynwinrt/com/abi";
import { IDispatch } from "./generated/com/index.js";

const clsid = "ee09b103-97e0-11cf-978f-00a02463e06f";
using apartment = enterComApartment();
const source = DynCom.coCreateInstance(clsid, IDispatch.IID);
try {
  using dict = new DynComDispatch(source);
  dict.put("Item", "hello", "key");
  using item = dict.get("Item", "key");
  if (item === null) throw new Error("Missing dictionary item");
  console.log(item.toStringValue());
} finally {
  source.release();
}
```

**Python** — `python .\dictionary.py`

```python
from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment, DynComDispatch
from dynwinrt.com.abi import co_create_instance
from generated.com import IDispatch

clsid = "ee09b103-97e0-11cf-978f-00a02463e06f"
with (
    ComApartment(COINIT_APARTMENTTHREADED),
    co_create_instance(clsid, IDispatch.IID) as source,
    DynComDispatch(source) as dictionary,
):
    dictionary.put("Item", "hello", "key")
    item = dictionary.get("Item", "key")
    if item is None:
        raise RuntimeError("Missing dictionary item")
    with item:
        print(item.to_py())
```

Both print `hello`. For indexed properties, `put` takes the **value before
the key**. The helper owns a separate `IDispatch` view. The JS source
is a native value without `Symbol.dispose`, so release it in `finally`.

### 5.3 Choose a QueryInterface operation

| Goal | JavaScript | Python |
| --- | --- | --- |
| Require a view from a generated wrapper | `obj.as(T)` | `obj.as_interface(T)` |
| Return `null` / `None` for `E_NOINTERFACE` | `obj.tryAs(T)` | `obj.try_as(T)` |
| Test support without keeping a view | `obj.supports(T)` | `obj.supports(T)` |
| Project a managed value or wrapper | `projectAs(value, T)` | `project_as(value, T)` |

Use a generated safe interface class for `T`, not an IID string or pointer.
[QueryInterface views](classic-com-advanced.md#queryinterface-views) never consume the source.

### 5.4 Subscribe to events

For a generated sink such as `IFileDialogEvents`, supply synchronous handlers
to `implement()`. Keep the sink and the cookie returned by `advise` alive.
Call `unadvise(cookie)` before releasing the sink, including on errors.

Pass `events.nativeValue` in JS and `events` in Python. See the
[JS sink example](classic-com-advanced.md#implementing-generated-com-event-sinks)
and [Python runner](../../../tests/e2e/runners/com_py/sinks.py).

### 5.5 Audio endpoint activation

For an existing `IMMDevice`, use `device.activate(IAudioClient)` with a
generated target class. For a device interface path, await
`activateAudioInterfaceAsync` / `activate_audio_interface_async`.
The [synchronous](classic-com-advanced.md#audio-endpoint-activation) and
[one-shot](classic-com-advanced.md#native-one-shot-audio-activation) APIs
accept different targets. Neither accepts custom activation parameters.

### 5.6 Query WMI

After connecting, call `setProxyImpersonation(connection)` or
`set_proxy_impersonation(connection)` on the services proxy before querying.
Release each returned class object as you iterate, not just the enumerator.

### 5.7 Use a WinRT object from a window

For supported [interop interfaces](classic-com-advanced.md#winrt-interop-interfaces),
use `IDataTransferManagerInterop.create()` and pass a real window handle to
`getForWindow` / `get_for_window`. The returned object has its own lifetime.

### 5.8 Explicit overload names

If the JS declaration lists `createDeviceContextAtSlotN` instead of
`createDeviceContext`, use the exact name in the `.d.ts`. The number
identifies the native slot; it's not an extra argument. See
[overload selection](classic-com-advanced.md#explicit-overload-names).

## 6. Read a native signature

| Term | Meaning |
| --- | --- |
| GUID | A 128-bit identifier. |
| IID | The GUID identifying an interface, such as `IDispatch.IID`. |
| CLSID | The GUID identifying a class to activate, such as `Scripting.Dictionary`. |
| REFIID | A native read-only reference to an IID, not a by-value GUID. |

Prefer generated constants. When an API requires a GUID object, use
`WinGuid.parse(text)` in JS or `WinGUID.parse(text)` in Python.
See the [GUID reference](classic-com-advanced.md#complete-guid-type-reference).

| Native input | What to pass |
| --- | --- |
| POD struct or array | Use the generated type, e.g. `RECT`. Nested fields and array elements are live views, not copies. |
| Branded handle | Use the requested kind, e.g. `asHwnd(value)` or `HWND(value)`. Only `HWND` inputs accept Electron handle buffers. |
| Mutable scalar or GUID | Pass the initial value and use the returned value. Zero and a null pointer are different. |

See [POD and handle examples](classic-com-advanced.md#com-pod-named-field-accessors-and-live-sub-views)
and [mutable pointer results](classic-com-advanced.md#mutable-scalar-and-guid-pointers).

## 7. Manage apartments and ownership

| Resource | Rule |
| --- | --- |
| Apartment | Initialize each thread separately. Choose STA for UI that requires it or MTA for background work. Don't switch modes on an initialized thread. |
| Owned object | Close every activation, successful query and owned output on its owning thread before leaving the apartment. |
| Borrowed input | Keep its owner alive through the call. Don't release a sink's borrowed `nativeValue` separately. |
| Borrowed buffer | Use the documented [copy operation](classic-com-advanced.md#borrowed-native-storage-use-owned-copies), not an address retained after unlock. |

Prefer `using` or `with`. Otherwise call `release()` in `finally`. Don't
reuse a released object. A handle's cleanup depends on its kind; it isn't
a COM reference. See [ownership and cleanup](classic-com-advanced.md#lifetime-and-ownership).

## 8. Diagnose failures

| Symptom | Check |
| --- | --- |
| Missing class or method | Inspect the exact name and language, then check the [generation failure reasons](classic-com-advanced.md#generation-failures). |
| Method throws | A failing `HRESULT` raises an exception. Inspect it with [`inspectError(error)`](../node/runtime-reference.md#inspecting-errors) or [`inspect_error(exc)`](../python/runtime-reference.md#inspecting-failures) from the package root. |
| Unexpected status | Some methods preserve meaningful success codes. Compare `S_OK` (0) and `S_FALSE` (1) explicitly rather than testing truthiness. |
| References increase | Compare `.com` snapshots around a complete scope, as in [the taskbar example](#51-activate-a-coclass-and-query-an-interface). Reading counters doesn't release objects. |

## 9. Automation values

The [dictionary example](#52-call-scriptingdictionary-by-name) reads one
string. For other values, keep the native type and ownership in mind:

| Type | Use |
| --- | --- |
| `DynComVariant` (`VARIANT`) | `call` and `get` return owned variants or `null` / `None`. Close every non-null result, even an ignored `VT_EMPTY`. |
| `DynComPropVariant` (`PROPVARIANT`) | Use the property store's expected tag, including typed vectors for multi-value properties. |
| `DynComSafeArray` (`SAFEARRAY`) | Preserve element type, dimensions and lower bounds. Explicit array and variant arguments remain yours. |

See [Automation values and file ownership](classic-com-advanced.md#automation-values)
for conversions, indexed properties, error details and storage media.
