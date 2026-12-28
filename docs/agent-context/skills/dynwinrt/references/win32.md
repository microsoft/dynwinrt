# Flat Win32: runtime helpers and generated DLL calls

Import the safe runtime from `@microsoft/dynwinrt/win32` or `dynwinrt.win32`.
It is not a catalog of DLL exports. Generate specific `Apis` classes from
`Windows.Win32.winmd` for those. The `/win32/abi` and `dynwinrt.win32.abi`
modules are lower-level plumbing, not the default application imports.

## No generation required

**Unicode clipboard.** `readClipboardText()` / `read_clipboard_text()`
returns a copied string or `null` / `None` if Unicode text is unavailable.
That is different from an empty string or a thrown access error. Read only
on request. `writeClipboardText(text)` / `write_clipboard_text(text)` replaces
all formats; `clearClipboard()` / `clear_clipboard()` removes all formats.
Do not promise rollback if writing fails after emptying. Calls are synchronous.

**DPAPI.** Protect bytes without constructing native blobs. The default is the
current user, with no UI. If supplying optional entropy, supply the same
bytes to unprotect. The description is not secret. Machine scope permits
other users on this machine to decrypt with the same entropy.

```js
import { protectData, unprotectData } from '@microsoft/dynwinrt/win32';
const sealed = protectData(Buffer.from('example'), { description: 'sample' });
const { data, description } = unprotectData(sealed); // Buffer, string or null
```

```python
from dynwinrt.win32 import protect_data, unprotect_data
sealed = protect_data(b"example", description="sample")
data, description = unprotect_data(sealed)  # bytes, str or None
```

**Hidden window and global hotkeys.** `DynWin32MessageWindow` owns a hidden
top-level window and a dedicated message pump. Its `hwnd` is borrowed.
Subscribe before registration. Handle a busy key combination as a conflict,
not permission to take it over. For example, for an explicitly requested
shortcut, use a unique ID and validated modifier and virtual-key numbers:

```js
import { DynWin32MessageWindow } from '@microsoft/dynwinrt/win32';
using win = new DynWin32MessageWindow(event => {
  if (event.message === 0x0312 && event.wParam === 42n) onHotkey();
});
win.subscribe(0x0312); // WM_HOTKEY
win.registerHotKey(42, modifiers, vk);
try { await untilStopped; } finally { win.unregisterHotKey(42); }
```

Keep an actual event-loop source alive; the Node callback is unreferenced.
Use a synchronous callback and queue longer work. In Python use
`with DynWin32MessageWindow() as win:`, `win.subscribe(0x0312)`,
`win.register_hot_key(42, modifiers, vk)`, then `win.receive(timeout_ms)`
or `await win.next_message()`. Call `win.unregister_hot_key(42)` in
`finally`. Closing releases outstanding registrations. Delivery is bounded;
do not use the queue as a lossless log.

**Tray and popup menus cross the generation boundary.** `loadIconFromFile`
/ `load_icon_from_file` returns an owned icon. The window's
`await win.trackPopupMenu(menu, x, y)` / `await win.track_popup_menu_async(menu, x, y)`
uses screen coordinates and returns a command ID or zero on dismissal.
Supply an owned popup from generated `createPopupMenu()` / `create_popup_menu()`
after checking its `.result`. Do not overlap requests. Tray installation uses
generated `shell_NotifyIconW` / `shell_notify_icon_w`, not a built-in tray class.
Delete the notification before closing the icon and window. See the helpers
in `samples/js/win32/tray-icon-helper.mjs` and `samples/python/win32/tray_icon_helper.py`.

**Bitmap capture.** `selectBitmap(dc, bitmap)` / `select_bitmap(dc, bitmap)`
is a scoped selection guard for managed resources. Restore it before calling
`readBitmapBgra(screen, bitmap)` / `read_bitmap_bgra(screen, bitmap)`.
The copy has `width`, `height`, `stride` and top-down `pixels` (JS Buffer,
Python bytes). These helpers do not acquire the screen or perform the blit;
see [generated GDI capture and PNG export](desktop-agent.md).

## Generate only the export groups you need

The pinned catalog covers 9,524 / 18,321 functions. In `Windows.Win32.System.Threading`,
`GetCurrentProcess` and `GetCurrentThread` return pseudo-handles: never close them.
For `GetThreadDescription`, call `getThreadDescription(getCurrentThread())` or
`get_thread_description(get_current_thread())` from the generated module. Check
`status < 0` for failure before reading `threadDescription` / `thread_description`;
empty text is valid. See [Flat Win32 usage](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/flat-win32-usage.md).

Example target: `Windows.Win32.System.SystemInformation.Apis`. For output
under `generated`, use the projected namespace, not the runtime package:

```js
import { createSYSTEMTIME, getSystemTime, getTickCount64 }
  from './generated/win32/windows/win32/system/system-information/index.mjs';
const utc = createSYSTEMTIME();
getSystemTime(utc);
console.log(utc.wYear, getTickCount64());
```

```python
from generated.win32.windows.win32.system.system_information import (
    SYSTEMTIME, get_system_time, get_tick_count64,
)
utc = SYSTEMTIME()
get_system_time(utc)
print(utc.w_year, get_tick_count64())
```

Use plain unboxed JS inputs as declared: strings for paths, numbers for
32-bit flags, `bigint` for 64-bit offsets, writable Buffers for output
bytes, and the specified generated struct for a typed record. Do not box
arguments as WinRT values, coerce handles to lossy numbers, or pass a
buffer's address as a handle. Inspect declarations rather than mechanically
translating names: JS `regOpenKeyEx` corresponds to Python `reg_open_key_ex_w`.

## Results, owners and recovery

- Check the declared success convention before using outputs. For registry
  open, verify `.status` against `WIN32_ERROR.ERROR_SUCCESS` and check that
  `.key` is a `DynWin32Resource`. For `createFileW` / `create_file_w`, check
  `.result` and consult `.lastError` / `.last_error` on failure. Not every
  API throws or returns a result record.
- Scope successful owners immediately: JS `using` on Node 24+ or
  `try { ... } finally { resource.close(); }`; Python `with resource as handle:`.
  Close dependents first. Never close a borrowed snapshot handle or adopt
  `.value` as a second owner. A screen DC requires its paired release.
- A `DynWin32CallError` can preserve resources whose cleanup failed.
  In JS inspect `DynWin32CallError.getCleanupFailures(err)` and, after
  correcting the cause, use `DynWin32CallError.retryCleanup(err)`. In Python
  catch `DynWin32CallError`, inspect `exc.cleanup_failures`, then call
  `exc.retry_cleanup()`. Keep the original error if cleanup still fails.
  Retrying cleanup is **not** permission to replay the original call.

## IOCP and callback boundaries

For generated `Windows.Win32.Storage.FileSystem.Apis`, open an owned file
with `FILE_FLAGS_AND_ATTRIBUTES.FILE_FLAG_OVERLAPPED`. Use
`await writeFileAsync(file, bytes, 0n, signal)` or
`await readFileAsync(file, buffer, 0n, signal)` with an `AbortSignal`.
Python uses `await write_file_async(file, payload, 0)` and
`await read_file_async(file, buffer, 0)` with a writable `bytearray` for reads.
Check the transferred byte count. Keep buffers and the handle alive until
settled; do not reuse in-flight storage. See `samples/js/win32/overlapped-file.mjs`
and `samples/python/win32/app.py`.

**Unsafe opt-in only:** `DynWin32Unsafe.createCallback(spec, fn)` from
`@microsoft/dynwinrt/win32/unsafe` or `create_callback(parameters, return_type, fn)`
from `dynwinrt.win32.unsafe` returns a `DynWin32Callback`. Use only with a
verified native signature and bounded synchronous lifetime: zero to eight
scalar parameters, scalar or void return. Only the creating thread enters
host code. Foreign calls use the typed fallback, not a queued callback.
Check `takeError()` / `take_error()` for handler failures. Keep the wrapper
alive, unregister and drain all native callers **before** disposal. A stale
address can crash the process. Prefer generated enumeration snapshots.
