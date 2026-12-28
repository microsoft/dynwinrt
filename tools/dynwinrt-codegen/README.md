# dynwinrt-codegen

`dynwinrt-codegen` reads Windows metadata (`.winmd`) and generates typed
bindings for [dynwinrt](https://github.com/microsoft/dynwinrt):

- WinRT JavaScript (`.js`) with TypeScript declarations (`.d.ts`)
- WinRT Python (`.py`) with type stubs (`.pyi`) and a `py.typed` marker
- Supported Classic COM APIs from `Windows.Win32.winmd` as JavaScript/TypeScript
  and Python
- Contract-driven Win32 DLL exports from `Windows.Win32.winmd` as JavaScript/TypeScript
  and Python

Python output uses an installable `src/<import_name>` project layout. Install the
`--output` directory normally or editable; do not add its parent to the import
path. Upgrading from preview.23 or earlier requires clean, complete regeneration
and reinstallation; installed imports and the runtime ABI are unchanged. See the
[Python layout and migration guide](../../docs/guides/python/generated-packages.md#generated-output).

The command is available for Windows x64 and ARM64. Generated JavaScript uses
`@microsoft/dynwinrt`; generated Python uses `dynwinrt`.

See [Codegen benchmarks](../../docs/benchmarks/CODEGEN_BENCHMARKS.md) for generation time, file counts and output sizes.

## Install

Choose the package for your target language. The npm CLI
(`@microsoft/dynwinrt-codegen`) defaults to `js` and supports only JavaScript
and TypeScript. The PyPI CLI (`dynwinrt-codegen`) defaults to `py` and supports
only Python. Cargo builds support both languages and default to `js`.

These defaults apply to `generate`, `search`, `inspect`, and the Classic COM
census commands. For `generate`, an explicit `--lang` overrides `lang` in
`--spec`. If the resolved language is unsupported, the CLI points to the
other package before processing metadata or writing output.

### Python

```powershell
python -m pip install --pre dynwinrt-codegen
dynwinrt-codegen generate --namespace Windows.Foundation --class-name Uri `
  --output .\generated
```

The Python distribution is a standalone native command. Its
`py3-none-win_amd64` and `py3-none-win_arm64` wheels require Python 3.8+
but do not require Cargo or Rust. Generated Python package manifests require
CPython 3.11–3.15 (including free-threaded 3.14t/3.15t), declare a compatible
`dynwinrt` ABI version range, and use a bundled zero-dependency stdlib PEP 517
backend (`_dynwinrt_build.py`).

### npm

```powershell
npm install @microsoft/dynwinrt
npm install --save-dev @microsoft/dynwinrt-codegen
npx dynwinrt-codegen generate --namespace Windows.Foundation --class-name Uri `
  --output .\generated
```

## Offline agent context

Both CLI packages embed [SKILL.md](../../docs/agent-context/skills/dynwinrt/SKILL.md),
five references and [llms.txt](../../docs/agent-context/llms.txt). The npm
package also exposes `@microsoft/dynwinrt-codegen/skill` and
`@microsoft/dynwinrt-codegen/llms.txt` for `require.resolve`.

```powershell
dynwinrt-codegen skill print
dynwinrt-codegen skill print --file references/errors.md --json
dynwinrt-codegen skill install --agent all --target-dir . --include-llms --dry-run --json
```

`print --file` accepts only `SKILL.md` (default), `llms.txt` or an exact
`references/<name>.md` from the bundle. `--json` includes the selected text
and a manifest of byte lengths and SHA-256 digests for every file.

`install` writes `SKILL.md` and `references/` under `.agents/skills/dynwinrt/`
(`agents`, the default, or `codex`), `.github/skills/dynwinrt/` (`copilot`)
or `.claude/skills/dynwinrt/` (`claude`). `all` selects all three once.
Paths are relative to `--target-dir` (current directory by default).
`--include-llms` puts `llms.txt` beside each `SKILL.md` and adjusts its
relative links for that directory. `skill print --file llms.txt` retains
the package-relative links and matches the bundled file's digest.
Identical files are skipped. The workspace may be reached through a junction,
but links and reparse points beneath `--target-dir` on installation paths are
rejected. Differing files block the whole plan unless `--force` is given.
`--dry-run` validates without writing; `writtenFiles` in its JSON receipt
lists planned writes.

## Generate

```text
dynwinrt-codegen generate [OPTIONS]
```

Use `npx dynwinrt-codegen` instead of `dynwinrt-codegen` when running the npm
package. Run `dynwinrt-codegen --version` (or `-V`) to print the installed
version reported by `capabilities --json`.

| Option | Description |
|---|---|
| `--winmd PATH[;PATH...]` | Repeat for multiple metadata files. Sibling `.winmd` files are discovered automatically. The Windows SDK is auto-detected when no input supplies `Windows.*` metadata. |
| `--winmd-list FILE` | Newline-separated metadata paths to emit; blank lines and `#` comments are ignored. |
| `--folder DIR` | Load every `.winmd` file directly inside a directory. |
| `--namespace NS` | Generate one or more namespaces. Repeat `--namespace` (or pass a comma-separated list) to generate multiple namespaces in one batch invocation. Without a selector, generate all non-`Windows.*` namespaces in the input. |
| `--class-name NAME[,NAME...]` | Generate specific classes, public interfaces, non-generic WinRT delegates, or native `Apis` containers. Use fully qualified names, or unqualified names together with a single `--namespace`. Cannot be combined with multiple `--namespace` values. |
| `--spec FILE` | Path to a JSON batch manifest (`{"version": 1, "namespaces": [...], "classes": [...]}`) selecting multiple namespaces and/or fully qualified classes in one shared-session, single-transaction invocation. Conflicts with `--namespace` and `--class-name`. |
| `--target SPEC` | Repeat `Namespace` or `Namespace:Class1,Class2` for one atomic batch. Cannot be combined with `--namespace`, `--class-name`, or `--spec`. |
| `--ref PATH[;PATH...]` | Repeat for multiple resolution-only metadata files. See the legacy sibling discovery rules below. |
| `--ref-list FILE` | Newline-separated reference metadata paths; blank lines and `#` comments are ignored. |
| `--lang js\|py` | `js` emits CommonJS `.js`, an ESM facade, and `.d.ts` files; `py` emits `.py`, `.pyi`, and `py.typed`. See [package defaults](#install). |
| `-o DIR`, `--output DIR` | Dedicated codegen-owned output directory (default `./generated`). Existing contents may be replaced or removed. |
| `--import-name NAME` | Runtime imported by generated JavaScript (default `@microsoft/dynwinrt`). Bootstrap bundling requires an npm package name, not a file path or package subpath. |
| `--dry-run` | Validate metadata, dependencies, ABI contracts, and layout without publishing output. |
| `--json` | Print a single JSON receipt on success, sending progress and warnings to stderr. |
| `--json-verbose` | Include sorted `generatedFiles` in `--json` or `--manifest`. |
| `--manifest PATH` | Atomically replace a receipt file outside `--output` in an existing directory. Incompatible with `--dry-run`. |
| `--pyi` | With `--lang py`, explicitly request the default type stubs; retained for compatibility. |
| `--no-pyi` | With `--lang py`, omit `.pyi` files and `py.typed`. |
| `--winappsdk-version MAJOR.MINOR` | Stable Windows App SDK product version, such as `2.5`, not a NuGet servicing version. Requires `--winappsdk-bootstrap-path`. |
| `--winappsdk-bootstrap-path PATH` | Bootstrap DLL file or recursively searched directory; repeat for multiple inputs. Requires `--winappsdk-version`. |
| `--native-dll-path PATH` | Third-party WinRT component DLL file or recursively searched directory to bundle into generated Python or JavaScript packages; repeat for multiple inputs. |

### Machine-readable output

```powershell
dynwinrt-codegen capabilities --json
dynwinrt-codegen generate --target Windows.Foundation:Uri --output .\generated `
  --json --json-verbose --manifest .\receipt.json
```

`capabilities` lists the installed command's supported languages and features,
one per line by default. Its version 1 JSON object
includes `codegenVersion`, the same `capabilities` list, and `runtimeAbi` versions.
The npm CLI reports its published package version in `codegenVersion` and lists
`runtime-dependency` in both plain text and JSON.
The version 1 `generate` receipt includes the resolved options and output directory,
`runtimeContract`, `entrypoints`, requested `exports` (not transitive dependencies),
`importExamples`, `generatedFileCount`, `wheelPath`, and `warnings`. Check each
export's `status`: `unsafe_companion_only` is not a safe COM binding.
Each `entrypoints.namespaces[namespace]` maps the emitted `winrt`, `com`,
`comUnsafe` and `win32` surfaces to their entrypoints. Only emitted keys
appear, so safe and unsafe siblings can share a namespace without hiding
each other. `runtimeContract.requiredSubpaths` lists imports relative to
the runtime package (including declaration imports), excluding the root.
For example, `--import-name @microsoft/dynwinrt/com` reports the package
`@microsoft/dynwinrt` and lists `com` alongside any sibling imports.
File paths are relative to the output directory with `/` separators. Run JS
examples from that directory; Python examples use the installed package name.

`--dry-run --json` renders into a disposable staging directory to count planned
files accurately, then discards it without publishing bindings or a wheel.
`--manifest` alone keeps human-readable stdout; combined with `--json` it writes
the same bytes as stdout. Check the exit status before consuming a receipt.
Report-only COM targets still fail: even when a diagnostic `support.json` is
persisted, no callable export or success receipt is published.

### Examples

Generate two Windows SDK classes as JavaScript and TypeScript:

```powershell
npx dynwinrt-codegen generate `
  --namespace Windows.Storage `
  --class-name StorageFile,StorageFolder `
  --output .\generated
```

Generate multiple Windows SDK namespaces in a single invocation (sharing one metadata session and one atomic output transaction):

```powershell
dynwinrt-codegen generate `
  --namespace Windows.Foundation `
  --namespace Windows.Storage `
  --namespace Windows.Globalization `
  --output .\generated
```

Mix a whole namespace with individual classes without merging output directories:

```powershell
dynwinrt-codegen generate --target Windows.Foundation:Uri,PropertyValue `
  --target Windows.Storage.Streams:Buffer --target Windows.Data.Json
```

In PowerShell, use `--winmd a.winmd --winmd b.winmd` or quote the separator
(`--winmd "a.winmd;b.winmd"`). Both forms can be mixed, including for `--ref`.

Or use a JSON `--spec` file. Version 1 still accepts just `namespaces` and/or
`classes`. Optional `winmds` and `refs` contain one path per entry, relative
to the spec file or absolute. They add to the CLI emit inputs (`--winmd`,
`--winmd-list`, `--folder`) and resolution inputs (`--ref`, `--ref-list`),
respectively. Explicit CLI options override the corresponding `lang`, `output`,
`module_format`, `runtime_classes` and `import_name` defaults individually;
the usual language restrictions still apply. Relative output and CLI paths
use the working directory. With `--target` or nonempty spec metadata lists,
only emit paths trigger sibling discovery. References can resolve dependencies
but cannot be selected as generation roots, even when they share an emit
directory. Explicit emit inputs take precedence over duplicate references.
Older invocations retain their existing sibling discovery behavior.

Version 1 also accepts optional packaging defaults:

- `no_pyi` and `emit_wheel` are booleans; `true` requires Python. `--pyi` restores
  stubs, `--no-pyi` skips them, and `--emit-wheel` enables wheel output.
- `winappsdk_version` (for example `"2.5"`) and `winappsdk_bootstrap_paths`
  must be supplied together after CLI overrides. `native_dll_paths` is independent.
  Both path arrays take one nonempty path per entry (no `;`), absolute or
  relative to the spec. `--winappsdk-version` replaces the version; repeated
  `--winappsdk-bootstrap-path` or `--native-dll-path` replace the corresponding array.

```json
{
  "version": 1,
  "winmds": ["metadata/Contoso.winmd", "metadata/Fabrikam.winmd"],
  "refs": ["sdk/Windows.winmd"],
  "lang": "js",
  "module_format": "esm",
  "runtime_classes": "on-demand",
  "import_name": "@microsoft/dynwinrt",
  "output": "generated",
  "namespaces": ["Contoso.Controls"],
  "classes": ["Fabrikam.Storage.Reader"]
}
```

```powershell
dynwinrt-codegen generate `
  --spec .\targets.json `
  --output .\generated
```

Generate Python from a restored metadata folder:

```powershell
dynwinrt-codegen generate `
  --folder C:\path\to\metadata `
  --lang py `
  --output .\generated-python
```

Explicitly select a WinRT class and its delegate (also supported with `--lang py`):

```powershell
dynwinrt-codegen generate `
  --namespace Windows.System.Threading `
  --class-name ThreadPool,WorkItemHandler `
  --output .\generated
```

Delegates can also be selected alone or emitted through their namespace. Their
IID, parameter metadata, and generated `NameCreate(callback)` /
`NameFromValue(value)` helpers come from the same metadata pipeline used for
automatic dependencies, supporting complete `Invoke` signatures (arbitrary
parameter counts, GUIDs, structs, returns, explicit outputs, and pass/fill/receive
arrays). Forward methods, properties, out parameters, arrays, collections, and
async results return projected callable views (`NameCallable`) directly when the
delegate contract is supported (retaining `._obj` and integrating with lifetime
scopes), while `NameCreate` / `NameFromValue` remain available for explicit
raw-value interop. Unknown or unsupported delegates fail closed to raw values.
Open generic delegate definitions are not supported as explicit roots; closed
instantiations continue to be resolved as dependencies.

Load emitted metadata and reference metadata from list files:

```powershell
dynwinrt-codegen generate `
  --winmd-list .\winmd-inputs.txt `
  --ref-list .\winmd-references.txt `
  --output .\generated
```

Validate a generation request without changing the output directory:

```powershell
dynwinrt-codegen generate `
  --folder C:\path\to\metadata `
  --dry-run
```

### Contract-driven flat Win32

Generate JavaScript/TypeScript (`--lang js`) or Python (`--lang py`,
optionally with `--emit-wheel`) bindings and declarations for Win32 DLL exports
from `Windows.Win32.winmd`. Built-in contracts are validated against the pinned
`Microsoft.Windows.SDK.Win32Metadata` `71.0.14-preview` package. Metadata
provides native ABI facts; the independent Win32 registry supplies explicit
ownership, buffer, and lifecycle evidence where required.

```powershell
# JavaScript / TypeScript
npx dynwinrt-codegen generate `
  --winmd $env:DYNWINRT_WIN32_WINMD `
  --class-name "Windows.Win32.System.SystemInformation.Apis,Windows.Win32.System.Registry.Apis" `
  --output .\generated

# Python (+ direct PEP 427 wheel emission)
dynwinrt-codegen generate `
  --winmd $env:DYNWINRT_WIN32_WINMD `
  --class-name "Windows.Win32.System.SystemInformation.Apis,Windows.Win32.System.Registry.Apis" `
  --lang py --emit-wheel `
  --output .\generated_py
```

`--namespace Windows.Win32.System.Registry` is equivalent to selecting its
`Apis` container. Unsupported shapes are explicitly diagnosed. Generated JS
modules live under `win32/windows/win32/system/registry/` and
`win32/windows/win32/system/system-information/`; generated Python modules live
under `win32/windows/win32/system/registry/` and
`win32/windows/win32/system/system_information/`, outside the WinRT root.
The runtime package must include the matching `win32` entrypoint
(`@microsoft/dynwinrt/win32` or `dynwinrt.win32`). The deterministic
`win32-census --winmd <PATH> --json` command checks JS/Python plan parity and
reports coverage and first rejection codes (`--include-omissions` for details).
Support requires validated ABI, ownership, and lifecycle
contracts; unsupported APIs remain explicit diagnostics.
See the [supported capabilities and contract architecture](../../docs/architecture/flat-win32-contracts.md).

### Other commands

```powershell
dynwinrt-codegen search uri --namespace Windows.Foundation --limit 10 --json
dynwinrt-codegen inspect Windows.Foundation.Uri --lang py
dynwinrt-codegen search TaskbarList --kind com --winmd .\Windows.Win32.winmd
dynwinrt-codegen search GetCurrentProcessId --kind win32 --lang py --folder .\metadata --json
dynwinrt-codegen inspect Windows.Win32.UI.Shell.SHCreateItemFromParsingName --winmd .\Windows.Win32.winmd --json
```

`search` and `inspect` read only the files specified by repeatable `--winmd`
and/or `--folder DIR` (all `.winmd` files directly inside, sorted).
Discovery and census commands load each canonical path once, keeping the
first spelling and input order. `com-census` accepts spaces around `;`.
With neither option, `search --kind winrt` uses the installed Windows SDK;
`--kind com` and `--kind win32` require `DYNWINRT_WIN32_WINMD` to point to
`Windows.Win32.winmd`. `search --kind all` (the default) and `inspect` use
both sources when available and require at least one. An invalid configured
path is an error. `generate` never reads `DYNWINRT_WIN32_WINMD` implicitly.

Both commands use the [package language](#install) for projected names and
native support checks. `search` matches
case-insensitive substrings of full names, filters by namespace prefix and
`--kind all|winrt|com|win32`, and returns up to 50 sorted results by default.
`--json` returns an array with `full_name`, `namespace`, `family`, and `kind`.
Native results include `status` (`safe-complete` or `safe-incomplete`)
and a `reason` for incomplete projections. Flat structs and enums are checked
against exports of their namespace's `Apis` container, not standalone generation.
`inspect` requires an exact name, returns one object with `--json`, and exits
nonzero on a miss or when multiple kinds match the same full name. Signatures use metadata names.

`dynwinrt-codegen capabilities` prints the command's supported features, one
machine-readable value per line.

`dynwinrt-codegen com-census --winmd <PATH> [--json]` measures how many eligible
interfaces in `Windows.Win32.winmd` have complete safe Classic COM generation.

### Packaged Windows App SDK initialization

For framework-dependent applications with already-restored SDK inputs:

```powershell
dynwinrt-codegen generate `
  --winmd-list .\winmd-inputs.txt --ref-list .\winmd-references.txt `
  --lang py --output .\app_bindings `
  --winappsdk-version 2.5 `
  --winappsdk-bootstrap-path '.winapp\bin'
```

The same options work with `--lang js`. Each path is a **generation-time input**.
A directory is searched recursively only for `Microsoft.WindowsAppRuntime.Bootstrap.dll`
(case-insensitively on Windows), within that directory and its descendants.
No system directories or global package caches are searched. Directory links and
reparse points are rejected rather than followed, including links back into the
tree. An unreadable directory or damaged/unreadable matching DLL fails generation.

The generator validates PE/DLL architecture, bounds and the bootstrap export
without executing any input, then copies the original bytes into
`_native/winappsdk/<architecture>/Microsoft.WindowsAppRuntime.Bootstrap.dll`.
Directory matches for unsupported architectures such as x86 are ignored with a
warning; each directory must contain at least one supported x64/ARM64 DLL.
Explicit file inputs still reject unsupported architectures. Repeat the option
to combine directories or concrete files, including renamed files. Only the
architectures identified by PE headers are packaged; directory names and the
generator's architecture do not select or supply DLLs.
Repeated paths and byte-identical DLLs for the same architecture are deduplicated.
Different DLL contents for the same architecture are rejected with both sources
identified, never overwritten. Licenses are checked for every supported source,
including deduplicated DLLs. Input order and overlapping directory/file inputs do
not affect the configuration, payloads or build-cache digest. The SDK's
`win-arm64ec` directory may contain a byte-identical x64 Bootstrap DLL; this is
deduplicated as x64, not treated as native ARM64EC support.

Concrete files can still be supplied individually:

```powershell
--winappsdk-bootstrap-path '.winapp\bin\x64\Microsoft.WindowsAppRuntime.Bootstrap.dll' `
--winappsdk-bootstrap-path '.winapp\bin\arm64\Microsoft.WindowsAppRuntime.Bootstrap.dll'
```

`MAJOR.MINOR` is the stable SDK **product** version used by Bootstrap, not the
NuGet servicing version, the DLL's FileVersion, or a minimum Runtime package
version. Preview/experimental channels and three-component versions are rejected.
The caller supplies matching restored inputs; WinMD paths and DLL file versions
do not establish NuGet provenance.

Python packages register a `dynwinrt.winappsdk` entry point for explicit,
no-argument `dynwinrt.init_winappsdk()`. JavaScript packages register configuration
when imported, enabling the existing `initWinappsdk()` after the normal generated
package/type import. Neither registration nor discovery initializes Bootstrap or
COM automatically. See the [Python runtime](../../docs/guides/python/runtime-reference.md#windows-app-sdk-initialization)
and [Node runtime](../../docs/guides/node/runtime-reference.md#windows-app-sdk-initialization) for
the calling and override contracts.

With JavaScript Bootstrap bundling, `--import-name` must be a scoped or unscoped
npm package name exposing the runtime's `/winappsdk` support entry point, such as
the default `@microsoft/dynwinrt`. File paths and package subpaths are rejected
before generation, including later passes that omit the Bootstrap options.
To use a file import such as `../../bindings/js/dist/winrt.js`, generate without
Bootstrap bundling in a clean output directory; that existing mode is unchanged.

Generated Python wheels use `py3-none-win_amd64`, `py3-none-win_arm64`, or the
compressed `py3-none-win_amd64.win_arm64` tag. The generated setuptools wheel hook
is build-only; both ordinary and editable installations locate DLLs inside the
package. JavaScript `files`/`exports`, an exact runtime peer dependency and
side-effect metadata preserve registration and resources through `npm pack`.
The generated package never embeds the original machine's absolute input path.

Repeated passes may repeat identical inputs or omit both options to retain the
bundle. `--no-pyi` does not remove its DLLs. A different product version, DLL
payload or source license requires cleaning the dedicated output and regenerating
the complete package; failures leave the original output unchanged. Bundle
digests participate in Python build-cache identity. A new package generated
without these options keeps the existing output and has no App SDK requirement.

The copied DLLs remain subject to the **Microsoft Windows App SDK license**, not
dynwinrt's MIT license. `NOTICE.txt` records the distribution requirements.
An adjacent/common-directory `license.txt`, or the license in a standard source
NuGet package, is copied unchanged when present; otherwise generation warns the
application producer to supply the matching terms before redistribution.
This is for distributing applications that satisfy the SDK's terms, not for
redistributing the SDK as a standalone offering. The Bootstrap DLL is **not**
the complete Windows App Runtime; matching Runtime deployment is still required.
This feature does not implement MSIX/sparse-identity or self-contained deployment.

Integrators must check `dynwinrt-codegen capabilities` for
`python.winappsdk-bootstrap-config`, `javascript.winappsdk-bootstrap-config`,
`python.native-dll-bundle`, or `javascript.native-dll-bundle`
before passing these options. Older published generators, including rc23, do not
support them. Use the matching runtime version; local source builds are not a
published upgrade.

### Bundling custom WinRT component DLLs

Use `--native-dll-path PATH` (repeatable; file or directory searched recursively
without following links) with `--lang py` or `--lang js` to package x64/ARM64
regfree WinRT component DLLs into `_native/components/<arch>/` alongside
SHA-256 manifests (`_native_dlls.json`) and automatic registration hooks
(`_native_dlls.py` for Python, `_native_dlls.cjs` for JavaScript). `--native-dll-path`
requires WinRT output and fails closed on Classic COM-only or flat Win32-only
generation. Generated JavaScript registrars resolve real Electron `.asar`
archive paths to `<archive>.asar.unpacked` automatically (without breaking
ordinary directories named `*.asar`) and fail closed on missing, unpacked-missing,
or tampered DLLs. When bundling a DLL-carrying generated JavaScript package with
esbuild, Vite, Rollup, or webpack, externalize the generated package
(recommended, and required for Node ESM bundles because bundling generated CJS
into ESM fails on `require()` / `__dirname`); for Node CJS bundles you may
alternatively copy its `_native/` directory next to the emitted bundle. Pure-JS
generated WinRT packages without bundled DLLs can be bundled directly into Node
CJS bundles while externalizing `@microsoft/dynwinrt`. When combined with
`--winappsdk-bootstrap-path`, the target architecture set is the intersection of
both bundles (disjoint architectures fail closed).

## Generated output

The generator resolves transitive dependencies and emits namespace index files.
WinRT output includes typed classes and interfaces, public activation
constructors, static factory methods, enums, structs, delegates, async
operations, and generic collections.

JavaScript implementation modules are CommonJS, with `index.mjs` facades for
ESM consumers, and need no TypeScript compilation step. Python output uses
snake_case names and includes type information by default. Documentation from
sibling XML files is included when available.

WinRT JavaScript runtime classes retain the explicit instance-method aliases
declared by their interfaces, alongside their existing class overload names.
For example, `StorageFile.copyAsync(...)` remains unchanged, and the class also
exposes `IStorageFile`'s `copyOverloadDefaultOptions(...)` alias with the same
native signature. These are real JavaScript methods, not declaration-only
members, so a `StorageFile` can be passed directly to `FileIO.readTextAsync(...)`
and a `StorageFolder` to `StorageFile.copyAsync(...)` in strict TypeScript.
Standalone interface aliases and explicit `.as(IStorageFile)` views remain
supported. Existing public class members take precedence when names collide.

Classic COM generation is available for both `--lang js` and `--lang py`. It is
isolated in a `com` subpackage and fails closed when metadata does not provide
enough ABI, layout, ownership, or cleanup information. See the
[Classic COM usage guide](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/classic-com-usage.md).

The output directory belongs to codegen; do not store handwritten files in it.
After changing metadata files, SDK versions, or reference inputs, regenerate the
complete output. Python module stems are selectively shortened to a 56-unit
UTF-16 relative-path budget, including namespace directories for public facades.
Public type names, namespace exports, and ordinary short module imports remain
unchanged; direct imports of shortened long modules must migrate. Compact,
layout-scoped setuptools build and wheel staging paths leave additional room
for source installation and bytecode caches.

Python output records the complete producer `generator_version` in
`.dynwinrt-generator.json`. A different version, an unstamped generated package,
or corrupt producer metadata fails before changing existing output: manually
clean the dedicated output and regenerate the entire selection, or use fresh
output. Equal versions retain incremental behavior. This includes preview
versions and downgrades, but cannot detect unversioned same-version development
changes. See the [regeneration contract](../../docs/guides/python/generated-packages.md#producer-version-and-regeneration).

That component budget does not constrain an arbitrary output root. On Windows,
Python generation warns once about final `.py`/`.pyi` paths of 260 or more
UTF-16 code units, without rejecting generation or changing generated bytes.
See [Python short-path guidance](../../docs/guides/python/generated-packages.md#windows-path-length) for
import, type-checking, build, and installation considerations.

Implementation helper names are allocated alongside metadata types and follow
their owning interfaces through incremental renames. Python's package-level
root exports drop an interface and its helpers when its short name becomes
ambiguous, while namespace imports remain available. Python's
heterogeneous interface-pair union is generated from validated inventory
records, not inferred from `.pyi` text. New inventories retain these records;
older producer versions require full regeneration as described above.
After `--no-pyi`, include the earlier types when regenerating with stubs enabled
(or fully regenerate the package). A typed append fails rather than publishing
imports of missing retained declarations or dropping interfaces from the union.

Closed generic Python interface markers also require a one-time
[stub migration](../../docs/guides/python/generated-packages.md#closed-generic-stub-migration): regenerate
complete affected packages together rather than mixing old projection-name
markers with new semantic-identity markers, even for the same closed interface.

The npm wrapper accepts the legacy `--source-map`, `--declaration`, and
`--no-declaration` flags as no-ops. The Rust command accepts only `js` and `py`
for `--lang`.

## Build and test from source

From the repository root:

```powershell
cargo build -p dynwinrt-codegen --release
cargo test -p dynwinrt-codegen
```

`delegate_root_selection_test` covers explicit, incremental, namespace, and
automatic delegate selection. Its native callback cases use a built JavaScript
binding and `DYNWINRT_TEST_PYTHON` pointing to a Python environment with the
matching wheel installed. `DYNWINRT_TEST_JS_RUNTIME` (binding package directory)
and `DYNWINRT_TEST_NODE` can select a matching JavaScript runtime/architecture;
`DYNWINRT_PYRIGHT` enables the additional strict Python consumer checks.

Official npm and PyPI packages are built and published by the repository release
pipelines.

### Win32 result contracts

Flat Win32 generation uses `dynwinrt-win32-contracts` as its single wire-protocol
authority. Native metadata still determines pointer depth, constness, encoding,
type identity, and ownership provenance. After caller-owned buffers become
physical input pointers, projection resolves a version 3 descriptor covering
every direct return, native output cell, and declared aggregate result field.
Version 1 and slot-only version 2 descriptors remain readable; aggregate field
targets require version 3.

`contracts\win32\function-contracts.json` accepts `result-contract` effects
containing the shared `ResultContract` type. These replace the default or
upgraded policy for that native target; legacy `call-contract` evidence remains
readable. New generation uses `upgrade_metadata()`: legacy ownership evidence
alone does not establish defined output storage on failure, so owned failure
results default to undefined. An explicit result policy may instead guarantee a
defined failure result, including a discarded owned value requiring cleanup.
Historical version 1 cleanup behavior is confined to compatibility decoding;
ordinary scalar/status/count defaults remain unchanged.
Success, failure, and disjoint conditional overrides distinguish
undefined storage from defined values, ownership/cleanup, and delivery/discard.
Projection derives nullable results and resource conversions from those
policies; renderers neither infer ownership nor bind native functions on import.

An Out/InOut aggregate pointer retains its exact layout in `pointeeDescriptor`,
separately from the by-value-only `aggregateDescriptor`. Its physical ABI remains
Pointer/In, not pointer-to-pointer. The native descriptor's `outputFields` lists
evidenced result fields in native declaration order; `aggregate-field` targets
index that list and the native parameter, not the physical output cells.
`PROCESS_INFORMATION` therefore has four field results: two independently owned
CloseHandle resources and two scalar IDs. All four default to undefined on
failure unless reviewed result evidence states otherwise.

Generated builders, native-struct arguments, and pointee specifications share
one descriptor constant. Native invocation prepares and registers field
lifetimes before any return conversion or JavaScript wrapping; generated code
does not call the manual `prepareNativeStructCall`/`markNativeStructCallResult`
helpers. The caller still owns the structure bytes, and existing field getters
and take-resource helpers keep their names and types. Unknown owned arrays,
unions, and nested result shapes fail closed.

The production registry schema references generated
`contracts\win32\call-contract.schema.json`, not a second handwritten protocol.
After changing the shared protocol or reviewed registry data, update its schema
and LF-normalized production manifest hashes using the existing test runner:

```powershell
$env:DYNWINRT_UPDATE_WIN32_SCHEMA = '1'
cargo test -p dynwinrt-codegen --test win32_contract_schema_test
Remove-Item Env:DYNWINRT_UPDATE_WIN32_SCHEMA
```

Without the update variable, the same test checks schema and manifest
consistency. Synthetic result matrices cover failure-only cleanup/delivery
combinations; metadata regressions and complete CommonJS/ESM/TypeScript module
tests preserve the pinned 8,936/18,321 export census.

## License

[MIT](https://github.com/microsoft/dynwinrt/blob/main/LICENSE)
