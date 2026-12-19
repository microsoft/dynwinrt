# JavaScript samples

The application samples below use generated bindings and the
`@microsoft/dynwinrt` runtime.

| Sample                                                        | Demonstrates                                                 |
| ------------------------------------------------------------- | ------------------------------------------------------------ |
| [`winui-tic-tac-toe`](winui-tic-tac-toe/)                     | WinUI 3 XAML loading, auto-projected controls, events, and Mica |
| [`winui-tic-tac-toe-code-only`](winui-tic-tac-toe-code-only/) | Programmatic WinUI 3 controls, collections, events, and Mica |
| [`windows-hello`](windows-hello/)                             | Electron, Windows Hello, and HWND-bound Classic COM interop  |
| [`electron-share-ui`](electron-share-ui/)                     | Electron Share UI with WinRT and Classic COM                 |
| [`electron-smtc`](electron-smtc/)                             | Electron system media controls and GSMTC loopback            |
| [`electron-aion-chat`](electron-aion-chat/) | Local Aion streaming chat in Electron; requires Snapdragon ARM64, QNN, and the Aion preview framework |
| [`interface-implementation`](interface-implementation/) | Standalone JavaScript-backed WinRT interfaces, native IBackgroundTask calls, and multi-interface lifetime |
| [`com`](com/) | Classic COM: UI Automation desktop inspector, WMI system information and a temporary Shell shortcut with a property store |
| [`win32`](win32/) | Generated Win32 DLL exports, `Apis` constants, typed `SYSTEMTIME` POD fields, Registry cleanup, DPAPI, piped child process stdout, `FreeWith` known folder paths, IOCP async file I/O, and tray icon events |
| [`ocr`](ocr/) | Windows AI TextRecognizer OCR, generated bindings, interactive picker or `--image`, and private WinApp CLI identity |

For metadata, apartment, WinAppSDK bootstrap, architecture, or contract errors,
see the [Troubleshooting guide](../../docs/guides/troubleshooting.md).

The WinUI and OCR samples use WinApp CLI to restore matching Windows App SDK
metadata, runtime packages, bootstrap binaries, and generated npm bindings.
Their `winapp.yaml` and `winapp.jsBindings` configuration is already checked in,
so run `npm run restore` rather than initializing a sample again.
Run `prepare-local.ps1` first to build the repository's JavaScript runtime and
codegen executable used by the samples.

## Low-level runtime examples

Direct runtime API demonstrations are grouped under
[`low-level`](low-level/), separately from the generated-binding application
samples and automated tests. Start with its Uri, asynchronous file, Geopoint
struct, and PropertyValue array examples; these need no GUI or package identity.
The interactive `low-level/picker.ts` additionally requires Windows App SDK 1.8;
its setup and separate native-free contract check are documented alongside it.
