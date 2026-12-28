# Classic COM: activation, views and ownership

Use `@microsoft/dynwinrt/com` or `dynwinrt.com` for apartments, projection,
monikers and Automation. The WinRT root is not a COM facade. For typed calls
generate specific interfaces and coclasses from `Windows.Win32.winmd`.
The safe-complete baseline for `Microsoft.Windows.SDK.Win32Metadata`
71.0.14-preview is **5,699 / 7,929** eligible interfaces. Check the generated
exports and the actual object's interfaces separately.

## Enter an apartment before activation

Initialize each calling thread. JS uses `enterComApartment(0)` for STA and
`enterComApartment(1)` for MTA. Python uses `ComApartment` with
`COINIT_APARTMENTTHREADED` or `COINIT_MULTITHREADED`, not JS mode numbers.
Respect an existing apartment. A lease doesn't create a thread or pump
messages. Release children, views and sources before leaving the apartment.

A CLSID identifies what to activate; an IID identifies the requested interface.
For example, generate `Windows.Win32.UI.Shell:ShellLink,IShellLinkW` and
`Windows.Win32.System.Com:IPersistFile` together. This prepares a shortcut
in memory without saving or launching it:

```js
// Node.js 24+, ESM
import { enterComApartment, projectAs } from '@microsoft/dynwinrt/com';
import { ShellLink, IPersistFile } from './generated/com/index.mjs';

using apartment = enterComApartment(0);
using link = new ShellLink();
link.setPath(process.execPath);
using file = projectAs(link, IPersistFile);
```

```python
import sys
from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment, project_as
from generated.com import ShellLink, IPersistFile

with ComApartment(COINIT_APARTMENTTHREADED), ShellLink() as link:
    link.set_path(sys.executable)
    with project_as(link, IPersistFile) as file:
        pass  # Use the persistence view here.
```

Projection queries the interface without consuming the source. For an optional
view, call `link.tryAs(IPersistFile)` / `link.try_as(IPersistFile)` on the
generated wrapper.

## Choose CLSIDs and IIDs

Prefer generated constructors (`new ShellLink()`, `new WbemLocator()`) and
generated identifiers (`CLSID_*`, Python `.CLSID`, interface `.IID`). Never
guess or hand-code GUIDs from memory. Fall back to `DynCom.coCreateInstance(clsid, iid)`
/ `co_create_instance(clsid, iid)` only in these cases:

1. **No projected default interface:** For a coclass in `Windows.Win32.winmd`
   such as `CUIAutomation`, read `clsid` from
   `dynwinrt-codegen inspect <Namespace.Coclass> --json` and request the
   generated interface's `.IID`, such as `IUIAutomation.IID`.
2. **External Automation server:** For `Scripting.Dictionary` or Office,
   obtain the CLSID from the server's documentation or registration. Pass
   `IDispatch.IID` when you've generated `IDispatch`.

For a trusted moniker, `coGetObject(displayName, iid)` /
`co_get_object(display_name, iid)` can activate a server. Never bind arbitrary
page text. In JS, `'clsid:' + CLSID_ShellLink` with `IClassFactory.IID`
requests the Shell Link factory, not a link. Release the returned JS value in
`finally` or use `with` for the Python value, even if projection fails.

## Late-bound Automation (IDispatch)

Use this path for Automation servers outside `Windows.Win32.winmd` whose
typed bindings can't be generated from it. `DynComDispatch` takes an object
supporting `IDispatch`, not a ProgID string. Manage the source separately.
For indexed properties `put` takes the value before the key.

```js
import { DynComDispatch, enterComApartment } from '@microsoft/dynwinrt/com';
import { DynCom, WinGuid } from '@microsoft/dynwinrt/com/abi';

const clsid = 'ee09b103-97e0-11cf-978f-00a02463e06f'; // Scripting.Dictionary (outside Win32.winmd)
const iidText = '00020400-0000-0000-c000-000000000046'; // Standard IID_IDispatch (or use generated IDispatch.IID)
using apartment = enterComApartment(0);
const source = DynCom.coCreateInstance(clsid, WinGuid.parse(iidText));
try {
  using dict = new DynComDispatch(source);
  dict.put('Item', 'hello', 'key');
  using item = dict.get('Item', 'key');
  if (item === null) throw new Error('Missing dictionary item');
  console.log(item.toStringValue());
} finally {
  source.release();
}
```

In Python use `co_create_instance(clsid, iid)` from `dynwinrt.com.abi`,
`with DynComDispatch(source) as dictionary:` and `item.to_py()`. Scope each
non-null `get` or `call` result as an owned variant, even if ignored.

## UI Automation

Run UIA away from the app UI thread. Prefer a dedicated MTA client, as in
the console inspectors. If a host requires a separate STA, pump messages
there and keep its objects on that thread. Exchange plain records only.

1. Generate `IUIAutomation`, `IUIAutomationElement`, `IUIAutomationCondition`
   and `IUIAutomationCacheRequest` under `Windows.Win32.UI.Accessibility`.
   With `DYNWINRT_WIN32_WINMD` set, look up `clsid` using
   `dynwinrt-codegen inspect Windows.Win32.UI.Accessibility.CUIAutomation --json`.
   Activate with that CLSID and `IUIAutomation.IID`, then project to `IUIAutomation`.
   Safe declarations cover `IUIAutomation` through `IUIAutomation6`; query
   support before using a newer interface on a particular instance.
2. Create a selective condition and cache request. Add only necessary properties
   with `AddProperty` and scope the cache to the match. Use the element's
   `FindFirstBuildCache` for one result. Check for null before projecting;
   read cached fields rather than polling current values. Follow generated
   spellings and [bound the search](desktop-agent.md#structured-observation).

## Local WMI

In an MTA, create `WbemLocator` and connect to `ROOT\CIMV2` using
`connectServer` / `connect_server` with `null` / `None` for default credentials.
Call `setProxyImpersonation(connection)` / `set_proxy_impersonation(connection)`
only on that trusted local services proxy. Project it to `IWbemServices`.

Use a fixed query such as `SELECT Caption, Version FROM Win32_OperatingSystem`
and `WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY` from
`WBEM_GENERIC_FLAG_TYPE`. Pass a `WbemContext` (its owned `clone()` in JS)
to `services.execQuery('WQL', query, flags, context)` /
`services.exec_query("WQL", query, flags, context)`. Project the result to
`IEnumWbemClassObject`. Its `next(5000, 1)` waits up to 5 seconds for one
row and returns status and items, not a single object. Check both before
indexing. Limit total work and release each row and property variant promptly.

## Other native contracts

- **Shell and WIC:** `IShellItem2.getString` / `get_string` returns decoded
  text. Check each link in an imaging pipeline: safe `IWICImagingFactory`
  and `IWICBitmapFrameEncode` don't imply a safe `IWICBitmapEncoder`.
  The encoding examples explicitly import `IWICBitmapEncoderUnsafe`.
- **Borrowed buffers:** `IMFMediaBuffer.readCopy()` / `read_copy()` returns
  independent bytes; `replaceCopy(data)` / `replace_copy(data)` checks capacity.
  The transaction owns lock and unlock. If unlock fails, stop using the object
  and its aliases. Don't keep native views or retry through another wrapper.
- **Audio:** generate `ActivateAudioInterfaceAsync` and the desired target.
  Await `activateAudioInterfaceAsync(path, IAudioClient)` /
  `activate_audio_interface_async(path, IAudioClient)` once on the owner
  apartment. Pass the registered `IAudioClient` or `IAudioEndpointVolume`
  class, not an IID. Keep the apartment and event loop alive through completion,
  then scope the returned interface. Dropping a Promise doesn't cancel activation.

An unsafe companion may expose only part of an interface. Never silently
substitute `generated/com/unsafe`, `generated.com.unsafe` or a raw runtime
for a safe API. A borrowed address is not an owned reference. Adopt a
documented transferred reference at most once, after checking output validity.
