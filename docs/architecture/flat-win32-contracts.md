# Contract-driven flat Win32

Flat Win32 bindings dynamically invoke DLL exports described by Windows
metadata. They use a Win32-local ABI model and explicit semantic contracts,
separate from WinRT activation and Classic COM vtables.

> **Status: experimental.** Flat Win32 support is under active development and
> intended for evaluation and prototyping. Its JavaScript/TypeScript and Python
> APIs, generated bindings, and Win32 runtime/codegen contracts may change
> between releases; backward compatibility is not yet guaranteed. Do not treat
> this projection as a stable production dependency. Use matching runtime and
> codegen versions, regenerate Win32 bindings when upgrading, and validate the
> APIs you rely on in your target environment.

## Unsafe reverse callbacks

Each `Win32Callback` owns a distinct libffi closure using the system ABI
(stdcall on x86), with no implicit receiver. Signatures accept zero to eight
`i8`, `u8`, `i16`, `u16`, `i32`, `u32`, `i64`, `u64`, `f32`, `f64`, `bool32`,
`handle` or `pointer` arguments. Results also allow `void`. `bool32` is a
signed 32-bit integer. Pointer and handle bits are borrowed, never dereferenced
or adopted. This manual API does not promote callbacks into safe generation.

Only the creating thread enters the host. Foreign calls and closed dispatches
use the typed fallback (default zero or void); exceptions, invalid results and
panics also save an error for `take_error`. Release disconnects the handler,
but active calls retain their own reference. For reentrant release, the last
dispatch retires the code and CIF until the next callback creation on that
thread or thread exit, after the libffi epilogue.

**Keep the wrapper alive, unregister the pointer and drain other native calls
before release, garbage collection or runtime shutdown.** Release inside the
last call is valid only if no further calls can occur. A saved address is not
a tombstone: using it after release can crash or invoke unrelated code.

## Windows data protection (DPAPI)

`protect_data` and `unprotect_data` use a cached System32 `crypt32.dll`
function table, not generated pointer bindings. Both forbid UI and pass
null reserved and prompt arguments. Protection defaults to the current user;
machine scope lets other users on the computer decrypt with the same entropy.
Descriptions are non-secret UTF-16 text; omitted and empty descriptions
both project as absent.

Input blobs borrow bytes for one call. Python snapshots inputs before
releasing the GIL and wipes the snapshots after use. An output guard owns
both DPAPI allocations, wipes blob bytes before `LocalFree`, and frees the
description even on conversion errors. Caller buffers and returned plaintext
remain the caller's responsibility. Native failures capture `GetLastError`
before cleanup.

## Text clipboard

The safe Win32 helpers copy `CF_UNICODETEXT` under a scoped clipboard lock.
Reads borrow the system HGLOBAL and stop at NUL or `GlobalSize` (64 MiB
maximum). Writes prepare and unlock movable, zero-initialized storage before
emptying the clipboard. Only successful `SetClipboardData` transfers ownership;
a failure after emptying can leave the clipboard empty. Clear removes all formats.

The optional HWND is borrowed, with a resource lease for managed windows.
Ownerless writes use a temporary hidden window because `EmptyClipboard` after
`OpenClipboard(NULL)` can prevent setting data. Only access-denied opens retry
(four 5 ms waits). Calls are synchronous; delayed rendering by another app can
still block. Python releases the GIL. No pointers or allocation handles escape.

Rust, JS, and Python clipboard mutation tests run automatically on GitHub
Actions (`GITHUB_ACTIONS=true`). Locally, set `DYNWINRT_TEST_CLIPBOARD=1`
only on a disposable clipboard and run one suite at a time. Tests restore
prior text, not other formats.

## Controlled message windows

`DynWin32MessageWindow` lives on `@microsoft/dynwinrt/win32` and
`dynwinrt.win32`. Each instance owns a hidden, non-activating top-level tool
window and a dedicated message pump. Its borrowed `hwnd` remains valid until
close. Unlike a message-only window, it receives broadcasts such as the
registered `TaskbarCreated` notification. The runtime loads USER32 on demand;
it never exposes a window procedure or executes host code on the pump.

Subscribe to numeric IDs before posting or registering an external listener.
`postMessage` / `post_message` accepts application and registered IDs
(`0x8000`–`0xffff`) plus scalar `WM_HOTKEY` (`0x0312`). Parameters are unsigned `WPARAM` and signed `LPARAM`
bits, not usable pointers. Unsubscribe stops new forwarding, not records
already queued. Each queue (native and, for Node, the callback queue) holds
256 records and drops new arrivals when full.

Node takes a synchronous callback receiving `{ hwnd, message, wParam, lParam }`
with `bigint` handles and parameters. Keep the window alive and use `close()`
or `using`; the callback does not keep the event loop running. Callback errors
emit warnings. Python supports `with`, GIL-free `receive(timeout_ms)` and
`await window.next_message()` (cancellable 10 ms polling). Remove external
listeners before closing. Close wakes and joins the pump and is idempotent.

`loword` and `hiword` extract unsigned words from any message parameter.
Use `signedLoword` / `signedHiword` (`signed_loword` / `signed_hiword` in
Python) for signed screen coordinates on monitors left of or above the origin.

Subscribe to `WM_HOTKEY` before calling `registerHotKey(id, modifiers, vk)`
(`register_hot_key` in Python and Rust). Use a unique application ID
(`0..=0xbfff`), only Alt, Control, Shift, Win and NoRepeat bits (`0x400f`),
and a virtual key in `1..=0xfe`. The owning thread processes the private
`0x7401` wake in both normal and modal loops. The caller waits for the native
result, including conflicts. `unregisterHotKey(id)` / `unregister_hot_key(id)`
releases a combination early; shutdown releases all remaining registrations.
Posting `WM_HOTKEY` simulates delivery, not a keypress or a registration.

`window.trackPopupMenu(menu, x, y, flags)` returns a Promise for a command
ID (zero on dismissal). Python has blocking `track_popup_menu` and awaitable
`track_popup_menu_async`. The window reserves one managed popup menu before
dispatch and rejects overlapping requests. Only the outer pump handles the
private wake message `0x7400`. It foregrounds the owner, tracks with
`TPM_RETURNCMD | TPM_NONOTIFY`, then posts `WM_NULL`. Callers can specify
alignment, button, animation and RTL flags, not recursion. Closing the window
or cancelling the Python task dismisses tracking on the owning thread before
the menu lease is released.

### Notification area icons

Generate `Windows.Win32.UI.Shell.Apis` and
`Windows.Win32.UI.WindowsAndMessaging.Apis` together. Pass the message
window's `hwnd` directly to `createNotifyIconDataW({ hWnd: win.hwnd, ... })`
or `create_notify_icon_data_w(h_wnd=win.hwnd, ...)`. Use a live, nonzero
`hWnd`; check lookup results such as `FindWindowW` first. The builder sets
`cbSize` (976 bytes on x64 and ARM64, 956 on x86), checks `uFlags` against
`0xff`, and reserves a terminating NUL in `szTip`, `szInfo`, and `szInfoTitle`
(127, 255, and 63 usable UTF-16 code units). It exposes the four-byte
`uTimeout`/`uVersion` union as `uVersion` for `NIM_SETVERSION`.

`LoadIconW(NULL, "#32512")` borrows the shared application icon. Only its
`CopyIcon` duplicate is owned. `loadIconFromFile` / `load_icon_from_file`
loads a private, managed `HICON` directly from an `.ico` file, using the
system default size when both dimensions are zero. Scalar builder fields
retain numeric inputs and also expose their WinMD enums in the generated
namespace, including `NOTIFY_ICON_DATA_FLAGS`, `NOTIFY_ICON_INFOTIP_FLAGS`
and `NOTIFY_ICON_STATE`. Enum values do not bypass the builder's flag masks.
`CreatePopupMenu` returns an owned standalone
menu that can be closed on another thread. The generated
`DestroyMenu` now consumes a managed `HMENU` rather than accepting raw handles.
Both factories return a nullable `result` with `lastError` / `last_error`.
`AppendMenuW` and `TrackPopupMenu` borrow managed menus. `CreateWindowExA/W`
and `SetMenu` accept only raw `HMENU` values or null because destroying a
window also destroys its attached menu. For `WS_CHILD`, the same creation
slot carries a control ID rather than transferring ownership. TypeScript
accepts unbranded `number` and `bigint` inputs in these slots, but rejects
managed resources and handles branded for another type.

Subscribe to the callback and `TaskbarCreated` before `NIM_ADD`. Use
`shell_NotifyIconW` / `shell_notify_icon_w` with `NOTIFY_ICON_MESSAGE` values;
the result is a Boolean, not a LastError record. Set the version after each
successful add, including after Explorer restarts. The builder borrows icon
handles for dispatch; keep the window and resources alive until `NIM_DELETE`
in `finally`. See the [JS](../../tests/e2e/runners/win32/tray-icon.mjs) and
[Python](../../tests/e2e/runners/win32_py/tray_icon.py) desktop examples.

## Metadata and supported capabilities

Built-in contracts are validated against
`Microsoft.Windows.SDK.Win32Metadata 71.0.14-preview` with SHA-256
`B64EE4818A7ED9F9D135038D58C51BD08369184D4D5ED428F20E9DE55DF8121D`.

The measured deterministic `win32-census` inventory contains 18,321 eligible
exports and 9,524 complete projections (51.98%): 9,516 synchronous call plans,
4 synchronous enumeration snapshots and 4 asynchronous helpers. Across
183 of 222 namespaces with eligible exports, codegen emits
523 typed POD structs and 71,635 constants. The 84,704 `Apis` exports include
Unicode aliases, constants, POD wrappers, builders and helper functions;
namespace indexes also expose 734 enum modules. The JS/TS and Python
projections agree on the enum definitions. These are generation counts, not a claim
that every API has been exercised against a live system.

`win32-census --winmd <PATH> --json` checks both projectors in every namespace,
including those with no complete functions. It exits nonzero instead of
reporting coverage if native identities, synchronous plans, projected parameter
counts, async or snapshot kinds, POD or constant counts, enum definitions, or
omissions disagree. `host_parity` reports the checked scope and counts for
supported namespaces.

For the 8,797 omissions, `detailed_omitted_reasons` counts the first failed
check per export, not every blocker. For example, `pointer_aggregate` means
a field needs a pointee ownership contract; `aggregate_pointer_depth` means
the indirection itself is unsupported. The original `omission_reasons`
histogram remains for compatibility. Add `--include-omissions` to the JSON
command for a sorted `omissions` list with `identity`, `code` and diagnostic
`reason`. Use the code rather than parsing the diagnostic.

`selectBitmap` / `select_bitmap` and `readBitmapBgra` / `read_bitmap_bgra`
replace raw `SelectObject` and `GetDIBits`, which remain unprojected. The
System32 loader resolves GDI exports on demand. Selection leases both managed
owners, verifies `OBJ_MEMDC` and `OBJ_BITMAP`, and allows drawing through the
DC but not borrowing the selected bitmap. The runtime treats `SaveDC` and
`RestoreDC` as exclusive changes to a managed DC, even for older generated
bindings. Neither can capture or replace a scoped selection. Restore reselects the previous
object before releasing either lease. Failed explicit restoration is retryable;
failed finalization retains both owners rather than deleting a selected object.
Readback checks the DC type and bitmap dimensions, then copies at most 256 MiB
of top-down 32-bit BI_RGB data with no palette. The fourth byte is reserved,
not a guarantee of opacity.

[`GdipCreateBitmapFromHBITMAP`](https://learn.microsoft.com/windows/win32/api/gdiplusheaders/nf-gdiplusheaders-bitmap-fromhbitmap)
requires a managed, never-selected bitmap and a null palette. The runtime
checks selection history under the input borrow and retains the parent until
`GdipDisposeImage`. For screenshots, copy the captured pixels to a fresh
bitmap first. `GdipSaveImageToFile` takes an encoder CLSID and always passes
NULL for the variable-length `EncoderParameters`.

`GdipGetImageGraphicsContext` creates an owned `GpGraphics` on `Status::Ok`.
Its version 4 `retain-parent` effect keeps the managed image (including a
`GpBitmap`) alive and rejects both close and `GdipDisposeImage` until graphics
cleanup succeeds. Older runtimes reject this descriptor; unrelated calls still
use version 3. Closing the subsystem context defers shutdown until the last
resource closes. The 24 audited clear, state, drawing and blit calls borrow
their handles only during dispatch.

| Area | Supported behavior |
| --- | --- |
| Native ABI | All admitted scalars, enums (`IntEnum`/`IntFlag` in Python, const/flags in TS), GUID/scalar pointers, native structures/unions, pointer and by-value aggregate shapes; system/cdecl calls and target availability. |
| Return contracts | Direct, void, status/HRESULT/GDI+ Status and LastError behavior, including expected failure results. |
| Strings and buffers | UTF-16/ANSI storage, double-NUL lists, `FreeWith`-owned double-pointer string outputs (`OwnedWideString` / `OwnedAnsiString` for `PWSTR*`/`PSTR*` with `CoTaskMemFree`/`LocalFree` immediate decode + free honoring resolved result policies, defaulting to `Undefined` on failure unless explicitly evidenced), reserved inputs, counted buffers, capacity/actual-size relationships and caller-owned output semantics. |
| Resources | 33 native cleanups in `crates/dynwinrt/src/win32.rs`: 8 foundational (`CloseHandle`, `RegCloseKey`, `LocalFree`, `GlobalFree`, `FreeLibrary`, `CloseServiceHandle`, `CoTaskMemFree`, `CredFree`), 10 additional Win32 cleanups (`CloseSocket`, `FindClose`, `DestroyWindow`, `DestroyIcon`, `DestroyMenu`, `DeleteObject`, `DeleteDC`, `CertCloseStore`, `UnmapViewOfFile`, `NetApiBufferFree`), and 15 lazy GDI+ cleanups (`GdipDelete*`/`GdipDispose*` via `OpaquePointerHandle` with GDI+ subsystem retention and domain-level `requireExplicitFunctionContract: true` in `policy-domains.json` for un-SAL-annotated `Windows.Win32.Graphics.GdiPlus`); synchronized leases and consuming calls. |
| Native builders | Data-driven builders for `SECURITY_ATTRIBUTES`, `STARTUPINFOA/W` (with `dwFlags`/`wShowWindow`/`lpTitle`/stdio handle leases), `PROCESS_INFORMATION`, `CRYPT_INTEGER_BLOB` (`DATA_BLOB` with `LocalFree` owned bytes extraction), `CRYPTPROTECT_PROMPTSTRUCT`, `WSABUF`, `NOTIFYICONDATAW`, `SHELLEXECUTEINFOA/W` (with explicit `allowedBits` `fMask` flag allowlists), and typed POD wrappers with checked accessors, live nested sub-views, inline UTF-16/ANSI text properties, and Python PEP 688 `__buffer__`. |
| Classic COM | Exact-IID borrowed inputs and eleven audited fixed-IID owned output factories. |
| Asynchronous I/O | Pure-Rust IOCP runtime (`crates/dynwinrt/src/win32_io.rs`) backing `ReadFile`, `WriteFile`, `ConnectNamedPipe` and `ReadDirectoryChangesW` via JS Promises (`AbortSignal`) and Python `asyncio` awaitables (`DynWin32OverlappedOperation`). |
| Subsystems | Lazy-loaded Winsock, GDI+, Media Foundation, and explicit unsafe MAPI utility contexts (`crates/dynwinrt/src/win32_subsystem.rs`) with resource-backed subsystem retention. |
| Tooling | Three-layer entrypoints for both JS (`@microsoft/dynwinrt/win32{,/abi,/unsafe}`) and Python (`dynwinrt.win32{,.abi,.unsafe}`), strict `.d.ts` and `.pyi` declarations, deterministic `win32-census --json`, versioned manifests (`WIN32_MANIFEST_VERSION = 4`, `WIN32_PY_MANIFEST_VERSION = 1`), `--emit-wheel`, examples, and stock-Windows E2E (`-Lang win32` and `-Lang win32-py`). |

The examples under `samples/js/win32` demonstrate system information,
Registry queries and asynchronous file I/O with the namespace layout.

### Fixed-IID Classic COM factories

Enter a COM apartment on the calling thread (`enterComApartment` in JS,
`ComApartment` in Python) and release the returned interfaces before leaving
it. The generated result preserves the signed HRESULT as `status`. Its
interface field is a managed `DynWinRtValue` or `DynComValue`, not a pointer
or Win32 resource. A failed HRESULT or a successful null output yields
`null`/`None`. Pass a live value to `coIsHandlerConnected` /
`co_is_handler_connected`, or project a stream with `IStream._fromNative`
or `project_as(raw, IStream)`. Release each view independently with
`.release()` or a Python `with` block.

| Native exports | Owned output | Additional requirements |
| --- | --- | --- |
| `SHCreateStreamOnFileW`, `SHCreateStreamOnFileEx` | `IStream` | The optional [Ex template](https://learn.microsoft.com/windows/win32/api/shlwapi/nf-shlwapi-shcreatestreamonfileex) is reserved; the projection passes NULL. |
| `CreateBindCtx` | `IBindCtx` | The projection supplies [reserved DWORD zero](https://learn.microsoft.com/windows/win32/api/objbase/nf-objbase-createbindctx). |
| `CreateFileMoniker`, `CreateItemMoniker`, `CreateAntiMoniker` | `IMoniker` | No subsystem context. |
| `SHCreateItemFromParsingName` | `IShellItem` | Pass a path and a borrowed `IBindCtx` or `null`/`None`. |
| `D2D1CreateFactory` | `ID2D1Factory` | Pass a factory type and `D2D1_FACTORY_OPTIONS` or `null`/`None`. |
| `DWriteCreateFactory` | `IDWriteFactory` | Pass a factory type. No subsystem context. |
| `MFCreateSample`, `MFCreateMediaType` | `IMFSample`, `IMFMediaType` | Pass an open `initializeMediaFoundation()` / `init_media_foundation()` context. Closing it prevents new calls but defers shutdown until the last retained COM view releases its reference. |

The v3 `owned-com` ownership tag records the fixed IID in canonical byte
order. Older decoders reject the unknown tag. A typed interface pointer alone
never authorizes adoption: codegen checks the audited function fingerprint,
output direction, depth and IID. The runtime requires a pure pointer output
with no handle cleanup, defined only on nonnegative HRESULT. `ResultOwners`
captures each non-null +1 before fallible decoding and drops undelivered
references. `CallResult::take_com_object` transfers it once by output index;
the sendable `Value::ComObject` marker carries no address. COM references
remain apartment-local and release before their subsystem guard.

The `fixed-com-iid` effect pairs a required `const GUID*` input with an
untyped `void**` output. The pinned metadata uses `void**` even for
[DirectWrite](https://learn.microsoft.com/windows/win32/api/dwrite/nf-dwrite-dwritecreatefactory),
whose header declares `IUnknown**`. Only the three Shell item, Direct2D and
DirectWrite exports above have this effect. Codegen checks the interface IID
in metadata and emits its GUID bytes instead of a public argument. The native
plan checks the DLL, export, signature and owned IID, then passes a private
aligned GUID rather than trusting the input buffer. None of these factories
retains Media Foundation. Their managed results do not imply complete safe
COM method coverage: the graphics tests use the explicitly generated
`ID2D1FactoryUnsafe` and `IDWriteFactoryUnsafe` companions.

Managed queries, interface results from an MF-backed receiver, and supported
Automation copies retain the MF lifetime independently of the original wrapper.
Only a direct factory result or a same-identity query of it may accept a
subsystem-dependent COM input. A method result inherits lifetime protection,
not permission to store another object: an `IBindCtx` retrieved through
`GetUnknown` still rejects that transfer. Automation copies preserve each
element's provenance instead of applying one element's lease to its siblings.

Flat Win32 rejects these inputs unless an audited `call-scoped-com-input`
contract proves that the reference cannot escape. Only parameter 0 of
`CoIsHandlerConnected` qualifies. The runtime rechecks the export at dispatch
so a prepared borrow cannot be reused with `IUnknown_SetSite`.
Borrowed address inspection does not transfer ownership or extend the lifetime.

### Synchronous enumeration snapshots

`enumWindows()`, `enumChildWindows(parent)` and `enumThreadWindows(threadId)`
return borrowed `HWND` values. `enumDisplayMonitors(hdc, clip)` returns
`{ monitor, rect }` entries in JavaScript and `enum_display_monitors(hdc, clip)`
returns `(HMONITOR, RECT)` pairs in Python. Pass `null`/`None` for both arguments
to enumerate the virtual desktop, or supply a borrowed `HDC` and/or a GDI
`RECT` to restrict the region. Managed `HWND` and `HDC` inputs are leased for
the native call, which runs without the Python GIL. Closed resources and
mismatched cleanup kinds are rejected before dispatch. A snapshot does not
keep windows or monitors alive.

Only these four pinned user32 exports have a `synchronous-enumeration`
contract. Rust supplies the callback and context, copies each rectangle before
returning from the same-thread callback, and never retains the callback HDC.
Host objects are built only after the native call returns. The 65,537th item
stops enumeration and raises an error rather than returning a partial list.
A false result with no items and cleared LastError means an empty list only
for child and thread enumeration; other false results report the captured
LastError. The remaining 394 callback omissions still require separate contracts.

## Contract boundary

```text
Windows.Win32.winmd facts
    + independent Win32 JSON semantic evidence (contracts/win32/)
    -> language-neutral lowering (codegen/win32/shared/)
    -> JS/TS (codegen/win32/javascript/) & Python (codegen/win32/python/) projections
    -> generic renderers and pure-Rust core plans (crates/dynwinrt/src/win32*.rs)
```

`tools/dynwinrt-codegen/contracts/win32/` owns Win32-specific manual evidence,
including the slimmed domain-default `policy-domains.json` (which sets
`requireExplicitFunctionContract: true` on `Windows.Win32.Graphics.GdiPlus` so
un-SAL-annotated `gdiplusflat.h` exports cannot be promoted without explicit
function-level audit). Pure-Rust core runtime logic lives in
`crates/dynwinrt/src/{win32.rs, win32_subsystem.rs, win32_descriptor.rs,
win32_io.rs, win32_resource.rs, win32_aggregate.rs, win32_contract.rs,
win32_module.rs, win32_result_cleanup.rs}` so JS (`bindings/js`) and Python
(`bindings/py`) share one native ABI, resource-coordination, aggregate-layout,
subsystem, and IOCP implementation. COM retains its own interface/IID/vtable
contracts. Both follow the
[contract evidence principles](classic-com-contract-evidence-registry.md);
their selectors and ABI models are not interchangeable.

Generate-command routing uses one lazily loaded flat-function index for the
metadata set, rather than rereading and hashing WinMD for every requested COM
interface. Presence-only lookup preserves the existing DllImport-based routing
order and does not compute provenance hashes. Actual flat Win32 parsing still
performs the unchanged metadata-hash and contract-fingerprint validation.

Metadata-complete shapes use generic projection. Manual facts such as missing
count relationships, ownership, cleanup, special layouts and lifecycle
requirements belong in typed, closed contracts with exact selectors,
fingerprints, metadata provenance and authoritative evidence. Contracts must
not contain JavaScript, declaration fragments, arbitrary cleanup functions or
unconstrained native adapter names. Unsupported facts remain explicit errors.

Refactoring must not weaken an existing safety boundary to increase
coverage. If a behavior needs a correctness fix, implement and
document that fix and exercise its nearest failure case rather than silently
dropping the API or relabeling it as supported.

### Shared protocol and result model

`crates/dynwinrt-win32-contracts` is the single source of the Win32 wire types,
version handling and structural validation. It depends on neither Windows,
libffi nor a language binding. Metadata validation still proves pointer depth,
encoding, type identity and provenance against the selected WinMD; core still
checks the executing ABI and its supported capabilities. Sharing the protocol
does not merge these responsibilities or the WinRT/COM models.

Version 3 describes every direct return, native output slot and declared
caller-aggregate result field with a
`ResultContract`: a target, explicit success/failure policies and bounded,
non-overlapping conditional overrides. The schema is derived from these Rust
types rather than separately maintained protocol definitions. Unknown fields,
unsupported versions, contradictory cases and incomplete slot coverage fail
before native dispatch.

| Resolved result policy | Native behavior |
| --- | --- |
| Undefined | Do not decode the payload, adopt a resource or call a cleanup function on it. |
| Defined value or borrowed result | Deliver the value, or discard it without inventing an independent native owner. |
| Defined owned result | Transfer an owned value when delivered; otherwise run the exact declared cleanup even when the overall operation failed. |
| Defined input alias | Validate the declared input relationship and share its owner; never create a second owner by matching arbitrary handle numbers. |

Delivery is independent from native validity and ownership. A valid discarded
resource uses `Value::Discarded`, not the undefined-output state. Direct returns
and out parameters have cleanup guards before any fallible conversion, so an
allocation or conversion failure also retires valid, untransferred resources.
Language projection chooses nullability and exception/result shape; it cannot
erase cleanup obligations.

Direct-return and independent out-slot resource owners are captured before
fallible result processing. An error retires untransferred results and preserves
any failed cleanup in `win32::CallError::cleanup_failures()`, together with its
result target, original cleanup error, and shared `OwnedResource`. This includes
results converted earlier in the call but not yet delivered to the caller.
`retry_cleanup()` attempts every retained cleanup without invoking the original
function again; successful owners stay closed and failed owners remain available
for another retry. Native consumption and resource effects are not rolled back
by a result-processing failure. Callers can also retain
or explicitly close the same resource owner through the failure record.
No raw-handle re-adoption or process-global recovery queue is used.

The JavaScript call boundary retains byte/string storage independently of managed
COM inputs. COM admission and leases, retained-storage validation, and aggregate
owner validation precede native dispatch. After these checks, plans with owned
direct returns or out slots prepare their JavaScript recovery carrier before
dispatch; scalar and aggregate-only plans do not allocate that carrier.

JavaScript recovery wrapping uses null-prototype property descriptors. If an
`AggregateError` cannot be constructed or decorated after projection failure,
the original native error carrier is rethrown rather than replaced by the
wrapping exception. `DynWin32CallError.getCleanupFailures(error)` and
`DynWin32CallError.retryCleanup(error)` work without installing an instance
prototype, including for non-extensible carriers. Keeping the thrown carrier
therefore keeps the native cleanup owner and its recovery path alive.

`CallPlan::invoke()` returns the Win32-specific `CallError` on failure; its
`message()` and `source_error()` preserve the original invocation error.
Dropping the error releases its retained owners and performs best-effort cleanup.
Deterministic recovery requires keeping the error or resource alive, resolving
the reason cleanup was refused, and retrying. The runtime does not remove native
close-protection flags or bypass resource leases. Aggregate-field ownership
continues to reside in the caller's aggregate buffer.

Descriptors without a version are read as version 1. Their historical null
resource results and cleanup behavior are isolated in an explicit compatibility
adapter and lowered to the common execution plan. Version 2 slot-only contracts
remain readable; aggregate field targets require version 3. New generated code emits
version 3. Metadata ownership evidence alone does not prove a pointer is defined
on failure: new generation leaves that failure result undefined unless reviewed
result evidence establishes validity and the required cleanup/delivery policy.

An aggregate pointer remains a physical input pointer; it is not converted into
a pointer-to-pointer or an owned aggregate allocation. Its `pointeeDescriptor`
retains the exact native layout and ordered `outputFields`. The caller owns the
structure bytes, while the native buffer's result store independently owns
resources written into fields such as `PROCESS_INFORMATION.hProcess/hThread`.
Field validity, cleanup and native completion state for every described aggregate
are registered immediately after native dispatch, before any per-field conversion
or discard cleanup can fail, before return/out decoding and before N-API wraps
`_call`. Taking a field moves the existing resource owner rather than adopting
its handle a second time. Failed discard cleanup preserves the original field
bytes and cleanup guard for retry by `prepare()` or destruction; merely attempting
cleanup does not release ownership or remove overlapping-write protection.
Generated code does not rely on JS prepare/mark calls for this lifetime boundary.
Legacy manual mark helpers cannot erase already registered native ownership.

Output-buffer reuse first locks the aggregate storage, then coordinates input
owners and old owned-field results in one identity-ordered resource lock set.
If retiring an old field would close an input owner in the same call, invocation
fails before any old output is retired or the native function is dispatched.
`field_value()` shares the field's owner; use `take_field()` to move that owner
out before reusing its buffer as an output. Input-alias result policies do not
retire their shared input owner. Retirement uses the already acquired owner
guards rather than recursively calling a locking `close()` method.

Once all output guards and native aggregate states are registered, the call
commits successful input consumption and resource effects while input-resource
locks are still held, before any field/return/out conversion or discard cleanup.
The decision uses native success, not result-delivery success. A native failure
leaves consuming-input ownership and success-only resource effects unchanged,
even when valid failure outputs subsequently fail to decode or clean up.

Legacy raw-field adoption is explicitly `unsafe` in Rust, including the binding
adapter entrypoint. The caller must prove that successful fields are initialized
and valid, that each non-null owned resource transfers exclusive ownership, and
that its declared cleanup matches the allocator/resource kind. Native writes must
have completed; borrowed handles and duplicated owning fields cannot be adopted.
Safe aggregate construction, reads and writes only manage bytes, not resource
ownership. If field conversion fails with raw cleanup still pending, safe writes
cannot overwrite any part of those cleanup targets until they are retired.
Version 3's native result registration does not use this legacy adoption boundary.

## Runtime and package boundary

Win32 stays outside the public WinRT model and both language roots
(`@microsoft/dynwinrt` and `dynwinrt` stay WinRT-only). Both runtimes enforce a
strict three-layer boundary:

| Layer | JavaScript / TypeScript | Python | Responsibility |
| --- | --- | --- | --- |
| Tier 1 (safe) | `@microsoft/dynwinrt/win32` | `dynwinrt.win32` | Safe user-facing resources (`DynWin32Resource`, `Symbol.dispose` / `with`), POD storage (`DynWin32NativeStruct`, PEP 688 `__buffer__`), subsystem contexts (`DynWin32SubsystemContext`), `DynWin32CallError`, overlapped async operations, and branded Win32 handles (`dynwinrt._handles` shared `NewType` identities in Python). |
| Tier 2 (codegen ABI) | `@microsoft/dynwinrt/win32/abi` | `dynwinrt.win32.abi` | Validated call-plan binding (`DynWin32Function`, `DynWin32CallResult`, `native_struct` / `native_struct_value`, layout checks) imported internally by safe generated Win32 modules (not re-exported by Tier 1 or generated safe `.pyi` stubs) and never exposes raw pointers or legacy adoption. |
| Tier 3 (unsafe) | `@microsoft/dynwinrt/win32/unsafe` | `dynwinrt.win32.unsafe` | Raw pointers, `pointerAddress` / `pointer_address`, manual unsafe binding, legacy aggregate marking, and MAPI utility initialization. Never imported by Tier 1 or safe generated Win32 modules. |

Existing WinRT and COM entrypoints remain unchanged. Sharing behavior-neutral
private FFI storage/execution remains allowed.

Native invocation follows completed plans; it does not infer pointer meanings
from JavaScript objects. Handle values, dereferenced storage and owned resources
remain distinct. Resource consumption and lease acquisition are synchronized.
Buffer bounds come from validated native backing storage, not spoofable JS
length properties. Unknown ownership or successful out-of-bounds lengths must
not produce success-shaped fallback values.

Output relationships and validity are part of the native call contract, not
renderer-specific Registry rules. Bounded input predicates are evaluated before
the call; native return conditions are evaluated immediately after the call.
The resulting output disposition is applied before decoding, ownership adoption
or cleanup. Undefined outputs use `Value::Unavailable`; language projection maps
that outcome to `null`, rather than reading a native value and hiding it afterward.

`RegOpenKeyA/W` with a null/empty subkey returns an alias of its input.
Managed aliases share the existing owner, close state and leases; borrowed input
handles stay borrowed. `RegOpenKeyExA/W` applies that relationship only to the
documented native predefined-key case. Its predicate compares the full,
pointer-sized signed handle value: on 64-bit Windows, a zero-extended
`0x80000002` can produce a new owned handle, whereas the native predefined value
is sign-extended. These representations must not be merged by masking away
the upper bits. Aliases are authorized by exact contracts and
checked against the specified input, never discovered by globally merging handle
numbers. For `RegQueryValueExA/W` and `RegGetValueA/W`, performance-data queries
remain supported: successful results retain their size, while
`HKEY_PERFORMANCE_DATA` combined with `ERROR_MORE_DATA` exposes `dataSize: null`
without decoding the undefined count. Callers grow a separate capacity and retry.
Normal-key size queries retain their prior behavior.

Native Win32 carriers use type tags rather than mutable JavaScript prototypes.
Manual raw pointers, unsafe bindings, legacy aggregate marking, and MAPI
utility initialization live exclusively on the Tier 3 unsafe subpath; safe
generated helpers import only Tier 1 and Tier 2. x86 plan invocation remains
explicitly unsupported; both x64 (`e2e-runtime`) and native ARM64 (`e2e-arm64`)
execute the live JS and Python Flat Win32 E2E suites in CI.

Win32 optional lifecycle DLLs are loaded on explicit subsystem initialization,
not on addon or generated-wrapper import. Winsock, GDI+, Media Foundation and
MAPI use complete typed startup/shutdown function tables, including rollback
and native error-query entrypoints. Every required export is resolved before
Startup; neither a missing module/export nor a failed Startup publishes a
context. Module and function-table caches retain successful values only, so
later requests can retry failures. Winsock version-negotiation rollback failure
is reported and retried before any new Startup.

The shared Win32 module loader accepts bare system DLL/DRV names, uses
`LOAD_LIBRARY_SEARCH_SYSTEM32`, and owns each successful load reference.
Concurrent first loads publish one module and release losing references outside
the cache lock. Cached modules and tables live for the process; their lifetime
is separate from subsystem activation. The last context closes the activation,
not the DLL. Explicit Shutdown failure leaves the context active for retry.
Ordinary export plans still bind lazily, and subsystem-exempt contracts do not
gain an initialization requirement. WinRT/COM models and foundational imports
remain unchanged. Normal shared-addon PE import tables must not contain these
optional lifecycle DLLs; test-hook-only COM media fixtures retain their separate
native test dependencies.

Generated `Apis.js` and `apis.py` share identical serialized call contracts
within each module, not bound functions. Each export builds its descriptor
on first use and caches only a successful bind. Parameter helpers supply the
required type and direction; omitted optional fields use the defaults in
`win32_descriptor::parse_function_spec`.

MAPI utility symbols follow the same loading and caching policy. Their x86
exports carry stdcall suffixes (`ScInitMapiUtil@4`, `DeinitMapiUtil@0`);
binding them as unconditional undecorated imports would prevent unrelated
WinRT/COM consumers from loading the addon. Missing utility exports produce
an explicit error when that subsystem is requested. The system DLL is a
dispatch stub, not a MAPI provider: utility initialization requires an installed,
configured provider matching the process architecture. Without one, the stub
can display a native initialization message before returning `E_FAIL`, as
documented in [MAPI stub registry settings](https://learn.microsoft.com/en-us/previous-versions/windows/desktop/windowsmapi/mapi32-dll-stub-registry-settings).
The unsafe entrypoint preserves that native behavior; it does not install a
provider, change mail-client registration, or substitute a successful no-op.

`GetCurrentProcess` and `GetCurrentThread` return borrowed `HANDLE` bits
(`bigint` in JS, `int` in Python), never closeable resources. The all-ones
process value is valid here. The thread value refers to the thread **using**
it, not necessarily the one that obtained it. Pass these directly to
`OpenProcessToken` (close only the returned token) or `GetThreadDescription`.
The latter preserves the signed HRESULT in `status`. On nonnegative status
it copies the UTF-16 text, including empty strings. On failure the description
is `null`/`None`. The output starts at NULL and any allocation is released
with `LocalFree` without decoding failed output.

`GetStdHandle` remains unprojected. A borrowed return alone would accept
`INVALID_HANDLE_VALUE`, while the ordinary valid-handle rule also rejects
NULL (a valid absent standard stream). It needs failure-only `LastError`
and a distinct absence result.

`CreateToolhelp32Snapshot` has a pinned owned-return contract like `CreateFileW`.
`INVALID_HANDLE_VALUE` produces no resource and preserves the captured last
error. A valid snapshot owns one `CloseHandle` obligation; enumeration borrows
it. A `HANDLE` return by itself is not evidence of ownership.

The four IOCP contracts pin parameter roles in native order. Use a managed
handle opened with `FILE_FLAG_OVERLAPPED`. Pipe connection treats an already
connected client (`ERROR_PIPE_CONNECTED`) as success. Directory watches also
require `FILE_FLAG_BACKUP_SEMANTICS` and `FILE_LIST_DIRECTORY`; they reject
skip-on-success mode. The runtime owns `OVERLAPPED` and DWORD-aligned storage
and passes a null completion routine. It validates `NextEntryOffset` and
UTF-16 `FileNameLength` against the completed byte count before copying that
prefix into the caller's buffer. Zero bytes indicates overflow: rescan the
directory rather than interpreting stale buffer contents.

The IOCP engine retains native state through terminal completion, including
cancellation. The limits are 1,024 pending operations, 64 MiB per
operation and 256 MiB of pending private buffers. These limits include completed
results waiting to be consumed or discarded, not only active OS requests.
A shared worker set is used,
not one blocked OS/libuv worker per operation. Subsystem call guards prevent
close from racing synchronous dependent calls. File I/O retains its native
resource leases independently and does not require these optional subsystems.
Opaque unsafe subsystem resources remain caller-managed: callers must retain
their context for the required native lifetime. A future managed subsystem-owned
resource or asynchronous operation requires an explicit retained subsystem
lease; DLL caching alone does not provide that activation lifetime.

The native Win32 I/O module owns the operation registry, stable `OVERLAPPED`,
private buffers, cancellation and terminal completion. It can run from Rust
without loading Node. Native completion records keep their storage, resource
occupancy and quota ownership until consumption or discard; failed notification
or a dropped consumer cannot strand them.

Native operations hand off owning records through a native queue/channel. They
do not retain an arbitrary callback closure that can capture adapter objects.
The Node adapter independently owns its completion receiver and TSFN
registrations; even indirectly, no native operation owns a TSFN.

The private Node bridge keeps JS references and original backing information on
the owner thread. That thread revalidates the backing, performs read copy-back
and delivers the callback. No Node Buffer, N-API environment/reference or TSFN
type enters core I/O. Environment teardown cancels native work without freeing
OS-owned storage early, while JS references are released on their owner thread.
COM/WinRT carriers and their backing-storage ownership remain separate from
the native Win32 I/O engine. The adapter uses the private
`js_storage::RetainedBuffer` for JS ownership and
the original view; completion, cancellation and resource coordination remain
Win32-specific. Synchronous Win32 byte/string storage also uses shared storage
primitives directly, separate from managed COM inputs. See
[JavaScript binding internals](javascript-binding-internals.md).

Generic resource coordination governs borrowing, consuming, state mutation and
asynchronous occupancy. File-specific modes and association state belong to a
typed file capability, not a growing collection of API-specific fields on the
generic owner. Neither a string-keyed state bag nor a global handle-value owner
registry is used.

File completion notification changes have a typed resource state effect.
Native mode changes are serialized with managed calls and rejected while an
asynchronous lease exists, including a prepared operation not yet submitted.
Successful changes only add mode bits; failures do not update state. Before
each IOCP submission the runtime queries the actual native notification modes,
so a preconfigured handle is not assumed to use defaults. Synchronous success
with `FILE_SKIP_COMPLETION_PORT_ON_SUCCESS` completes locally through the same
retirement path; ordinary synchronous success and `ERROR_IO_PENDING` still wait
for their IOCP packet. Buffers and leases are retired exactly once in either path.
Raw/unsafe handle escape does not authorize concurrent foreign mutation or close
of a managed handle.

## Namespace output

Generated JavaScript/TypeScript modules use a lowercase/kebab namespace
directory mapping, for example
`win32/windows/win32/system/registry/Apis.js`, tracked by
`.dynwinrt-win32-manifest.json` (`WIN32_MANIFEST_VERSION = 4`). Generated
Python modules use a PEP 8 snake_case namespace directory mapping, for example
`win32/windows/win32/system/registry/apis.py` + `apis.pyi`, lazy PEP 562
namespace `__init__.py` + static `__init__.pyi`, a `py.typed` marker, and
optional direct PEP 427 wheel emission (`--emit-wheel`), tracked by
`win32/.dynwinrt-win32-py-manifest.json` (`WIN32_PY_MANIFEST_VERSION = 1`).
Both targets use the shared atomic output transaction, retaining other
generated namespaces on incremental runs and rejecting stale or conflicting
output.

Win32-only packages do not acquire a WinRT package-root entrypoint. Mixed
generation preserves existing root exports and adds explicit Win32 subpaths.
Namespaces containing COM interfaces retain explicit `--class-name`
selection; use their `Apis` container for flat exports.

Flags declarations permit normal bitwise combinations while ordinary enums
retain their member types (`IntFlag` / `IntEnum` in Python). ABI-width
validation remains separate from the static type surface. CI uploads the
complete `dist` runtime tree and native Python wheels, matching the published
distribution boundaries, and verifies every public entrypoint through CJS,
ESM, Python imports, strict typechecks, and native dispatch.

## Tests

Behavior is protected by contract, ABI, ownership, generated-output, package,
and live Windows API tests:

| Tests | Assertions |
| --- | --- |
| Shared Win32 contract tests | Strict version decoding, legacy migration, complete result coverage, ownership/delivery combinations, disjoint conditions and Rust-derived schema consistency. |
| Codegen Win32 unit tests | Exact contract selectors and drift rejection, typed ABI and ownership plans, count/size relationships, native layouts, builders, return conventions and generated behavior. |
| Core Win32 unit tests | Real FFI scalar/aggregate calls, output ordering, success/failure and cleanup, handle leases and consuming calls. |
| Aggregate field result tests | Caller-owned storage identity, per-field validity and ownership, failed delivery before `_call` wrapping, partial and cross-aggregate conversion failures, unsafe legacy transfers, safe-write protection, extraction, failed discard cleanup retry and real `CreateProcessW` handle retirement. |
| Aggregate owner lock tests | Bounded real `DuplicateHandle` reuse, shared-owner rejection without mutation, moved/distinct owners, input-alias policies, failed/busy retirement, invalid-input preservation and ordered/cross-thread resource coordination. |
| Native side-effect tests | Input consumption, alias/lease state and real file completion-mode updates across native success/failure, field/return conversion errors and discard cleanup failure. |
| Result cleanup recovery tests | Protected-handle cleanup failures for direct returns and out slots, partial conversion, cleanup of other results, repeated and partial retries, shared owner state, lease exclusion, and best-effort error destruction. |
| Native I/O tests | Real local file/pipe I/O without Node, synchronous/pending completion, cancellation, dropped consumers, queued-result quotas and exact lifetime retirement. |
| JS Win32 tests | Native carrier identity, argument/descriptor validation, encoded strings and buffers, resource lifetimes, `Symbol.dispose`, IOCP cancellation/capacity, unsafe `pointerAddress` pointer-vs-by-value separation, and subsystem state. |
| Python Win32 tests | Three-layer isolation (`dynwinrt.win32{,.abi,.unsafe}`), POD field codecs + live sub-views + PEP 688 `memoryview`, `asyncio` IOCP overlapped I/O & cancellation, `DynWin32CallError` cleanup retry, GC cycle breaking, and `run_stubtest.py` API verification. |
| Module/lifecycle loading tests | Controlled System32 paths, successful-cache identity, retryable failures, concurrent load reference balance, complete function-table publication, startup/shutdown/rollback state, and the actual shared-addon PE import boundary. |
| Win32 CLI & census tests | Namespace/enum files, relative runtime imports, CJS/ESM/Python resolution, `--emit-wheel`, missing or malformed output, atomic failure/rollback and retry, incremental regeneration, coexistence with WinRT/COM, and double-run byte-identical `win32-census --json` determinism. |
| Generated-module tests | Load every currently admitted JS/enum module as CJS and ESM without native dispatch, compile JS `.d.ts` with strict `tsc`, compare JS/Python projections across 222 namespaces, parse Python output for all 183 supported namespaces (`ast.parse`), and run `mypy --strict` + strict `pyright` on representative packages and consumer contracts. |
| Win32 E2E runners | Live stock-Windows JS (`-Lang win32`, `tests/e2e/runners/win32/*.mjs` + `win32_contracts.ts`) and Python (`-Lang win32-py`, `tests/e2e/runners/win32_py/*.py` + `win32_contracts.py`) covering Registry, POD/builders/DPAPI/`FreeWith`, IOCP, subsystems & lazy DLL loading, and `--emit-wheel` install smoke on both x64 and native ARM64. |

The existing CI jobs run these tests together with WinRT and Classic COM
regressions. The census minimum is an additional coverage signal, not proof
of correctness or a substitute for explicit behavioral assertions.
`npm test` includes Win32 consumer typechecking; the existing CI jobs run the
Rust binding tests and Node suite in addition to generated E2E scenarios.

Real-metadata tests read `DYNWINRT_WIN32_WINMD`. CI also sets
`DYNWINRT_REQUIRE_WIN32_METADATA=1` so missing metadata is a failure, not an
unnoticed skip. Live scenarios require stock Windows; optional-device and
ARM64 execution coverage must be reported separately from compilation.
Native subsystem lifecycle tests run in isolated, time-bounded processes with
initialization/cleanup stage output, so a platform startup failure cannot
silently block unrelated tests behind a process-global lock.

Deterministic lifecycle tests use test-only function tables to exercise the
same context, counting and call-guard implementation. They cover reserved
flags, first-lease initialization, last-lease cleanup, retries after startup
or shutdown failure, rollback, missing exports, aliases, idempotent close,
`Drop` and concurrent close. Separate integration cases invoke the installed
Winsock, GDI+ and Media Foundation APIs; only positively identified missing
optional DLLs or lifecycle exports permit a skip, not arbitrary Startup
failures. Architecture-specific MAPI system export resolution is mandatory
without invoking a provider.

The real MAPI lifecycle test remains available separately on a machine with a
configured provider (for example, matching-bitness Outlook). It is ignored by
default, fails on initialization errors/timeouts, and never treats an unavailable
provider as success:

```powershell
cargo test -p jswinrt_rs --lib win32_subsystem::tests::mapi_utility_contexts_use_installed_provider -- --exact --ignored --nocapture
```
