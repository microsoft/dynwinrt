# Classic COM: choose the narrowest interface

Use `@microsoft/dynwinrt/com` or `dynwinrt.com` for apartments, projection,
monikers and Automation. These are not WinRT root APIs. Generate specific
interfaces and coclasses from `Windows.Win32.winmd` for typed calls. Match the
runtime and generator versions; inspect the emitted declarations, including
which interfaces are actually exported from the safe package.

## Enter the apartment before activation

Initialize each calling thread. JS uses **0 for STA, 1 for MTA**; Python uses
`COINIT_APARTMENTTHREADED` or `COINIT_MULTITHREADED` from `dynwinrt.com`.
Do not pass JS mode numbers as Python flags. Do not change an existing
thread's apartment. A lease does not create a thread or pump messages.
Release children, projected views and sources before leaving the apartment.

For a typed example, generate `Windows.Win32.UI.Shell.ShellLink`,
`Windows.Win32.UI.Shell.IShellLinkW` and `Windows.Win32.System.Com.IPersistFile`.
This prepares a shortcut in memory; it does not write or launch it.

```js
// Node 24+ ESM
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
        pass  # Use file here, while the apartment is active.
```

A coclass identifies **what to activate** (CLSID). An interface identifies
**which contract to request** (IID). Projection queries for that contract;
it is not a type assertion. Not every coclass has a generated constructor.

For a trusted moniker use `coGetObject(displayName, iid)` / `co_get_object(display_name, iid)`.
Binding can activate a server. Never bind arbitrary user or page text.
For example, `clsid:00021401-0000-0000-C000-000000000046` with the generated
`IClassFactory` IID requests the Shell Link **factory**, not a link.
Release the returned JS native value in `finally` with `.release()` even
when projection fails; use `with` for the Python value. A projected view
has its own lifetime.

## Late-bound Automation without code generation

`DynComDispatch` takes an existing object supporting `IDispatch`, not a
ProgID string. It acquires an independent reference. Supply arguments in
natural order. Each non-null `call` or `get` result is an owned variant;
release even ignored results. Example for a fresh Scripting.Dictionary
source, inside an apartment:

```js
import { DynComDispatch } from '@microsoft/dynwinrt/com';
using dict = new DynComDispatch(source);
dict.call('Add', 'key', 'first')?.release();
dict.put('Item', 'second', 'key');
using item = dict.get('Item', 'key');
console.log(item?.toStringValue());
```

```python
from dynwinrt.com import DynComDispatch
with DynComDispatch(source) as dictionary:
    added = dictionary.call("Add", "key", "first")
    if added is not None:
        added.release()
    dictionary.put("Item", "second", "key")
    item = dictionary.get("Item", "key")
    if item is not None:
        with item:
            print(item.to_py())
```

For activation without generated types, the lower-level **ABI** entry points
are `DynCom.coCreateInstance(clsid, WinGuid.parse(iidText))` from `@microsoft/dynwinrt/com/abi`
and `co_create_instance(clsid, iid)` from `dynwinrt.com.abi`. The dictionary
CLSID is `ee09b103-97e0-11cf-978f-00a02463e06f`; the `IDispatch` IID is
`00020400-0000-0000-c000-000000000046`. Manage the source separately.

## UI Automation and WMI: check both ends of the call

Safe generated interfaces do not imply a safe activation or enumeration
path. A generated `*Unsafe` companion lives under `generated/com/unsafe`
or `generated.com.unsafe`. It may cover only some methods. The raw runtime
is `@microsoft/dynwinrt/com/unsafe` or `dynwinrt.com.unsafe`, not the ABI
or safe facade. Never substitute a companion silently. A borrowed address
is not an owned COM reference; only adopt a documented transferred reference
once, with the correct IID and valid output status.

- **UIA:** The console inspectors use a dedicated client context in **MTA**
  (`enterComApartment(1)` / `ComApartment(COINIT_MULTITHREADED)`), not STA.
  Keep UIA calls off the app's UI thread. If the host requires a dedicated
  STA, pump messages there, create and release STA-bound objects there,
  and exchange plain records, not wrappers, with other threads. Do not
  move an existing STA object to an MTA worker.
- The pinned catalog covers 5,699 / 7,929 interfaces, including `IUIAutomation`
  through `IUIAutomation6`, WIC `IWICImagingFactory` and Shell `IShellItem2`
  (`getString` / `get_string` returns decoded text). Check interface availability
  on the actual object. The inspectors activate CUIAutomation by CLSID and
  project to `IUIAutomation` for the root and condition. Generate
  `IUIAutomationCacheRequest` explicitly and create a request. Limit
  properties and scope, use the element's `FindFirstBuildCache` contract,
  then read cached fields rather than polling current properties.
  See [bounded observation](desktop-agent.md).
- **WMI:** The local samples query `ROOT\CIMV2` in MTA with a `WbemLocator`,
  `WbemContext` and `IWbemServices`. `services.execQuery('WQL', query, flags, context)`
  / `services.exec_query("WQL", query, flags, context)` returns an enumeration
  value, not rows. Pass `null` / `None` for default credentials to
  `connectServer` / `connect_server`. Call `setProxyImpersonation(connection)`
  / `set_proxy_impersonation(connection)` only on the trusted local connection.
  Project the query result to `IEnumWbemClassObject`; `next(5000, 1)` returns
  status and items. Check for an empty batch and dispose each row and variant.
  Keep queries local, read-only, field-limited and time-bounded.

## Borrowed buffers and one-shot completions

Use the generated transaction rather than retaining a native view.
`IMFMediaBuffer.readCopy()` / `read_copy()` returns an independent copy;
`replaceCopy(data)` / `replace_copy(data)` validates capacity. The native
lock and unlock belong to the transaction. If unlock fails, stop using
the affected object and its aliases; do not retry through another view.

For audio, the generated COM helper `activateAudioInterfaceAsync(path, IAudioClient)`
or `activate_audio_interface_async(path, IAudioClient)` starts on the owner
apartment. Pass the registered generated class (`IAudioClient` or
`IAudioEndpointVolume`), not an IID. Await once and scope the returned
interface with `using` / `with`. Keep the apartment and event loop alive
through completion. Abandoning the JS Promise does not cancel native work;
an STA lease alone does not supply a consent UI.

Repository examples: `samples/js/com`, `samples/python/com`, and
`tests/e2e/runners/com/automation-scripting.mjs`.
