# Getting started with dynwinrt

First parse a URL without making a network request. Then write bytes to a
stream, respond to a change and decide whether you need another Windows API
or a desktop host. Pick **JavaScript / TypeScript** or **Python** throughout.
Browse the [samples by task and prerequisites](../../samples/README.md) to
find a project you can run with your current setup.

## How dynwinrt works

1. **Metadata describes the API.** A `.winmd` file lists types, methods and
   parameters. It doesn't contain the implementation.
2. **Generate once, ahead of time.** `dynwinrt-codegen` turns your selection
   and its dependencies into JavaScript with `.d.ts` declarations or Python
   with `.pyi` stubs. Your editor can now show the signatures you'll call.
3. **Run your program.** The wrappers pass calls to the shared native
   `dynwinrt` runtime. It converts values and invokes Windows dynamically.
   Adding another API means regenerating wrappers, not compiling a new native
   extension. The API must still be available on the target machine.

## Which Windows API surface should I pick?

| Choose | When you need | Runtime: npm / Python | Metadata |
| --- | --- | --- | --- |
| WinRT | Classes like `Uri`, storage, speech or WinUI | `@microsoft/dynwinrt` / `dynwinrt` | Windows SDK `Windows.winmd`; add Windows App SDK or component `.winmd` files for their APIs |
| Classic COM | An interface on an object, such as a Shell shortcut | `@microsoft/dynwinrt/com` / `dynwinrt.com` | `Windows.Win32.winmd` from Win32Metadata |
| Flat Win32 | A DLL function, such as `GetCurrentProcessId` | `@microsoft/dynwinrt/win32` / `dynwinrt.win32` | `Windows.Win32.winmd` from Win32Metadata |

Start with WinRT if it covers your task. COM and flat Win32 are experimental
and only generate safe wrappers for supported signatures and ownership rules.

## Step 1: Generate and run your first API

**About two minutes after setup.** Use PowerShell in a new project directory
on Windows 10/11 (x64 or ARM64). Install the Windows SDK for `Windows.winmd`;
codegen finds it automatically. No Windows **App** SDK, package identity,
Rust or C++ compiler is needed with the prebuilt packages.

### Older CLI versions

The examples use this branch's CLI. If `generate --help` doesn't list `-o`
(npm preview.27 or PyPI rc27), use `--output` instead. With PyPI rc27, also
add `--lang py` to `generate`. For the newer diagnostics and
process handle APIs in step 4, use matching current builds.

### JavaScript / TypeScript

Use Node.js 18+ in an npm project (`npm init -y` in an empty directory).

```powershell
npm install @microsoft/dynwinrt
npm install -D @microsoft/dynwinrt-codegen
npx dynwinrt-codegen generate --target Windows.Foundation:Uri -o .\generated
```

Save `uri.cjs` **beside** `generated`, then run `node .\uri.cjs`. The same
generated folder includes TypeScript declarations; no transpilation is needed
to run this JavaScript.

```js
const { Uri } = require('./generated');
const base = new Uri('https://example.com/docs/');
const page = base.combineUri('start');
console.log(page.host);
console.log(page.path);
```

### Python

Use standard CPython 3.11+ or free-threaded 3.14t or 3.15t. The PyPI generator defaults to Python. Install the
generated **project**, not its `src` folder. Keep the environment active
for the rest of the guide.

```powershell
python -m venv .venv
.\.venv\Scripts\Activate.ps1
python -m pip install --pre dynwinrt-codegen
dynwinrt-codegen generate --target Windows.Foundation:Uri -o .\generated_uri
python -m pip install .\generated_uri
```

Save `uri.py` beside `generated_uri`, then run `python .\uri.py`:

```python
from generated_uri.windows.foundation import Uri
base = Uri("https://example.com/docs/")
page = base.combine_uri("start")
print(page.host)
print(page.path)
```

Both programs print `example.com` and `/docs/start`. Try changing `start`
to `/start`. The leading slash makes the path relative to the site root.

`--target Namespace:Type` selects what to generate. Give `-o` a dedicated
directory: codegen manages its contents. The Python import name comes from
that directory's name.

## Step 2: Async operations, progress and cancellation

Write three bytes to an in-memory stream. Generate the stream and the map
for step 3 together, in a separate output directory. Use only your language's
commands.

### JavaScript / TypeScript

```powershell
npx dynwinrt-codegen generate --target Windows.Storage.Streams:InMemoryRandomAccessStream `
  --target Windows.Foundation.Collections:StringMap -o .\practice
```

Save `write.mjs` and run `node .\write.mjs`. Pass the controller's
`AbortSignal` as the last argument. Try `node .\write.mjs --cancel` to
pass an already-aborted signal and see `cancelled` even on a fast machine.
In an app, call `controller.abort()` from the Cancel button instead.

```js
import { InMemoryRandomAccessStream } from './practice/index.mjs';

const stream = new InMemoryRandomAccessStream();
const controller = new AbortController();
try {
  if (process.argv.includes('--cancel')) controller.abort();
  const op = stream.writeAsync(new Uint8Array([1, 2, 3]), controller.signal);
  op.progress(n => console.log('progress:', n));
  console.log('written:', await op);
} catch (error) {
  if (error !== controller.signal.reason) throw error;
  console.log('cancelled');
} finally {
  stream.close();
}
```

### Python

```powershell
dynwinrt-codegen generate --target Windows.Storage.Streams:InMemoryRandomAccessStream `
  --target Windows.Foundation.Collections:StringMap -o .\practice
python -m pip install .\practice
```

Save `write.py` and run `python .\write.py`. You can `await op` directly.
Here a task gives us something to cancel: `python .\write.py --cancel`
schedules cancellation after the task starts.

```python
import asyncio
import sys
from practice.windows.storage.streams import IBuffer, InMemoryRandomAccessStream

async def main():
    with InMemoryRandomAccessStream() as stream:
        op = stream.write_async(IBuffer.from_bytes(b"\x01\x02\x03"))
        op.progress(lambda n: print("progress:", n))
        task = asyncio.create_task(op)
        if "--cancel" in sys.argv:
            asyncio.get_running_loop().call_soon(task.cancel)
        try:
            print("written:", await task)
        except asyncio.CancelledError:
            print("cancelled")

asyncio.run(main())
```

Expect `written: 3` normally. Only operations with progress expose
`.progress()`. A fast write can finish before any progress notification or
before cancellation wins. **Keep awaiting after you request cancellation**
so the stream stays open while Windows finishes the operation.

## Step 3: Collections, structs, events and lifetimes

Use the `StringMap` you just generated. Subscribe before changing it and
unsubscribe in `finally`, even if the read fails. Run these as `map.cjs`
with Node or `map.py` with Python.

```js
const { StringMap } = require('./practice');
const names = new StringMap();
const unsubscribe = names.onMapChanged(() => console.log('changed'));
try {
  names.set('language', 'JavaScript');
  console.log(names.get('language'));
} finally {
  unsubscribe();
}
```

```python
from practice.windows.foundation.collections import StringMap

names = StringMap()
unsubscribe = names.subscribe_map_changed(lambda sender, args: print("changed"))
try:
    names["language"] = "Python"
    print(names["language"])
finally:
    unsubscribe()
```

The map is a live Windows collection. A **struct** instead groups fields
passed by value. For example, when an API takes `Windows.Foundation.Point`,
pass `{ x: 1, y: 2 }` in JS or the generated `Point(x=1.0, y=2.0)` in Python.
Check the generated declarations for field names. For events from a worker
thread, follow the [device watcher](../../samples/python/device-watcher/)
rather than touching UI objects in the callback.

| Situation | What to do |
| --- | --- |
| Ordinary WinRT script | Let the runtime use an implicit multithreaded apartment (MTA) when needed. JS garbage collection or CPython reference counting releases ordinary wrappers. |
| `IClosable` resource, such as the stream | Close it promptly with `using` on Node.js 24+, `try`/`finally` and `.close()` on older Node, or `with` in Python. Closing the resource is different from releasing the wrapper. |
| Objects must be released at a known boundary, such as window shutdown | Create them inside the callback to `withProjectedLifetimeScope(fn)` from the generated JS package or inside `with projected_lifetime_scope():` from `dynwinrt`. Await pending work and remove subscriptions before leaving. Don't keep using released wrappers. |
| WinUI 3 or another API requiring a single-threaded apartment (STA) | Enter `enterRoApartment(RO_INIT_SINGLETHREADED)` from `@microsoft/dynwinrt` or `with RoApartment(RO_INIT_SINGLETHREADED):` from `dynwinrt` on the UI thread. Keep the lifetime scope inside it. Dispose the JS apartment with `.dispose()` in `finally`; Python exits it with `with`. |

For more on callbacks and cleanup, see the [Node.js runtime reference](node/runtime-reference.md)
or [Python runtime reference](python/runtime-reference.md).

## Step 4: Classic COM and flat Win32

Use a 64-bit process and [obtain Win32Metadata](troubleshooting.md#1-metadata-discovery-and-pinned-win32metadata)
`71.0.14-preview`. Set `$env:DYNWINRT_WIN32_WINMD` to the full path of
`Windows.Win32.winmd`, **not** `Windows.winmd`.

**Not sure of the namespace?** Run `dynwinrt-codegen search GetCurrentProcessId --kind win32`.
Use the full name from the results: `dynwinrt-codegen inspect Windows.Win32.System.Threading.GetCurrentProcessId`.
Check for `safe-complete` before generating a COM or Win32 binding.
For npm, prefix both commands with `npx`. On npm preview.27 or PyPI rc27, add
`--winmd $env:DYNWINRT_WIN32_WINMD` to both commands; on PyPI rc27, also add `--lang py` to `inspect`.

Pass the metadata path explicitly to `generate` with `--winmd`.
Here one batch selects a COM interface (`IMalloc`)
and a container of DLL functions (`Apis`). Choose one block. Its last command
prints the process ID reported by Windows.

**JavaScript / TypeScript**

```powershell
npx dynwinrt-codegen generate --winmd $env:DYNWINRT_WIN32_WINMD `
  --target Windows.Win32.System.Com:IMalloc --target Windows.Win32.System.Threading:Apis -o .\native_api
node -e "console.log(require('./native_api/win32/windows/win32/system/threading').getCurrentProcessId())"
```

**Python**

```powershell
dynwinrt-codegen generate --winmd $env:DYNWINRT_WIN32_WINMD `
  --target Windows.Win32.System.Com:IMalloc --target Windows.Win32.System.Threading:Apis -o .\native_api
python -m pip install .\native_api
python -c "from native_api.win32.windows.win32.system import threading; print(threading.get_current_process_id())"
```

Look for separate `com` and `win32` trees. Warnings about omitted functions
mean codegen couldn't verify a safe call. Check the generated declarations
rather than guessing parameters.

- **[Classic COM](windows/classic-com-usage.md):** initialize a COM apartment
  with [`enterComApartment`](../../samples/js/com/) or
  [`ComApartment`](../../samples/python/com/). Release
  owned interface references before leaving the apartment. A borrowed
  interface argument doesn't transfer ownership.
- **[Flat Win32](windows/flat-win32-usage.md):** `getCurrentProcess()` /
  `get_current_process()` returns a borrowed pseudo-handle. Never close it.
  An owned resource returned by a successful `OpenProcessToken` call needs
  `using`, `.close()` or `with` after its last use.
- **Check teardown:** from the runtime root, compare
  `getRuntimeDiagnostics().win32.resources` or
  `get_runtime_diagnostics().win32.resources` before opening the token and
  after closing it. In an isolated run the count should return to baseline.
  Snapshots don't force garbage collection. On failure, check `.code` and
  `.remediation` on `inspectError(error)` or `inspect_error(exc)` rather than
  parsing localized text.

## Step 5: Desktop UI and packaging

When the target list grows, save it as a **version 1** `targets.json`.
Use `--spec` **instead of** repeated `--target` flags. Start by reproducing
the stock Windows exercises so you can check packaging without a UI SDK:

```json
{
  "version": 1,
  "classes": [
    "Windows.Foundation.Uri",
    "Windows.Storage.Streams.InMemoryRandomAccessStream",
    "Windows.Foundation.Collections.StringMap"
  ]
}
```

**JavaScript / TypeScript**

```powershell
npx dynwinrt-codegen generate --spec .\targets.json -o .\app_bindings
```

**Python**

```powershell
dynwinrt-codegen generate --spec .\targets.json -o .\app_bindings --emit-wheel
```

Use separate output directories if you generate both languages. Ship the JS
bindings with the runtime. For Python, `--emit-wheel` also writes
a `.whl` under `app_bindings\dist`. See [generated packages](python/generated-packages.md)
for installation and native dependencies.

Now choose what to add:

- **WinUI 3 (experimental):** start with [Hello World](../../samples/python/winui-hello-world/)
  or [JavaScript XAML](../../samples/js/winui-tic-tac-toe/). Restore the
  sample's pinned Windows App SDK metadata and bootstrap DLL. When bundling
  bootstrap support, pair `--winappsdk-version` (product major.minor) with
  `--winappsdk-bootstrap-path` (matching DLL or directory). The target still
  needs the matching Windows App Runtime.
- **Electron:** [Share UI](../../samples/js/electron-share-ui/) shows how
  to connect the native window to WinRT through COM. Check whether your API
  needs [development identity](node/dev-mode.md) before [packaging as MSIX](windows/msix-packaging.md).
- **Your own component:** supply its metadata with `--winmd` and use
  `--native-dll-path` for redistributable component DLLs, not the Windows App
  SDK bootstrap DLL. See [custom metadata](../../samples/python/custom-winmd-codegen/)
  and the [CLI reference](../../tools/dynwinrt-codegen/README.md).
