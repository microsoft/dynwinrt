# dynwinrt

**Typed WinRT, Classic COM and flat Win32 bindings for JavaScript, TypeScript and Python.**

[![@microsoft/dynwinrt](https://img.shields.io/npm/v/@microsoft/dynwinrt.svg?label=%40microsoft%2Fdynwinrt)](https://www.npmjs.com/package/@microsoft/dynwinrt)
[![@microsoft/dynwinrt-codegen](https://img.shields.io/npm/v/@microsoft/dynwinrt-codegen.svg?label=%40microsoft%2Fdynwinrt-codegen)](https://www.npmjs.com/package/@microsoft/dynwinrt-codegen)
[![dynwinrt on PyPI](https://img.shields.io/pypi/v/dynwinrt.svg?label=PyPI%20dynwinrt)](https://pypi.org/project/dynwinrt/)
[![dynwinrt-codegen on PyPI](https://img.shields.io/pypi/v/dynwinrt-codegen.svg?label=PyPI%20dynwinrt-codegen)](https://pypi.org/project/dynwinrt-codegen/)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Call Windows Runtime (WinRT) APIs, Classic COM interfaces and flat Win32 DLL
exports from Node.js, Electron or Python. `dynwinrt-codegen` reads `.winmd`
metadata ahead of time and generates typed wrappers. The prebuilt `dynwinrt`
runtime invokes native methods dynamically, so you don't need to compile a
native extension for each API.

## Features

WinRT bindings include constructors, properties, collections, structs, enums,
delegates, and events. JavaScript gets camelCase APIs, TypeScript declarations,
and Promise-based async operations; Python gets snake_case APIs, type stubs,
and asyncio-compatible operations. Both support async progress and cancellation.

| API surface | Languages | Scope |
| --- | --- | --- |
| **WinRT (preview)** | JS/TS, Python | Typed bindings for Windows SDK, Windows App SDK, and custom WinRT APIs. |
| **Classic COM (experimental)** | JS/TS, Python | A validated subset of interfaces from `Windows.Win32.winmd`, through `@microsoft/dynwinrt/com` and `dynwinrt.com`. |
| **Flat Win32 APIs (experimental)** | JS/TS, Python | Contract-driven native DLL exports and associated types from `Windows.Win32.winmd`, through `@microsoft/dynwinrt/win32` and `dynwinrt.win32`. |

WinUI 3 application and window hosting is **experimental** and requires
application-managed UI threads and lifecycle.

You can also implement supported WinRT interfaces in
JavaScript or Python and pass them to native consumers.

COM and Win32 are not complete projections of every Windows API: safe generation
requires validated ABI, layout, and ownership contracts. Win32 support is intended
for evaluation and prototyping, with no backward-compatibility guarantee yet.
See the [COM support guide](docs/architecture/classic-com-support.md) and
[Win32 support guide](docs/architecture/flat-win32-contracts.md) for current
coverage and limitations.

## Getting started

Follow the **[Step-by-step learning guide](docs/guides/getting-started.md)**
from your first call to a desktop app, or browse
**[samples by task and prerequisites](samples/README.md)**.
For a quick start, choose one language below.

### Requirements

- **Windows 10 or 11, x64 or ARM64.** Available APIs depend on your Windows version.
- **Node.js 18+** for JavaScript/TypeScript, or **CPython 3.11+** (standard builds) or **3.14t/3.15t** (free-threaded) for Python.
- **Windows SDK metadata** for the examples below. Codegen auto-detects an
  installed Windows SDK; use `--winmd` to supply metadata explicitly.

The examples use a built-in Windows API and do not require Windows App SDK,
package identity, or an AI model. Additional runtime packages, permissions, or
hardware may be needed for other APIs.

Run the commands below in PowerShell from your project directory. Keep generated
output in its own directory: codegen manages that directory's contents.
These commands use the current CLI. With npm preview.27 or PyPI rc27, see
the [older CLI instructions](docs/guides/getting-started.md#older-cli-versions).

### JavaScript / TypeScript

Install the runtime and generator, then generate a binding for
`Windows.Foundation.Uri`:

```powershell
npm install @microsoft/dynwinrt
npm install -D @microsoft/dynwinrt-codegen

npx dynwinrt-codegen generate --target Windows.Foundation:Uri -o .\generated
```

Save this as `example.cjs`:

```js
const { Uri } = require('./generated');

const uri = new Uri('https://example.com/path?q=1');
console.log(uri.host); // "example.com"
```

```powershell
node .\example.cjs
```

Ordinary WinRT calls lazily initialize an implicit multithreaded apartment
(MTA), and ordinary wrappers are released automatically when garbage-collected.
Call `.close()` or use `using` for `IClosable` resources such as streams.
For deterministic teardown, use `withProjectedLifetimeScope()` or
`releaseProjected()` from `./generated`. For WinUI 3, enter an STA on the
UI thread and [dispose it after cleanup](docs/guides/node/runtime-reference.md#apartments-and-cleanup).

The generated `.js` files run directly; accompanying `.d.ts` files provide
IntelliSense and TypeScript type checking.

### Python

Install the PyPI generator in your Python environment. It defaults to Python.
Installing the generated package pulls in a compatible `dynwinrt` runtime:

```powershell
python -m pip install --pre dynwinrt-codegen

dynwinrt-codegen generate --target Windows.Foundation:Uri -o .\generated_uri

python -m pip install .\generated_uri
```

Save this as `example.py`:

```python
from generated_uri.windows.foundation import Uri

uri = Uri("https://example.com/path?q=1")
print(uri.host)  # "example.com"
```

```powershell
python .\example.py
```

Ordinary WinRT calls lazily initialize an implicit multithreaded apartment
(MTA), and CPython reference counting releases ordinary wrappers automatically
(use `with` for `IClosable` resources such as streams). Use
`projected_lifetime_scope()` for deterministic wrapper cleanup. For WinUI 3,
place the scope inside `RoApartment(RO_INIT_SINGLETHREADED)` on the UI thread.

## Examples

Browse **[samples by task and prerequisites](samples/README.md)** or jump
to a specific example:

| Build something with | Example |
| --- | --- |
| Stock Windows APIs | [Node.js Uri, structs and async calls](samples/js/low-level/README.md), [Python file I/O](samples/python/async-file-io/README.md) |
| Built-in OCR | [Windows OCR in Python](samples/python/ocr-image/README.md) with an installed OCR language |
| Classic COM | [JavaScript](samples/js/com/README.md) and [Python](samples/python/com/README.md): inspect the desktop, query WMI and round-trip a Shell shortcut |
| Flat Win32 APIs (experimental) | [JavaScript Win32 desktop workflows](samples/js/win32/README.md), [Python Win32 + Classic COM desktop sample](samples/python/win32/README.md) |
| WinRT and Classic COM interop | [Windows Hello in Electron](samples/js/windows-hello/README.md) |
| WinUI 3 controls and events (experimental) | [JavaScript Tic-Tac-Toe](samples/js/winui-tic-tac-toe/README.md), [Python Hello World](samples/python/winui-hello-world/README.md) |
| Windows AI OCR | [TextRecognizer in Node.js](samples/js/ocr/README.md) on Windows 11 with a supported NPU and Windows App SDK 1.8 |
| Local AI inference | [Aion Instruct chat in Electron](samples/js/electron-aion-chat/README.md) |

Each sample documents its Windows version, SDK, package identity, and hardware
requirements. Browse all [JavaScript/Electron samples](samples/js/README.md) or
[Python samples](samples/python/README.md) for setup instructions and more examples.

### Examples with WinApp CLI

WinApp CLI integrates with dynwinrt to restore SDK dependencies and generate
typed bindings. It also simplifies SDK package management, package identity
setup for local development, and MSIX packaging and signing. See its
[Electron JavaScript guides](https://github.com/microsoft/winappCli/blob/main/docs/guides/electron/index.md#2-call-windows-apis-from-javascript)
for notifications, file pickers, Phi Silica, and WinML provider integration.

## Documentation

| Task | Guide |
| --- | --- |
| Learn by building | [Step-by-step learning guide](docs/guides/getting-started.md), [Samples by task and prerequisites](samples/README.md) |
| Compare performance and package sizes | [Runtime](docs/benchmarks/BENCHMARK_ANALYSIS.md), [Code generation](docs/benchmarks/CODEGEN_BENCHMARKS.md) |
| Generate typed bindings | [CLI reference](tools/dynwinrt-codegen/README.md), [JavaScript/TypeScript](tools/dynwinrt-codegen/npm/README.md), [Python](tools/dynwinrt-codegen/python/README.md) |
| Use the runtime and manage object lifetimes | [JavaScript](docs/guides/node/runtime-reference.md), [Python](docs/guides/python/runtime-reference.md) |
| Implement WinRT interfaces in JavaScript or Python | [Interface implementations](docs/guides/windows/winrt-interface-implementations.md) |
| Use Classic COM APIs | [Usage guide](docs/guides/windows/classic-com-usage.md) |
| Use flat Win32 APIs | [Usage guide](docs/guides/windows/flat-win32-usage.md), [Capabilities and contract boundaries](docs/architecture/flat-win32-contracts.md) |
| Configure package identity and deployment | [Node.js development](docs/guides/node/dev-mode.md), [MSIX packaging](docs/guides/windows/msix-packaging.md) |
| Troubleshoot metadata, apartments, bootstrap, and wheels | [Troubleshooting guide](docs/guides/troubleshooting.md) |

## Using with AI coding agents

Install the [dynwinrt skill](plugins/dynwinrt/skills/dynwinrt/SKILL.md) for
your client, or use [llms.txt](llms.txt) as a guide to the APIs and CLI.

| Client | Add the marketplace | Install the plugin |
| --- | --- | --- |
| GitHub Copilot CLI | `copilot plugin marketplace add microsoft/dynwinrt` | `copilot plugin install dynwinrt@dynwinrt` |
| Claude Code | `claude plugin marketplace add microsoft/dynwinrt` | `claude plugin install dynwinrt@dynwinrt` |
| Codex | `codex plugin marketplace add microsoft/dynwinrt` | `codex plugin add dynwinrt@dynwinrt` |

## Development

The [core runtime](crates/dynwinrt/) is written in Rust, with
[Node-API bindings](bindings/js/) and [PyO3 bindings](bindings/py/).
The [code generator](tools/dynwinrt-codegen/) is shared by both languages.

To build the core and generator from source, install Rust, the MSVC C++ build
tools, and the Windows SDK, then run from the repository root:

```powershell
cargo build -p dynwinrt -p dynwinrt-codegen
cargo test -p dynwinrt -p dynwinrt-codegen
```

See [Development Setup](CONTRIBUTING.md#development-setup) for language-binding
builds, test suites, and contribution guidelines.

## Contributing

See the [Build CI guide](docs/guides/development/ci.md) for parallel validation,
artifact reuse, documentation-only PR checks, and running E2E with a prebuilt generator.

This project welcomes contributions and suggestions. Most contributions require you to agree to a Contributor License Agreement (CLA) declaring that you have the right to, and actually do, grant us the rights to use your contribution. For details, visit <https://cla.opensource.microsoft.com>.

When you submit a pull request, a CLA bot will automatically determine whether you need to provide a CLA and decorate the PR appropriately (e.g., status check, comment). Simply follow the instructions provided by the bot. You will only need to do this once across all repos using our CLA.

This project has adopted the [Microsoft Open Source Code of Conduct](https://opensource.microsoft.com/codeofconduct/). For more information see the [Code of Conduct FAQ](https://opensource.microsoft.com/codeofconduct/faq/) or contact <opencode@microsoft.com> with any additional questions or comments.

## Trademarks

This project may contain trademarks or logos for projects, products, or services. Authorized use of Microsoft trademarks or logos is subject to and must follow [Microsoft's Trademark & Brand Guidelines](https://www.microsoft.com/en-us/legal/intellectualproperty/trademarks/usage/general). Use of Microsoft trademarks or logos in modified versions of this project must not cause confusion or imply Microsoft sponsorship. Any use of third-party trademarks or logos are subject to those third-party's policies.

## License

This project is licensed under the [MIT License](LICENSE).
