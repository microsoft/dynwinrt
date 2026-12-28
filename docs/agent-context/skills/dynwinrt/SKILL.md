---
name: dynwinrt
description: Use when calling Windows APIs from Node.js, Electron, TypeScript or Python with dynwinrt. Choose WinRT, Classic COM or flat Win32; generate typed bindings; handle WinUI, WinAppSDK, UIA, WMI, DPAPI, apartments, resource cleanup and native errors.
---

# Call Windows APIs with dynwinrt

## Choose the surface before generating code

Start with a built-in helper if it covers the task. Otherwise generate the
smallest typed API that does. JS paths below are relative to `@microsoft/dynwinrt`;
Python paths are relative to `dynwinrt`.

| Surface | Built in, no codegen | Generate from metadata | Explicit unsafe boundary |
| --- | --- | --- | --- |
| WinRT (root) | Boxing, apartments, HWND interop | `Windows.winmd` for `Uri`, storage, OCR; SDK or component metadata for WinUI and custom classes | No unsafe import needed |
| Classic COM (`/com`, `.com`) | `DynComDispatch` for late-bound Automation | Supported interfaces and coclasses, e.g. UI Automation and WMI | `/com/unsafe`, `.com.unsafe` |
| Flat Win32 (`/win32`, `.win32`) | Clipboard, DPAPI, message windows, bitmap capture | Supported DLL functions from a namespace's `Apis` container | `/win32/unsafe`, `.win32.unsafe` |

Classic COM and flat Win32 use `Windows.Win32.winmd`, not `Windows.winmd`.
Both are experimental subsets. Metadata presence does not prove a callable
contract. Never silently fall back to an unsafe companion: first establish
buffer sizes, ownership, thread affinity and cleanup.

## Four-step workflow

On Windows, install the runtime and generator in the consuming project:

- Node.js/Electron: `npm install @microsoft/dynwinrt` and
  `npm install -D @microsoft/dynwinrt-codegen`. Prefix the CLI below with `npx`.
- Python: `python -m pip install --pre dynwinrt dynwinrt-codegen` in the active environment.

Check `dynwinrt-codegen --version` (`-V`) and `dynwinrt-codegen capabilities --json`.
npm supports only `js`, PyPI only `py`; Cargo source supports both (default `js`).
Use the same `--lang` for search, inspection and generation, or keep the package default.
The example uses the installed Windows SDK. For other inputs repeat `--winmd`
or use `--folder` for a directory of metadata. With no explicit inputs, search
and inspection can use `DYNWINRT_WIN32_WINMD` for COM and Win32; generation
requires explicit native metadata. Repeat `--ref` for resolution-only files.

1. **Search** by substring. Use the fully qualified result, not a guessed class name.

   ```powershell
   dynwinrt-codegen search --json Uri --kind winrt --namespace Windows.Foundation
   ```

2. **Inspect** signatures and support for the intended language (`js` or `py`).

   ```powershell
   dynwinrt-codegen inspect --json Windows.Foundation.Uri
   ```

3. **Generate** into a dedicated directory. Choose one command for your language.

   ```powershell
   dynwinrt-codegen generate --target Windows.Foundation:Uri --lang js -o .\generated --json
   dynwinrt-codegen generate --target Windows.Foundation:Uri --lang py -o .\generated_uri --json
   ```

   Repeat `--target` for additional selections or use `--spec` instead for a
   batch manifest. Version 1 accepts `classes` or `namespaces`, `winmds`, `refs`,
   `lang`, `output`, Python `no_pyi` and `emit_wheel`, `native_dll_paths`, and
   paired `winappsdk_version` / `winappsdk_bootstrap_paths`. Input paths are
   spec-relative; `-o` (`--output`) is working-directory relative.
   Codegen owns the output and may remove files. Check exit
   status before reading stdout as JSON. Review `warnings`, `exports` and
   `entrypoints`; `unsafe_companion_only` is not a safe export. JS receipt
   examples are relative to the output directory. For Python, run
   `python -m pip install .\generated_uri` before importing the package.

4. **Call** the generated binding, checking `.d.ts` or `.pyi` for exact names
   and overloads. Test on the target Windows version. Return plain data from
   scopes; don't return wrappers that will be released at scope exit.
   Compare root `getRuntimeDiagnostics()` / `get_runtime_diagnostics()` snapshots
   before and after teardown. They neither collect garbage nor drain pending work.

## Working templates

### Node.js / TypeScript

For ESM use the explicit facade. Run from a file beside `generated`:

```js
import { Uri, withProjectedLifetimeScope } from './generated/index.mjs';
import { inspectError, unwrapNativeValue } from '@microsoft/dynwinrt';

try {
  const host = withProjectedLifetimeScope(() => {
    const uri = new Uri('https://example.com/path');
    const raw = unwrapNativeValue(uri);
    try {
      console.log(raw.getRuntimeClassName());
      return uri.host;
    } finally {
      raw.release();
    }
  });
  console.log(host);
} catch (err) {
  console.error(inspectError(err).code);
  throw err;
}
```

For CommonJS replace the two imports with:

```js
const { Uri, withProjectedLifetimeScope } = require('./generated');
const { inspectError, unwrapNativeValue } = require('@microsoft/dynwinrt');
```

For TypeScript consuming the default generated package, import
`{ Uri, withProjectedLifetimeScope }` from `./generated/index.js` to resolve
`index.d.ts`. Use `await withProjectedLifetimeScope(async () => { ... })`
for asynchronous work.

### Python

```python
import dynwinrt as dw
from generated_uri.windows.foundation import Uri

try:
    with dw.projected_lifetime_scope():
        uri = Uri("https://example.com/path")
        raw = dw.unwrap_native_value(uri)
        try:
            print(raw.get_runtime_class_name(), uri.host)
        finally:
            raw.release()
except Exception as exc:
    print(dw.inspect_error(exc).code)
    raise
```

### Window-bound factories

For a live, nonzero borrowed `hwnd` on its UI thread, prefer the named
`getDataTransferManagerForWindow` / `get_data_transfer_manager_for_window`
helper. Its explicit equivalent below uses the factory interop IID, result
IID and absolute slot for DataTransferManager, not arbitrary vtable indices.
Use the owned result inside `try` and release it even if projection fails.

```js
const { getForWindow, WinGuid } = require('@microsoft/dynwinrt');
const manager = getForWindow(
  'Windows.ApplicationModel.DataTransfer.DataTransferManager',
  WinGuid.parse('3a3dcd6c-3eab-43dc-bcde-45671ce800c8'), hwnd,
  WinGuid.parse('a5caee9b-8708-49d1-8d36-67d25a8da00c'), 3);
try { console.log(manager.getRuntimeClassName()); } finally { manager.release(); }
```

```python
import dynwinrt as dw

manager = dw.get_for_window(
    "Windows.ApplicationModel.DataTransfer.DataTransferManager",
    dw.WinGUID.parse("3a3dcd6c-3eab-43dc-bcde-45671ce800c8"), hwnd,
    dw.WinGUID.parse("a5caee9b-8708-49d1-8d36-67d25a8da00c"), 3)
try:
    print(manager.get_runtime_class_name())
finally:
    manager.release()
```

## Four apartment and lifetime rules

1. **Choose the apartment per thread.** Ordinary WinRT calls can use the
   implicit MTA. Use an STA with a message pump for WinUI. For an STA-based
   UIA worker, initialize it explicitly, separate from the app UI. Respect
   an existing host apartment; don't switch modes on a live thread.
2. **Match the lease to the surface.** For WinRT STA use `enterRoApartment(0)`
   or `with dw.RoApartment(dw.RO_INIT_SINGLETHREADED):`. For Classic COM STA
   use `enterComApartment(0)` from `/com` or `with ComApartment(COINIT_APARTMENTTHREADED):`
   from `dynwinrt.com`. Don't transfer numeric flags between language APIs.
3. **Release in reverse order.** Use JS `using` where supported (otherwise
   `try/finally` and the documented disposer) or Python `with`. Await operations,
   unsubscribe events, close resources and exit projected scopes before
   leaving the apartment. A native clone needs its own release.
4. **Keep STA objects on their owner thread.** Send copied data or requests
   between workers, not live wrappers. Create, call and dispose on the owner.

## Eight anti-patterns to catch in review

1. Reflecting on `._obj` or `._fromNative` → use public unwrap and projection helpers.
2. Matching localized `error.message` with regex → branch on `inspectError` / `inspect_error` fields.
3. Generating all Win32 namespaces → select the relevant `Namespace:Apis` or exact COM interfaces.
4. Reusing an STA object across threads → dispatch work to its owner.
5. Leaking handles or scopes → pair every acquisition with cleanup, including error paths.
6. Guessing a WinRT `Object` type → use `toWinrtObject`, `unboxObject` or `objectValueView` with explicit numeric types.
7. Assuming implicit MTA satisfies WinUI or a dedicated STA UIA design → initialize STA before use.
8. Merging generated trees by hand → use repeated `--target` or one `--spec`.

## Load only the relevant reference

- [WinRT](references/winrt.md): activation, values, async, desktop interop, WinUI and deployment.
- [Classic COM](references/com.md): Automation, UIA, WMI and ownership.
- [Flat Win32](references/win32.md): built-ins, generated functions, resources and callbacks.
- [Errors](references/errors.md): stable codes, remediation and retry boundaries.
- [Desktop agent](references/desktop-agent.md): bounded, observe-first workflows.
