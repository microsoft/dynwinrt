# WinRT: projection, lifetime and deployment

## From metadata to a live object

Follow the [generation workflow](../SKILL.md) with `Windows.Foundation:Uri`
for a smoke test that needs neither package identity nor the Windows App SDK.
Metadata describes APIs; it doesn't install implementations or grant permissions.
Import classes from the generated package. For factory-only types, use the
generated static member instead of inventing a default constructor.

Ordinary wrappers are released automatically. For a batch, a worker or an
explicit apartment, use a projected lifetime scope to release tracked objects
deterministically. Keep the scope inside the apartment and return plain data.
Closing an `IClosable` resource and releasing a projection are distinct operations.

```js
const { Uri, withProjectedLifetimeScope } = require('./generated');
const { unwrapNativeValue } = require('@microsoft/dynwinrt');

const className = withProjectedLifetimeScope(() => {
  const uri = new Uri('https://example.com');
  const copy = unwrapNativeValue(uri);
  try {
    return copy.getRuntimeClassName();
  } finally {
    copy.release();
  }
});
```

```python
import dynwinrt as dw
from generated_uri.windows.foundation import Uri

with dw.projected_lifetime_scope():
    uri = Uri("https://example.com")
    copy = dw.unwrap_native_value(uri)
    try:
        class_name = copy.get_runtime_class_name()
    finally:
        copy.release()
```

Unwrapping creates an independent native value, not a borrowed pointer.
Don't unwrap released values or single-shot async operations. Going the other
way, `projectAs(raw, Type)` from the JS output or `dw.project_as(raw, Type)`
requests a typed view, not a new instance. Release the original owned value
in `finally` even if projection fails.

## Object, references and buffers

WinRT `Object` means `IInspectable`, not arbitrary JSON. For default generated
Python calls:

- Pass `str`, `bool`, `uuid.UUID`, timezone-aware `datetime.datetime`,
  `datetime.timedelta`, `DynWinRTValue` and projected wrappers directly.
  Use `None` for null. The projection releases temporary boxes after the call.
- Bare `int` and `float` are ambiguous. Pass a type tag such as
  `UInt32(8080)` from `dynwinrt.values`, or explicitly box the value with
  `dw.to_winrt_object(8080, PropertyType.UInt32)` using `PropertyType` from
  `dynwinrt.values`. Release an explicitly owned box when done.
- Known runtime classes return generated wrappers; null returns `None`.
  For example, generate `PropertySet` and `Uri` together to read a stored
  URI back as a `Uri`. Boxed primitives and unknown classes remain raw
  `DynWinRTValue` objects. Use `dw.unbox_object(raw)` for boxes, not for
  casting an unknown class. `preserve_type=True` retains numeric width.

In JS, box ambiguous `number` and `bigint` inputs explicitly:

```js
const { PropertyType, toWinrtObject, unboxObject } = require('@microsoft/dynwinrt');
const box = toWinrtObject(8080, PropertyType.UInt32);
try {
  console.log(unboxObject(box, { preserveType: true }));
} finally {
  box.release();
}
```

For an `IMap` or `IMapView` with string or GUID keys and `Object` values,
`objectValueView(map)` from the JS runtime or `object_value_view(mapping)`
from `dynwinrt.values` provides a live view. Reads unbox, mutable writes
box and `.raw` exposes the original map.

- Scalar `IReference<T>` projects as `T | null` or `T | None`. A generated
  reference wrapper also works as input. JS array results contain values or
  nulls; ordinary Python reference-array results keep wrappers or `None`.
- Pass arrays supply values, fill arrays supply writable capacity and receive
  arrays are returned. Follow the declaration's element type and direction.
- `IBuffer` is an interface. Copy with generated `IBuffer.fromBuffer(data)` /
  `.toBuffer()` or `IBuffer.from_bytes(data)` / `.to_bytes()`. For borrowed
  access use synchronous `buf.withByteView(callback)` or
  `with memoryview(buf) as view:`. Never retain the view across an `await`.

## Async and cancellation

Keep parent resources and the apartment alive until work settles. In JS use
`await withProjectedLifetimeScope(async () => { ... })` for scoped work.
Pass an `AbortSignal` last, e.g. `await writer.storeAsync(controller.signal)`.
Call `controller.abort()` to request cancellation. In Python:

```python
import asyncio

async def store(writer, timeout_seconds):
    async with asyncio.timeout(timeout_seconds):
        return await writer.store_async()
```

Cancellation is cooperative, not a hard deadline. Native completion can delay
delivery of cancellation. Don't swallow `asyncio.CancelledError` or schedule
the same coroutine twice. Register `.progress(callback)` immediately on
operations that expose it. Don't block the event loop for a synchronous result.

## Desktop I*Interop

On the window's UI thread, `getWindowNativeHandle(window)` /
`get_window_native_handle(window)` returns a borrowed HWND (`bigint` / `int`),
not a `WindowId`. Don't close it. For `IInitializeWithWindow`, use
`initializeWithWindow(obj, hwnd)` / `initialize_with_window(obj, hwnd)`.
An Electron native handle buffer must be exactly pointer-width.

Prefer named helpers: `getDataTransferManagerForWindow(hwnd)` /
`get_data_transfer_manager_for_window(hwnd)` or
`createGraphicsCaptureItemForWindow(hwnd)` / `create_graphics_capture_item_for_window(hwnd)`.
The monitor variants `createGraphicsCaptureItemForMonitor` /
`create_graphics_capture_item_for_monitor` take a borrowed HMONITOR.
Project these owned results and release the originals as above.

The lower-level `getForWindow` / `get_for_window` takes class name, interop
IID, HWND, result IID and absolute slot. Only `IGraphicsCaptureItemInterop`
and `IDataTransferManagerInterop` at slot 3, or
`ISystemMediaTransportControlsInterop` at slot 6, are allowed.

## Composition and callback threads

Subclass only generated composable classes. For protected constructors, call
`super(...)` / `super().__init__(...)` in the subclass. Use `super` for base
dispatch, not a recursive call through the instance. Overrides are synchronous
and owner-thread-only. Detach controls from the native tree before teardown;
dispose JS subclasses to disconnect overrides and break reference cycles.

Generated interface `.implement()` callbacks are owner-thread-only. Node can
queue void notifications from other threads, not synchronous results. Python
delegates can run on native threads. For a standalone Python interface, not
a WinUI control, opt into agile dispatch using the generated descriptor:

```python
descriptor = IStringable.implementation(handlers)
with dw.DynWinRTImplementation.create(
    [descriptor.plan], lambda index, slot, args: descriptor.dispatch(slot, args),
    agile=True,
) as owner:
    view = IStringable.from_implementation(owner)
    # Pass the view to the consumer while the owner is connected.
```

Calls may overlap. Synchronize shared state, return synchronously and never
capture STA-bound objects for use on another thread.

## WinAppSDK and Node SEA

For unpackaged WinUI, supply matching metadata, deploy the Windows App Runtime,
enter STA and bootstrap before creating UI objects. Run the message pump.
Release UI objects before Bootstrap shutdown, then leave the apartment.

- **Bundle configuration:** for SDK 1.8, generate with
  `--winappsdk-version 1.8 --winappsdk-bootstrap-path .\bootstrap`. Use the
  product major/minor and matching Bootstrap DLL or directory. Import the
  configured JS package before `enterWinappsdk()` and dispose its lease;
  install the generated Python package before `with dw.init_winappsdk():`.
  This does not bundle the entire runtime.
- **Locate explicitly:** `findWinappsdkBootstrapDll({ major: 1, minor: 8 })`
  / `dw.find_winappsdk_bootstrap_dll(major=1, minor=8)` searches without
  loading. Check for `null` / `None`, verify architecture and pass the path
  and matching version to the initializer. An invalid explicit
  `WINAPPSDK_BOOTSTRAP_DLL_PATH` override can fail initialization.
- **Node Single Executable Application (SEA):** bundle JS into the CommonJS
  entry and each worker. Ship the native addon on disk beside `process.execPath`,
  not as a SEA asset. Match `process.arch` (e.g. `dynwinrt.win32-x64-msvc.node`).
