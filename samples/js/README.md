# JavaScript and TypeScript samples

Start with the [step-by-step learning guide](../../docs/guides/getting-started.md)
for a generated `Uri` binding using prebuilt npm packages. These repository
samples build the local runtime with Rust and Visual Studio C++ build tools.
Follow each sample's README for commands and Node.js version requirements.
See [progressive samples](../README.md) to compare with Python.

## Level 1: Start here on stock Windows

Open [low-level](low-level/) on Windows 10/11 with Node.js 24+ (x64 or ARM64).
These TypeScript examples call the runtime directly, without codegen. After
setup, run them in this order:

| Command | What you learn |
| --- | --- |
| `npm run uri` | Read a URI property without making a network request. |
| `npm run struct-geopoint` | Pass fixed coordinates as a struct, without accessing GPS. |
| `npm run array-property-value` | Box and read an array of integers. |
| `npm run async-file` | Await a native operation on a temporary file. |

Only the [interactive picker](low-level/README.md#file-picker) needs the
Windows App SDK 1.8 runtime and matching bootstrap DLL.

## Level 2: Async and Windows AI OCR

For async calls without extra hardware, try the [in-memory stream exercise](../../docs/guides/getting-started.md#step-2-async-operations-progress-and-cancellation).
The [ocr](ocr/) sample uses Windows AI `TextRecognizer` with a picker or
`--image`. It needs Windows 11, a supported NPU, Node.js 24+, the Windows App
SDK 1.8 runtime and Developer Mode. The launcher sets up private package
identity. Use `..\prepare-local.ps1`, `npm install`, then `npm run restore`
from the sample directory before `npm start`.

## Level 3: Classic COM and flat Win32

Both use `Windows.Win32.winmd` from `Microsoft.Windows.SDK.Win32Metadata`
`71.0.14-preview`, not the Windows SDK's `Windows.winmd`.

| Sample | What you learn | Requirements |
| --- | --- | --- |
| [com](com/) | Inspect the UI Automation desktop, query WMI and round-trip a temporary Shell shortcut with a property store. | Node.js 24+ for `using` and `DisposableStack`, PowerShell 7; WMI service access for the query. |
| [win32](win32/) | Call DLL exports, read `SYSTEMTIME` fields and constants, then try Registry cleanup, DPAPI, pipes, known folders, async file I/O and tray events. | 64-bit Node.js 18+ (18.3+ for the tray), PowerShell and NuGet. |

## Level 4: Implement WinRT interfaces

[interface-implementation](interface-implementation/) uses the Windows SDK
and matching local builds. Implement `IBackgroundTask`, `IStringable` and
`IClosable` on one object, then invoke your JavaScript through a native
interface. No background task registration or package identity is needed.

## Level 5: Electron and WinUI 3 desktop apps

| Sample | What you learn | Additional setup |
| --- | --- | --- |
| [windows-hello](windows-hello/) | Bind a verification dialog to an Electron window. | Windows SDK, Win32Metadata and Windows Hello configured for the user. |
| [electron-share-ui](electron-share-ui/) | Connect Share UI to an Electron window and release event subscriptions on close. | Windows SDK and Win32Metadata. |
| [electron-smtc](electron-smtc/) | Publish a media session and control it from the same Electron app. | Windows 10 version 2004+, Node.js 22.12+, Windows SDK, Win32Metadata and Developer Mode for debug identity. |
| [winui-tic-tac-toe](winui-tic-tac-toe/) | Load XAML, handle events on projected controls and use Mica. | Windows 11, Node.js 20+ and WinApp CLI 0.6.2+. |
| [winui-tic-tac-toe-code-only](winui-tic-tac-toe-code-only/) | Build the same controls and collections without XAML. | Same as the XAML game. |
| [electron-aion-chat](electron-aion-chat/) | Stream local Aion responses in Electron. | Windows 11 SDK, Snapdragon ARM64 Copilot+ PC, QNN, Aion preview framework, Windows App Runtimes 1.8 and 2, Developer Mode and Node.js 22.12+. |

The WinUI games and OCR sample already include their WinApp CLI configuration.
Use the checked-in restore scripts rather than initializing a new project.
For metadata, apartment, bootstrap or architecture errors, see
[troubleshooting](../../docs/guides/troubleshooting.md).
