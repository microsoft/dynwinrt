# Flat Win32 usage guide (JavaScript / TypeScript and Python)

Start with the Windows function name. Find its namespace, generate the
namespace's `Apis` container, then read the `.d.ts` or `.pyi` before calling
it. The wrapper may return an output parameter, manage a handle or replace a
callback with a snapshot. Don't translate the C signature argument by argument.

**Experimental:** this guide describes the current repository source. Run in
a 64-bit Windows process (x64 or ARM64) and regenerate on upgrade. The target
Windows version must provide the DLL and export.

## Choose a layer

| Layer | JavaScript / TypeScript | Python | Use it for |
| --- | --- | --- | --- |
| Application | `@microsoft/dynwinrt/win32` | `dynwinrt.win32` | Resources and helpers alongside the functions in your generated `win32/` tree. |
| Codegen ABI | `@microsoft/dynwinrt/win32/abi` | `dynwinrt.win32.abi` | Binding validated call plans inside generated modules. Application code normally skips this layer. |
| Explicit unsafe | `@microsoft/dynwinrt/win32/unsafe` | `dynwinrt.win32.unsafe` | Hand-declared calls, raw addresses, buffers and handles, and `DynWin32Callback`. Never an automatic fallback. |

Flat DLL exports are separate from WinRT activation and [Classic COM
interfaces](classic-com-usage.md). Import Win32 helpers from the subpath,
not the package root. The roots provide shared error and lifetime diagnostics.

On `Windows.Win32.winmd` from `Microsoft.Windows.SDK.Win32Metadata`
`71.0.14-preview`, **9,524 / 18,321 eligible exports (51.98%)** have safe
projections across **183 namespaces**, with JS/Python parity (9,520 synchronous
functions and four async helpers). This measures generation, not live calls.
Hand-written `win32/unsafe` bindings can reach additional exports outside the
safe count. Neither route covers C varargs, asynchronous or cross-thread
native callbacks, or unmodeled aggregates passed by value.

## Discover and generate

For the thread workflow, use **matching builds from this checkout** or a
release with both features. Codegen must project `getCurrentProcess` /
`get_current_process`, `getCurrentThread` / `get_current_thread` and
`getThreadDescription` / `get_thread_description`. The runtime must export
`getRuntimeDiagnostics` / `get_runtime_diagnostics`.

Set `$env:DYNWINRT_WIN32_WINMD` to the full path of the pinned `Windows.Win32.winmd`
([metadata setup](../troubleshooting.md#1-metadata-discovery-and-pinned-win32metadata)).

**Registry only:** With npm `0.1.0-preview.27` or PyPI `0.1.0rc27`, skip
discovery and replace the `--target` and `-o` arguments below with
`--class-name Windows.Win32.System.Registry.Apis --output .\generated`.
Add `--lang py` for Python on those releases.

For Win32 discovery, `search` and `inspect` read this variable when you omit
both `--winmd` and `--folder`. Run the pair for your package:

```powershell
# npm (JavaScript / TypeScript)
npx dynwinrt-codegen search GetThreadDescription --kind win32
npx dynwinrt-codegen inspect Windows.Win32.System.Threading.GetThreadDescription

# PyPI (Python)
dynwinrt-codegen search GetThreadDescription --kind win32
dynwinrt-codegen inspect Windows.Win32.System.Threading.GetThreadDescription
```

`search` and `inspect` accept `--lang js|py` and report projection status for
the selected language. npm and PyPI default to their only supported language:
`js` and `py`, respectively. Cargo workspace builds support both and default to
`js`; add `--lang py` for Python. `inspect` takes the exact full name and
shows the DLL, native signature and projected name.
Here both hosts report `safe-complete`. For `safe-incomplete`, read the reason: for
example, `Windows.Win32.System.Console.GetStdHandle` lacks a verified handle
return contract. Generating the namespace won't make that export safe.

`generate` **never** reads `DYNWINRT_WIN32_WINMD` implicitly. Pass the file
explicitly and repeat `--target` to generate both `Apis` containers in one
batch. Run only your language's commands in each application directory:

```powershell
# npm
npx dynwinrt-codegen generate --winmd $env:DYNWINRT_WIN32_WINMD `
  --target Windows.Win32.System.Threading:Apis --target Windows.Win32.System.Registry:Apis -o .\generated

# PyPI
dynwinrt-codegen generate --winmd $env:DYNWINRT_WIN32_WINMD `
  --target Windows.Win32.System.Threading:Apis --target Windows.Win32.System.Registry:Apis -o .\generated
python -m pip install -e .\generated
```

For larger selections see the [JS generation script](../../../samples/js/win32/generate.ps1)
and [Python generation script](../../../samples/python/win32/generate.ps1).
The latter also packages Classic COM interfaces with `--emit-wheel`.

### Read the generated declarations

Open `Apis.d.ts` or `apis.pyi` in the generated namespace. Use the namespace
index for constants and enums too. Copy the spelling, including underscores.

| What you see | How to use it |
| --- | --- |
| `result` and `lastError` / `last_error` | Test the documented failure value of `result` first. For `openProcessToken` / `open_process_token`, false means failure. Don't infer failure from a nonzero last error alone. |
| `status` | Registry calls succeed at zero. For an HRESULT such as `getThreadDescription` / `get_thread_description`, negative means failure. Check nullable outputs before using them; an empty description is valid. |
| `DynWin32Resource` | Close the owner once with `using` or `with`. On older Node versions use `try`/`finally` and `.close()`. Don't close a borrowed alias. |
| Direct `HANDLE` | `getCurrentProcess` / `get_current_process` and `getCurrentThread` / `get_current_thread` return borrowed pseudo-handles (`bigint` / `int`). Never close them. The thread handle refers to the thread **using** it. |
| Struct or builder | Use a typed plain-data (POD) struct such as `RECT` for fields. Use `createStartupInfoW` / `create_startup_info_w` for strings and standard-handle lifetimes, not a hand-packed buffer. |
| Exception or suspected leak | Import `inspectError` and `getRuntimeDiagnostics` from `@microsoft/dynwinrt`, or `inspect_error` and `get_runtime_diagnostics` from `dynwinrt`. |

## Everyday workflow support matrix

Names are **JS / Python**. Generate the corresponding `Windows.Win32.<namespace>.Apis`
containers; **runtime** means the application subpath above. Links show a
representative workflow, not a live test of every export in the row.

| Task | Safe APIs and helpers | Examples | When to consider `win32/unsafe` |
| --- | --- | --- | --- |
| Inspect a process, thread or token (`System.Threading`) | `getCurrentProcess` / `get_current_process`, `getCurrentThread` / `get_current_thread`, `getPriorityClass` / `get_priority_class`, `openProcessToken` / `open_process_token`, `getThreadDescription` / `get_thread_description` | [JS][js-returns] · [Python][py-returns] | Not for pseudo-handles. For an omitted handle return, first establish ownership and every failure sentinel. |
| Launch and group processes (`System.Threading`, `System.Pipes`, `System.JobObjects`) | `createPipe` / `create_pipe`, `createProcessW` / `create_process_w`, `createJobObjectW` / `create_job_object_w`, `assignProcessToJobObject` / `assign_process_to_job_object` | [JS][js-desktop] · [Python][py-desktop] | Only for an omitted operation with a verified layout. Keep inherited pipe ends and owned process/thread handles distinct. |
| Read, write and enumerate keys (`System.Registry`) | `regOpenKeyExW` / `reg_open_key_ex_w`, `regQueryValueExW` / `reg_query_value_ex_w`, `regGetValueW` / `reg_get_value_w`, `regSetValueExW` / `reg_set_value_ex_w`, `regEnumKeyExW` / `reg_enum_key_ex_w`, `regEnumValueW` / `reg_enum_value_w` | [JS][js-reg] · [Python][py-reg] | Not for size probes. Scope the owned `HKEY` with `using` / `with`; prefer individual queries over unmodeled pointer arrays. |
| Open files and list directories (`Storage.FileSystem`) | `createFileW` / `create_file_w`, `findFirstFileW` / `find_first_file_w`, `findNextFileW` / `find_next_file_w` | [JS][js-file] · [Python][py-returns] | No raw close needed. Dispose the search resource separately from file handles. |
| Overlapped I/O via IOCP (`Storage.FileSystem`, `System.Pipes`) | `readFileAsync` / `read_file_async`, `writeFileAsync` / `write_file_async`, `connectNamedPipeAsync` / `connect_named_pipe_async`, `readDirectoryChangesWAsync` / `read_directory_changes_w_async` | [JS][js-io] · [Python][py-io] | Never supply a raw completion callback. Use `AbortSignal` / `asyncio` cancellation and await completion before closing. |
| Windows and monitor snapshots (`UI.WindowsAndMessaging`, `Graphics.Gdi`) | `createWindowExW` / `create_window_ex_w`, `destroyWindow` / `destroy_window`, `enumWindows` / `enum_windows`, `enumDisplayMonitors` / `enum_display_monitors` | [JS][js-enum] · [Python][py-enum] | Only for synchronous, same-thread enumeration needing early exit. A snapshot doesn't own the returned handles. |
| Hotkeys, input and desktop composition (`UI.Input.KeyboardAndMouse`, `Graphics.Dwm`) | **Runtime:** `DynWin32MessageWindow` with `registerHotKey` / `register_hot_key`. Generated: `sendInput` / `send_input`, `dwmGetWindowAttribute` / `dwm_get_window_attribute`, `dwmSetWindowAttribute` / `dwm_set_window_attribute` | [JS][js-runtime] · [Python][py-runtime] | Subscribe to `WM_HOTKEY` before registering. Don't replace the pump with a raw window procedure. Check `INPUT` size and the attribute-specific buffer layout. |
| Known folders and shell launch (`UI.Shell`) | `shGetKnownFolderPath` / `sh_get_known_folder_path`, `shellExecuteExW` / `shell_execute_ex_w` with `createShellExecuteInfoW` / `create_shell_execute_info_w` | [JS][js-desktop] · [Python][py-desktop] | Not for the copied path. Stay within the builder's supported flags. |
| Tray icon (`UI.Shell`, `UI.WindowsAndMessaging`) | `shell_NotifyIconW` / `shell_notify_icon_w` returns a Boolean. The sample `TrayIcon` helpers handle versioning, restart and removal. | [JS][js-tray] · [Python][py-tray] | No raw callback needed. Check `NIM_ADD` and keep the window and icon alive through `NIM_DELETE`. |
| Unicode clipboard | **Runtime:** `readClipboardText` / `read_clipboard_text`, `writeClipboardText` / `write_clipboard_text` | [JS][js-runtime] · [Python][py-runtime] | Other formats require their own lock, allocation and transfer rules. Text writes replace other formats. |
| Screenshot to PNG (`Graphics.Gdi`, `Graphics.GdiPlus`) | **Runtime:** `selectBitmap` / `select_bitmap`, then `readBitmapBgra` / `read_bitmap_bgra` after restoring the selection. Encode with `gdipSaveImageToFile` / `gdip_save_image_to_file`. | [JS][js-png] · [Python][py-png] | Don't bypass selection leases. Copy pixels into a fresh, never-selected bitmap for GDI+ conversion. |
| Subsystem guards (`Networking.WinSock`, `Graphics.GdiPlus`, `Media.MediaFoundation`) | `initializeWinsock` / `init_winsock`, `initializeGdiPlus` / `init_gdi_plus`, `initializeMediaFoundation` / `init_media_foundation` | [JS][js-init] · [Python][py-init] | Scope the context around dependent calls and resources. Manual startup isn't needed for these subsystems. |
| Data protection, random bytes, hashes and certificates (`Security.Cryptography`) | **Runtime DPAPI:** `protectData` / `protect_data`, `unprotectData` / `unprotect_data`. Generated: `bCryptGenRandom` / `b_crypt_gen_random`, `bCryptHash` / `b_crypt_hash`, `certOpenSystemStoreW` / `cert_open_system_store_w` | [JS][js-dpapi] · [Python][py-dpapi] | Prefer managed blobs and stores. Don't infer pointer ownership from a provider-specific buffer. |
| Fixed-IID COM factories (`UI.Shell`, `System.Com`) | `shCreateItemFromParsingName` / `sh_create_item_from_parsing_name`, `createItemMoniker` / `create_item_moniker` | [JS][js-com] · [Python][py-com] | Enter a COM apartment and release each returned interface before leaving. Don't adopt it as a Win32 handle. |
| Unprojected DLL export | Look for a safe helper first. | [JS][js-runtime] · [Python][py-runtime] | Use `DynWin32Function.bind` for a verified fixed signature. Limit `DynWin32Callback` to 0–8 arguments and synchronous, same-thread calls. |

For IOCP, open a managed handle with `FILE_FLAG_OVERLAPPED`. For directory
watches, add `FILE_FLAG_BACKUP_SEMANTICS` and pass `0x0001` as
`dwDesiredAccess` / `dw_desired_access`. `FILE_LIST_DIRECTORY` is the native
name for that bit, not a generated `Storage.FileSystem` constant.
Check `{ bytesTransferred, overflow }` in JS or unpack `(count, overflow)`
in Python. On overflow, rescan the directory instead of parsing stale bytes.

## Run the examples

Save each block beside `generated/` as `example.mjs` or `example.py` and run
`node example.mjs` (Node.js 24+ for `using`) or `python example.py` (CPython
3.11–3.15). Install the matching `@microsoft/dynwinrt` or `dynwinrt` runtime
first. The JS examples default-import the CommonJS `index.js` so TypeScript
can use `index.d.ts` with `NodeNext`. For named ESM imports use `index.mjs`.

### Inspect the current thread and close only the token

The description may be empty. The before/after check runs **outside** the
token's scope so it observes disposal, not a still-live owner.

**JavaScript / TypeScript**

```js
import assert from "node:assert/strict";
import { getRuntimeDiagnostics } from "@microsoft/dynwinrt";
import t from "./generated/win32/windows/win32/system/threading/index.js";

const before = getRuntimeDiagnostics().win32;
{
  const self = t.getCurrentProcess();
  const opened = t.openProcessToken(self, t.TOKEN_ACCESS_MASK.TOKEN_QUERY);
  if (!opened.result || !opened.tokenHandle) {
    throw new Error(`OpenProcessToken: ${opened.lastError}`);
  }
  using token = opened.tokenHandle;
  const info = t.getThreadDescription(t.getCurrentThread());
  if (info.status < 0) throw new Error(`GetThreadDescription: ${info.status}`);
  console.log(info.threadDescription, "token open:", !token.closed);
}
assert.deepEqual(getRuntimeDiagnostics().win32, before);
```

**Python**

```python
from dynwinrt import get_runtime_diagnostics
from generated.win32.windows.win32.system import threading as t

before = get_runtime_diagnostics().win32
current = t.get_current_process()
opened = t.open_process_token(current, t.TOKEN_ACCESS_MASK.TOKEN_QUERY)
if not opened.result or opened.token_handle is None:
    raise OSError(f"OpenProcessToken: {opened.last_error}")
with opened.token_handle as token:
    info = t.get_thread_description(t.get_current_thread())
    if info.status < 0:
        raise OSError(f"GetThreadDescription: {info.status}")
    print(info.thread_description, "token open:", not token.closed)
assert get_runtime_diagnostics().win32 == before
```

### Read a Registry string with deterministic cleanup

Open a nonempty subkey under the predefined, borrowed `HKEY_LOCAL_MACHINE`.
Check that this open returned an owner. Probe `ProductName` for its **byte**
count, then decode only the bytes returned by the second call. These examples
stop on any failure. For a value that can grow between calls, retry the probe
on `ERROR_MORE_DATA` rather than decoding a partial buffer.

**JavaScript / TypeScript**

```js
import { DynWin32Resource } from "@microsoft/dynwinrt/win32";
import r from "./generated/win32/windows/win32/system/registry/index.js";

const path = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
const opened = r.regOpenKeyExW(r.HKEY_LOCAL_MACHINE, path, 0, r.REG_SAM_FLAGS.KEY_READ);
if (opened.status !== 0 || !(opened.key instanceof DynWin32Resource)) {
  throw new Error(`RegOpenKeyExW: ${opened.status}`);
}
using key = opened.key;
const size = r.regQueryValueExW(key, "ProductName", null);
if (size.status !== 0 || size.dataSize === null) {
  throw new Error(`RegQueryValueExW probe: ${size.status}`);
}
const data = Buffer.alloc(size.dataSize);
const read = r.regQueryValueExW(key, "ProductName", data);
if (read.status !== 0 || read.dataSize === null || read.type !== r.REG_VALUE_TYPE.REG_SZ) {
  throw new Error(`Expected REG_SZ, status: ${read.status}`);
}
console.log(data.toString("utf16le", 0, read.dataSize).replace(/\0$/, ""));
```

**Python**

```python
from dynwinrt.win32 import DynWin32Resource
from generated.win32.windows.win32.system import registry as r

path = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"
opened = r.reg_open_key_ex_w(r.HKEY_LOCAL_MACHINE, path, 0, r.REG_SAM_FLAGS.KEY_READ)
if opened.status != 0 or not isinstance(opened.key, DynWin32Resource):
    raise OSError(f"RegOpenKeyExW: {opened.status}")
with opened.key as key:
    size = r.reg_query_value_ex_w(key, "ProductName", None)
    if size.status != 0 or size.data_size is None:
        raise OSError(f"RegQueryValueExW probe: {size.status}")
    data = bytearray(size.data_size)
    read = r.reg_query_value_ex_w(key, "ProductName", data)
    if read.status != 0 or read.data_size is None or read.type_ != r.REG_VALUE_TYPE.REG_SZ:
        raise OSError(f"Expected REG_SZ, status: {read.status}")
    print(data[:read.data_size].decode("utf-16-le").removesuffix("\0"))
```

## When a safe wrapper is missing

Check the SDK declaration and documentation for the calling convention,
parameter widths and direction, buffer sizes, nullability, success condition
and cleanup. Stop if any are unknown. A hand-written descriptor is not proof
that the native function matches it.

| From the unsafe subpath | JavaScript / TypeScript | Python |
| --- | --- | --- |
| Bind a supported scalar or modeled pointer signature with validation | `DynWin32Function.bind(spec)` | `DynWin32Function.bind(spec)` |
| Bind a raw pointer contract explicitly | `DynWin32Unsafe.bind(spec)` | `DynWin32Unsafe.bind_unsafe(spec)` |
| Pass a raw address or backing buffer | `DynWin32Unsafe.pointer(value)` | `DynWin32Unsafe.raw_pointer(value)` |
| Create a `DynWin32Callback` | `DynWin32Unsafe.createCallback(spec, handler)` | `create_callback(parameters, return_type, handler)` |
| Check a callback failure | `callback.takeError()` | `callback.take_error()` |

Keep backing memory alive. A buffer address is not a handle value, and raw
bits don't transfer ownership. `DynWin32Function.bind` is also exposed by the
ABI layer; importing it from the unsafe subpath doesn't relax its checks.

Generated wrappers select direct calls automatically when every outcome
delivers the result and no outputs, captured `LastError` or cleanup are needed.
JavaScript's `plan.invokeScalar(args)` accepts up to two non-nullable scalar
inputs (`number` for `i32`/`u32`, `bigint` for `i64`/`u64`, `boolean` for
`bool32`). Python's `plan.invoke_wide_int(args)` takes the usual
`DynWin32Value` arguments. Both return 64-bit integers and borrowed handle
bits without a result carrier (`bigint` in JS, `int` in Python). Neither
method adopts handles. Use `invoke` for owned results or to inspect status,
outputs and captured errors.

Use callbacks only for **synchronous calls on the creating thread**, with
**0–8** supported scalar, handle or pointer arguments. Return immediately,
not a Promise or coroutine. Foreign-thread calls use a fallback, not host
dispatch. Keep the wrapper alive until native callers have unregistered and
drained, then call `release()`. Never reuse a saved address after release.
Prefer `enumWindows` / `enum_windows` if a snapshot suffices.

## Troubleshooting and maintenance checklist

- **Call failed:** distinguish a returned failure from an exception. For a
  thrown error use `inspectError(error).code` / `inspect_error(exc).code`,
  not localized text. For `ERR_WIN32_CLEANUP_FAILED`, [retry the retained
  cleanup](../troubleshooting.md#dynwin32callerror-with-retained-cleanup-failures),
  not the original operation.
- **Check teardown:** after awaiting I/O and closing resources, compare
  `getRuntimeDiagnostics().win32` / `get_runtime_diagnostics().win32` to
  the starting snapshot. In an isolated process expect zero `resources`,
  `allocations` (a subset), `pendingIo` / `pending_io`, `messageWindows` /
  `message_windows` and `callbacks`. These runtime-wide counts cannot detect
  arbitrary raw handles or prove that a native operation succeeded.
- **Upgrade or change a contract:** verify the [pin and contract boundaries](../../architecture/flat-win32-contracts.md),
  rerun `dynwinrt-codegen win32-census --winmd $env:DYNWINRT_WIN32_WINMD --json`, regenerate both
  hosts and check the declarations and cleanup on success and failure. From
  a built checkout with `DYNWINRT_WIN32_WINMD` set, run
  `.\tests\e2e\e2e_test.ps1 -SkipBuild -Lang win32,win32-py`.

[js-returns]: ../../../tests/e2e/runners/win32/returns.mjs
[py-returns]: ../../../tests/e2e/runners/win32_py/returns.py
[js-desktop]: ../../../samples/js/win32/desktop-scenarios.mjs
[py-desktop]: ../../../samples/python/win32/app.py
[js-reg]: ../../../tests/e2e/runners/win32/registry.mjs
[py-reg]: ../../../tests/e2e/runners/win32_py/registry.py
[js-file]: ../../../samples/js/win32/overlapped-file.mjs
[js-io]: ../../../tests/e2e/runners/win32/snapshot-io.mjs
[py-io]: ../../../tests/e2e/runners/win32_py/snapshot_io.py
[js-enum]: ../../../tests/e2e/runners/win32/enumeration.mjs
[py-enum]: ../../../tests/e2e/runners/win32_py/enumeration.py
[js-runtime]: ../../../bindings/js/__test__/win32-contracts.spec.ts
[py-runtime]: ../../../bindings/py/tests/test_win32_runtime.py
[js-tray]: ../../../samples/js/win32/tray-icon-helper.mjs
[py-tray]: ../../../samples/python/win32/tray_icon_helper.py
[js-png]: ../../../tests/e2e/runners/win32/screenshot-png.mjs
[py-png]: ../../../tests/e2e/runners/win32_py/screenshot_png.py
[js-init]: ../../../tests/e2e/runners/win32/subsystems.mjs
[py-init]: ../../../tests/e2e/runners/win32_py/subsystems.py
[js-dpapi]: ../../../tests/e2e/runners/win32/dpapi.mjs
[py-dpapi]: ../../../tests/e2e/runners/win32_py/dpapi.py
[js-com]: ../../../tests/e2e/runners/win32/com-factories.mjs
[py-com]: ../../../tests/e2e/runners/win32_py/com_factories.py
