# Samples by task and prerequisites

New to dynwinrt? [Generate and run `Uri` first](../docs/guides/getting-started.md).
Choose a sample for the API you need and the tools you have installed.
Each sample includes setup and run instructions. For language-specific setup, see
[JavaScript / TypeScript](js/README.md) or [Python](python/README.md).

## Built-in Windows APIs

Use Windows 10 or 11. These examples need no Windows App SDK, Win32Metadata
or package identity.
Python examples use Windows SDK metadata. The JS examples here use Node.js
24+ and skip generation; build the local runtime with Rust and the Visual
Studio C++ build tools first.

| Try | What to look for |
| --- | --- |
| JS: [low-level](js/low-level/) | Run `uri` first, then `struct-geopoint`, `array-property-value` and `async-file`. Compare the handwritten calls with the generated `Uri` wrapper. Skip the picker for now. |
| Python: [cryptography](python/cryptography/) | Pass bytes to Windows and compare the digest with `hashlib`. |
| Python: [async-file-io](python/async-file-io/) | Write and read a temporary file with `await`. |
| Python: [text-to-speech](python/text-to-speech/) | Synthesize speech, then wait for playback events. Playback needs an audio output device. |
| Python: [async-events](python/async-events/) | A map change starts async work. Try `--fail` to see errors after cleanup. |
| Python: [device-watcher](python/device-watcher/) | Device notifications can arrive on another thread. Hand data back to the event loop. |
| Python: [ocr-image](python/ocr-image/) | Recognize text in a generated image with `Windows.Media.Ocr`. You need a matching OCR language pack, not an NPU. |

## Classic COM and flat Win32

Add `Windows.Win32.winmd` from `Microsoft.Windows.SDK.Win32Metadata`
`71.0.14-preview`. Start with a read-only query before trying resource cleanup.

| Try | JavaScript / TypeScript | Python |
| --- | --- | --- |
| Classic COM: inspect the desktop through an interface, then query WMI or create a temporary shortcut | [com](js/com/) | [com](python/com/) |
| Flat Win32: read the Registry through DLL exports, then follow an owned handle through async I/O and cleanup (64-bit process) | [win32](js/win32/) | [win32](python/win32/) |

## Custom interfaces and metadata

The [JS](js/interface-implementation/) and [Python](python/interface-implementation/)
samples use Windows SDK metadata to call **your** handler through a native
WinRT interface. No background task registration is needed.

For a component outside the SDK, try Python
[custom-winmd-codegen](python/custom-winmd-codegen/) with its `.winmd` and
references. Calling it also needs the component implementation.

## Desktop apps (Electron, WinUI 3 and Windows AI)

Check the host, runtime and hardware requirements before you start.
Windows App SDK examples use WinApp CLI to restore matching SDK inputs.

| Try | What to add |
| --- | --- |
| Electron: [windows-hello](js/windows-hello/), [electron-share-ui](js/electron-share-ui/) | Connect an Electron window to native UI with Win32Metadata. Configure Windows Hello for the first example. |
| Electron: [electron-smtc](js/electron-smtc/) | Add media controls and a debug identity. Needs Win32Metadata and Developer Mode. |
| Python: [winui-hello-world](python/winui-hello-world/) | Start with one Windows App SDK window, a button and a click handler. |
| WinUI 3: XAML ([JS](js/winui-tic-tac-toe/), [Python](python/winui-tic-tac-toe/)) or code only ([JS](js/winui-tic-tac-toe-code-only/), [Python](python/winui-tic-tac-toe-code-only/)) | Compare two ways to build the [same game](python/assets/winui-tic-tac-toe.png) on Windows 11. The Python games target x64. |
| Python: [app-notification](python/app-notification/), [app-lifecycle-single-instance](python/app-lifecycle-single-instance/) | Use Windows App SDK activation to respond to a notification or redirect a second launch. |
| JS: [ocr](js/ocr/) | Windows AI `TextRecognizer` needs Windows 11, a supported NPU, Node.js 24+, Windows App SDK 1.8 and Developer Mode. The launcher supplies package identity. |
| Electron: [electron-aion-chat](js/electron-aion-chat/) | Stream local model output on a Windows 11 **Snapdragon ARM64 Copilot+ PC** with QNN, the Aion preview framework and matching Windows App Runtimes. |
