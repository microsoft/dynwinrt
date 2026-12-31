---
name: dynwinrt
description: Use dynwinrt to call Windows APIs from JavaScript, TypeScript, Node.js, Electron or Python. Choose WinRT, Classic COM or flat Win32, generate bindings, work with WinUI, UIA, WMI or DPAPI, and diagnose apartment, lifetime and native errors.
---

# Call Windows APIs with dynwinrt

## Choose a surface

Use a built-in helper when it covers the task. Otherwise generate the smallest
typed API you need. Paths below are relative to `@microsoft/dynwinrt` (JS)
or `dynwinrt` (Python).

| Surface | Built in, no generation | Generate from metadata |
| --- | --- | --- |
| WinRT (root) | Boxing, apartments, window interop | `Windows.winmd` for Uri, storage or OCR; component metadata for WinUI or custom APIs |
| Classic COM (`/com`, `.com`) | `DynComDispatch` for late-bound Automation | Interfaces and coclasses for Shell, UI Automation (UIA) or WMI |
| Flat Win32 (`/win32`, `.win32`) | Clipboard, DPAPI, message windows, bitmap helpers | DLL functions from a namespace's `Apis` container |

Classic COM and flat Win32 use **`Windows.Win32.winmd`**, not `Windows.winmd`.
Both are experimental subsets. A metadata entry alone does not prove a safe
call. If a contract is missing, report the limitation rather than switching
to an unsafe import or guessing ownership.

## Four-step workflow

- Node.js/Electron: `npm install @microsoft/dynwinrt` and
  `npm install -D @microsoft/dynwinrt-codegen`. Prefix CLI calls with `npx`.
- Python: `python -m pip install --pre dynwinrt-codegen` in the active environment.
  Installing the generated package pulls in the runtime. For built-in helpers
  alone, install `dynwinrt` instead.

Check `dynwinrt-codegen -V` and `dynwinrt-codegen capabilities --json`.
If `generate --help` lacks `--target` or `-o`, use a matching current build before running these examples.
The npm CLI targets `js` only and PyPI targets `py` only. Cargo source builds
support both; use `--lang py` consistently for Python (default: `js`).

1. **Search** by substring. The example uses the installed Windows SDK.

   ```powershell
   dynwinrt-codegen search Uri --namespace Windows.Foundation --json
   ```

2. **Inspect** signatures by exact name. COM and Win32 also report projection `status`.

   ```powershell
   dynwinrt-codegen inspect Windows.Foundation.Uri --json
   ```

   For COM or Win32, search with `--kind com` or `--kind win32`. Supply
   `--winmd` or `--folder` for explicit inputs. Search and inspection can
   use `DYNWINRT_WIN32_WINMD`; generation needs explicit Win32 metadata.

3. **Generate** into a dedicated, codegen-managed directory. Choose npm or PyPI:

   ```powershell
   # npm
   npx dynwinrt-codegen generate --target Windows.Foundation:Uri -o .\generated --json

   # PyPI
   dynwinrt-codegen generate --target Windows.Foundation:Uri -o .\generated_uri --json
   python -m pip install .\generated_uri
   ```

   Batch with repeated `--target` or `--spec targets.json`. For example,
   pass `--winmd .\Windows.Win32.winmd` with this v1 spec (`--ref` is resolution-only):

   ```json
   {
     "version": 1,
     "classes": ["Windows.Win32.UI.WindowsAndMessaging.Apis", "Windows.Win32.Graphics.Gdi.Apis"],
     "output": "generated"
   }
   ```

   On success, check `warnings`, `entrypoints` and `exports[].status` in the
   `generate --json` receipt, including for WinRT. `unsafe_companion_only` is
   not a safe export. Run JS receipt examples from the output directory.

4. **Call** the generated API. Check `.d.ts` or `.pyi` for names and overloads.
   Run on the target Windows version. Compare `getRuntimeDiagnostics()` /
   `get_runtime_diagnostics()` from the runtime root before acquisition and
   after teardown. `com.references` back at zero means no tracked owned COM
   references remain. After release, JS `values` can still count temporary
   wrappers awaiting V8 GC, not just native references.
   Check WinRT resources separately; snapshots neither force GC nor drain work.

## Everyday calls

Run beside the output directory. `Uri` is not closable. Both examples print `example.com`.

```js
const { Uri } = require('./generated');
const { inspectError } = require('@microsoft/dynwinrt');

try {
  const uri = new Uri('https://example.com/path');
  console.log(uri.host);
} catch (err) {
  console.error(inspectError(err).code);
  throw err;
}
```

For ESM import `Uri` from `./generated/index.mjs`; for TypeScript use
`./generated/index.js` to resolve `index.d.ts`.

```python
from dynwinrt import inspect_error
from generated_uri.windows.foundation import Uri

try:
    uri = Uri("https://example.com/path")
    print(uri.host)
except Exception as exc:
    print(inspect_error(exc).code)
    raise
```

For an `IClosable` resource, add `--target Windows.Storage.Streams:InMemoryRandomAccessStream`
to the same generation command and reinstall the Python output if applicable.
Close the stream even when work fails:

```js
const { InMemoryRandomAccessStream } = require('./generated');
{
  using stream = new InMemoryRandomAccessStream(); // Node.js 24+
  console.log(stream.size);
}
```

```python
from generated_uri.windows.storage.streams import InMemoryRandomAccessStream

with InMemoryRandomAccessStream() as stream:
    print(stream.size)
```

## Four apartment and lifetime rules

1. Ordinary WinRT calls can use the implicit MTA. WinUI needs an STA with a message pump. Respect an existing host apartment.
2. Match the lease to the surface. For WinRT STA use `enterRoApartment(0)` / `RoApartment(RO_INIT_SINGLETHREADED)`; for COM STA use `enterComApartment(0)` / `ComApartment(COINIT_APARTMENTTHREADED)`. Don't copy numeric modes between languages.
3. Release in reverse order. Await work, unsubscribe events, close resources and exit scopes before leaving the apartment. Use `using`, `try/finally` or `with`.
4. Create, use and dispose STA objects on their owner thread. Send requests or plain data between workers, not live wrappers.

## Eight anti-patterns to catch

1. Reading `._obj` or calling `._fromNative`: use public projection helpers.
2. Matching localized error text: inspect structured codes instead.
3. Generating every Win32 namespace: select `Namespace:Apis` or specific COM interfaces.
4. Moving an STA object to a worker: dispatch to its owner.
5. Relying on GC to close native resources: pair acquisition and cleanup on every path.
6. Guessing numeric widths in WinRT `Object` inputs: box numbers explicitly.
7. Assuming implicit MTA satisfies UI-thread requirements: initialize the required apartment first.
8. Merging generated trees by hand: generate all targets together.

## Focused references

- [WinRT](references/winrt.md): values, deterministic teardown, async, desktop interop and WinUI.
- [Classic COM](references/com.md): activation, Automation, UIA, WMI and borrowed buffers.
- [Flat Win32](references/win32.md): helpers, generated DLL calls, handles and I/O.
- [Errors](references/errors.md): codes, remediation and retry policy.
- [Desktop agent](references/desktop-agent.md): bounded observation and capture.
