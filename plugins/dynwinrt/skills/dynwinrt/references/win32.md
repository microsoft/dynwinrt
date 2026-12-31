# Flat Win32: generated functions, resources and helpers

For DLL exports, generate selected `Apis` containers from `Windows.Win32.winmd`.
Import built-in helpers from `@microsoft/dynwinrt/win32` or `dynwinrt.win32`.
The safe baseline for `Microsoft.Windows.SDK.Win32Metadata` 71.0.14-preview
is **9,524 / 18,321** eligible exports. The ABI subpaths are plumbing for
generated bindings, not substitutes for missing contracts.

## Generated functions

Generated `Apis` modules also export enums and constants. Prefer names such as
`WIN32_ERROR`, `FILE_FLAGS_AND_ATTRIBUTES` and `WM_HOTKEY` over magic numbers
when available. `Windows.Win32.UI.WindowsAndMessaging:Apis` exports `WM_HOTKEY`
even though `search` doesn't list individual constants. For functions, `inspect`
reports `safe-complete`; the `generate --json` receipt uses `safe_complete`.

For `--target Windows.Win32.System.Threading:Apis`, `GetCurrentProcess` and
`GetCurrentThread` return pseudo-handles. Never close them. For
`GetThreadDescription`, call `getThreadDescription(getCurrentThread())` or
`get_thread_description(get_current_thread())`. Check `status < 0` for failure
before reading `threadDescription` / `thread_description`. Empty text is valid.

For `--target Windows.Win32.System.SystemInformation:Apis`, use the projected
namespace, not the runtime root:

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

Follow declarations for record types, buffers and handle kinds. JS uses
numbers for 32-bit flags, `bigint` for 64-bit offsets and writable Buffers for
output bytes. Never substitute a buffer address for handle bits or box a
Win32 argument as a WinRT value.

## Results, owners and recovery

- Check the declared success convention. For registry open, verify `.status`
  against `WIN32_ERROR.ERROR_SUCCESS` and check `.key`. For `createFileW` /
  `create_file_w`, check `.result` and consult `.lastError` / `.last_error`
  on failure. For a missing file in an existing directory, `createFileW` with
  `OPEN_EXISTING` returns `result: null`, `lastError: 2`. In contrast,
  `loadIconFromFile` throws `ERR_WINDOWS_HRESULT` (`0x80070002`, `win32Error: 2`).
- Scope owners immediately with JS `using` or `try/finally` and `.close()`,
  or Python `with`. Close dependents first. Never adopt `.value` as a second
  owner or close a borrowed handle. A screen DC needs its paired release.
- `DynWin32CallError` can retain resources whose cleanup failed. Inspect
  `DynWin32CallError.getCleanupFailures(err)` and, after correcting the cause,
  call `DynWin32CallError.retryCleanup(err)`. In Python inspect
  `exc.cleanup_failures` and call `exc.retry_cleanup()`. Preserve the error
  if cleanup still fails. Never replay the original call to retry cleanup.

## IOCP and callbacks

For generated `Windows.Win32.Storage.FileSystem:Apis`, open an owned file
with `FILE_FLAGS_AND_ATTRIBUTES.FILE_FLAG_OVERLAPPED`. Use
`await writeFileAsync(file, bytes, 0n, signal)` or
`await readFileAsync(file, buffer, 0n, signal)` with an `AbortSignal`.
Python uses `await write_file_async(file, payload, 0)` and
`await read_file_async(file, buffer, 0)` with a writable `bytearray`.
Check transferred byte counts. Keep the handle and buffers alive and don't
reuse in-flight storage until completion, including after cancellation.

Prefer generated enumeration snapshots. Only with a verified signature and
bounded synchronous lifetime, `DynWin32Unsafe.createCallback(spec, fn)` from
`@microsoft/dynwinrt/win32/unsafe` or `create_callback(parameters, return_type, fn)`
from `dynwinrt.win32.unsafe` returns a `DynWin32Callback`. It supports zero
to eight scalar parameters and a scalar or void return. Only the creating
thread enters host code; foreign calls use the typed fallback, not a queue.
Check `takeError()` / `take_error()`. Keep the wrapper alive, unregister and
drain all native callers before disposal. A stale address can crash the process.

## Built-in helpers

**Clipboard.** `readClipboardText()` / `read_clipboard_text()` returns a
copied string or `null` / `None` when Unicode text is unavailable. Distinguish
that from empty text or an access error. Read only on request. The synchronous
`writeClipboardText(text)` / `write_clipboard_text(text)` replaces all formats;
`clearClipboard()` / `clear_clipboard()` removes them. A failed write after
emptying the clipboard cannot guarantee rollback.

**DPAPI.** Protect bytes under the current user by default, without UI. If
you use additional entropy, supply the same bytes to unprotect. Descriptions
are not secret. Machine scope allows other users on the machine to decrypt
with the same entropy.

```js
import { protectData, unprotectData } from '@microsoft/dynwinrt/win32';
const sealed = protectData(Buffer.from('example'), { description: 'sample' });
const { data, description } = unprotectData(sealed);
```

```python
from dynwinrt.win32 import protect_data, unprotect_data

sealed = protect_data(b"example", description="sample")
data, description = unprotect_data(sealed)
```

**Hotkeys.** `DynWin32MessageWindow` owns a hidden top-level window and
dedicated message pump. Its `hwnd` is borrowed. Subscribe before registration;
treat a busy combination as a conflict. For an approved shortcut on Node.js 24+:

```js
import { DynWin32MessageWindow } from '@microsoft/dynwinrt/win32';

const WM_HOTKEY = 0x0312; // or import generated WM_HOTKEY
const HOTKEY_ID = 1; // caller-chosen ID

async function listen(modifiers, vk, onHotkey, untilStopped) {
  using win = new DynWin32MessageWindow(event => {
    if (event.message === WM_HOTKEY && event.wParam === BigInt(HOTKEY_ID)) onHotkey();
  });
  win.subscribe(WM_HOTKEY);
  win.registerHotKey(HOTKEY_ID, modifiers, vk);
  try {
    await untilStopped;
  } finally {
    win.unregisterHotKey(HOTKEY_ID);
  }
}
```

Keep an event-loop source alive; the Node callback alone doesn't. Queue long
work outside the synchronous handler. The queue is bounded, not a lossless log.

In Python, import `WM_HOTKEY` or define `WM_HOTKEY = 0x0312` and choose a
registration ID such as `HOTKEY_ID = 1`. Inside `with DynWin32MessageWindow() as win:`,
call `win.subscribe(WM_HOTKEY)` before `win.register_hot_key(HOTKEY_ID, modifiers, vk)`.
Use `win.receive(timeout_ms)` or `await win.next_message()`, then
`win.unregister_hot_key(HOTKEY_ID)` in `finally`. Closing releases outstanding
registrations.

### Combine built-in and generated APIs

- **Tray and popup menus:** `loadIconFromFile` / `load_icon_from_file` returns
  an owned icon. Use generated `shell_NotifyIconW` / `shell_notify_icon_w`
  and check whether the shell accepted the operation. Check `.result` from
  generated `createPopupMenu()` / `create_popup_menu()` and scope the owned
  popup. `await win.trackPopupMenu(menu, x, y)` /
  `await win.track_popup_menu_async(menu, x, y)` takes screen coordinates
  and returns a command ID or zero on dismissal. Don't overlap requests.
  Remove the tray notification before closing the icon and window.
- **Bitmap capture:** scope `selectBitmap(dc, bitmap)` /
  `select_bitmap(dc, bitmap)` around the generated blit. Restore the selection
  before `readBitmapBgra(screen, bitmap)` / `read_bitmap_bgra(screen, bitmap)`.
  The top-down copy exposes `width`, `height`, `stride` and `pixels` (Buffer
  or bytes). See [bounded capture and PNG cleanup](desktop-agent.md#screen-capture-and-png).
