# Troubleshooting

This guide covers common failures across `dynwinrt` WinRT, Classic COM, and
Flat Win32 workflows in JavaScript/TypeScript and Python. Each entry follows
**symptom -> root cause -> fix**.

- [1. Metadata discovery and pinned Win32Metadata](#1-metadata-discovery-and-pinned-win32metadata)
- [2. COM and WinRT apartments and UI threads](#2-com-and-winrt-apartments-and-ui-threads)
- [3. Windows App SDK bootstrap and package identity](#3-windows-app-sdk-bootstrap-and-package-identity)
- [4. Architecture, wheels, and runtime compatibility](#4-architecture-wheels-and-runtime-compatibility)
- [5. Domain isolation and fail-closed contract omissions](#5-domain-isolation-and-fail-closed-contract-omissions)

---

## Inspect errors without parsing messages

Use `inspectError(error)` from `@microsoft/dynwinrt` or
`dynwinrt.inspect_error(exc)` in Python. Branch on the returned `code`, not
the localized description or the original JavaScript `error.code`. For
example, HRESULT `0x80070005` and Win32 error `5` both identify
`ERR_ACCESS_DENIED`. The `surface` identifies the API that raised the error;
it can be `unknown` when only a Windows number is available.

Check `remediation` before retrying. For `ERR_WIN32_CLEANUP_FAILED`,
`retryable` applies to **cleanup only**: use the retained exception to
[retry cleanup](#dynwin32callerror-with-retained-cleanup-failures), not to
repeat a native call that may already have taken effect.

## 1. Metadata discovery and pinned Win32Metadata

Check the generator version against your runtime release with
`npx dynwinrt-codegen --version` (npm) or `dynwinrt-codegen -V` (PyPI).
For `search`, `inspect` and `generate`, npm supports only `js` (JavaScript
with TypeScript declarations) and PyPI only `py` (Python). Each defaults to
its own language. Cargo workspace builds support both and default to `js`;
add `--lang py` for Python unless your generation spec selects it.

### `Could not auto-detect Windows.winmd` or wrong SDK version selected

- **Root cause:** `dynwinrt-codegen` auto-detects the newest installed Windows
  SDK `Windows.winmd` under
  `C:\Program Files (x86)\Windows Kits\10\UnionMetadata` only when no explicit
  `Windows.*` metadata is provided via `--winmd`, `--winmd-list`, `--folder`,
  `--ref`, `--ref-list`, or the `winmds` / `refs` lists in `--spec`.
- **Fix:** Install a Windows 10/11 SDK, or pass an explicit path for
  reproducible builds:

  ```powershell
  dynwinrt-codegen generate `
    --winmd "C:\Program Files (x86)\Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd" `
    --namespace Windows.Foundation --class-name Uri --output .\generated
  ```

### Type resolution errors when generating third-party or Windows App SDK WinMDs

- **Root cause:** A referenced SDK or component is missing. With `--target`
  or nonempty `--spec` metadata lists, only generation inputs discover sibling
  `.winmd` files. References resolve types but cannot be selected as roots.
- **Fix:** Repeat `--winmd` for generation inputs and `--ref` for dependencies,
  or use `--winmd-list` and `--ref-list` (one path per line). In PowerShell,
  prefer `--ref a.winmd --ref b.winmd` or quote `"a.winmd;b.winmd"`: an
  unquoted `;` ends the command. See the
  [CLI reference](../../tools/dynwinrt-codegen/README.md#generate).

### Classic COM or Flat Win32 target not found or metadata provenance mismatch

- **Root cause:** Classic COM and Flat Win32 bindings require
  `Windows.Win32.winmd` (never the WinRT `Windows.winmd`), and built-in Win32
  contracts validate metadata provenance against the pinned
  `Microsoft.Windows.SDK.Win32Metadata` version `71.0.14-preview`
  (SHA-256 `B64EE4818A7ED9F9D135038D58C51BD08369184D4D5ED428F20E9DE55DF8121D`).
- **Read-only discovery:** `search` and `inspect` accept repeatable `--winmd`
  and at most one `--folder` (direct children only). If you omit both, `inspect` and
  `search` with `--kind com`, `win32` or `all` (the default) use
  `DYNWINRT_WIN32_WINMD` when set. `search --kind winrt` ignores it.
- **Generation:** `generate` **never** reads `DYNWINRT_WIN32_WINMD` implicitly.
  SDK auto-detection finds WinRT `Windows.winmd`, not `Windows.Win32.winmd`.
- **Fix:** Restore the pinned package, verify its SHA-256 and pass the Win32
  metadata explicitly to `generate`:

  ```powershell
  $metadataRoot = Join-Path $env:TEMP "dynwinrt-win32metadata"
  nuget install Microsoft.Windows.SDK.Win32Metadata `
    -Version 71.0.14-preview `
    -OutputDirectory $metadataRoot `
    -DirectDownload `
    -NonInteractive

  $winmd = (Get-ChildItem $metadataRoot -Filter Windows.Win32.winmd -File -Recurse |
    Select-Object -First 1).FullName
  (Get-FileHash $winmd -Algorithm SHA256).Hash
  # Expected: B64EE4818A7ED9F9D135038D58C51BD08369184D4D5ED428F20E9DE55DF8121D

  $env:DYNWINRT_WIN32_WINMD = $winmd
  dynwinrt-codegen generate --winmd $env:DYNWINRT_WIN32_WINMD `
    --target Windows.Win32.System.Registry:Apis -o .\generated
  ```

### Checking whether a COM interface or Win32 function is supported before generating

- **Root cause:** Classic COM and Flat Win32 fail closed when a target lacks
  complete ABI, layout, ownership, or cleanup evidence.
- **Fix:** With the variable set above, use `search` to find the full name and
  `inspect` to check its projection status. Then validate your selected roots
  with `generate --dry-run`:

  ```powershell
  dynwinrt-codegen search IShellItem2 --kind com
  dynwinrt-codegen inspect Windows.Win32.UI.Shell.IShellItem2
  dynwinrt-codegen search RegOpenKeyExW --kind win32
  dynwinrt-codegen inspect Windows.Win32.System.Registry.RegOpenKeyExW
  dynwinrt-codegen generate --winmd $env:DYNWINRT_WIN32_WINMD `
    --target Windows.Win32.System.Registry:Apis --dry-run
  ```

  For full coverage inventories, the hidden diagnostic commands remain
  callable and require explicit `--winmd`:

  ```powershell
  dynwinrt-codegen win32-census --winmd $env:DYNWINRT_WIN32_WINMD --json
  dynwinrt-codegen com-census --winmd $env:DYNWINRT_WIN32_WINMD --json
  ```

---

## 2. COM and WinRT apartments and UI threads

Ordinary WinRT calls lazily acquire one process-wide implicit multithreaded
apartment (MTA) via `CoIncrementMTAUsage` on the first WinRT call from an
uninitialized thread. This does **not** lock that thread into an explicit MTA
or leak per-thread init counts, so the same thread can still enter an explicit
STA later. Importing `dynwinrt` / `@microsoft/dynwinrt` never initializes COM.

### `RPC_E_CHANGED_MODE` (`0x80010106`)

- **Root cause:** A thread that already has an active explicit apartment tried
  to initialize with a conflicting concurrency model (for example, calling
  `roInitialize(0)` / `RoApartment(RO_INIT_SINGLETHREADED)` after an explicit
  MTA init, or mixing STA and MTA `ComApartment` / `initializeCom` calls on the
  same OS thread).
- **Fix:** Initialize each OS thread once with the model its APIs require
  before constructing objects, or run conflicting workloads on a separate
  worker thread:
  - **WinUI 3, XAML, Clipboard, and Shell COM dialogs/links** (`IShellLinkW`,
    `FileOpenDialog`, `TaskbarList`): use STA — `roInitialize(0)` /
    `initializeCom(0)` (JS) or `with RoApartment(RO_INIT_SINGLETHREADED):` /
    `with ComApartment(COINIT_APARTMENTTHREADED):` (Python).
  - **Background data/service APIs**: rely on implicit MTA (WinRT) or explicit
    MTA (`roInitialize(1)` / `initializeCom(1)` /
    `RoApartment(RO_INIT_MULTITHREADED)` / `ComApartment(COINIT_MULTITHREADED)`).

### `RPC_E_WRONG_THREAD` (`0x8001010E`)

- **Root cause:** A non-agile WinRT/COM wrapper, WinUI UI object,
  `DynWinRTImplementation.to_value()`, or `RoApartment` close was accessed from
  an OS thread other than its creating apartment thread.
- **Fix:**
  - Keep non-agile UI and COM objects on their creating thread. For WinUI 3,
    marshal work from background threads back to the UI thread with
    `DispatcherQueue.try_enqueue()` (Python) or `tryEnqueue()` (JS).
  - Always enter and close `RoApartment` / `projected_lifetime_scope()` on the
    same OS thread. If a Python `RoApartment` close was deferred during a
    synchronous native callback or dropped on another thread, retrieve and
    close it on the original thread with `RoApartment.recover_pending()` after
    releasing native references.

### `RO_E_CLOSED` (`0x80000013`)

- **Root cause:** An `IClosable` resource (stream, file, buffer reference) was
  used after `close()` / `with` exit, or a disconnected/disposed standalone
  WinRT implementation (`DynWinRTImplementation`) or torn-down WinUI object was
  invoked.
- **Fix:** Keep `IClosable` resources open until all operations (including
  `await`ed async calls) have completed, and dispose projected wrappers inside
  `projected_lifetime_scope()` (Python) or `createProjectedLifetimeScope()` /
  `withProjectedLifetimeScope()` (JS) before window or apartment teardown.

### `CO_E_NOTINITIALIZED` (`0x800401F0`) in Classic COM

- **Root cause:** A Classic COM call ran on a thread without an active COM
  apartment (`initializeCom` / `ComApartment` is per-thread, not process-wide).
- **Fix:** Wrap each COM thread in `with ComApartment(...):` (Python) or call
  `initializeCom(...)` / `enterComApartment(...)` (JS) before activating or
  calling COM objects on that thread.

### Python `.wait()` rejected on an STA thread

- **Root cause:** Blocking `.wait()` on a single-threaded apartment would
  deadlock the STA message pump required to deliver async completion.
- **Fix:** `await` the generated WinRT async operation on an `asyncio` event
  loop, or run the blocking `.wait()` fallback on an MTA worker thread.

---

## 3. Windows App SDK bootstrap and package identity

> **Design invariant — no ambient NuGet auto-discovery:** `dynwinrt`
> intentionally requires an **explicit** `bootstrap_dll_path`,
> `WINAPPSDK_BOOTSTRAP_DLL_PATH`, or a SHA-256-verified generated-package
> bootstrap configuration (`dynwinrt.winappsdk` entry point in Python,
> `@microsoft/dynwinrt/winappsdk` registration in JS). Initialization does
> **not** scan `~/.nuget/packages` or system directories at runtime so an
> application cannot silently load an unverified or mismatched
> `Microsoft.WindowsAppRuntime.Bootstrap.dll`.

### Find a restored Bootstrap DLL without loading it

```js
const { findWinappsdkBootstrapDll } = require('@microsoft/dynwinrt')
console.log(findWinappsdkBootstrapDll({ major: 1, minor: 8, searchRoots: ['.'] }))
```

```python
from dynwinrt import find_winappsdk_bootstrap_dll
print(find_winappsdk_bootstrap_dll(major=1, minor=8, search_roots=["."]))
```

These opt-in helpers return an absolute path or `null` / `None`. They do not
load a DLL, verify its contents, register configuration, or change later
initialization. Check that the path, version and architecture are trusted before
passing the result explicitly to the initializer. For deployment prefer a
digest-verified generated bundle.

1. An existing `WINAPPSDK_BOOTSTRAP_DLL_PATH` wins if it matches the filters.
2. Custom roots are tried in order: the DLL itself or directly inside the root,
   `.winapp/bin/<arch>`, `.winapp/packages`, `runtimes/win-<arch>/native`,
   then the root as a package cache.
3. The working, script and executable directories are checked for `.winapp/bin/<arch>`
   and `.winapp/packages`, then the directory beside the executable for the DLL.
4. Across `~/.winapp/packages` and `NUGET_PACKAGES` (default `~/.nuget/packages`),
   the highest matching `Microsoft.WindowsAppSDK*` package version with a
   `runtimes/win-<arch>/native` DLL wins. Versions compare numerically, with a
   stable release ahead of its prereleases. Equal versions use cache order,
   then sorted directory names.

`arch` defaults to the running process (`x64` or `arm64` only). Architecture
is inferred from the layout, not the binary. Either `major` or `minor` can be
specified independently; filtered searches require a `Microsoft.WindowsAppSDK*`
package with a nested or appended version immediately above `runtimes`. They skip
unversioned overrides and ordinary `.winapp/bin` copies even under a versioned
application directory. Omit both filters to
include those files. Without a user profile, explicit `NUGET_PACKAGES` and
local paths still work. Electron needs the DLL unpacked beside its ASAR archive.

### Desktop HRESULT hints

Use the signed `error.hresult` (JS) or `exc.winerror` (Python) for programmatic
checks. The bindings append guidance to the Windows description for
`CO_E_NOTINITIALIZED` (initialize the apartment), `RPC_E_CHANGED_MODE` (avoid
mixing STA and MTA), `RPC_E_WRONG_THREAD` (dispatch to the owner),
`APPMODEL_ERROR_NO_PACKAGE` (provide identity or use a desktop alternative),
and `REGDB_E_CLASSNOTREG` (check Bootstrap or component registration).

### `Windows App SDK bootstrap DLL path is required` or `No generated Windows App SDK configuration is installed`

- **Root cause:** `initWinappsdk()` / `init_winappsdk()` was called without an
  explicit DLL path, without `WINAPPSDK_BOOTSTRAP_DLL_PATH`, and without a
  generated package built with `--winappsdk-version` and
  `--winappsdk-bootstrap-path`.
- **Fix:** Choose one of the three supported provisioning paths:
  1. **Explicit path or environment variable** (requires explicit `major, minor`
     stable product version, such as `2, 5` — not a NuGet servicing version):

     ```powershell
     $env:WINAPPSDK_BOOTSTRAP_DLL_PATH = "C:\path\to\.winapp\bin\x64\Microsoft.WindowsAppRuntime.Bootstrap.dll"
     ```

     Or pass `bootstrap_dll_path` (Python) / `{ bootstrapDllPath }` (JS)
     directly to `init_winappsdk(2, 5, bootstrap_dll_path=...)` /
     `initWinappsdk({ major: 2, minor: 5, bootstrapDllPath })`.
  2. **Bundled, SHA-256-verified generated package** (recommended for packaged
     apps): restore SDK inputs with `winapp restore`, then generate bindings
     with paired bootstrap flags. This example uses PyPI's Python default;
     add `--lang py` for a Cargo workspace build:

     ```powershell
     dynwinrt-codegen generate `
       --winmd-list .\winmd-inputs.txt --ref-list .\winmd-references.txt `
       -o .\generated `
       --winappsdk-version 2.5 `
       --winappsdk-bootstrap-path .\.winapp\bin
     ```

     Install the generated package, then call no-argument `init_winappsdk()`
     (Python discovers the `dynwinrt.winappsdk` entry point automatically and
     verifies the PE architecture and SHA-256 digest before loading) or import
     the generated JS package before calling `initWinappsdk()`.
  3. **Repository sample workflow:** Run `winapp restore` in the sample folder
     (using its checked-in `winapp.yaml`); Python WinAppSDK samples resolve the
     restored metadata lockfile (`.winapp\winmds.lock.json`) and
     architecture-matched Bootstrap DLL (`.winapp\bin\<arch>\Microsoft.WindowsAppRuntime.Bootstrap.dll`)
     via [`samples/python/Resolve-WinAppSdkInputs.ps1`](../../samples/python/Resolve-WinAppSdkInputs.ps1).

### `Conflicting generated Windows App SDK configurations` or digest mismatch

- **Root cause:** Two installed generated packages advertise different
  `dynwinrt.winappsdk` product versions or DLL SHA-256 digests, or a bundled
  DLL under `_native/winappsdk/<arch>/` was modified or missing.
- **Fix:** Reinstall a single consistent generated SDK bundle (or pass explicit
  `major`, `minor`, and `bootstrap_dll_path`). Note override precedence:
  explicit `bootstrap_dll_path` > `WINAPPSDK_BOOTSTRAP_DLL_PATH` > bundled
  generated resource. Invalid overrides fail closed instead of falling back.

### `E_APPMODEL_ERROR_NO_PACKAGE` (`0x80073D54`) or `hasPackageIdentity()` returns `false`

- **Root cause:** APIs such as `AppNotificationManager` or Phi Silica require
  Windows package identity, which plain `node.exe` / `python.exe` invocations
  do not have.
- **Fix:** For local Node.js iteration, launch through a WinApp CLI dev-mode
  execution alias or `winapp run` (see
  [Plain Node.js dev mode](node/dev-mode.md)); for distribution, package as
  MSIX (see [MSIX packaging](windows/msix-packaging.md)).

### Bootstrap fails in an already-packaged (MSIX / dev-mode) process

- **Root cause:** Explicit `init_winappsdk(...)` / `initWinappsdk(...)` never
  silently skips initialization just because the process has package identity,
  and `MddBootstrapInitialize2` errors on packaged processes unless told to
  no-op.
- **Fix:** Either pass the no-op option flag:
  - Python: `init_winappsdk(..., options=WinAppSDKInitializeOptions.ON_PACKAGE_IDENTITY_NOOP)`
  - JavaScript: `initWinappsdk({ ..., options: WinAppSdkInitializeOptions.OnPackageIdentityNoop })`

  Or use the opt-in auto-initializer (`import dynwinrt.auto_init` in Python;
  `require('@microsoft/dynwinrt/auto-init')` / `await import('@microsoft/dynwinrt/auto-init')`
  in JS), which checks package identity first and skips Bootstrap when identity
  is already present.

### Missing Fluent controls or `resources.pri` not found in unpackaged WinUI

- **Root cause:** The installed Windows App Runtime framework package does not
  match the initialized `major.minor` version, or `resources.pri` was not
  resolved from the initialized context before XAML resources loaded.
- **Fix:** Install the matching Windows App Runtime for your target
  architecture, inspect `ctx.resource_pri_path()` (Python) /
  `ctx.resourcePriPath()` (JS) after `init_winappsdk()` / `enterWinappsdk()`,
  and initialize WinUI via the generated `Application.create()` helper.

---

## 4. Architecture, wheels, and runtime compatibility

### 32-bit (`i686`) process or mismatched Node.js / Python architecture

- **Root cause:** Published prebuilt npm and PyPI packages target 64-bit
  Windows (`x64` and `ARM64`). **Flat Win32 invocation is explicitly
  unsupported in 32-bit (`i686`) processes** and fails closed. Mixing an x64
  interpreter with an ARM64 Bootstrap DLL (or vice versa) also fails PE
  validation.
- **Fix:** Run a 64-bit Node.js 18+ or 64-bit CPython 3.11–3.15 process
  matching your Windows architecture (check `node -p process.arch` or
  `python -c "import sysconfig; print(sysconfig.get_platform())"`). For native
  ARM64 Python WinUI immediate teardown status, see
  [issue #116](https://github.com/microsoft/dynwinrt/issues/116).

### `ERROR: Invalid requirement: '.\generated\dist\*.whl'` in PowerShell

- **Root cause:** PowerShell does **not** expand `*` wildcards when passing
  arguments to native executables like `python.exe` / `pip`, so `pip` receives
  the literal string `*.whl`.
- **Fix:** Expand the wheel path with `Get-ChildItem` (add
  `--no-deps --force-reinstall` when reinstalling a regenerated wheel into an
  environment where `dynwinrt` is already installed):

  ```powershell
  python -m pip install (Get-ChildItem .\generated\dist\*.whl).FullName
  ```

### `ModuleNotFoundError` after upgrading Python codegen from `preview.23` or earlier

- **Root cause:** Python bindings use an installable PEP 517 project layout
  (`src/<import_name>`, or `com/` + `win32/` packaged via `--emit-wheel`)
  rather than placing modules directly under `generated/`. Adding the parent of
  `generated/` to `sys.path` will not work.
- **Fix:** Delete the old `generated` folder, regenerate completely, and
  install into the target interpreter (`python -m pip install -e .\generated`
  or `--emit-wheel` + `pip install`).

### Free-threaded CPython (`3.14t` / `3.15t`) and `TypeError` on counted Win32 builders

- **Root cause:** `dynwinrt` supports CPython 3.11–3.15 including free-threaded
  `3.14t` and `3.15t` (`#[pymodule(gil_used = false)]`; PyPy is unsupported).
  On safe Flat Win32 counted-buffer struct builders (`set_counted_buffer_field`,
  such as `create_crypt_integer_blob(data=...)` and `WSABUF`), the runtime
  strictly requires exact built-in **`bytes`** (or a read-only `memoryview`
  whose root backing is exact `bytes`). Mutable `bytearray`, writable
  `memoryview`, `memoryview(bytearray(...)).toreadonly()`, `bytes` subclasses,
  and third-party PEP 3118 exporters raise `TypeError` so free-threaded worker
  threads cannot race against sibling mutable views during snapshotting.
- **Fix:**
  - Pass immutable `bytes` (e.g. `bytes(buf)`) to counted Win32 struct
    builders.
  - Pass exact `bytearray` (or a writable `memoryview` backed by exact
    `bytearray`) for writable Win32 output buffers, and do not mutate the same
    `bytearray` through sibling views while a GIL-released call is in flight.
  - Import `dynwinrt` and generated modules on the main thread before spawning
    worker threads, and avoid concurrent conflicting borrows on shared mutable
    containers (`DynWinRTValue`, `DynWinRTArray`, `DynWinRTStruct`, etc.).

### `Unsupported ... generation manifest version` on incremental codegen

- **Root cause:** Generated directories record a strict manifest/schema version
  gate and fail closed across breaking layout or contract upgrades rather than
  producing a broken hybrid tree:

  | Surface | Manifest file | Required version |
  | --- | --- | --- |
  | JS Classic COM | `generated/com/.dynwinrt-com-manifest.json` | `COM_MANIFEST_VERSION = 8` |
  | Python Classic COM | `generated/com/.dynwinrt-com-py-manifest.json` | `COM_PY_MANIFEST_VERSION = 2` |
  | Classic COM `*Unsafe` support | `generated/com/unsafe/support.json` | `UNSAFE_SUPPORT_SCHEMA_VERSION = 14` |
  | JS Flat Win32 | `generated/win32/.dynwinrt-win32-manifest.json` | `WIN32_MANIFEST_VERSION = 4` |
  | Python Flat Win32 | `generated/win32/.dynwinrt-win32-py-manifest.json` | `WIN32_PY_MANIFEST_VERSION = 1` |

- **Fix:** Delete the entire generated output directory and regenerate all
  selected roots with matching runtime and `dynwinrt-codegen` versions. Never
  hand-edit manifest version numbers or mix old and new generated classes.

### Electron ASAR, JS bundlers, or PyInstaller missing native binaries

- **Root cause:** Windows `LoadLibrary` cannot load `.node` addons or `.dll`
  files from inside an `.asar` archive, and bundlers can rewrite native
  requires or drop `_native/` directories.
- **Fix:**
  - **Node SEA:** Place `dynwinrt.win32-<arch>-msvc.node` beside the `.exe`,
    not in the working directory or embedded assets. Match `process.arch` and
    bundle the runtime JavaScript into each Worker (see
    [Node Single Executable Applications](node/runtime-reference.md#node-single-executable-applications-sea)).
  - **Electron / JS bundlers:** Unpack native binaries via
    `asarUnpack: ["**/*.node", "**/_native/**/*.dll"]` and externalize
    `/^@microsoft\/dynwinrt(?:\/.*)?$/` (see
    [Electron ASAR and bundler compatibility](node/runtime-reference.md#electron-asar-and-bundler-compatibility)).
  - **PyInstaller:** Use the built-in `pyinstaller40` hook entry points shipped
    with `dynwinrt` and generated Python packages (see
    [PyInstaller and frozen applications](python/runtime-reference.md#pyinstaller-and-frozen-applications)).

---

## 5. Domain isolation and fail-closed contract omissions

### Symbol missing on root `@microsoft/dynwinrt` or `dynwinrt`

- **Root cause:** Both package roots are **strictly WinRT-only** and never
  export Classic COM or Flat Win32 APIs. Safe generated barrels also never
  re-export `*Unsafe` companions or Tier 2 ABI internals.
- **Fix:** Import from the matching 3-layer subpath:

  | Tier | JavaScript / TypeScript | Python | Use |
  | --- | --- | --- | --- |
  | WinRT root | `@microsoft/dynwinrt` | `dynwinrt` | WinRT runtime only |
  | Safe COM (Tier 1) | `@microsoft/dynwinrt/com` | `dynwinrt.com` | Application COM code |
  | Safe Win32 (Tier 1) | `@microsoft/dynwinrt/win32` | `dynwinrt.win32` | Application Win32 code |
  | Unsafe COM (Tier 3) | `@microsoft/dynwinrt/com/unsafe` | `dynwinrt.com.unsafe` | `*Unsafe` companions and audited raw COM ABI |
  | Unsafe Win32 (Tier 3) | `@microsoft/dynwinrt/win32/unsafe` | `dynwinrt.win32.unsafe` | Audited manual unsafe Win32 and MAPI utilities |

  Tier 2 (`/com/abi`, `/win32/abi`, `dynwinrt.com.abi`, `dynwinrt.win32.abi`)
  is internal to safe generated modules.

### Expected Classic COM method or Flat Win32 function is omitted (or emits `*Unsafe`)

- **Root cause:** Codegen fails closed whenever metadata lacks complete pointer
  depth, buffer count, ownership, or cleanup evidence:
  - In Flat Win32, domains without reliable SAL annotations (for example
    `Windows.Win32.Graphics.GdiPlus`, which sets
    `requireExplicitFunctionContract: true` in
    [`tools/dynwinrt-codegen/contracts/win32/policy-domains.json`](../../tools/dynwinrt-codegen/contracts/win32/policy-domains.json))
    only emit functions backed by an audited function-level contract.
  - In Classic COM, interfaces that cannot pass complete safe projection
    but have eligible raw methods emit an isolated `*Unsafe` v2 companion under
    `generated/com/unsafe/` together with `support.json` describing every
    method's status.
- **Fix:** Start with [`search` and `inspect`](#checking-whether-a-com-interface-or-win32-function-is-supported-before-generating)
  for the target language, then run `generate --dry-run` with explicit metadata.
  The hidden `com-census` and `win32-census` diagnostics remain available for
  full inventories. For Classic COM interfaces
  with a generated companion, import explicitly from `generated/com/unsafe/`
  (see the [Classic COM usage guide](windows/classic-com-usage.md#43-automatic-generated-unsafe-v2-companions-js--python)).
  See [Flat Win32 contract architecture](../architecture/flat-win32-contracts.md)
  and [Classic COM support](../architecture/classic-com-support.md) for current
  coverage boundaries.

### Subsystem-not-initialized error for Winsock, GDI+, or Media Foundation

- **Root cause:** Optional Win32 subsystem DLLs are loaded lazily on explicit
  initialization rather than on package import, so calling a Winsock, GDI+, or
  Media Foundation API requires passing an active subsystem context.
- **Fix:** Initialize and scope the required subsystem explicitly (owned
  subsystem resources such as `SOCKET` and `GpBitmap` retain subsystem
  activation until their own cleanup completes):
  - **Python (`dynwinrt.win32`):** `with init_winsock() as ws:`,
    `with init_gdi_plus() as gdi:`, `with init_media_foundation() as mf:`
  - **JavaScript (`@microsoft/dynwinrt/win32`):**
    `DynWin32.initializeWinsock()`, `DynWin32.initializeGdiPlus()`,
    `DynWin32.initializeMediaFoundation()` (close in `finally` or with `using`)
  - **MAPI utilities:** Available only on the Tier 3 unsafe subpath
    (`@microsoft/dynwinrt/win32/unsafe` / `dynwinrt.win32.unsafe`) and require
    a configured MAPI provider.

### `DynWin32CallError` with retained cleanup failures

- **Root cause:** A Win32 call failed during result processing or discard
  cleanup and could not close one or more owned native handles (for example, a
  close-protected handle). The runtime retains ownership on the error instead
  of leaking or blindly abandoning the handle.
- **Fix:** Inspect `error.cleanup_failures` (Python) /
  `error.cleanupFailures` or `DynWin32CallError.getCleanupFailures(error)` (JS),
  resolve the native condition preventing closure, and call
  `error.retry_cleanup()` (Python) / `error.retryCleanup()` or
  `DynWin32CallError.retryCleanup(error)` (JS) — retrying closes retained
  resources without re-invoking the Win32 function.

---

## Related guides and samples

- [Flat Win32 JavaScript samples](../../samples/js/win32/README.md)
- [Flat Win32 and Classic COM Python sample](../../samples/python/win32/README.md)
- [JavaScript runtime guide](node/runtime-reference.md)
- [Python runtime guide](python/runtime-reference.md)
- [Classic COM usage guide](windows/classic-com-usage.md)
- [Flat Win32 contract architecture](../architecture/flat-win32-contracts.md)
