# WinRT: from metadata to a live object

## Activation and projection

Use the [generation workflow](../SKILL.md) for each language. Generate
`--target Windows.Foundation:Uri` for a smoke test that needs neither package
identity nor Windows App SDK. SDK metadata describes an API; it doesn't
install its implementation or grant permissions.

- Import generated classes from the JS output or the installed Python
  package, not the runtime root. `new Uri('https://example.com')` and
  `Uri("https://example.com")` use the projected constructor. Read `.host`
  as a property. For a factory-only API, use its generated static member
  instead of inventing a default constructor.
- To wrap an existing native result, use `projectAs(raw, Type)` from the JS
  output or `dynwinrt.project_as(raw, Type)` in Python. This requests the
  projected interface, not a new instance. Release the original owned
  value even if projection fails.
- In the other direction, `unwrapNativeValue(wrapper)` from
  `@microsoft/dynwinrt` or `dynwinrt.unwrap_native_value(wrapper)` returns
  an independent native value. Call `.release()` on the copy in `finally`.
  This is not pointer access; released wrappers and single-shot async
  operations cannot be unwrapped.

## Values, references and arrays

WinRT `Object` means `IInspectable`, not arbitrary JSON. Use an explicit
property type for ambiguous numbers. JS rejects plain `number` and `bigint`
in `Object` inputs. Python generated `Object` positions use native values.

```js
const { PropertyType, toWinrtObject, unboxObject } = require('@microsoft/dynwinrt');
const box = toWinrtObject(8080, PropertyType.UInt32);
try {
  console.log(unboxObject(box));
} finally {
  box.release();
}
```

```python
import dynwinrt as dw
from dynwinrt.values import PropertyType

box = dw.to_winrt_object(8080, PropertyType.UInt32)
try:
    print(dw.unbox_object(box))
finally:
    box.release()
```

For a round trip that must retain numeric width, use
`unboxObject(box, { preserveType: true })` or
`dw.unbox_object(box, preserve_type=True)`. For a generated `PropertySet`
or compatible `IMap`/`IMapView` with string or GUID keys and `Object` values,
use `objectValueView(map)` from the JS runtime or
`object_value_view(mapping)` from `dynwinrt.values`. These are live views:
reads unbox, mutable writes box, and `.raw` accesses the original map.

- An individual `IReference<T>` projects as `T | null` in JS or `T | None`
  in Python. Pass the value directly; generated reference wrappers also work
  as inputs. Don't confuse zero or `false` with absence.
- For arrays, follow the declared element type and direction. A pass array
  supplies values; a fill array supplies writable capacity; a receive array
  is returned. JS reference-value arrays return values or `null`. Ordinary
  Python `IReference<T>` array results keep wrappers or `None`, unlike scalar
  results. Python byte-array inputs accept `bytes`, `bytearray` or a one-byte
  `memoryview`.
- `IBuffer` is an interface, not an array. For a copy, use generated
  `IBuffer.fromBuffer(bytes)` / `.toBuffer()` in JS, or
  `IBuffer.from_bytes(data)` / `.to_bytes()` in Python. For borrowed storage
  use synchronous `buf.withByteView(callback)` or `with memoryview(buf) as view:`.
  Don't retain the view or let it cross an `await`.

## Async and cancellation

Keep the apartment, projected lifetime scope and parent resources alive
until work settles. With a generated `Windows.Storage.Streams.DataWriter`
attached to a stream, pass an `AbortSignal` as the last JS argument:

```js
async function store(writer, timeoutMs) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    return await writer.storeAsync(controller.signal);
  } finally {
    clearTimeout(timer);
  }
}
```

```python
import asyncio

async def store(writer, timeout_seconds):
    async with asyncio.timeout(timeout_seconds):
        return await writer.store_async()
```

Cancellation requests native cancellation; it isn't a hard deadline. JS
aborts and Python `asyncio` task cancellation normally wait for native
completion. Don't swallow `asyncio.CancelledError`. Schedule a given generated
coroutine with `asyncio.create_task()` at most once. Register `.progress(callback)`
immediately on operations that support progress. Don't block an event loop
waiting for a synchronous result.

## Desktop I*Interop

Use the window's UI thread. `getWindowNativeHandle(window)` /
`get_window_native_handle(window)` returns a borrowed HWND (`bigint` / `int`),
not a WinUI `WindowId`. Don't close it. Use `initializeWithWindow` /
`initialize_with_window` for objects supporting `IInitializeWithWindow`.

For a live WinUI window and `--target Windows.Graphics.Capture:GraphicsCaptureItem`
generated into `generated`, read the capture target's name:

```js
const dw = require('@microsoft/dynwinrt');
const { GraphicsCaptureItem, projectAs, withProjectedLifetimeScope } = require('./generated');

function captureName(window) {
  const raw = dw.createGraphicsCaptureItemForWindow(dw.getWindowNativeHandle(window));
  try {
    return withProjectedLifetimeScope(() => projectAs(raw, GraphicsCaptureItem).displayName);
  } finally {
    raw.release();
  }
}
```

Python equivalents are `dw.create_graphics_capture_item_for_window(hwnd)`
and `dw.project_as(raw, GraphicsCaptureItem).display_name` inside
`with dw.projected_lifetime_scope():`. For monitors, use
`createGraphicsCaptureItemForMonitor` / `create_graphics_capture_item_for_monitor`
with a borrowed HMONITOR.

Prefer named helpers over `getForWindow` / `get_for_window`. The latter take
class name, interop IID, HWND, result IID and absolute slot, in that order.
Only `IGraphicsCaptureItemInterop` and `IDataTransferManagerInterop` at slot
3, or `ISystemMediaTransportControlsInterop` at slot 6, are allowed.

## Composition and callback threads

Subclass generated composable classes only. A protected-only constructor
requires a subclass calling `super(...)` / `super().__init__(...)`. Implement
only the declared overridable signatures. Use `super` for base dispatch,
not a recursive call through the projected instance. Overrides run
synchronously on the owner thread: no Promises or coroutines. Remove controls
from the native tree before teardown. Use `using` on disposable JS subclasses
to disconnect overrides and break native/JS reference cycles.

Generated interface `.implement()` callbacks are owner-thread-only. Python
can opt into Rust's `WinRtThreadingPolicy::Agile` for a standalone interface
implementation, not for a WinUI control. Given generated `IStringable` and
its handlers:

```python
descriptor = IStringable.implementation(handlers)
with dw.DynWinRTImplementation.create(
    [descriptor.plan],
    lambda index, slot, args: descriptor.dispatch(slot, args),
    agile=True,
) as owner:
    view = IStringable.from_implementation(owner)
    # Use the view while the owner is connected.
```

Native calls can now overlap on different threads. Synchronize shared state,
return synchronously and never capture STA objects for use on another thread.

## WinAppSDK and Node SEA deployment

For unpackaged WinUI, provide matching SDK metadata, deploy the matching
Windows App Runtime, enter STA and bootstrap before creating UI objects.
Keep the UI message pump running. Release UI objects before Bootstrap shutdown.

- **Bundle:** add `--winappsdk-version 1.8 --winappsdk-bootstrap-path .\bootstrap`
  to generation for a matching 1.8 SDK. Use the product major/minor, not the
  servicing version. The path can point to a Bootstrap DLL or directory.
  Import the configured JS package before `enterWinappsdk()` and dispose
  the returned lease; install the generated Python package before
  `with dw.init_winappsdk():`. Bundling registers configuration, not the full Runtime.
- **Locate explicitly:** `findWinappsdkBootstrapDll({ major: 1, minor: 8 })`
  or `dw.find_winappsdk_bootstrap_dll(major=1, minor=8)` searches without
  loading. Handle `null` / `None`, verify the candidate and architecture,
  then pass `bootstrapDllPath` in JS initializer options or
  `bootstrap_dll_path` in Python with the matching version. The opt-in
  finders check `WINAPPSDK_BOOTSTRAP_DLL_PATH` first and continue searching
  if it is not a matching candidate. In contrast, `initWinappsdk` and
  `init_winappsdk` reject an invalid path when using that override.
- **Node Single Executable Application (SEA):** bundle the JS runtime into
  the CommonJS entry and each worker. Ship the matching native addon on
  disk beside `process.execPath`, not embedded as an asset. The SEA loader
  looks there first; for x64 the filename is `dynwinrt.win32-x64-msvc.node`.
  Match `process.arch`, not the build machine.
