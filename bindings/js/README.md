# @microsoft/dynwinrt

Call Windows APIs from Node.js or Electron without building a native addon.
Generate JavaScript and TypeScript declarations from Windows metadata once,
then import the APIs you need like any other module.

- **WinRT:** Use typed classes, events, collections and awaitable operations.
- **Classic COM:** Work with supported interfaces and Automation objects.
- **Flat Win32:** Call supported DLL exports with managed handles and buffers.

## Requirements and installation

Use Windows 10 or 11 on x64 or ARM64 with Node.js 18 or later.
For the example, install the Windows SDK so the generator can find
`Windows.winmd`. You don't need the Windows App SDK or Visual Studio.

Run these commands in PowerShell in your project directory:

```powershell
npm install @microsoft/dynwinrt
npm install -D @microsoft/dynwinrt-codegen
```

Keep the runtime in your app's dependencies. The
[generator](https://www.npmjs.com/package/@microsoft/dynwinrt-codegen)
is a development tool; you don't need to ship it with your app.
Use matching runtime and generator versions. The npm generator defaults
to JavaScript with TypeScript declarations.

## Quick start

Generate a wrapper for the built-in `Windows.Foundation.Uri` class:

```powershell
npx dynwinrt-codegen generate --target Windows.Foundation:Uri -o .\generated
```

Use a dedicated output directory. The generator manages its contents,
including the dependencies of the types you select. To add more types,
repeat `--target` in the same command.

Save this as `example.cjs` beside `generated`:

```js
const { Uri } = require('./generated');

const uri = new Uri('https://example.com/path?q=1');
console.log(uri.host);
console.log(uri.combineUri('next').absoluteUri);
```

Run it:

```powershell
node .\example.cjs
```

```text
example.com
https://example.com/next
```

The `.js` files run directly. TypeScript and editors use the accompanying
`.d.ts` files for type checking and completion. Import generated classes
from `./generated`, not from `@microsoft/dynwinrt`.

Ordinary WinRT calls need no explicit initialization: the runtime uses an implicit
multithreaded apartment (MTA) on first use, and garbage collection releases wrappers.
Close `IClosable` resources such as streams explicitly.
For deterministic batch cleanup, STA/WinUI threads or Node.js Workers, see
[Apartments and cleanup](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/node/runtime-reference.md#apartments-and-cleanup).

### Classic COM and flat Win32

For these APIs, supply `Windows.Win32.winmd` from
`Microsoft.Windows.SDK.Win32Metadata` with `--winmd`. Select an interface
for Classic COM or a namespace's `Apis` container for flat Win32. Safe
wrappers require known native signatures, ownership and cleanup rules.

- [Classic COM examples](https://github.com/microsoft/dynwinrt/blob/main/samples/js/com/README.md):
  query WMI or create a Shell shortcut.
- [Flat Win32 examples](https://github.com/microsoft/dynwinrt/blob/main/samples/js/win32/README.md):
  work with the registry, files and desktop windows.

## Runtime entry points

| Import | Use it for |
| --- | --- |
| `./generated` | Your generated WinRT classes, enums and lifetime helpers |
| `@microsoft/dynwinrt` | WinRT initialization, low-level calls and diagnostics |
| `@microsoft/dynwinrt/com` | Classic COM apartments, Automation and managed objects |
| `@microsoft/dynwinrt/win32` | Flat Win32 resources and subsystem initialization |

Generated Classic COM and Win32 modules live under `com/` and `win32/`
in the output directory. Their low-level ABI and unsafe APIs are separate
from the application-facing entry points.

### Common tasks

| Task | API | Import from |
| --- | --- | --- |
| Enter an explicit WinRT apartment | `enterRoApartment(mode)` | `@microsoft/dynwinrt` |
| Release a group of projected values | `withProjectedLifetimeScope(fn)` | `./generated` |
| Release an individual wrapper | `releaseProjected(value)` | `./generated` |
| Inspect a failure across all three APIs | `inspectError(error)` | `@microsoft/dynwinrt` |
| Snapshot live resource counts | `getRuntimeDiagnostics()` | `@microsoft/dynwinrt` |
| Initialize the Windows App SDK | `initWinappsdk(major, minor, dllPath)` | `@microsoft/dynwinrt` |

Runtime snapshots were added after `0.1.0-preview.27`. The
[runtime reference](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/node/runtime-reference.md)
describes the current source, which may be newer than your installed version.

## Documentation

| Guide | Topics |
| --- | --- |
| [Node.js runtime reference](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/node/runtime-reference.md) | Values, lifetimes, async, callbacks, WinUI, Electron and Node SEA |
| [Code generator](https://github.com/microsoft/dynwinrt/blob/main/tools/dynwinrt-codegen/README.md) | Metadata inputs, CLI options and generated output |
| [Bundled agent skill](https://github.com/microsoft/dynwinrt/blob/main/docs/agent-context/skills/dynwinrt/SKILL.md) | Resolve `/skill` and `/llms.txt` with `require.resolve`, or run `dynwinrt-codegen skill print` |
| [Classic COM usage](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/classic-com-usage.md) | Activation, interfaces and ownership |
| [Flat Win32 usage](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/flat-win32-usage.md) | Workflow matrix, generated APIs and handle cleanup |
| [Flat Win32 architecture](https://github.com/microsoft/dynwinrt/blob/main/docs/architecture/flat-win32-contracts.md) | Supported DLL exports and resource contracts |
| [Troubleshooting](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/troubleshooting.md) | Metadata, apartments, Bootstrap and packaging errors |
| [Samples](https://github.com/microsoft/dynwinrt/blob/main/samples/js/README.md) | Runnable Node.js and Electron projects |
| [Changelog](https://github.com/microsoft/dynwinrt/blob/main/eng/release/RELEASE_NOTES.md) | Release notes and upgrade instructions |

## Platform support

The package ships prebuilt Windows x64 and ARM64 binaries. Match the binary
to your Node.js or Electron process architecture. Individual APIs may need
a newer Windows version, package identity, hardware or additional components.
WinUI hosting, Classic COM and flat Win32 support are experimental.

## License

[MIT](https://github.com/microsoft/dynwinrt/blob/main/LICENSE)
