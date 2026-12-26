# Node.js and Electron runtime reference

For installation and a first call, see the
[`@microsoft/dynwinrt` quick start](../../../bindings/js/README.md#quick-start).

## Contents

| Topic | Sections |
| --- | --- |
| Getting started | [Overview](#why-use-this), [quick start](#quick-start), [apartments and cleanup](#apartments-and-cleanup) |
| Generated packages | [Runtime compatibility](#versioned-support-for-generated-winrt-packages), [module layout](#generated-module-layout), [tree shaking](#opt-in-tree-shakable-esm--on-demand-runtime-class-registration) |
| Values | [Plain arguments](#plain-arguments-to-low-level-calls), [generated values](#generated-winrt-values), [buffers](#buffers-and-byte-views), [lifetime scopes](#projected-lifetime-scopes) |
| Types and collections | [Boxing and unboxing](#winrt-object-auto-boxing-unbox-and-objectvalueview), [writable properties](#writable-property-companion-types-dts), [collections](#creating-winrt-collections) |
| Callbacks | [Implementations](#standalone-winrt-interface-implementations), [delegates](#complete-delegate-signatures), [subclassing](#composable-winrt-subclassing-and-protected-constructors), [threading matrix](#native-thread-callbacks--threading-matrix) |
| Async | [Cancellation, progress and disposal](#async-cancellation-progress-and-disposal), [DispatcherQueue loading](#system-dispatcherqueue-loading) |
| Windows App SDK | [Initialization](#windows-app-sdk-initialization), [desktop and WinUI interop](#desktop--winui-interop-helpers), [automatic Bootstrap](#opt-in-automatic-bootstrap) |
| Deployment | [Component DLLs](#custom-winrt-component-dlls), [Electron ASAR and bundlers](#electron-asar-and-bundler-compatibility), [Node SEA](#node-single-executable-applications-sea) |
| Other Windows APIs | [Classic COM](#classic-com), [flat Win32](#flat-win32-dll-exports) |
| Troubleshooting | [Runtime diagnostics](#runtime-diagnostics), [inspecting errors](#inspecting-errors), [platform support](#platform-support) |

## Why use this?

**Call Windows Runtime (WinRT) APIs from JavaScript — without writing a native addon.**

`dynwinrt` is a runtime library that lets your Node.js or Electron code call modern Windows APIs (WinAppSDK, Windows AI, notifications, file pickers, sensors, storage, networking, …) **directly from JavaScript / TypeScript**, with full IntelliSense, no MSBuild step, no C++ or C# project, and no per-Windows-version recompile.

If you've ever tried to call a Windows API from an Electron or Node app, you've probably run into one of these:

- **Writing a C++ `node-addon-api` addon.** Needs `node-gyp`, MSVC, Python, the right Windows SDK, and a CI matrix per Electron version.
- **Writing a C# addon via `node-api-dotnet`.** Needs the .NET SDK, a separate `csproj` build step, and a manually-maintained C# wrapper for every API surface you want to expose.
- **Waiting for a typed projection.** Some Windows APIs ship `.winmd` metadata months before any JavaScript-friendly projection appears in a published package.

`dynwinrt-codegen` reads the `.winmd` metadata that ships with the Windows SDK
and WinAppSDK ahead of time. The generated JavaScript registers the required
interface signatures, and `dynwinrt` resolves and invokes the COM vtables
dynamically at runtime. There is no native build step in the consuming Electron
or Node project. The same generated bindings can work across compatible
metadata revisions without rebuilding a native addon.

The runtime primarily targets **data-style WinRT APIs** (AI, storage, notifications, networking, globalization, …). It also supports WinUI `Application + Window` hosting through the generated `Application.create()` helper when the caller supplies an STA UI thread, an initialized Windows App SDK runtime, and application lifecycle. Unpackaged callers initialize the runtime with explicit `initWinappsdk(major, minor)` arguments, or `initWinappsdk()` after importing a configured generated package; see [Windows App SDK initialization](#windows-app-sdk-initialization). The helper resolves the framework resources from that package graph. It also enables Per-Monitor V2 DPI awareness on the UI thread.

## Quick start

`@microsoft/dynwinrt` is the **runtime**. You generate the typed bindings ahead of time with [`@microsoft/dynwinrt-codegen`](https://www.npmjs.com/package/@microsoft/dynwinrt-codegen), then import them at runtime:

```bash
npm install @microsoft/dynwinrt
npm install -D @microsoft/dynwinrt-codegen

# Generate a binding for Windows.Foundation.Uri
npx dynwinrt-codegen generate \
  --namespace Windows.Foundation \
  --class-name Uri \
  --output ./generated
```

```js
const { Uri } = require('./generated');

const uri = new Uri('https://example.com/path?q=1');
console.log(uri.host);                                // "example.com"
console.log(uri.port);                                // 443
```

## Apartments and cleanup

Ordinary WinRT calls lazily initialize an implicit multithreaded apartment
(MTA) via `CoIncrementMTAUsage` on first use; importing `@microsoft/dynwinrt`
stays passive. Call `roInitialize(RO_INIT_SINGLETHREADED)` (`0`) for STA threads
(such as WinUI 3), which remains valid even after earlier implicit-MTA WinRT
calls on the same thread, or `roInitialize(RO_INIT_MULTITHREADED)` (`1`) for
explicit MTA initialization (for example before `initWinappsdk()`). Same-mode
re-entry (`S_FALSE`, such as `roInitialize(0)` on Electron's STA main thread)
succeeds and balances with `roUninitialize()`, while requesting an incompatible
apartment model throws an error with `error.hresult === (0x80010106 | 0)`
(`RPC_E_CHANGED_MODE`) — hosts already initialized as STA must pass `0`, not
`1` or omitted. For scoped apartment lifetime, use `enterRoApartment(mode)`
(returns an explicitly disposable `DynWinRtApartment` supporting `dispose()`
and `[Symbol.dispose]()` for `using`; disposal is explicit rather than GC-driven).

**Apartment modes:** Both WinRT and Classic COM use `0` for STA and `1` for
MTA (the default), unlike Win32's `COINIT_MULTITHREADED = 0`. Prefer
`enterRoApartment(RO_INIT_MULTITHREADED)` or `enterComApartment(COM_APARTMENT_MTA)`
with `using` or explicit `.dispose()` on the creating thread before Worker exit.

For deterministic batch cleanup, use a [projected lifetime scope](#projected-lifetime-scopes).
This example uses the [quick start](#quick-start) bindings on an explicit MTA
thread. The scope releases the wrapper before the apartment closes, leaving
the host string usable:

```js
const { enterRoApartment, RO_INIT_MULTITHREADED } = require('@microsoft/dynwinrt');
const { Uri, withProjectedLifetimeScope } = require('./generated');

const apartment = enterRoApartment(RO_INIT_MULTITHREADED);
try {
  const host = withProjectedLifetimeScope(() => {
    const uri = new Uri('https://example.com/');
    return uri.host;
  });
  console.log(host); // example.com
} finally {
  apartment.dispose();
}
```

Match the host thread's apartment mode. For WinUI or an existing STA,
use `RO_INIT_SINGLETHREADED` instead. Close `IClosable` resources such as
streams explicitly, and await pending work before leaving the apartment.

Explicit WinRT (`enterRoApartment` / `roInitialize`) and Classic COM
(`enterComApartment` / `initializeCom`) leases on the same thread share one
apartment lifetime. Leaving the **last** lease clears cached activation factories,
disconnects Classic COM sinks, WinRT implementations, composition overrides and
element factory callbacks, then releases WinRT and Classic COM handles before
`RoUninitialize()` or `CoUninitialize()`. This includes unscoped handles and
callback arguments. Match manual calls with `roUninitialize()` and
`coUninitialize()` respectively. Handles do not become usable
again when you re-enter. The registry is weak: it does not prevent earlier GC
or replace explicit event unsubscription, `close()`, or lifetime scopes.
This includes managed COM objects, owned raw COM references, IMalloc allocations
and Automation containers created under an explicit lease. Pure Classic COM
scalar values and implicit MTA calls are unaffected. Inner leases do not drain
handles. Explicit release remains useful for earlier cleanup.

Final teardown throws and leaves the lease active during a synchronous
WinRT or COM sink callback, native argument conversion, a native borrow, or an active
`withByteView` lease. Retry after the call returns. Await outstanding
Classic COM completions, `invokeScheduled()`, `toPromise()` and `waitTerminal()` deliveries before
leaving. A terminal notification alone does not mean `toPromise()` has
collected the result. For a cancelled operation that still holds native
resources, await `waitTerminal()` before retrying.

A reference-bearing struct created before entry also joins the apartment
when a setter stores a reference or copies a reference-bearing struct into it.

Synchronous and asynchronous WinRT failures preserve their `.message` and attach
numeric `.hresult` (signed 32-bit Windows `HRESULT`, e.g. `0x80004002 | 0` for
`E_NOINTERFACE`) and string `.code` (`'GenericFailure'`, or `'ERR_WINRT_CANCELED'`
with `hresult === undefined` for `AsyncStatus::Canceled`; typed as `DynWinRtError`).

## Versioned support for generated WinRT packages

`@microsoft/dynwinrt/winrt-support/v1` is a separate CommonJS and ESM entry for
generated code. Importing it does not load the native addon. A package's
`lifetime.js` passes its own runtime and literal contract version once:

```js
const runtime = require('@microsoft/dynwinrt');
const { createWinrtSupport } = require('@microsoft/dynwinrt/winrt-support/v1');
const support = createWinrtSupport(runtime, 1, ['delegate-arrays', 'delegate-structs']);
```

`createWinrtSupport` runs `requireWinrtSupport(runtime, version, capabilities)`
before creating an isolated scope and composition domain. Request only the
native capabilities the package needs. The base check covers registration,
scalar conversion, activation and dispatch. `arrays` and `structs` cover
forward registration and conversion. `struct-fields` checks the bulk struct
methods and is required for direct field-array inputs. Custom `--import-name`
packages keep the per-field conversion path because they embed their helpers.
`uncounted-fill` checks `withoutFillCount()`
when a trailing UInt32 output is data rather than a fill count.
`implementations` checks interface plans
and controllers without requiring subclass composition. `delegates` checks callable
wrappers and identity; request `delegate-arrays` and `delegate-structs`
separately for managed handoff. `composition` checks override plans and
base slots. `async` and `progress` select their respective signature
constructors, while `scheduled` checks scheduled dispatch. Require
`array-release` or `full-methods` only when the corresponding fallback
is insufficient. The shim must supply its expected
version, not copy the installed `WINRT_SUPPORT_VERSION`. Cache the result
per package so types share tracking within that package only. The public
types match `lifetime.d.ts`; the remaining helpers are internal to generated
JavaScript. Newly generated standard packages require a runtime exposing this
subpath with matching internal helpers. Update the JS runtime alongside codegen
when regenerating bindings: temporary struct, array, reference and cast cleanup
now uses the package's support module. Older embedded packages and packages
generated with a custom `--import-name` still use embedded helpers.
Keep the same `--import-name` when adding
types to an existing package. For older inventories, including preview.25,
codegen verifies the import in the generated declarations. To switch runtimes,
regenerate the entire package in a clean directory.

### Generated module layout

Generated WinRT implementations use canonical namespace paths. Prefer the root
barrel for concise imports:

```js
const { Uri, Button } = require('./generated');
```

Use the canonical path when a deep import is needed:

```js
const { Uri } = require('./generated/windows/foundation/Uri.js');
const { Button } = require(
  './generated/microsoft/ui/xaml/controls/Button.js'
);
```

Legacy flat paths such as `./generated/Uri.js` are not generated. When metadata
contains duplicate short names, each canonical module keeps its native symbol
name while the root barrel uses a namespace-qualified name, such as
`AIFoundationEmbeddingVector` or `SemanticSearchEmbeddingVector`.

## Windows App SDK initialization

The existing `initWinappsdk` API returns `void`. Explicit version calls keep their
native/environment behavior; the optional third argument supplies the DLL path
without setting a process environment variable:

```js
const { initWinappsdk } = require('@microsoft/dynwinrt');
initWinappsdk(2, 5, bootstrapDllPath);
```

Generate bindings with `--winappsdk-version 2.5` and
[`--winappsdk-bootstrap-path PATH`](../../../tools/dynwinrt-codegen/README.md#packaged-windows-app-sdk-initialization),
accepting a DLL file or a directory such as `.winapp\bin`; repeat the option for
multiple inputs. Directories are searched recursively for the Bootstrap DLL
without following links or searching system/global package locations.
Architecture is read from each PE, and byte-identical duplicates are deduplicated.
Unsupported directory matches are reported and ignored; explicit unsupported
files, corrupt matches and directories with no supported DLL fail. Then the normal
generated package or type import registers configuration, without initializing anything:

```js
import { initWinappsdk, roInitialize } from '@microsoft/dynwinrt';
import { Application } from '@winapp/bindings';

roInitialize(0); // The application selects the UI apartment.
initWinappsdk();
// Create and run Application here.
```

CJS, ESM, proxy barrels and generated type subpaths share registration. Import the
generated module before calling the no-argument initializer; no extra setup
function, ROOT or config argument is required. Generated packages declare an
exact runtime peer dependency so the application and generated modules resolve
the same runtime installation. `npm pack` includes the DLLs, JSON configuration
and notices, and registration is marked as a side effect for bundlers. Runtime
paths are package-relative, independent of the working directory.

Bootstrap bundling requires `--import-name` to name an npm package exposing the
`/winappsdk` support entry point (the default is `@microsoft/dynwinrt`).
File imports and package subpaths are rejected, even when a later generation pass
omits the Bootstrap options. File-based runtime imports remain supported when
generating without Bootstrap bundling in a clean output directory.

Missing imported configuration, partial version arguments, conflicting product
versions or differing DLL payloads produce explicit errors. Identical bundles
can be registered by multiple generated packages. The codegen-support
`@microsoft/dynwinrt/winappsdk` subpath is internal to generated registration;
applications still call `initWinappsdk`, not a replacement initializer.

Explicit DLL paths take precedence over `WINAPPSDK_BOOTSTRAP_DLL_PATH`.
No-argument calls use the environment when set, otherwise the generated resource
for `process.arch`; invalid overrides fail rather than falling back. Existing
`initWinappsdk(major, minor)` calls do not consult registered packages.

For an opt-in filesystem search, call `findWinappsdkBootstrapDll({ major: 1,
minor: 8, arch: 'x64', searchRoots: ['.'] })` from `@microsoft/dynwinrt`.
All options are optional. It returns an absolute path or `null`, without loading
the DLL or changing `initWinappsdk` / `enterWinappsdk`. Version filters skip
unversioned paths. Verify the candidate before passing it as `bootstrapDllPath`.
See [search order and HRESULT hints](../troubleshooting.md#find-a-restored-bootstrap-dll-without-loading-it).

The native cache checks matching `major`, `minor`, `versionTag`, `minVersion`,
`options`, and recorded DLL payload digest; `shutdownWinappsdk()` calls
`MddBootstrapShutdown()` and clears the cached state so the runtime can be
reinitialized. `initWinappsdk(options)` also accepts a `WinAppSdkBootstrapOptions`
object (`{ major?, minor?, versionTag?, minVersion?, options?, bootstrapDllPath? }`)
with `WinAppSdkInitializeOptions` flags (`None`, `OnErrorDebugBreak`,
`OnErrorDebugBreakIfDebuggerAttached`, `OnErrorFailFast`, `OnNoMatchShowUi`,
`OnPackageIdentityNoop`). For explicit scoped lifecycle (including `using`),
call `enterWinappsdk(...)` to obtain a disposable `DynWinRtWinAppSdkContext`
supporting `resourcePriPath()`, `shutdown()`, `dispose()`, `[Symbol.dispose]()`,
and `disposed`.

### Desktop & WinUI interop helpers

Use the runtime to obtain a native value and the generated SDK's `projectAs`
to wrap it, even for a class without a public constructor:

```js
const { createGraphicsCaptureItemForWindow, getWindowNativeHandle, unwrapNativeValue } =
  require('@microsoft/dynwinrt')
const { GraphicsCaptureItem, projectAs, releaseProjected } = require('./generated')

// winuiWindow is a live WinUI Window. Its HWND is borrowed, not owned.
const raw = createGraphicsCaptureItemForWindow(getWindowNativeHandle(winuiWindow))
try {
  const item = projectAs(raw, GraphicsCaptureItem)
  try {
    const copy = unwrapNativeValue(item)
    copy.release() // independent of both item and raw
    console.log(item.displayName)
  } finally {
    releaseProjected(item)
  }
} finally {
  raw.release()
}
```

`unwrapNativeValue` (also available from `@microsoft/dynwinrt/winrt-support/v1`)
clones a live projected wrapper's native value or a raw `DynWinRtValue`.
Release the returned copy yourself. Released values, single-shot async operations
and native pointer storage cannot be unwrapped.

`createGraphicsCaptureItemForMonitor(hmonitor)`, `getDataTransferManagerForWindow(hwnd)`
and `getSystemMediaTransportControlsForWindow(hwnd)` also return owned values.
`showShareUiForWindow(hwnd)` opens the share UI. Use a nonzero borrowed handle
in the same formats as `initializeWithWindow`, on the window's UI thread.
`getWindowNativeHandle(window)` returns a `bigint`, not a `WindowId`.
`getForWindow(className, interopIid, hwnd, targetIid, vtableSlot)` takes two
`WinGuid`s and allows only `IGraphicsCaptureItemInterop` or
`IDataTransferManagerInterop` slot 3, or `ISystemMediaTransportControlsInterop`
slot 6. Use the named helpers for the default interfaces.

- `initializeWithWindow(obj, hwnd)` queries `IInitializeWithWindow`
  (`3E68D4BD-7135-4D10-8018-9FB6D9F33FA1`) on a generated wrapper (`{ _obj }`)
  or raw `DynWinRtValue` and calls `Initialize(hwnd)`. `hwnd` accepts `bigint`,
  a non-negative safe integer, or an Electron `Buffer`/`Uint8Array` of exact
  pointer width (`4` bytes on x86, `8` bytes on x64/ARM64).
- `getWindowIdFromWindow(hwnd)`, `getWindowFromWindowId(windowId)`,
  `getDisplayIdFromMonitor(hmonitor)`, `getMonitorFromDisplayId(displayId)`,
  `getIconIdFromIcon(hicon)`, and `getIconFromIconId(iconId)` dynamically resolve
  `Microsoft.Internal.FrameworkUdk.dll` (matching `Microsoft.UI.Interop.h`).
  Handle-to-ID helpers return structural `{ value: bigint }` objects matching
  generated `WindowId`/`DisplayId`/`IconId`; ID-to-handle helpers accept
  `{ value: bigint } | bigint | number` and return `bigint`. Calls fail closed
  with `DynWinRtError` (`hresult = 0x8007007E | 0`) if the Windows App SDK
  runtime is not initialized.

Importing generated configuration does not initialize COM or Bootstrap, and
`initWinappsdk` does not choose an apartment. The example's apartment-first order
is a conservative use of the documented Bootstrap prerequisite, not a claim that
the existing init-first examples fail on modern Windows. Package identity alone
does not make initialization a successful no-op.

The Bootstrap DLL is not the complete Windows App Runtime and is governed by the
Microsoft Windows App SDK license, not dynwinrt's MIT license. Runtime deployment
and redistribution as part of a qualifying application remain the producer's
responsibility. Without the generation options, existing Windows SDK-only output
and calls remain unchanged.

### Opt-in automatic Bootstrap

`@microsoft/dynwinrt/auto-init` checks Windows package identity before doing any
Bootstrap work. With identity it skips configuration discovery and Bootstrap DLL
lookup, reading, loading, and initialization. Without identity it calls the
existing no-argument `initWinappsdk()`, using the configuration registered by a
previously imported generated package. Configuration and native errors propagate.

CommonJS preserves the preparation order:

```js
const { roInitialize } = require('@microsoft/dynwinrt');
roInitialize(0); // The application chooses STA here.
require('@winapp/bindings'); // Registers the generated Bootstrap configuration.
require('@microsoft/dynwinrt/auto-init');
// Create and run the application here.
```

For ESM, use dynamic import after apartment/configuration preparation; static
imports run before the module body:

```js
import { roInitialize } from '@microsoft/dynwinrt';
roInitialize(0);
await import('@winapp/bindings');
await import('@microsoft/dynwinrt/auto-init');
// Create and run the application here.
```

With package identity, no generated configuration is needed just to skip.
The skip does not validate SDK deployment or readiness. Ordinary runtime and
generated-package imports remain passive (configuration registration is unchanged).
Explicit `initWinappsdk(...)`, including its no-argument form, never skips because
of identity. CJS and ESM share the same entry point, native runtime and registered
configuration; normal module caching applies, not initialization on every import
or a custom retry mechanism. Neither initializer chooses STA/MTA, initializes COM,
creates threads/message loops, or forces an SDK reload/version switch. The
application remains responsible for apartment and runtime lifetimes.

## Custom WinRT component DLLs

To resolve registration-free (regfree) third-party WinRT component DLLs via
`DllGetActivationFactory` fallback, register their directory explicitly before
activating classes from that component:

```js
const {
  addComponentDllDirectory,
  componentDllDirectories,
} = require('@microsoft/dynwinrt');

addComponentDllDirectory('C:\\path\\to\\components\\x64');
```

`addComponentDllDirectory(path)` is **process-wide**, **idempotent** (canonical
case-insensitive deduplication), and **irreversible** for the lifetime of the
process. Registered directories are searched in registration order via
`LoadLibraryExW(LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS)`
(and registered with `AddDllDirectory` so sibling dependencies resolve cleanly)
before falling back to standard `LoadLibraryW`. Invalid, missing, or non-directory
paths throw a `DynWinRtError` with the underlying Windows `hresult`.
`componentDllDirectories()` returns a snapshot of registered directories in
registration order.

When generating JavaScript bindings with `dynwinrt-codegen --native-dll-path PATH`,
validated x64/ARM64 component DLLs are copied into `_native/components/<arch>/`,
SHA-256 verified on first import of the generated package, and registered
automatically via `addComponentDllDirectory()`.

## Electron ASAR and bundler compatibility

`@microsoft/dynwinrt`'s native `.node` loader (`dist/index.js`), WinAppSDK
Bootstrap configuration resolver, and generated component DLL registrars are
Electron ASAR-aware and bundler-safe:

- **Electron `app.asar` unpacking**: Native binaries (`.node` addons and `.dll`
  files) cannot be loaded by Win32 `LoadLibrary`/`AddDllDirectory` from inside
  an `.asar` archive. Configure your packager's `asarUnpack` to unpack native
  binaries (for example `["**/*.node", "**/_native/**/*.dll"]`). When running
  from a real `.asar` archive file, `@microsoft/dynwinrt` resolves the real
  filesystem path under `<archive>.asar.unpacked` directly (using `original-fs`
  in Electron so ordinary physical directories named `*.asar` are unaffected)
  and fails closed with an explicit error if a bundled DLL remains packed inside
  `.asar`.
- **Bundlers (Vite / `electron-vite` / Rollup / esbuild / webpack)**:
  - Except for [Node SEA bundles](#node-single-executable-applications-sea),
    externalize `@microsoft/dynwinrt` and all of its subpaths (e.g.
    `external: [/^@microsoft\/dynwinrt(?:\/.*)?$/, /\.node$/]`) in Node and
    Electron main-process builds. `@microsoft/dynwinrt` uses Windows-only
    `createRequire` loading without nonexistent cross-OS optional package
    requires.
  - **Pure-JS generated WinRT packages** (generated without `--native-dll-path`
    or `--winappsdk-bootstrap-path`): safe to bundle directly with esbuild,
    Rollup, Vite, or webpack because generated WinRT CommonJS barrels
    (`index.js`) use static `require('./...')` string literals.
  - **DLL-carrying generated packages** (generated with `--native-dll-path`
    and/or `--winappsdk-bootstrap-path`):
    - **Default CommonJS output (`--module-format cjs`)**: externalize the
      generated package in your bundler (recommended, and **required for Node
      ESM bundles** because bundling the generated CommonJS registrars
      `_native_dlls.cjs` / `_winappsdk.cjs` into ESM fails on `require()` /
      `__dirname`). For **Node CJS bundles**, you may alternatively copy the
      generated package's `_native/` directory alongside the emitted CJS bundle
      (`<bundleDir>/_native/...`).
    - **Native ESM output (`--module-format esm`)**: emits pure ESM registrars
      (`_native_dlls.js` / `_winappsdk.js`) using static ES imports and
      `fileURLToPath(import.meta.url)` with scoped `package.json`
      `"sideEffects"` entries, so you can bundle and tree-shake generated
      classes directly into a Node ESM bundle while externalizing
      `@microsoft/dynwinrt` (and `@microsoft/dynwinrt/winappsdk`) and copying
      the generated package's `_native/` directory beside the emitted bundle.
    - In both formats, the registrars resolve `_native/` relative to the module
      or bundle directory and verify SHA-256 digests before registering or
      initializing DLLs; bundling without copying `_native/` fails closed with
      an explicit bundler diagnostic.

## Node Single Executable Applications (SEA)

For a standalone Windows app without `node_modules`, bundle the JavaScript
from `@microsoft/dynwinrt` into **both** the embedded CommonJS entry and any
separate Worker script (for example, with esbuild `--bundle --platform=node
--format=cjs`). Keep the matching native addon on disk, not in SEA assets:

```text
MyApp.exe
dynwinrt.win32-x64-msvc.node
worker.cjs
```

Copy the addon from the matching runtime release. Replace `x64` with `arm64`
or `ia32` for that Node executable's `process.arch`. The SEA loader checks
beside `process.execPath` first, then `dist/`, `node_modules/@microsoft/dynwinrt/dist/`
and `node_modules/@microsoft/dynwinrt-win32-<arch>-msvc/` under the executable
directory, before checking the bundle directory and its local packages.

```js
// Embedded entry
const { Worker } = require('node:worker_threads')
const { dirname, join } = require('node:path')
new Worker(join(dirname(process.execPath), 'worker.cjs')).on('message', console.log)
```

```js
// Worker source, bundled as worker.cjs
const { parentPort } = require('node:worker_threads')
const { getWindowsDirectory } = require('@microsoft/dynwinrt')
parentPort.postMessage(getWindowsDirectory())
```

## Plain arguments to low-level calls

`method.bindFactory(className, iid)` returns a `DynWinRtFactoryMethodHandle`
for a registered interface slot. The IID must match the registration. Call
`bound.invoke(args)` or a typed method such as `bound.invokeHstring(text)`
without a receiver. The handle stores only metadata; each call pins the
current apartment's cached factory until dispatch returns. Generated static
and activation methods use this path when available and fall back to scoped
factory acquisition on older runtimes. Composition still uses `invokeComposed`.

`DynWinRtMethodHandle.invoke` and `invokeAll` accept plain inputs alongside
`DynWinRtValue` wrappers. For example, a method taking `(HString, Int32)` can
use `method.invoke(obj, ['hello', 42])`. The declared type selects the native
value directly, without creating a JS wrapper for each primitive. Strings keep
their UTF-16 code units. Use `null` for object references and explicit wrappers
for GUIDs, WinRT arrays and FillArray buffers.

For a struct parameter, pass a `DynWinRtStruct` of the declared type or a
field array in metadata order, e.g. `create.invoke(factory, [[47, -122, 10]])`.
`DynWinRtStruct.fromFields(type, fields)` creates a reusable struct in one
call. Read it with `struct.toFields()` or read a returned value directly with
`result.toStructFields()`. Pass an expected struct type to either read method
to reject a mismatched schema before any fields are copied. Generated bulk
unpackers pass their expected type. Nested structs accept arrays or matching structs
and return nested arrays. Use booleans, numeric Char16 code units, `WinGuid`
objects and lossless strings; 64-bit integers read back as `bigint`. Reference
fields accept `null`, `DynWinRtValue` or projected objects and return owned
`DynWinRtValue` handles (including null handles). Release those handles
independently of the container. Generated bindings using the `struct-fields`
capability require a matching support module and native addon.

`DynWin32Function.invoke` (including functions from `DynWin32Unsafe.bind`)
also accepts mixed inputs, e.g. `mulDiv.invoke([6, DynWin32.i32(7), 2])`.
Use booleans for `bool32` and non-negative pointer-width integers for handles.
Like `DynWin32.handle(0n)`, `0` and `0n` pass zero bits even for non-nullable
handles, whereas `null` and `undefined` require `nullable: true`. Generic data pointers
accept `Buffer` or `Uint8Array` storage, or `null` when nullable. Supply enough
storage for the native call. Numeric addresses require `DynWin32Unsafe.pointer`;
use `DynWin32.wideString` for UTF-16 strings rather than guessing an encoding.
Resource and aggregate contracts still require explicit wrappers.

Both APIs require numbers within the declared integer range, with no rounding
or string coercion. For 64-bit integers use `bigint` or a safe integer `number`.

## Standalone WinRT interface implementations

Metadata-generated standalone WinRT interfaces expose `implementation(handlers)`
and `implement(handlers, ...additionalDescriptors)`. The latter creates a native
instance and returns `DynWinRtImplementationHandle<GeneratedInterface>`:

```js
const impl = IBackgroundTask.implement(taskHandlers, {
  interfaces: [[IStringable, textHandlers]],
})
try {
  impl.value.run(instanceView)
} finally {
  impl.dispose()
}
```

`.value` is a stable, lazily created typed primary view, managed by the handle.
`release()` releases its primary view and owner without disconnecting other
native references; `dispose()` (and `[Symbol.dispose]()` on both
`DynWinRtImplementationHandle` and `DynWinRtImplementation`) additionally
disconnects the object for deterministic `using` cleanup. Neither allows
`.value` to recreate a view afterward. The common pattern does not need
`releaseProjected(impl.value)`.
`GeneratedInterface.fromImplementation(impl)` remains the advanced,
independently owned view path; positional descriptors and raw native owners
remain supported. Low-level users must select an interface with
`value.cast(iid)` before invoking that interface's method handles: `toValue()`
returns the canonical `IInspectable`, not an arbitrary interface's vtable.
These are local, synchronous, non-agile WinRT objects, not COM class
registrations or OS background-task registrations.

The npm root also exports the low-level primitives for metadata-driven callers:

```ts
DynWinRtInterfacePlan.create(name, interfaceType, [
  { name: 'ToString', vtableIndex: 6, signature },
], requiredIids)

DynWinRtImplementation.create(plans, (interfaceIndex, vtableIndex, args) => {
  return [DynWinRtValue.hstring('implemented in JavaScript')]
}, runtimeClassName)
```

Plans must describe each complete interface, including every contiguous native
slot starting at 6. Required interfaces need separate plans. The dispatcher
receives `DynWinRtValue[]` and must return an array of **all** outputs in signature
order (`[]` for void). Fill-array inputs are capacities; their returned arrays
must have exactly that length. Async functions, promises, and thenable results
are unsupported. Dispatch errors fail the native call; `takeError()` returns and
clears the latest diagnostic, or `null` when there is none.

In this low-level callback API, incoming reference values own retained native
references. Forwarding the original native `args` array to a generated
`descriptor.dispatch(slot, args)` transfers the original inputs in unchanged
slots to the projection. Replaced inputs and values in caller-created arrays
are borrowed, even on failure.
Return the original `descriptor.dispatch` result array to the native bridge:
it releases generated boxes and array/struct carriers after copying the outputs,
including on conversion failure. A direct JS caller instead receives live results
and must release newly created values. Handles supplied by the handler remain
caller-owned in both cases.

A callback that rejects an input without retaining it should release
that `DynWinRtValue`, including on a throwing path. Waiting for garbage collection
can keep a delegate's event-loop resource alive. Conversely, a value deliberately
retained before throwing stays valid until explicitly released or collected.
This is not a requirement to release hidden arguments of generated typed
handlers: the generated adapters retain their own conversion/lifetime contract.

Low-level owner `release()` and garbage collection drop only its native reference.
Separately retained native values keep their callbacks alive. `disconnect()`
closes every view while retaining the owner reference; `dispose()` disconnects
and releases it, and both are idempotent. Disposing during a callback allows that
active invocation to finish safely. `isClosed` describes object-wide callback
disconnection, not merely whether this owner was released.

**Always dispose deterministically when handlers capture their owner or a native
view.** Such cross-runtime cycles cannot be collected by JavaScript alone.
Disposal breaks native callback roots; final reference cleanup runs on a later
event-loop turn. Cleanup TSFNs do not keep Node alive. Environment shutdown
disconnects all live implementations before releasing handler references, and
callbacks from other threads fail rather than touching the JS environment.

### Complete delegate signatures

Native delegates received by an implementation can be invoked with
`value.invokeDelegate(iid, signature, args)`. For repeated calls, cache a
`DynWinRtDelegateMethod.create(iid, signature)` and use its `invoke(value, args)`
method instead. Both query the metadata's concrete delegate IID, retain the
managed values for the call, and return all outputs in signature order (`[]` for void). Delegate
`Invoke` occupies `IUnknown` slot 3; do not register it as an ordinary slot-6
WinRT interface method. The IID and full signature must come from delegate
metadata, including concrete type arguments for generic delegates. This helper
uses only the WinRT call planner and performs no COM registration.
Existing `DynWinRtArray.toValue()` and `DynWinRtStruct.toValue()` arguments
remain supported. At delegate array and struct slots you may also pass
recursive JS lists of `DynWinRtValue` elements or fields: the signature
supplies their types and the native bridge owns the materialized container for
the call. A fill input supplies storage of the requested length, not a U32
capacity. Only callback handlers receive capacities.

Regenerate wrappers with the matching runtime to use complete delegate
signatures: arbitrary parameter counts, GUIDs, structs, return values, explicit
outputs, and pass/fill/receive arrays. `NameCreate(callback)` creates an owned
native value; `NameFromValue(value)` borrows a raw `DynWinRtValue` without
consuming it and returns an independently retained callable (or `null`).
Forward WinRT methods, properties, out parameters, arrays, generic collections,
and promises return projected callables (`NameCallable | null`) directly when
the delegate contract is supported, consuming the temporary raw handle and
retaining `._obj` so passing the callable back to WinRT keeps native COM
identity. Unknown or unsupported delegate contracts fail closed to raw
`DynWinRtValue | null`. Returned callable views participate in
`createProjectedLifetimeScope()` and can also be released with
`releaseProjected(view)`. Nested delegate views returned by a call (including
array elements) belong to the scope active at invocation. Receiving a delegate
or managed object in a standalone delegate callback does not give that scope ownership.
Reverse interface handlers continue to receive callable views. Delegate property
setters accept `null`, and generated methods, setters, events, `NameCreate`,
and constructors accept a callback, a projected `NameCallable`, an existing
`DynWinRtDelegate`, or its native value (overloaded constructors with the same
arity accept function callbacks and `NameCallable` views; use the named factory
to pass a raw `DynWinRtValue` without ambiguity). Callback shapes requiring the
newer ABI check for `createWithSignature` before registering with native code.
Regenerate with a matching addon for reference-array
(`DynWinRtValue.prototype.arrayValues`) and reference-struct
(`DynWinRtStruct.prototype.release`) handoff; an older addon is rejected when
the affected callback is created or invoked.
A callback returns its single output directly, or a named result object for
multiple outputs, with explicit outputs followed by the logical `result`.
If a delegate-valued output is named `then`, the generated field is `then_`
(with additional underscores if necessary) so the result is not a thenable.
An interface output accepts a projected wrapper or a raw `DynWinRtValue`
that supports the requested IID. The callable view still returns the projected
interface (or `null`). Passing a managed reference to a delegate borrows it;
the native call plan checks the IID and pins the reference during the call.
This does not consume the caller's value or create another JS-owned view.
Fill-array inputs are capacities; their returned arrays must match exactly.
This keeps dynwinrt's reverse-call projection rather than adopting PyWinRT's
tuple and mutable-buffer conventions.

`DynWinRtDelegate.createWithSignature(iid, signature, callback)` is the low-level
complete-signature factory. Its callback receives raw `DynWinRtValue` arguments
and returns one entry per output in signature order. Entries are normally
`DynWinRtValue` handles; **array and struct slots** also accept JS lists of
element or field handles recursively, letting Rust materialize and drop the
container without creating an extra JS owner. In the other direction, `value.arrayValues()` borrows an
array and returns independently owned elements, without creating a native
array wrapper in JS. It does not release `value`. The callback executes
synchronously on the creating thread; another native thread receives
`RPC_E_WRONG_THREAD`, with outputs cleared, without entering JavaScript.
Async functions, generators, promises, and thenable results are rejected.
A returned Promise's rejection is observed without awaiting it; the invocation
still fails synchronously. A thrown callback error retains its message at the
native caller.
Existing native WinRT async objects can be returned as native values; JavaScript
promises are not converted to them.

## Composable WinRT subclassing and protected constructors

Generated JavaScript/TypeScript projections support WinRT composable runtime
classes (`[Composable(..., Public | Protected)]`) and `[Overridable]` virtual
interfaces:

- **Structural subtyping across flat WinRT hierarchies**: Generated JS/TS
  classes are flat (they do not `extends` their WinRT base class). To keep
  every subclass (sealed, non-composable, composable, or `IClosable`)
  structurally assignable to every composable ancestor in TypeScript, `.d.ts`
  for composable classes emits a structural public instance type
  (`export interface Name`, or `export type Name = __NameInstance & _WinRtDisposable`
  when `IClosable`) separately from the composable subclassing constructor
  (`export declare const Name: typeof __NameComposable`, which carries
  `protected` constructor/override signatures and composable `dispose()` /
  `[Symbol.dispose]()`). Constructors (`new Name(...)`) and static methods
  returning `Name` (such as `createInstance(...)` or `fromValue(...)`) return
  `Name.Composable` (or `Name.Composable | null`), preserving `dispose()` and
  `using` while remaining structurally assignable to `Name` and all ancestor
  interfaces. Explicit `const x: Name = new Name()` annotations type `x` as the
  structural view without composable-only `.dispose()`; use inferred
  `const x = new Name()` or `Name.Composable` for `.dispose()` / `using`, or
  `releaseProjected(x)` when releasing a structurally typed view (note that
  `disposeComposition(x)` only disconnects native override controllers and does
  not release `x._obj`).
- **Protected constructors (`ProtectedComposition`)** emit `protected constructor(...)`
  in `.d.ts` (blocking direct `new Base()` at compile time) and throw `TypeError`
  at runtime when `new.target === Base`, while allowing subclasses to invoke
  `super(...)`. On classes that expose both public and distinct protected
  constructors, `.d.ts` emits all supported overloads (since TypeScript cannot
  mix `public` and `protected` constructor modifiers on one class) and direct
  calls to protected overloads fail closed at runtime via `new.target`.
- **Public composable classes (`PublicComposition`)** keep the zero-overhead
  direct path (`outer = null`) for `new Base(...)`, and automatically aggregate
  a native outer (`DynamicOuter` when overrides are present, or `GenericOuter`
  otherwise) when subclassed via `class Sub extends Base`.
- **Virtual method overrides & `super` base dispatch**: `[Overridable]` methods
  are emitted as `protected` base methods on the generated class calling
  `this._obj.castBase(IID_...)` with private `DynWinRtMethodSig.bindSlot(slot)`
  handles (immune to global IID registration order). Subclasses may use
  `protected override` or `override` and call `super.method(...)` across
  single- or multi-level inheritance chains. Un-overridden slots forward
  directly to the aggregated inner object via `libffi`.
- **Threading & synchronous callback contracts**: Composed outers with JS
  overrides are always owner-thread-only (`WinRtThreadingPolicy::OwnerThread`),
  blocking `IAgileObject` and `IMarshal` and failing foreign-thread invocations
  with `RPC_E_WRONG_THREAD`. Async functions, generators, accessors, Promises,
  and thenables are rejected fail-closed.
- **Deterministic disposal**: Override closures capture `this`, forming a
  cross-runtime JS ↔ COM cycle not visible to V8's GC. Composable classes
  expose `dispose()` (for non-`IClosable` classes without a colliding member)
  and `[Symbol.dispose]()` (`using sub = new MyPanel()`), which disconnect
  override callbacks (`RO_E_CLOSED`) and release `this._obj` deterministically.
  `lifetime.js` also exports `getCompositionOwner(instance)` (diagnostics via
  `isClosed`, `isAlive`, `takeError()`) and `disposeComposition(instance)`
  (override-only disconnect). Environment / Worker cleanup hooks disconnect
  all live composition controllers before TSFN teardown so Worker exit or
  termination never UAFs or hangs Node's event loop.

Low-level composition primitives: `DynWinRtMethodHandle.invokeComposed(...)`,
`DynWinRtValue.castBase(iid)`, `DynWinRtMethodSig.bindSlot(vtableIndex)`, and
`DynWinRtCompositionOwner` (`disconnect()`, `dispose()`, `[Symbol.dispose]()`,
`isClosed`, `isAlive`, `takeError()`).

## Native-Thread Callbacks & Threading Matrix

| API | Entry from a native background thread |
| --- | --- |
| JS `DynWinRtDelegate.create()` (void notifications) | Supported. `ManagedTsfn` queues work on the JS event loop. |
| JS `createWithSignature()` (results/out parameters) and `.implement()` | Owner thread only. |
| Python delegates and `DynWinRTImplementation.create(..., agile=True)` | Synchronous on the caller, acquiring the GIL on GIL-enabled builds. |
| Python generated `.implement()` and `agile=False` (default) | Owner thread only. |

Use notifications for `AudioGraph.QuantumStarted`, `ThreadPool` or `DeviceWatcher`
instead of polling. A foreign-thread `S_OK` means queued, not executed. The
queue holds 1,024 pending calls per delegate; a full or closing queue returns
`E_FAIL` without blocking. Keep handlers short. Do not rely on JS running
before the native callback returns or meeting a real-time audio deadline.

Generated input-only void callbacks receive `Byte[]` as a Node `Buffer`, not
a `DynWinRtArray`. An array of delegates, including closed generic delegates,
arrives as `Array<DynWinRtValue | null>`. An `IReference<T>` argument is
delivered as `T | null`, not as an `IReference_*` wrapper. No blocking cross-thread result bridge is
provided. The full-signature factory's cleanup TSFN does not keep Node alive.

Existing `on*` and `once*` subscriptions keep their notification arguments:
for example, `StringMap.onMapChanged` passes two raw `DynWinRtValue` handles.
For callbacks passed directly to `on*` or `once*`, the projection scope active
in the callback owns the native arguments. Node restores the subscription's
`AsyncLocalStorage` context, even for synchronous notifications. Register the
callback inside the scope that should own its arguments. Without a live scope
in that context, captured arguments stay live until you release them.
`releaseProjected(sender, args)` also removes those handles from an active scope.
To receive projected map/event objects instead, pass a delegate made by
`MapChangedEventHandler_String_StringCreate(callback)` to `onMapChanged`.

`DynWinRtDelegate.release()` deterministically drops the creator's native
reference, without disconnecting references retained by a native event source.
Event registration code must release its temporary `toValue()` result and the
creator in `finally` after the add call, on success and failure. A successful
event source owns the delegate independently until removal. Retaining a creator
in the same closure context as its native callback can otherwise form a
cross-runtime cycle and keep the delegate's referenced TSFN alive after
unsubscribe. Releasing the creator twice is harmless; `toValue()` after release
throws. This does not unref active event callbacks or force process exit.

For metadata whose native type is HRESULT, use `DynWinRtValue.fromHResult(code)`
(also available as `hresult(code)`)
or `DynWinRtArray.fromHresultValues(codes)` to preserve its semantic type,
especially for array parameters. Codes must be signed 32-bit integers (for
example, `0x80004005 | 0`). These factories do not change the existing `i32()`
or `fromI32Values()` behavior. Read results with `toNumber()` or `toI32Vec()`.

WinRT enums retain their metadata-declared `Int32` or `UInt32` backing type.
`DynWinRtType.enumType(name, names, values)` still defaults to `Int32`. For a
`UInt32` flags enum, pass `DynWinRtType.u32()` as the fourth argument; generated
bindings do this automatically. `enumValue()`, `getEnumValue()`, `getEnumInt()`,
and `toNumber()` preserve unsigned values up to `0xffffffff`. Unsigned enum
arrays and struct fields use the U32 accessors, while signed enums keep their
I32 accessors. The backing type also participates in generic interface IIDs,
including `IReference<T>` and collection IIDs. Regenerate wrappers and update
the runtime together when adopting this support.

Generated inputs for metadata-declared `UInt32` flags also accept the signed
32-bit bit patterns produced by JavaScript bitwise operators: for example,
`-1` is normalized to `0xffffffff`. This applies only to generated flags-enum
inputs. Plain UInt32 values, non-flags enums, and low-level factories remain
strict and reject negative, fractional, non-finite, or out-of-range values.

## Generated WinRT values

Unambiguous public WinRT activation metadata is projected as JavaScript constructors.
Parameterized and composable activations support idiomatic forms such as
`new Uri(base, relative)` and `new StackPanel()`. The generated static factory
methods remain available for compatibility.

Generated constructors and static calls borrow a factory for one call. The
runtime caches factories per thread and apartment and clears them before the
last managed apartment exits or the Windows App SDK shuts down. Regenerate
older wrappers to remove their class-static factory handles. Temporary boxes,
casts and packed inputs are released after the native call; passing an existing
wrapper or raw value does not transfer ownership. Generated array returns
release their native containers after extraction. Returned wrappers and raw
elements have independent lifetimes: release them with `releaseProjected`,
including when you supplied the destination elements to `getMany`.

Generated `IReference<T>` values use `T | null` in JavaScript. Native values,
`null`, and generated `IReference_*` wrappers are accepted as inputs.
Collection factories take arrays of these inputs, typed as
`(T | null | IReference_*)[]`, not a scalar or a `null` container.
Automatic JavaScript array and `Map` inputs box these elements in the same
way, including native PassArray arguments. Reads, iteration and returned
arrays contain `T | null`, never an `IReference_*` wrapper.
The same projection applies when `IReference<T>` appears inside a WinRT struct;
packing boxes the field automatically and unpacking returns the native value.

Generated `unpack*` helpers borrow their input. Returned object fields own
independent handles. If a later field, array element, or output slot fails to
convert, the projection releases the handles acquired for the unpublished
result in reverse order, including fields inside `IReference<T>` values.
Generated method calls also release their temporary
struct carriers, including those containing async operations.

### Buffers and byte views

Generated `Windows.Storage.Streams.Buffer` and `IBuffer` projections provide
both copied byte conversion and scoped zero-copy access. `fromBuffer()` accepts
a Node.js `Buffer` or `Uint8Array` (including subarrays and cross-realm
`Uint8Array` views, rejecting `SharedArrayBuffer` and detached buffers),
`toBuffer()` returns a new `Buffer` containing exactly `Length` bytes, and
`withByteView(callback)` borrows the backing `IBufferByteAccess` memory directly
as a `Uint8Array` for the synchronous duration of `callback`. Generated WinRT
methods, constructors, property setters, and collection helpers that accept
`IBuffer` also accept `Uint8Array` / Node.js `Buffer` directly (typed as
`IBuffer | Uint8Array`), allocating and deterministically releasing a temporary
native `IBuffer` handle on both normal return and exception paths without
leaking into `ProjectedLifetimeScope`.

Generated `Windows.Foundation.MemoryBuffer`, `IMemoryBuffer`,
`IMemoryBufferReference`, and classes implementing `IMemoryBuffer` also expose
scoped zero-copy `withByteView(callback)` backed by `IMemoryBufferByteAccess`.
While a view is active, `IClosable::Close()` and `[Symbol.dispose]()` fail
closed on the active buffer/reference (and on the parent `IMemoryBuffer` when
created via `createReference()`) until `withByteView()` exits:

```js
const winrtBuffer = IBuffer.fromBuffer(Buffer.from([0, 1, 255]))
const bytes = winrtBuffer.toBuffer() // copied Buffer

const sum = winrtBuffer.withByteView((view) => {
  view[0] = 42 // mutates the underlying IBuffer in-place
  return view[0] + view[1]
})
// `view.buffer` is detached immediately on callback exit

const mem = new MemoryBuffer(16)
mem.withByteView((view) => {
  view.set([1, 2, 3, 4])
})
mem.close() // allowed once withByteView exits
```

The root `withByteView(value, callback)` accepts either a raw `DynWinRtValue`
or a projected wrapper with a native `_obj` and uses the same scoped lease.
`fromBuffer()` and `toBuffer()` always copy. `withByteView()` rejects async and
generator functions, returned Promises/thenables (both at compile time in `.d.ts`
and at runtime), and callbacks that detach or transfer the scoped `ArrayBuffer`,
detaches the backing `ArrayBuffer` on normal return or throw before releasing
its native lease, and fails closed with an actionable error in runtimes that
disallow external `ArrayBuffer`s (such as Electron's V8 sandbox,
`napi_no_external_buffers_allowed`)—use `toBuffer()` for `IBuffer` in those
environments. Because N-API external `ArrayBuffer`s are detachable, a callback
can still call `ArrayBuffer.prototype.transfer()` before returning;
`withByteView()` detects this on exit, throws an error, and keeps the native
lease alive until V8 finalizes the transferred buffer (quarantining non-agile
COM leases in the finalizer so late COM `Close`/`Release` never runs on a
torn-down or foreign apartment while still unregistering `IMemoryBuffer`
close-guard tracking).

Pure-struct WinRT namespaces (such as `--namespace Windows.Foundation.Numerics --lang js`)
and standalone struct targets (`--namespace Windows.Foundation.Numerics --class-name Vector3 --lang js`)
generate standalone CommonJS `.js`, ESM `.mjs` barrel re-exports, and strict `.d.ts`
modules exporting each struct's TypeScript interface, `*_Type`, `pack*`, and `unpack*` helpers.

`DynWinRtArray` provides single-`memcpy` constructors and exports for all 10
numeric scalar TypedArrays (`fromInt8Array`..`fromBigUint64Array` and
`toInt8Array`..`toBigUint64Array`), and generated scalar array parameters accept
the matching TypedArray alongside plain JavaScript arrays.

Opt-in `DateTime` and `TimeSpan` helpers (`dateToWinrtDateTime`,
`winrtDateTimeToDate`, `winrtDateTimeToEpochMs`, `msToWinrtTimeSpan`,
`winrtTimeSpanToMs`, plus `WINRT_TICKS_PER_MILLISECOND`,
`WINRT_TICKS_PER_SECOND`, and `WINRT_EPOCH_OFFSET_TICKS`) convert between
JavaScript `Date`/milliseconds and the lossless 100ns-tick struct shapes
`{ universalTime: bigint }` / `{ duration: bigint }`.

### Projected lifetime scopes

Generated packages export `createProjectedLifetimeScope()` and
`withProjectedLifetimeScope(fn)` (backed by Node.js `AsyncLocalStorage`).
Prefer `withProjectedLifetimeScope(async (scope) => { ... })` for overlapping
concurrent async tasks so each async execution tree owns an isolated scope and
disposes via `disposeAsync()` on exit; WinUI/XAML hosts and synchronous callers
can also use `createProjectedLifetimeScope()` (or `using scope =
createProjectedLifetimeScope()` / `await using scope =
createProjectedLifetimeScope()` via `[Symbol.dispose]()` /
`[Symbol.asyncDispose]()`), for example before the native window and XAML core
are destroyed. Active scopes retain projected native values strongly for
deterministic LIFO release; `releaseProjected(...values)` accepts one or more
`WinRtObject` wrappers, raw `DynWinRtValue` handles, or `null`/`undefined`
(skipping `null`/`undefined` cleanly), releases each handle, and removes
released wrappers from any active scope. Projects that never create a scope do
not retain projected values. Direct runtime users can also release an individual
`DynWinRtValue` with `value.release()`. Repeated releases are harmless. A
released handle still reports `isNull()` for inspection, but passing it as a
WinRT input throws. To pass a nullable value, use `null` where supported or
a live `DynWinRtValue.nullValue()`.

Scopes also own raw `Object` results, including struct fields and
`--raw-object-returns`. Generated `IPropertyValue.unbox()` and `objectValueView`
track newly materialized `InspectableArray` children in the scope without
consuming the borrowed `unbox()` receiver. `IIterable[Symbol.iterator]()` acquires
its iterator immediately and releases it on completion, error, or early exit.
An explicit `first()` remains caller-owned. If `moveNext()` fails during
`next()`, the iterator releases only the element it could not return, not
previously yielded elements.

For component trees or long-lived object graphs, `scope.createChildScope()`
creates a detached child scope owned by `scope` that can be disposed in any
order relative to sibling scopes; disposing a parent scope recursively disposes
all remaining live child scopes (in reverse creation order) before releasing
the parent's own values. `scope.run(fn)` temporarily binds `scope` as the active
ambient scope without disposing it when `fn` returns. `scope.pendingAsyncCount`
and `scope.hasPendingAsync` report unsettled cancelled WinRT async operations
blocking disposal across the scope and its live descendants, and scope lifecycle
errors carry stable `.code` values exported on `ProjectedLifetimeErrorCode`
from the generated `lifetime` module (`DYNWINRT_SCOPE_DISPOSED`,
`DYNWINRT_SCOPE_LIFO_VIOLATION`, `DYNWINRT_SCOPE_PENDING_ASYNC`,
`DYNWINRT_SCOPE_ASYNC_TIMEOUT`). Generated WinRT JS packages also expose a
`./runtime` subpath (`_runtime.js`, `_runtime.mjs`, `_runtime.d.ts`) re-exporting
the configured `@microsoft/dynwinrt` runtime, including `sameWinrtObject(a, b)`
for canonical COM `IUnknown` identity comparison across `IUnknown`-backed
`DynWinRtValue` objects (WinRT objects, `IUnknown`-rooted WinRT delegates, and
COM interface wrappers carried in `DynWinRtValue`) while rejecting non-object
values and COM sidecar payloads.

Generated `Object` (`IInspectable`) and unsealed base-class returns
automatically project to the concrete generated runtime class via
`IInspectable::GetRuntimeClassName()` (backed by the generated lazy
`_runtime_classes.js` registry), consuming temporary raw handles and tracking
the concrete wrapper in the active `ProjectedLifetimeScope`. Boxed
`IPropertyValue` payloads and classes outside the generated package remain raw
`DynWinRtValue` handles so `.unbox()` / `unboxObject()` keep lossless
round-tripping. Sealed classes (`Uri`, `StorageFile`, etc.) skip
`GetRuntimeClassName()` for zero overhead. Because generated JS runtime classes
are flat wrappers rather than JS prototype subclasses, an auto-downcast unsealed
base-class return satisfies `x instanceof Button === true` and
`x instanceof Control === false` (use `Control.from(x)` or
`projectAs(x, Control)` if a `Control` wrapper is required). `_runtime_classes.js`
uses static `require()` thunks so complete generated packages bundle cleanly
with `esbuild`; Node's runtime `try/catch` tolerates deleted modules, whereas
static bundlers resolve `require()` paths at bundle time, so pruning tools (such
as `prune-winrt-bindings.js`) must prune deleted modules' `_runtime_classes.js`
lines alongside `index.js` before bundling with `esbuild`. Pass
`--raw-object-returns` (deprecated) to `dynwinrt-codegen generate` to disable
both `Object` auto-projection and unsealed base-class auto-downcasting while
migrating legacy code that calls `.release()` directly on `Object` returns or
relies on pre-W6-1 base-class `instanceof`.

### Opt-In Tree-Shakable ESM & On-Demand Runtime-Class Registration

For applications bundled with `esbuild`, Rollup, Vite, or Node SEA that want
zero-config tree-shaking without custom post-generation pruning scripts, pass
`--module-format esm` (and optionally `--runtime-classes on-demand`, which is
the default when `--module-format esm` is selected):

```bash
dynwinrt-codegen generate \
  --namespace Windows.Foundation --namespace Windows.Globalization \
  --lang js --module-format esm --output ./generated
```

- **Default (`--module-format cjs --runtime-classes eager`)** is unchanged for
  full backward compatibility.
- **`--module-format esm`** emits pure ES modules (`"type": "module"`,
  `"sideEffects": false`), direct static `export { ... } from './...js'`
  re-exports in `index.js` (no `__lazy` Proxy wrappers or `require()` calls),
  native `node:async_hooks` / `node:util` imports in `lifetime.js`, a pure ESM
  `./runtime` subpath (`_runtime.js` + `_runtime.d.ts` via `export * from ...`),
  and TypeScript declarations compatible with `moduleResolution: "NodeNext"` and
  `"Bundler"` (`verbatimModuleSyntax: true`, `skipLibCheck: false`).
- **`--runtime-classes on-demand`** removes all static `require()` / `import`
  class thunks from `_runtime_classes.js` so unused generated classes are
  completely tree-shaken out of bundles. Imported projectable classes
  self-register on module evaluation, and `registerRuntimeClass` /
  `registerRuntimeClasses([Button, Grid, TextBlock])` are re-exported from the
  root barrel so apps can explicitly pre-register concrete subclasses expected
  from dynamic `Object` or unsealed base-class returns without constructing them
  directly.
- Both flags apply to WinRT JavaScript generation (`--lang js`) and are
  persisted in `.dynwinrt-js-types` so incremental runs fail closed rather than
  mixing incompatible module formats or registration modes.

```ts
import {
  Button,
  IStringable,
  StackPanel,
  XamlReader,
  projectAs,
  releaseProjected,
} from "./generated/index.mjs";

const panel = XamlReader.load(xaml) as StackPanel; // panel instanceof StackPanel === true
const btn = panel.findName("ResetButton") as Button; // btn instanceof Button === true
const stringable = projectAs(panel, IStringable);
releaseProjected(stringable, btn, panel, null);
```

Use `wrapper.as(Type)`, `Type.from(value)`, or `projectAs(value, Type)` to
explicitly cast/borrow a raw value or wrapper as a generated runtime class or
interface view. A failed QueryInterface is reported as an error.

### WinRT `Object` auto-boxing, `.unbox()`, and `objectValueView()`

Generated `Object`/`IInspectable` input positions (method parameters, property
setters such as `button.content = 'Click me'`, `PropertySet.insert`, `Object[]`
arrays, and constructors) accept `WinRtAutoBoxable` (`WinRtObject |
DynWinRtValue | null`, `boolean`, `string`, `WinGuid`, `Date`, numeric
`TypedArray`s except `Int8Array`, `WinRtPropertyValue`, and non-empty
homogeneous arrays of `boolean`/`string`/`WinGuid`/`Date`), deterministically
releasing temporary boxed handles in `finally`. Plain JavaScript `number` and
`bigint` values are still rejected at compile time and runtime so numeric WinRT
types are never guessed — box them explicitly with `toWinrtObject(value,
PropertyType.*)` or `typedPropertyValue(...)`.

Unbox `IPropertyValue` handles with `value.unbox(options?)` (on `DynWinRtValue`
and generated `Windows.Foundation.IPropertyValue`), standalone `unboxObject()`,
or live `objectValueView(map)`:

```js
import {
  PropertyType,
  objectValueView,
  toWinrtObject,
  typedPropertyValue,
  unboxObject,
} from '@microsoft/dynwinrt'

const boxedPort = toWinrtObject(8080, PropertyType.UInt32)
const port = boxedPort.unbox() // 8080
const preserved = boxedPort.unbox({ preserveType: true }) // WinRtPropertyValue(UInt32, 8080)

const view = objectValueView(propertySet)
view.set('host', 'localhost')
view.set('port', 8080, PropertyType.UInt32)
view.set('scale', typedPropertyValue(PropertyType.Single, 1.5))
const host = view.get('host') // 'localhost'
```

`unboxObject(value, { preserveType? })` and `value.unbox(options?)` borrow
their argument and support all 37 language-neutral
`Windows.Foundation.PropertyType` values: numeric scalars, `Boolean`, `String`,
`Char16`, `Guid`, `DateTime` (`{ universalTime: bigint }`), `TimeSpan` (`{
duration: bigint }`), `Point`, `Size`, `Rect`, recursive `InspectableArray`,
and all corresponding `*Array` types. Passing `{ preserveType: true }` returns
exact TypedArrays for numeric arrays and frozen `WinRtPropertyValue` tags for
ambiguous scalar/geometry/other-array types so `toWinrtObject()` restores the
exact `PropertyType`. `null` stays `null`, Classic COM payloads fail closed,
non-`IPropertyValue` `DynWinRtValue`s and already-projected `WinRtObject`
wrappers are returned unchanged preserving identity, and payloadless kinds
(`Empty`, `Inspectable`, `OtherType`, `OtherTypeArray`) throw.

`WinRtObject` is the primary structural interface for generated WinRT wrappers
(`DynWinRtObject` and `DynWinRtObjectInput` remain exported as `@deprecated`
aliases).

`toWinrtObject(value, propertyType?)` never guesses ambiguous WinRT numeric
types: plain JavaScript `number` and `bigint` values require an explicit
`propertyType` or `typedPropertyValue(propertyType, value)`. Unambiguous inputs
(`null`, `DynWinRtValue` objects, projected WinRT wrappers, `boolean`, `string`,
`WinGuid`, `Date`, numeric TypedArrays except `Int8Array`, and non-empty
homogeneous arrays of `boolean`/`string`/`WinGuid`/`Date`) box without
`propertyType`.

`objectValueView(map, { preserveType? })` validates via `QueryInterface` that a
generated map wrapper implements `IMap`/`IMapView<String | Guid, Object>` (such
as `PropertySet`, `ValueSet`, `IPropertySet`, or `DeviceInformation.properties`),
unboxes on read, boxes via `toWinrtObject()` on write, and exposes `view.raw`
for native access.

Generated WinUI `IElementFactory` bindings expose `IElementFactory.create()`.
It creates a synchronous, UI-thread factory backed by JavaScript
`getElement`/`recycleElement` callbacks. Call `releaseCallbacks()` on the
returned factory after clearing its ItemsRepeater source so JavaScript item
state can be released before the native repeater is destroyed.

`DynWinRtValue.createVector()` objects implement `IObservableVector<T>` in
addition to `IIterable<T>`, `IVector<T>`, and `IVectorView<T>`. Mutations emit
the standard `VectorChanged` collection-change notifications. Generated
`IObservableVector<T>` and `IObservableMap<K, V>` projections flatten
`IVector<T>` / `IMap<K, V>` methods, properties, and `[Symbol.iterator]`
directly onto the observable wrapper (while preserving `asVector()` / `asMap()`
for compatibility; because `IObservableVector<T>.create()` returns a single
`IObservableVector<T>` wrapper, `v instanceof IObservableVector_<T>` is `true`
and `v instanceof IVector_<T>` is `false` — call `v.asVector()` if an
`IVector_<T>` instance is needed). Non-`[Flags]` generated enums define
non-enumerable reverse name lookups (`MyEnum[value] -> 'MemberName'`) backed by
exact literal reverse keys in `.d.ts` without altering `Object.keys()` /
`Object.entries()` / `for..in`, and generated `on<Event>` declarations emit the
widened delegate/raw union overload followed by the clean plain-callback
overload so both inline contextual typing and `Parameters<Obj['onEvent']>` work
strictly.

### Writable property companion types (`.d.ts`)

Every non-static-only generated WinRT runtime class emits an additive,
zero-runtime-cost TypeScript interface `<ClassName>WritableProps` in its `.d.ts`
module and re-exports it as `export type { <ClassName>WritableProps }` from the
root `index.d.ts` barrel:

- Contains only **writable instance properties** (excluding readonly properties
  and static properties), marked optional (`prop?: SetterType`) using the exact
  setter parameter type (`WinRtAutoBoxable` for `Object` setters, nullable
  `IReference<T>` unions, `IBuffer | Uint8Array`, etc.).
- Derived classes extend their nearest generated ancestor's companion interface
  (`export interface TextBlockWritableProps extends FrameworkElementWritableProps`),
  using a collision-safe local mapped omit helper if a derived class shadows a
  base property with a different type or readonly getter. Classes with no own
  writable properties emit an empty interface (`export interface UriWritableProps {}`
  or `extends BaseWritableProps {}`) so generic prop-extraction helpers work
  uniformly.
- Static-only utility classes (`PropertyValue`, `CryptographicBuffer`, etc.) do
  not emit `*WritableProps`, and generated `.js` / `.mjs` files are unchanged.

### Creating WinRT collections

Generated methods accept JavaScript arrays for `IVector<T>`, `IVectorView<T>`
and `IIterable<T>`, and JavaScript `Map` values for `IMap<K,V>`,
`IMapView<K,V>`, and `IIterable<IKeyValuePair<K,V>>`. Generated `IMap_*.create()`
accepts either a JavaScript `Map` (`IMap.create(map)`) or parallel `(keys, values)`
arrays. Standalone interfaces such as `IPropertySet` flatten their transitive
required interfaces (`IMap<String, Object>`, `IObservableMap<String, Object>`)
so they expose full map and event ergonomics directly. A map-view input is an
independently owned snapshot obtained through `getView()`, not a query for
another interface on the mutable map. All collection reference inputs also
accept `null`, but not `undefined` or an omitted argument. Empty arrays/maps
create non-null collections.

**Strict TypeScript consumers:** generated `.d.ts` files mark documented-null
Windows SDK returns, `Try*` methods, `contract_nullable_outputs`, `Object`
returns, delegates, `IReference<T>`, and collection references as `| null`. Check
for `null` before dereferencing nullable results. A map's `get()` distinguishes
a present `null` from a missing key's `undefined`; `at()` similarly returns
`undefined` only outside the vector's range. Collection factories still
return non-null wrappers, and array containers remain non-nullable.
Map `get()` uses separate `HasKey` and `Lookup` calls, so it is not atomic
against concurrent native mutation; a lookup failure still propagates.

`DynWinRtValue.createVector(items, elementType)` and
`DynWinRtValue.createMap(keys, values, keyType, valueType)` keep their public
signatures. They validate element identity, native layout, ownership, and the
complete set of closed collection IIDs before creating a native object.
These limits apply to **producing** collections, including generated input
conversions, not to consuming collections returned by Windows.

| Element / key / value | x64 | ARM64 | i686 |
|---|---|---|---|
| Boolean, integers (including I64/U64), F32, F64, Char16, GUID, enum, HRESULT | Supported | Supported | Supported |
| HSTRING; owned nullable interface/object references | Supported | Supported | Supported |
| Validated POD structs (any size, nested, HFA, or padded) in vectors and maps | Supported | Supported | Supported |
| Validated non-POD structs recursively containing `HSTRING` and/or COM references | Supported | Supported | Supported |
| Empty structs, arrays/open generics, or zero-IID interface fields | Rejected | Rejected | Rejected |

Single-word scalars, `HSTRING`, COM references, and target-compatible
single-word non-HFA POD structs use the word fast path; top-level
`f32`/`f64`/`GUID`, x86 `i64`/`u64`, ARM64 HFAs, multi-word or indirect POD
structs, and all non-POD structs use contiguous `Layout`-aligned storage and
cached libffi by-value vtable closures (see
[WinRT dynamic collection producers](../../architecture/winrt-collections.md)).

Structs and typed enums require exact type identity, not a matching byte size
or shape. Scalars require the matching value variant, except U16 inputs for
Char16, I32 inputs for signed enum/HRESULT, U32 inputs for unsigned enum, and
range-checked I32 inputs for I8/U8/Char16. For example, I32 `255` is accepted for
U8; I32 `257` throws instead of wrapping. Reference inputs (and non-null COM
fields inside structs) are retained and queried for the declared IID; an
incompatible interface throws, while a null reference remains null.

For structs and floating scalars, vector `IndexOf` and map key operations
compare metadata-declared leaves by value, including nested fields, and ignore
padding. `HSTRING` fields compare by string content, COM reference fields
compare by pointer identity, and floating values use numerical equality: `+0`
and `-0` match, while NaN does not match even the same NaN bits. This also
applies to collection views; a NaN-containing key is not found by lookup.
Stored bits are not normalized.
Map construction uses the same comparison as `Insert`: the last value for an
equal key wins, retaining the first key's bits and iteration position.

The JavaScript helpers use validated typed core factories. Rust callers can use
the safe `create_vector_from_values` / `create_map_from_values` factories for
the same checks. The metadata-free Rust `create_value_vector`, `create_vector`,
and `create_map` constructors require `unsafe`: callers must prove the native
ABI, ownership, element types, and complete IID set themselves.
The metadata-free `create_value_vector` retains packed-byte equality, including
padding, rather than metadata-directed field equality.

## Async cancellation, progress, and disposal

Generated WinRT async methods accept an optional `AbortSignal`, and
`WithProgress` operations expose `.progress(cb)`, `.cancel(options?)`, and
`.waitTerminal(timeoutMs?)` (raw async `DynWinRtValue` objects also expose
`cancel(options?)`, `isTerminal()`, and `waitTerminal(timeoutMs?)`).
`WithProgress` defers native completion attachment to a microtask so `.progress(cb)`
chained in the same turn (even after `.toPromise()`) registers `put_Progress`
before `put_Completed`, and fans out multiple `.progress()` listeners through one
native progress handler. Calling `AbortController.abort()` or `op.cancel()`
disables further native progress queueing and requests `IAsyncInfo::Cancel()`.
`await op` / `await op.toPromise()` settles only after the native `Completed`
callback fires (rejecting with `signal.reason` when aborted via `AbortSignal`,
or an error with `code === 'ERR_WINRT_CANCELED'` when cancelled directly), so
closing parent `IClosable` resources after `await` runs after cooperative native
work has finished. For non-cooperative native operations that ignore `Cancel()`,
`op.cancel({ force: true })` detaches the Promise immediately while keeping
native COM ownership alive until completion and letting
`op.waitTerminal(timeoutMs?)` (accepting finite `0 <= timeoutMs <= Number.MAX_SAFE_INTEGER`)
track native completion without blocking the event loop; releasing an unobserved
async handle fails closed (`isTerminal() === false`). `DynWinRtValue` also
exposes `asyncId()`, `asyncStatus()` (matching exported `AsyncStatus`:
`Started`, `Completed`, `Canceled`, `Error`), and `asyncErrorCode()`, and
generated `WinRTAsyncWithProgress` operations expose read-only `id`, `status`,
and `errorCode` getters (cached across post-settlement release).
`ProjectedLifetimeScope.dispose()` and final apartment teardown fail closed
while a cancelled operation is still winding down (use
`await scope.disposeAsync(timeoutMs?)` or `await using scope = createProjectedLifetimeScope()`
to drain asynchronously). Calling `onProgress()` after an operation has already
reached a terminal state or been cancelled is a no-op.

Generated `IClosable` and every projected WinRT class implementing `IClosable`
expose `[Symbol.dispose]()` to close and release the native handle (guarded at runtime when
`Symbol.dispose` is available, compatible with both `ES2022` and
`ESNext.Disposable` TypeScript targets) for `using resource = ...`.
Explicit `close()` only closes. Disposal skips already released handles and
rethrows close errors after cleanup, except that an active `withByteView`
lease leaves the handle live so disposal can be retried after the view exits.

Synchronous WinRT void delegates (`DynWinRtDelegate.create`, generated event
handlers, and `onProgress`) reject `async`/generator callbacks at registration
time and reject returned Promises/thenables safely; cross-thread `ManagedTsfn`
callbacks preserve Node.js `AsyncLocalStorage` identically to same-thread
callbacks.

### System DispatcherQueue loading

The system DispatcherQueue helper resolves
`CoreMessaging.dll!CreateDispatcherQueueController` only when it needs to create
a current-thread queue, loading the DLL from the Windows system directory.
Capturing an existing queue skips that resolution. A successful resolution
retains the module for the process lifetime so controllers and callbacks remain
valid; DLL or export failures are reported at queue creation and can be retried.
Importing the root or `/com` entrypoint does not load CoreMessaging for this
helper. Apartment, message-pumping, and shutdown requirements are unchanged.
This is not a general older-Windows compatibility or addon feature-isolation
guarantee.

For any WinRT async action or operation converted to a Promise via
`toPromise()`, the completion callback only signals completion and schedules
`GetResults` on the originating JS thread (via the registered WinUI
`DispatcherQueue` when active, or Node's shared async dispatcher otherwise).
Keeping the native async handle on its owning thread preserves apartment and
UI-thread affinity for both void actions and data-returning operations and
returns results directly in the JS thread's apartment.

`npm run test:imports` checks every `.node` file in `dist` directly, including
x64 and ARM64 artifacts, without loading it or requiring Visual Studio discovery
or `dumpbin`. It rejects CoreMessaging DLL imports (including ordinal imports)
and named CreateDispatcherQueueController imports in both ordinary and
RVA-based delay-import tables. Malformed tables, legacy VA-based delay
descriptors, and unknown delay-descriptor flags fail explicitly rather than
being ignored. The separate optional-Win32 eager-import check remains
ordinary-import-only.

The same test measures root and `/com` imports in separate fresh processes with
a 10-second limit. Loaded-DLL reports omit network enumeration and DNS on Node
versions that support `process.report.excludeNetwork`; failures include
report/import phase timings.

## Classic COM

Classic COM is a preview under active development. It keeps the WinRT root API
unchanged and uses three isolated subpaths:

- **`@microsoft/dynwinrt/com`** (Tier 1 safe): `initializeCom` /
  `enterComApartment` / `coUninitialize`, `projectAs`, `getErrorInfo`,
  `getRunningObjectTable`, `coGetObject`, branded
  Win32 handle types (`DynComHandle<Tag>`, `HWND`/`HICON`/`HBITMAP`/...,
  `asHwnd`/`asHandle`, `HwndInput` accepting Electron `Buffer` on `HWND` only),
  and managed POD/Automation/OLE/handle/sink/dispatch-result types.
- **`@microsoft/dynwinrt/com/abi`** (Tier 2 codegen ABI): validated dynamic ABI
  plumbing (`DynCom`, `DynComType`, `DynComMethodSig`, `DynComInterface`,
  `DynComMethodHandle`, `DynComBorrowedCopyPlan`) imported internally by safe
  generated COM modules. Never exposes raw memory or manual ownership adoption.
- **`@microsoft/dynwinrt/com/unsafe`** (Tier 3 strictly unsafe; permanent
  `/com/unsafe/raw` re-export alias): `DynComUnsafe`, `DynComUnsafeInterface`,
  and aligned raw primitives (`DynComRaw`, `DynComRawCleanup`,
  `DynComRawMemory`, `DynComRawPointer`, `DynComRawOwnedComPointer`,
  `DynComRawStructLayout`, `DynComRawUnionLayout`).

Generated coclasses default to in-process activation. Pass `DynComClsCtx.LocalServer`
to a constructor for a registered out-of-process server. In a COM apartment,
`getRunningObjectTable()` and `coGetObject(displayName, iid)` return managed
values; call `release()` when finished. Use only trusted display names because
binding can launch a server.

```js
const { COM_APARTMENT_MTA, enterComApartment } = require('@microsoft/dynwinrt/com');
using apartment = enterComApartment(COM_APARTMENT_MTA);
```

Use `COM_APARTMENT_STA` for STA. If using `initializeCom` or `DynCom.initialize`
instead, balance each success with `coUninitialize()` on the same thread.

For late-bound Automation, `new DynComDispatch(value)` from `/com` owns an
independent `IDispatch` view. Use `call`, `get`, `put` or `putRef` by name,
for example `dict.put("Item", "value", "key")`. Release the helper and each
non-null `call`/`get` result with `using` or `release()`. Explicit variants
and SAFEARRAY inputs remain yours. See [Automation examples](../windows/classic-com-usage.md#9-automation-values).

`DynComVariant.vt` (alias of `vartype`) exposes the numeric Automation tag.
Use the matching accessor; these values do not coerce to ordinary numeric tags:

| Constructor | Accessor | Representation |
| --- | --- | --- |
| `date(-1.25)` | `toDate()` | Raw OLE DATE number, strictly between -657435 and 2958466, not a JavaScript `Date`. |
| `currency(-12345n)` | `toCurrency()` | Signed 64-bit `bigint` in ten-thousandths of a currency unit. |
| `decimal(2, true, 0, 123n)` | `toDecimal()` | `DynComDecimal`: scale 0–28, boolean sign (`true` is negative), unsigned 32-bit `hi32` number and unsigned 64-bit `lo64` bigint forming the 96-bit magnitude. |
| `error(-1)` or `missing()` | `toError()` | Signed 32-bit SCODE. `missing()` is `VT_ERROR` with `DISP_E_PARAMNOTFOUND` for an omitted Automation argument. |

`DynComPropVariant` vector constructors take arrays. Use `toNumbers()` for
`i8Vector` through `u32Vector` and `f32Vector`/`f64Vector`, `toBigints()` for
`i64Vector`, `u64Vector` and `filetimeVector`, `toBools()` for `boolVector`,
and `toStrings()` for `stringVector`. `guidVector` accepts `WinGuid[]`;
`toGuids()` returns `WinGuid[]` and `toGuidStrings()` returns strings.
The accessors copy the elements and reject mismatched tags.

Match `DynComFormatEtc.hglobal`, `.file` or `.stream` (clipboard format,
optional aspect and index) with the corresponding `DynComStgMedium`:

| Constructor | `tymed` | Accessor |
| --- | --- | --- |
| `hglobal(bytes)` | 1 | `toBuffer()` returns a copy. |
| `fromOwnedFile(absolutePath)` | 2 | `filePath()` returns the owned path. **Final release deletes the file.** Only transfer a disposable file you own. |
| `fromStream(value)` | 4 | `toStream()` returns an independently owned `DynWinRtValue` for `IStream`. Use and release it on the owning COM apartment thread. |

Use `using` or call `release()`/`dispose()` on the medium before leaving the
apartment. A stream source must be an apartment-bound managed COM value without
a subsystem dependency. `GetDataHere` remains limited to caller-owned HGLOBAL
storage. `SetData` borrows the medium without transferring ownership.

Generated safe COM bindings emit typed POD wrapper classes with named field
accessors, live nested/array sub-views, and read-only `cbStruct` enforcement,
and implement `release()`, `dispose()`, and `[Symbol.dispose]()` (`using`).
When complete safe projection fails, codegen automatically emits an isolated
`*Unsafe` v2 companion under `generated/com/unsafe/` with direct pointee and
`CountConst` inputs, required `{ ownership }` / `{ cleanup }` / `{ outputs }`
options, anchored `UnsafeOwnedPointer.view()`, dedicated `UnsafeOwnedHandle`,
inline `InterfaceReplacement` with pre-dispatch rollback, and one-shot
`UnsafeFailureOutput.take()`. `COM_MANIFEST_VERSION = 8` and
`UNSAFE_SUPPORT_SCHEMA_VERSION = 14`.

See the repository's
[Classic COM usage guide](../windows/classic-com-usage.md) for
codegen, coverage, POD/handle branding, `using` disposal, Automation, and
`*Unsafe` v2 examples.

## Flat Win32 DLL exports

Flat Win32 bindings invoke DLL exports described by `Windows.Win32.winmd` while
keeping the `@microsoft/dynwinrt` package root WinRT-only across three isolated
subpaths:

- **`@microsoft/dynwinrt/win32`** (Tier 1 safe): `DynWin32`,
  `DynWin32Resource`, `DynWin32NativeStruct`, `DynWin32SubsystemContext`,
  `DynWin32CallError`, branded handle helpers, and subsystem initializers.
  Both `DynWin32Resource` and `DynWin32SubsystemContext` implement
  `[Symbol.dispose]()` (`using`) alongside idempotent `close()`.
- **`@microsoft/dynwinrt/win32/abi`** (Tier 2 codegen ABI): validated call-plan
  binding (`DynWin32Function`, `DynWin32CallResult`, layout/struct plumbing)
  imported internally by safe generated Win32 modules. Never exposes raw
  pointers or manual unsafe binding.
- **`@microsoft/dynwinrt/win32/unsafe`** (Tier 3 strictly unsafe):
  `DynWin32Unsafe` (`bind`, `pointer`, `pointerAddress` for data/struct
  pointers only, rejecting by-value `nativeStructValue` aggregates) and MAPI
  utility initialization. Never imported by Tier 1 or safe generated Win32
  modules.

For a synchronous `WNDENUMPROC` (return `0` to stop):

```js
const { DynWin32Unsafe: unsafe } = require('@microsoft/dynwinrt/win32/unsafe')
const cb = unsafe.createCallback({ parameters: ['handle', 'pointer'], returnType: 'bool32' },
  (hwnd, data) => 0)
try {
  // Pass unsafe.pointer(cb.address) to a bound EnumWindows call.
  // cb.takeError() returns and clears the last handler error, or returns null.
} finally {
  cb.dispose()
}
```

Keep `cb` alive and unregister and drain native callers **before** `release()`,
`dispose()` or `using` scope exit. Never reuse a saved address. Only the owner
thread runs JS; other threads and handler errors return `fallback` (default
zero). Use `bigint` for handles, pointers and 64-bit integers, and `number`
for other scalars. See [callback limits](../../architecture/flat-win32-contracts.md#unsafe-reverse-callbacks).

For synchronous, non-interactive Windows DPAPI protection:

```js
const { protectData, unprotectData } = require('@microsoft/dynwinrt/win32')
const blob = protectData(Buffer.from('example'), { description: 'settings' })
const { data, description } = unprotectData(blob) // Buffer and 'settings'
```

Inputs accept `Uint8Array` or `Buffer`. Supply the same optional `entropy`
bytes in both options objects. Protection defaults to `DpapiScope.CurrentUser`;
`scope: DpapiScope.LocalMachine` lets other users on the computer decrypt
with the same entropy. Descriptions are not secret and return `null` when
empty or omitted.

On `@microsoft/dynwinrt/win32`, `readClipboardText(ownerHwnd?)` returns a
string (including `''`) or `null` when text is unavailable. `writeClipboardText(text, ownerHwnd?)`
replaces **all formats**; `clearClipboard(ownerHwnd?)` removes them. Pass a
live `window.hwnd`, a managed HWND, or omit the owner. These synchronous
helpers reject embedded NUL on write, malformed UTF-16, and blocks over
64 MiB including the terminator. A failed write after emptying can lose the old contents.

The safe `/win32` entrypoint also exposes `DynWin32MessageWindow` and helpers
for tray applications. `loword` and `hiword` extract bits 0–15 and 16–31;
`signedLoword` and `signedHiword` interpret them as signed screen coordinates.
All four accept a `bigint` or safe integer and return a `number`.

For global hotkeys, call `win.subscribe(0x0312)` (`WM_HOTKEY`), then
`win.registerHotKey(1, 0x4007, 0x87)` (Ctrl+Alt+Shift+F24, no repeat).
The callback receives `wParam === 1n`, with modifiers in `loword(lParam)`
and the virtual key in `hiword(lParam)`. Registration runs synchronously on
the window's pump and throws on conflicts. Use a unique ID from 0 to `0xbfff`;
`win.unregisterHotKey(1)` or `win.close()` releases the shortcut.

```js
import { loadIconFromFile, signedLoword, signedHiword } from '@microsoft/dynwinrt/win32'

const icon = loadIconFromFile('app.ico', 16, 16)
// Keep icon alive until the tray entry is removed, then call icon.close().

// For a message whose wParam packs screen coordinates:
function showMenu(win, menu, wParam) {
  return win.trackPopupMenu(menu, signedLoword(wParam), signedHiword(wParam))
}
```

`loadIconFromFile(path, width?, height?)` returns an owned
`DynWin32Resource<'HICON'>` cleaned up with `DestroyIcon`. Dimensions must be
nonnegative integers. Omit both or pass two zeros for the system default size.
`win.trackPopupMenu(menu, x, y, flags?)` borrows a managed `HMENU` immediately
and returns a `Promise<number>` without blocking Node. Await it before closing
the menu. The result is the selected command ID or zero on dismissal. The
window supplies `TPM_RETURNCMD | TPM_NONOTIFY`; pass only supported positioning,
right-button, layout or animation flags. Keep the window alive until `close()`,
which also dismisses an active menu.

Generated `Apis` modules (`WIN32_MANIFEST_VERSION = 4`) emit:

- **Constants and enums** (`HKEY_LOCAL_MACHINE`, `KEY_READ`, bitwise flags,
  typed enums) and Unicode aliases (`regOpenKeyEx === regOpenKeyExW`).
- **Typed POD struct classes** (`SYSTEMTIME`, `RECT`, `POINT`, `MONITORINFO`,
  `DEVMODEW`, ...) with named field getters/setters, live nested sub-views
  (`monInfo.rcMonitor.left = 42`), inline UTF-16/ANSI text accessors
  (`devmode.dmDeviceNameText`), `byteSize`/`alignment` constants, and layout
  validation on `_fromNative()`.
- **Branded handle types** (`HKEY`, `HANDLE`, `SOCKET`, and audited GDI+ opaque
  marker-struct pointer handles such as `GpBitmap`, `GpSolidFill`, `GpPath`) so
  distinct handle families and managed `DynWin32Resource<Brand>` owners cannot
  be confused at compile time or runtime.
- **Data-driven struct builders** (`createStartupInfoW` with stdio handle
  leases, `createProcessInformation`, DPAPI `createCryptIntegerBlob` +
  `takeCryptIntegerBlobData`, `createShellExecuteInfoW/A` with pre-dispatch
  `allowedBits` `fMask` validation, `createSecurityAttributes`, `WSABUF`).
- **`FreeWith`-owned double-pointer string outputs** (`shGetKnownFolderPath`,
  `stringFromCLSID`, `convertSidToStringSidW`), decoded and freed immediately
  with `CoTaskMemFree` / `LocalFree`.
- **IOCP-backed asynchronous I/O** on managed overlapped handles supports
  `AbortSignal` cancellation. Alongside `readFileAsync` / `writeFileAsync`,
  `connectNamedPipeAsync(pipe, signal?)` resolves to `undefined` on connection.
  `readDirectoryChangesWAsync(directory, buffer, watchSubtree, notifyFilter, signal?)`
  returns `{ bytesTransferred, overflow }`. Read only the validated
  `FILE_NOTIFY_INFORMATION` prefix of `buffer`; rescan on overflow.

Winsock, GDI+, and Media Foundation functions that require initialization take
an explicit subsystem context (`initializeWinsock()`, `initializeGdiPlus()`,
`initializeMediaFoundation()`). Keep that context for the required native
lifetime and close it via `using` or `close()` when finished; owned subsystem
resources (such as live `SOCKET` and GDI+ `GpBitmap`/`GpPen`/`GpFontFamily`
handles) retain subsystem activation until their own cleanup completes.
Lifecycle DLLs load on initialization, not package import; missing components
fail the requested initialization without adding an eager dependency to
ordinary WinRT/COM imports. MAPI utility initialization is available only on
the unsafe subpath and requires a configured provider.

For screenshots, import `selectBitmap` and `readBitmapBgra` from
`@microsoft/dynwinrt/win32`. Scope `using selected = selectBitmap(dc, bitmap)`
around `bitBlt` with a managed memory DC and compatible bitmap. Leave the
scope or call `selected.restore()` before `readBitmapBgra(dc, bitmap)`.
It returns `{ width, height, stride, pixels }` with a top-down BGRA `Buffer`
(four bytes per pixel, reserved alpha, 256 MiB limit). Pair `getDC(null)`
with `releaseDC(null, screen)` in `finally`. GDI+ requires a **never-selected**
source for `gdipCreateBitmapFromHBITMAP`; use `setBitmapBits` to copy captured
pixels into a fresh 32-bit bitmap first. Use `gdipSaveImageToFile` with the PNG encoder CLSID
`557CF406-1A04-11D3-9A73-0000F81EF32E` and no encoder parameters. See the
[round trip](../../../tests/e2e/runners/win32/screenshot-png.mjs).

`shCreateItemFromParsingName(path, bindCtx)` returns `{ status, shellItem }`.
Pass `createBindCtx().bindCtx` or `null` for the borrowed context.
`d2D1CreateFactory(type, options)` and `dWriteCreateFactory(type)` return
`{ status, factory }`; pass `D2D1_FACTORY_OPTIONS` or `null` for options.
The projection supplies the IID for `IShellItem`, `ID2D1Factory` or
`IDWriteFactory`. No Media Foundation context is needed.

Fixed-IID COM factories such as `CreateBindCtx` and `SHCreateStreamOnFileW`
require an initialized COM apartment on the calling thread (for example,
`enterComApartment()` from `@microsoft/dynwinrt/com`). Their interface output
is a managed `DynWinRtValue` or `null`, not a handle. Pass it to generated COM
wrappers or borrowed COM inputs and call `.release()` before leaving the
apartment. For `MFCreateSample` and `MFCreateMediaType`, closing the Media
Foundation context defers shutdown until the object and its managed
`QueryInterface` aliases are released. `asRaw()` only observes a borrowed
address. Detaching an independently owned raw COM reference (for example
with `addRef` or `fromManagedBorrowed`) is rejected for these objects.
`coIsHandlerConnected` may borrow them for the call, but `iUnknown_SetSite`
cannot store them. An inherited lease on a COM method result keeps it alive
without authorizing it to store another Media Foundation object.

When a failed call cannot close an owned result, both Win32 entrypoints throw
`DynWin32CallError`, an `Error` with the original invocation message.
Its read-only `cleanupFailures` array contains each native `target`, the original
cleanup `error` (`code`, a signed HRESULT, and `message`), and a managed
`DynWin32Resource`. Keep the error or a resource alias until cleanup succeeds.
After correcting the native condition, call `error.retryCleanup()` or close the
individual resources. Retry does not invoke the original function again.
Failed retries retain the owners; successful retries and `close()` are
idempotent, and the original records remain available with `resource.closed`
set to `true`. Aliases share that close state.

If projecting a recoverable error or its records fails, the runtime attempts
to create an `AggregateError` retaining the native error in `cause` and
`errors[0]`, alongside the projection failure in `errors[1]`.
It also exposes `cleanupFailures` and `retryCleanup()`
for recovery without discarding the native owner. Recovery property descriptors
have no prototype, so inherited descriptor fields cannot break decoration.
If constructing or decorating that aggregate also fails, the original native
error is rethrown unchanged. It can remain unprojected or non-extensible and
need not satisfy `instanceof DynWin32CallError`; use
`DynWin32CallError.getCleanupFailures(error)` and
`DynWin32CallError.retryCleanup(error)` to recover without modifying its
prototype. These static methods validate the native carrier, not `instanceof`.
Errors without cleanup failures retain their existing behavior.

See the [Win32 generation guide](../../../tools/dynwinrt-codegen/README.md#contract-driven-flat-win32),
[JavaScript samples](../../../samples/js/win32/README.md), and
[supported capabilities and ownership rules](../../architecture/flat-win32-contracts.md).

## Runtime diagnostics

`getRuntimeDiagnostics()` is a root-only, synchronous snapshot. It works before
apartment initialization and returns frozen records of numbers, not native
objects or addresses. Reading it does not activate factories, invoke callbacks,
drain owners, or run a garbage collection.

```ts
import { getRuntimeDiagnostics, type RuntimeDiagnostics } from '@microsoft/dynwinrt'

const before: RuntimeDiagnostics = getRuntimeDiagnostics()
// Run the operation and release its resources.
const after = getRuntimeDiagnostics()
console.log('Change in open resources:', after.win32.resources - before.win32.resources)
```

- `thread` reports the combined `managedApartmentDepth`, its manual
  `manualWinrtApartmentDepth` and `manualComApartmentDepth` portions,
  `cachedActivationFactories`, and `apartmentOwnersLive` (live weak registry
  entries, including released wrappers still reachable before the final drain).
  `activeProjectedScopes` includes open scopes across support factories using
  this JS runtime, not just the current async context.
- `winrt` counts live `values`, `structs`, `arrays`, native `delegates`, and
  `memoryBufferPins`. `eventTokens` counts `Windows.Foundation.EventRegistrationToken`
  value payloads, **not** event subscriptions. `asyncOperations` counts async
  values even before `toPromise()`; `asyncPendingWaits` counts outstanding native
  completion registrations.
- `com` covers Classic COM `values`, owned interface `references` (including raw
  reference slots), `variants` (VARIANT and PROPVARIANT owners), `safeArrays`,
  `allocations` (IMalloc and owned CoTaskMem pointers), connected `sinks`, and
  `pendingCompletions` in the calling Node environment.
- `win32` reports open `resources` (shared handles count once), `pendingIo`,
  `messageWindows`, and `callbacks`. `allocations` is the allocator-backed
  **subset** of `resources`, not an additional total.

Except for thread and environment state, counts span threads sharing the same
native addon. They are independent observations and can overlap. Compare
snapshots at quiet points after explicit cleanup; finalizers and in-flight work
can delay a return to baseline. A count is not a leak verdict or a signal that
it is safe to shut down.

## Inspecting errors

Import `inspectError` from the package root for WinRT, Classic COM and flat
Win32 failures, including Promise rejections and projected lifetime errors:

```ts
import { inspectError } from '@microsoft/dynwinrt'

function report(error: unknown) {
  const info = inspectError(error)
  console.error(info.surface, info.code, info.hresultHex, info.remediation)
}
```

`DynErrorInfo` reports the stable catalog `code` (also `error.dynwinrtCode`
on native errors), `surface`, `retryable`, and, when available, a signed
`hresult`, `hresultHex`, unsigned `win32Error`, `stage` and `remediation`.
Existing `error.code` values such as `GenericFailure` are unchanged. Numeric
errors without a native marker have surface `unknown`; classification never
depends on localized message text. For `ERR_WIN32_CLEANUP_FAILED`, retry
**cleanup only** using the original `DynWin32CallError`, not the native call.

## Platform support

- **Windows 10 / 11** — x64 and arm64 native binaries shipped via `napi-rs` prebuilds
- **Node.js** ≥ 18 (Electron, plain Node, VS Code extensions, …)
- **Native class validation** uses N-API 8 type tags. Keep runtime facades from
  the same installed package; native values from differently branded builds
  are rejected rather than reinterpreted.
- **Building from source** requires Rust 1.88 or later.

## Links

- 📦 [`@microsoft/dynwinrt-codegen`](https://www.npmjs.com/package/@microsoft/dynwinrt-codegen) — the typed-binding generator
- 🛠️ [Troubleshooting guide](../troubleshooting.md) — metadata, apartments, WinAppSDK bootstrap, architecture, and contract diagnostics
- 🐛 [Source on GitHub](https://github.com/microsoft/dynwinrt) — issues, contributions, internal design docs

## License

[MIT](https://github.com/microsoft/dynwinrt/blob/main/LICENSE)
