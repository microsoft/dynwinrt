# Flat Win32 JavaScript samples

These examples use generated JavaScript bindings to call real Windows DLL
exports. `generate.ps1` reads `Windows.Win32.winmd` and emits `.js` modules and
`.d.ts` declarations; the examples load those modules through the locally built
`@microsoft/dynwinrt/win32` runtime. No TypeScript compilation or handwritten
native call signatures are required.

See the [Flat Win32 usage guide](../../../docs/guides/windows/flat-win32-usage.md) for the workflow matrix and cleanup rules.

| Sample | Windows APIs | Demonstrates |
| --- | --- | --- |
| [system-info.mjs](system-info.mjs) | `GetTickCount64`, `GetSystemTime` | A `bigint` return and the typed `SYSTEMTIME` POD wrapper (`wYear`, `wMonth`, `wDay`, ...). |
| [registry-product-name.mjs](registry-product-name.mjs) | `RegOpenKeyExW`, `RegQueryValueExW`, `RegCloseKey` | Generated `Apis` constants (`HKEY_LOCAL_MACHINE`, `REG_SAM_FLAGS.KEY_READ`, `WIN32_ERROR.ERROR_SUCCESS`), size probing, UTF-16 buffer decoding, and deterministic `HKEY` cleanup. |
| [overlapped-file.mjs](overlapped-file.mjs) | `CreateFileW`, `ReadFile`, `WriteFile`, `CloseHandle` | Generated file enums, IOCP-backed Promises, file offsets, retained buffers, and an `AbortSignal`. |
| [desktop-scenarios.mjs](desktop-scenarios.mjs) | `CryptProtectData`, `CryptUnprotectData`, `CreatePipe`, `SetHandleInformation`, `CreateProcessW`, `PeekNamedPipe`, `SHGetKnownFolderPath` | DPAPI round-trip (`CRYPT_INTEGER_BLOB` builder + owned-bytes extraction), piped child process stdout redirection (`SetHandleInformation` non-inheritable parent ends + `STARTUPINFOW` `stdInput`/`stdOutput`/`stdError` handle leases), and `FreeWith`-owned known folder paths (`CoTaskMemFree`). |
| [tray-icon.mjs](tray-icon.mjs) | `Shell_NotifyIconW`, `LoadIconW`, `CopyIcon`, `CreatePopupMenu` | Stock or private icons, version 4 callbacks, balloon notifications, a right-click menu, and Explorer restart recovery. |

None of the samples requires administrator privileges, network access at
runtime, package identity, or WinAppSDK initialization. Application code uses
the generated safe wrappers, not the manual unsafe Win32 entrypoint.

## Prerequisites

- Windows 10 or later with a 64-bit Node.js 18+ process (x64 or ARM64).
  The tray sample uses `util.parseArgs` (Node.js 18.3+).
  Flat Win32 invocation is not supported in a 32-bit process.
- Rust with the Windows MSVC build tools/SDK, PowerShell, and NuGet.
- `Microsoft.Windows.SDK.Win32Metadata` version `71.0.14-preview`, containing
  `Windows.Win32.winmd`.

The sample package references `bindings\js` in this checkout rather than a
published npm runtime. Dependency installation may require network access.

From the repository root, build the runtime and code generator:

```powershell
Push-Location bindings\js
npm install
npm run build
Pop-Location

cargo build -p dynwinrt-codegen --release
```

Restore the same metadata package used by CI if it is not already installed:

```powershell
$metadataRoot = Join-Path $env:TEMP "dynwinrt-win32metadata"
nuget install Microsoft.Windows.SDK.Win32Metadata `
  -Version 71.0.14-preview `
  -OutputDirectory $metadataRoot `
  -DirectDownload `
  -NonInteractive
$winmd = Get-ChildItem $metadataRoot -Filter Windows.Win32.winmd -File -Recurse |
  Select-Object -First 1
```

Generate the bindings and install the locally built runtime:

```powershell
Push-Location samples\js\win32
npm install
.\generate.ps1 `
  -Win32Winmd $winmd.FullName `
  -Codegen ..\..\..\target\release\dynwinrt-codegen.exe
```

Run any sample:

```powershell
npm run system-info
npm run registry
npm run overlapped-file
npm run desktop-scenarios
npm run tray-icon -- --seconds 10
Pop-Location
```

Generated files and `node_modules` are local artifacts and are not tracked.

## Generated modules

The nine namespaces are kept in separate directories:

```text
generated\
  package.json
  win32\
    windows\win32\foundation\
    windows\win32\security\cryptography\
    windows\win32\storage\file-system\
    windows\win32\system\pipes\
    windows\win32\system\registry\
    windows\win32\system\system-information\
    windows\win32\system\threading\
    windows\win32\ui\shell\
    windows\win32\ui\windows-and-messaging\
```

Each namespace contains `Apis.js`, `Apis.d.ts`, namespace indexes, and any
required enum modules. The samples import `index.mjs`; unsuffixed names such
as `regOpenKeyEx` and `regQueryValueEx` are aliases of the Unicode `W` APIs.
`generate.ps1` replaces this sample's entire `generated` directory, so do not
put handwritten files there.

## Expected behavior

### System information

`npm run system-info` prints the system uptime in milliseconds and the current
UTC time. `createSYSTEMTIME()` allocates the native structure; `getSystemTime()`
fills it, and the sample reads the typed POD fields (`wYear`, `wMonth`, `wDay`,
`wHour`, `wMinute`, `wSecond`, `wMilliseconds`) directly without manual byte
offsets.

Illustrative output; values change on every run:

```text
Windows uptime: 123456789 ms
System UTC time: 2026-09-11T10:00:00.000Z
```

### Registry product name

`npm run registry` opens
`HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows NT\CurrentVersion` using the
generated `HKEY_LOCAL_MACHINE`, `REG_SAM_FLAGS.KEY_READ`, and
`WIN32_ERROR.ERROR_SUCCESS` constants and reads `ProductName`. It first passes
`null` to obtain the required byte count, allocates a `Buffer`, then decodes the
filled UTF-16LE data. The managed key is closed deterministically in `finally`
for Node.js 18+ compatibility (`DynWin32Resource` also implements
`[Symbol.dispose]()` for `using` in TypeScript and Node.js 24+); no registry
values are changed.

Example output:

```text
Windows 10 Enterprise
```

The exact string depends on the machine's registry value and may still say
Windows 10 on a Windows 11 installation.

### Asynchronous file round trip

`npm run overlapped-file` creates a uniquely named file in the system temporary
directory with `FILE_FLAGS_AND_ATTRIBUTES.FILE_FLAG_OVERLAPPED`. It writes and
reads the same bytes at offset `0n`, checks the transferred byte counts and
payload, then closes the handle and removes the file in `finally`.

```text
Hello from OVERLAPPED Win32 I/O
```

The sample passes an `AbortSignal` but does not deliberately abort the
operation. The generated helpers support cancellation through
`AbortController.abort()`; cancellation and detached-buffer behavior are
covered separately by the Win32 E2E runners.

### Desktop scenarios (DPAPI, piped child stdout, and known folders)

`npm run desktop-scenarios` runs three stock-Windows workflows in sequence:

1. **DPAPI round-trip:** encrypts and decrypts a secret payload with optional
   entropy via `cryptProtectData` / `cryptUnprotectData`, using
   `createCryptIntegerBlob` and one-shot `takeCryptIntegerBlobData` (which frees
   the native `LocalFree` buffer after copying bytes).
2. **Piped child process stdout:** creates inheritable stdin/stdout anonymous
   pipes with `createPipe`, marks the parent's ends non-inheritable with
   `setHandleInformation` (`HANDLE_FLAGS.HANDLE_FLAG_INHERIT`, `0`) and closes
   stdin's write end for clean EOF, borrows all three stdio handles into
   `STARTUPINFOW` (`createStartupInfoW`), runs
   `cmd.exe /d /c echo dynwinrt-win32-js` via `createProcessW`, captures stdout
   with `peekNamedPipe`, and closes process, thread, and pipe handles in
   `finally`.
3. **`FreeWith` known folders:** queries `SHGetKnownFolderPath` for
   `FOLDERID_Profile` and `FOLDERID_Desktop`; the generated wrapper immediately
   decodes the returned `PWSTR*` and frees it with `CoTaskMemFree`.

Illustrative output:

```text
DPAPI round-trip: protected 228 bytes, recovered "dynwinrt-win32-js-dpapi-secret"
Piped child stdout: dynwinrt-win32-js
Known folder (Profile): C:\Users\example
Known folder (Desktop): C:\Users\example\Desktop
```

### Tray icon

Start with [tray-icon.mjs](tray-icon.mjs). The sample-local
[TrayIcon helper](tray-icon-helper.mjs) owns the Win32 resources. The caller
chooses the actions and how long to run:

```js
import { TrayIcon } from "./tray-icon-helper.mjs";

const tray = new TrayIcon({
  tooltip: "dynwinrt JavaScript tray sample",
  onClick: () => console.log("Tray icon clicked."),
  menu: [
    { label: "Update tooltip", onClick: () => tray.setTooltip(`Updated at ${new Date().toISOString()}`) },
    { label: "Exit", onClick: () => tray.close() },
  ],
});

const timer = setTimeout(() => tray.close(), 30_000);
try {
  await tray.show();
} finally {
  clearTimeout(timer);
}
```

`show()` waits until the tray closes and cleanup finishes. The message window
alone does not keep Node running, so a standalone script needs a timer or
another active event source. `onClick` handles selection by mouse or keyboard,
not the accompanying button-up event.

`npm run tray-icon` shows an information icon for 10 seconds by default.
Look in the notification area overflow if it is hidden. Right-click and choose
**Update tooltip**, then hover to see the new timestamp. Choose **Exit** to
stop early. Windows notification settings can suppress the balloon.
Use `npm run tray-icon -- --seconds 0` to add and remove the icon without waiting.

To load your own `.ico` with `loadIconFromFile` instead of copying the stock
icon, pass `--icon` with an existing file:

```powershell
npm run tray-icon -- --icon "C:\Icons\app.ico" --seconds 30
```

Example output after choosing **Update tooltip** and then **Exit**:

```text
Tray icon added (version 4).
WM_CONTEXTMENU (1510, 1030)
Tooltip updated.
WM_CONTEXTMENU (1510, 1030)
NIM_DELETE: true
```

The sample uses generated notification flags and decodes `WM_APP + 1` with
`loword` and `hiword`. `signedLoword` and `signedHiword` preserve negative
screen coordinates. `win.trackPopupMenu` runs on the window's thread and
returns a Promise, so the synchronous callback does not block Node.

`TaskbarCreated` restores the icon, current tooltip, and version after Explorer
restarts. On exit, timeout, or Ctrl+C the sample requests deletion and closes
the window to dismiss any open menu before destroying it. If `NIM_ADD` fails,
the sample explains that an interactive Explorer taskbar may be unavailable.

## Common setup issues

- Missing `generated` modules: run `generate.ps1` before an npm sample command.
- Missing native addon or `win32` entrypoint: build `bindings\js` and run
  `npm install` in this sample directory, using a matching Node.js architecture.
- Metadata mismatch: use the pinned Win32Metadata version above rather than
  substituting the WinRT `Windows.winmd` file.
- For additional metadata, apartment, architecture, manifest, or contract
  diagnostics, see the [Troubleshooting guide](../../../docs/guides/troubleshooting.md).
