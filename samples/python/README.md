# Python samples

Start with the [step-by-step learning guide](../../docs/guides/getting-started.md)
or browse [samples by task and prerequisites](../README.md). Use one
virtual environment per sample: several install a package named `generated`.

Install matching `dynwinrt` and `dynwinrt-codegen` builds. The PyPI CLI
defaults to Python: `dynwinrt-codegen generate --target Windows.Foundation:Uri -o .\generated`
creates an installable project. The Cargo CLI defaults to JavaScript, so add
`--lang py` when invoking that binary directly.

For the samples, use **their own targets**. Most use `.\generate.ps1`, then
`python -m pip install -e .\generated`, then `.\run.ps1` with the same
interpreter. Follow each README for exceptions. Install the project root,
not `generated\src\generated`. If sharing an environment, reinstall when
switching samples. Upgrading from preview.23 or earlier? [Regenerate and reinstall](../../docs/guides/python/generated-packages.md).

## Built-in Windows APIs

Start on Windows 10/11 with Windows SDK `Windows.winmd` (auto-detected).
No Windows App SDK, Win32Metadata or package identity is needed.

| Sample | What you learn |
| --- | --- |
| [cryptography](cryptography/) | Convert `bytes` to `IBuffer`, compute SHA-256 and compare with `hashlib`. |
| [async-file-io](async-file-io/) | Use `asyncio` to create, write, read and clean up a temporary file. |
| [text-to-speech](text-to-speech/) | Synthesize speech and handle playback events. Use an active audio output device. |
| [async-events](async-events/) | Handle same-thread notifications and wait for `TaskGroup` cleanup. Follow its direct CLI commands with CPython 3.11–3.14 and `AsyncEventScope`. |
| [device-watcher](device-watcher/) | Subscribe to device changes and hand Python data back to the event loop safely. |
| [ocr-image](ocr-image/) | Decode a generated PNG and recognize text with `Windows.Media.Ocr`. Install an OCR language matching your profile; no Windows AI hardware is needed. |

## Classic COM and flat Win32

Add `Windows.Win32.winmd` from `Microsoft.Windows.SDK.Win32Metadata`
`71.0.14-preview`. No Windows App SDK is needed.

| Sample | What you learn |
| --- | --- |
| [com](com/) | Inspect the UI Automation desktop, query WMI and round-trip a temporary Shell shortcut. The checkout setup uses PowerShell 7 and Rust; the query needs WMI access. |
| [win32](win32/) | Combine DLL exports and Classic COM in one wheel. Explore Registry handles, structs, DPAPI, pipes, known folders, overlapped I/O and tray events. Use 64-bit CPython; `memoryview` on structs needs Python 3.12+. |

## Custom interfaces and metadata

| Sample | What you learn |
| --- | --- |
| [interface-implementation](interface-implementation/) | Use matching checkout builds and Windows SDK metadata to implement three WinRT interfaces on one object. Call `IBackgroundTask` without registering a system task. |
| [custom-winmd-codegen](custom-winmd-codegen/) | Supply external metadata and references, then import and inspect the generated types. Activation also needs the implementing component. |

## Desktop apps (Electron, WinUI 3 and Windows AI)

The Python samples here use Windows App SDK. For Electron and Windows AI,
see the [JavaScript desktop apps](../js/README.md#desktop-apps-electron-winui-3-and-windows-ai).

Run `winapp restore` with WinApp CLI 0.6.2+ in the selected sample directory.
The checked-in `winapp.yaml` pins SDK inputs; `generate.ps1` uses the restored
metadata. Use the matching Windows App Runtime and bootstrap DLL.

| Sample | What you learn |
| --- | --- |
| [winui-hello-world](winui-hello-world/) | Start a UI thread, load XAML, handle a click and release projected objects before leaving the apartment. |
| [winui-tic-tac-toe](winui-tic-tac-toe/) | Add a Python-defined control, native layout overrides and Fluent resources. Both games target Windows 11 x64 and CPython 3.11–3.14. |
| [winui-tic-tac-toe-code-only](winui-tic-tac-toe-code-only/) | Compare programmatic controls with the XAML version. |
| [app-notification](app-notification/) | Register, display and handle a notification, then clean up. |
| [app-lifecycle-single-instance](app-lifecycle-single-instance/) | Redirect activation from a second process to the first. |

The [assets directory](assets/) contains the WinUI screenshot, not a runnable sample.
For metadata, apartment, bootstrap or wheel errors, see
[troubleshooting](../../docs/guides/troubleshooting.md).
