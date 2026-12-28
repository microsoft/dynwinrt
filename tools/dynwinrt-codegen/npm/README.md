# @microsoft/dynwinrt-codegen

**Generate JavaScript bindings and TypeScript declarations for WinRT,
Classic COM and flat Win32 from Windows metadata (`.winmd`).**

Generate the bindings once, then import them in a Node.js or Electron app.
The [`@microsoft/dynwinrt`](https://www.npmjs.com/package/@microsoft/dynwinrt)
runtime calls Windows APIs dynamically. You get editor completion and type
checking without compiling a native addon for each API.

The npm CLI defaults to `js` and targets JavaScript and TypeScript only.
For Python, use [dynwinrt-codegen on PyPI](https://pypi.org/project/dynwinrt-codegen/).

## Install and generate

Use Windows 10 or 11 on x64 or ARM64 with Node.js 18 or later. Install the
Windows SDK so the generator can find `Windows.winmd` for this example.
Run these commands in PowerShell from your project directory:

```powershell
npm install @microsoft/dynwinrt
npm install -D @microsoft/dynwinrt-codegen
npx dynwinrt-codegen generate --target Windows.Foundation:Uri -o .\generated
```

Save this as `example.cjs` beside `generated`:

```js
const { Uri } = require('./generated');

const uri = new Uri('https://example.com/path');
console.log(uri.host);
```

Run `node .\example.cjs` to print `example.com`. The `.js` modules run
directly; TypeScript uses the accompanying `.d.ts` declarations.
Ship the generated modules and runtime with your app, not the generator.

## CLI usage

Find a type with `search`, then use its exact metadata name with `inspect`:

```powershell
npx dynwinrt-codegen search Uri --namespace Windows.Foundation
npx dynwinrt-codegen inspect Windows.Foundation.Uri
```

Repeat `--target` to mix individual types and whole namespaces. Generate
the complete selection together in a dedicated directory: subsequent runs
can replace or remove generated files.

```powershell
npx dynwinrt-codegen generate `
  --target Windows.Foundation:Uri,PropertyValue `
  --target Windows.Data.Json -o .\bindings
```

To reuse the same selection, save it as `targets.json`:

```json
{
  "version": 1,
  "namespaces": ["Windows.Data.Json"],
  "classes": ["Windows.Foundation.Uri", "Windows.Foundation.PropertyValue"]
}
```

```powershell
npx dynwinrt-codegen generate --spec .\targets.json --output .\bindings
```

### Flags

| Flag | Description |
|---|---|
| `--target SPEC` | Repeat `Namespace` or `Namespace:Class1,Class2` to generate a batch. |
| `--spec FILE` | Read a version 1 JSON selection and optional generation settings. |
| `--namespace NS` | Select whole namespaces. Repeat or separate names with commas. |
| `--class-name NAME[,NAME...]` | Select types or `Apis` containers by full name. Use at most one `--namespace`, required for short names. |
| `--winmd PATH` | Repeat for multiple metadata inputs. The generator also discovers sibling `.winmd` files. |
| `--folder DIR` | Load the `.winmd` files directly inside a directory. |
| `--ref PATH` | Repeat for additional metadata used only to resolve dependencies. |
| `-o DIR`, `--output DIR` | Set the generated directory (default `.\generated`). |
| `--dry-run` | Validate the request without publishing output. |
| `--version`, `-V` | Run `npx dynwinrt-codegen -V` without a subcommand to print the installed version. |

Choose one selection style: `--target`, `--spec`, or the
`--namespace` / `--class-name` flags. Run `npx dynwinrt-codegen generate --help`
for all generation options.

## What gets generated

WinRT bindings include the selected types and their dependencies. Import
them from the generated directory, not from `@microsoft/dynwinrt`.

- Classes expose constructors, factory methods and camelCase members.
- Async operations support `await`, with progress callbacks where available.
- Collections, structs, enums, delegates and events have typed helpers.

### Classic COM and flat Win32

For these experimental bindings, set `DYNWINRT_WIN32_WINMD` to the full
path of `Windows.Win32.winmd` from `Microsoft.Windows.SDK.Win32Metadata`.
Select an interface for Classic COM or a namespace's `Apis` container for
DLL exports. For example, generate registry functions:

```powershell
npx dynwinrt-codegen generate `
  --winmd $env:DYNWINRT_WIN32_WINMD `
  --class-name Windows.Win32.System.Registry.Apis `
  -o .\registry
```

- [Classic COM](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/classic-com-usage.md)
  wrappers live under `com/` and use `@microsoft/dynwinrt/com`.
- [Flat Win32](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/flat-win32-usage.md)
  modules live under `win32/` and use `@microsoft/dynwinrt/win32`.

Safe wrappers require validated native signatures, ownership and cleanup
rules. Check the generator diagnostics for unsupported APIs.

## Platform

The package ships Windows x64 and ARM64 binaries. Individual APIs may need
a newer Windows version, package identity or additional components. WinUI
hosting requires an STA UI thread and Windows App SDK initialization.

## Links

- [`@microsoft/dynwinrt` runtime on npm](https://www.npmjs.com/package/@microsoft/dynwinrt)
- [Generator CLI reference](https://github.com/microsoft/dynwinrt/blob/main/tools/dynwinrt-codegen/README.md)
- [Node.js runtime reference](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/node/runtime-reference.md)
- [JavaScript samples](https://github.com/microsoft/dynwinrt/blob/main/samples/js/README.md)
- [Project overview](https://github.com/microsoft/dynwinrt/blob/main/README.md)

## License

[MIT](https://github.com/microsoft/dynwinrt/blob/main/LICENSE)
