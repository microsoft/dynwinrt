# Python Flat Win32 + Classic COM desktop sample

See the [Flat Win32 usage guide](../../../docs/guides/windows/flat-win32-usage.md) for the workflow matrix and cleanup rules.

This sample generates **one unified installable Python wheel** containing both
Flat Win32 (`generated.win32`) and Classic COM (`generated.com`) bindings from
`Windows.Win32.winmd`, then runs seven real Windows desktop workflows on any
stock Windows 10/11 machine:

1. **Registry + `with` cleanup** (`RegOpenKeyExW`, `RegQueryValueExW`): reads
   `ProductName` with generated `HKEY_LOCAL_MACHINE`, `REG_SAM_FLAGS.KEY_READ`,
   and `WIN32_ERROR.ERROR_SUCCESS` constants.
2. **Typed POD structs, live nested sub-views, and PEP 688 `memoryview`**
   (`GetTickCount64`, `GetSystemTime`, `PtInRect`, `MONITORINFO`): reads typed
   `SYSTEMTIME` fields and a read-only `memoryview(system_time)` (Python 3.12+),
   mutates `POINT` / `RECT`, and verifies `MONITORINFO.rc_monitor` live sub-view
   writes against parent storage.
3. **DPAPI round-trip** (`CryptProtectData`, `CryptUnprotectData`): encrypts and
   decrypts a payload with optional entropy using `create_crypt_integer_blob`
   (immutable `bytes`) and one-shot `take_crypt_integer_blob_data`.
4. **Piped child process stdout redirection** (`CreatePipe`,
   `SetHandleInformation`, `CreateProcessW`, `WaitForSingleObject`,
   `GetExitCodeProcess`, `PeekNamedPipe`): marks parent pipe ends
   non-inheritable (`HANDLE_FLAGS.HANDLE_FLAG_INHERIT`, `0`), supplies an EOF
   stdin pipe alongside stdout/stderr via `create_startup_info_w` handle leases,
   redirects `cmd.exe /d /c echo dynwinrt-win32-py`, and closes all handles
   deterministically with `with`.
5. **`FreeWith` string output** (`SHGetKnownFolderPath`): queries
   `FOLDERID_Profile`, automatically decoding the returned `PWSTR*` and freeing
   it via `CoTaskMemFree`.
6. **`asyncio` overlapped file I/O** (`CreateFileW`, `write_file_async`,
   `read_file_async`): performs an IOCP-backed round-trip in a temporary
   directory with guaranteed cleanup.
7. **Classic COM interop in the same package** (`IShellLinkW`, `IMalloc`): runs
   Classic COM side-by-side inside `ComApartment(COINIT_APARTMENTTHREADED)`
   while confirming clean isolation between `generated.com`, `generated.win32`,
   and the WinRT-only `dynwinrt` root.

[tray_icon.py](tray_icon.py) uses the same wheel's `Windows.Win32.UI.Shell`
and `Windows.Win32.UI.WindowsAndMessaging` bindings to show a tray icon and
receive events with `asyncio`. The default [app.py](app.py) runs only the
seven workflows above.

None of these workflows requires administrator privileges, runtime network
access, package identity, or Windows App SDK initialization.

## Prerequisites

- Windows 10 or 11 (64-bit x64 or ARM64). Flat Win32 invocation is not
  supported in a 32-bit process.
- CPython 3.11–3.15 (including free-threaded `3.14t` / `3.15t`) with `dynwinrt`
  and `dynwinrt-codegen` installed (from PyPI or built from this checkout).
- `Microsoft.Windows.SDK.Win32Metadata` version `71.0.14-preview` (SHA-256
  `B64EE4818A7ED9F9D135038D58C51BD08369184D4D5ED428F20E9DE55DF8121D`), containing
  `Windows.Win32.winmd`.

For the tray sample, build `dynwinrt` and `dynwinrt-codegen` from the same
checkout with tray support, then rerun `generate.ps1`. The published
`0.1.0rc26` pair lacks the message window and generated notification flags.

Restore the pinned Win32Metadata package if it is not already installed:

```powershell
$metadataRoot = Join-Path $env:TEMP "dynwinrt-win32metadata"
nuget install Microsoft.Windows.SDK.Win32Metadata `
  -Version 71.0.14-preview `
  -OutputDirectory $metadataRoot `
  -DirectDownload `
  -NonInteractive
$winmd = (Get-ChildItem $metadataRoot -Filter Windows.Win32.winmd -File -Recurse |
  Select-Object -First 1).FullName
$env:DYNWINRT_WIN32_WINMD = $winmd
```

## Generate and run

From `samples\python\win32`:

```powershell
.\generate.ps1 `
  -Win32Winmd $env:DYNWINRT_WIN32_WINMD `
  -Codegen ..\..\..\target\release\dynwinrt-codegen.exe

.\run.ps1 -Python ..\..\..\bindings\py\.venv\Scripts\python.exe
.\run.ps1 -Python ..\..\..\bindings\py\.venv\Scripts\python.exe -Sample tray --seconds 10
```

For the default app, you can omit `-Codegen` and `-Python` if you installed
both packages from PyPI into your active interpreter. Omit `-Win32Winmd` when
`DYNWINRT_WIN32_WINMD` is set or `Microsoft.Windows.SDK.Win32Metadata`
`71.0.14-preview` is in `$env:USERPROFILE\.nuget\packages`:

```powershell
.\generate.ps1
.\run.ps1
```

To install the emitted wheel manually in PowerShell (note PowerShell does not
expand `*.whl` for native commands like `pip`), expand the path with
`Get-ChildItem` (add `--no-deps --force-reinstall` when reinstalling a
regenerated wheel into an interpreter that already has `dynwinrt` installed):

```powershell
python -m pip install (Get-ChildItem .\generated\dist\*.whl).FullName
python .\app.py
python .\tray_icon.py --seconds 10
```

## Expected output

Illustrative output (uptime, timestamp, product name, DPAPI length, and user
profile path depend on the host machine):

```text
1. Registry ProductName: Windows 10 Enterprise
2. POD structs: uptime=123456789 ms, utc=2026-12-14T03:00:00+00:00, PEP 688=16B read-only memoryview, PtInRect=(True->False), MONITORINFO.rc_monitor.left=42
3. DPAPI round-trip: protected 228 bytes, recovered 'dynwinrt-win32-py-dpapi-secret'
4. Piped child stdout: dynwinrt-win32-py
5. Known folder (Profile): C:\Users\example
6. Asyncio overlapped file I/O: Hello from asyncio OVERLAPPED Win32 I/O
7. Classic COM interop: IShellLinkW=('DynWinRT Python COM + Win32 Sample', '--sample=win32-com'), IMalloc='dynwinrt-imalloc'
python-win32-com-ok
```

### Tray icon

Start with [tray_icon.py](tray_icon.py). The sample-local
[TrayIcon helper](tray_icon_helper.py) owns the Win32 resources. The caller
chooses the actions and how long to run:

```python
import asyncio
from datetime import datetime, timezone
from tray_icon_helper import MenuItem, TrayIcon


async def main():
    def update_tooltip():
        tray.set_tooltip(f"Updated at {datetime.now(timezone.utc).isoformat()}")

    tray = TrayIcon(
        "dynwinrt Python tray sample",
        on_click=lambda x, y: print("Tray icon clicked."),
        menu=[
            MenuItem("Update tooltip", update_tooltip),
            MenuItem("Exit", lambda: tray.close()),
        ],
    )
    await tray.show()


asyncio.run(main())
```

This example runs until **Exit** or cancellation. Callbacks can be synchronous
or asynchronous. `on_click` receives signed screen coordinates on mouse or
keyboard selection, not the accompanying button-up event. `show()` waits for
cleanup before returning or propagating a callback error.

`.\run.ps1 -Sample tray` shows an information icon for 10 seconds by default.
Check the notification area overflow if it is hidden. Right-click and choose
**Update tooltip**, then hover to see the new timestamp. Choose **Exit** to
stop early. Windows notification settings can suppress the balloon. Use
`.\run.ps1 -Sample tray --seconds 0` to add and remove the icon without waiting.

To load your own `.ico` with `load_icon_from_file` instead of copying the
stock icon, pass `--icon` with an existing file:

```powershell
.\run.ps1 -Sample tray --icon "C:\Icons\app.ico" --seconds 30
```

Example output after choosing **Update tooltip** and then **Exit**:

```text
Tray icon added (version 4).
WM_CONTEXTMENU (1510, 1030)
Tooltip updated.
WM_CONTEXTMENU (1510, 1030)
NIM_DELETE: True
```

The sample uses generated notification flags and decodes `WM_APP + 1` with
`loword` and `hiword`. `signed_loword` and `signed_hiword` preserve negative
screen coordinates. A single `track_popup_menu_async` task lets the helper
ignore duplicate right-clicks and restore the icon even while the menu is open.

`TaskbarCreated` restores the icon, current tooltip, and version after Explorer
restarts. On exit, timeout, or Ctrl+C the sample requests deletion and the
context managers close the window before the menu. If `NIM_ADD` fails, the
sample explains that an interactive Explorer taskbar may be unavailable.

## Troubleshooting

For metadata, apartment, WinAppSDK bootstrap, architecture, wheel installation,
free-threaded CPython, or fail-closed contract issues, see the
[Troubleshooting guide](../../../docs/guides/troubleshooting.md).
