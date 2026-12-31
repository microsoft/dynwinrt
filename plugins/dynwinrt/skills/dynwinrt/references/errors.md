# Diagnose native failures

Use the runtime root for WinRT, Classic COM and flat Win32. Keep the original
exception and stack. Don't parse localized text or assume a JS `error.code`
is a dynwinrt catalog entry.

```js
import { inspectError } from '@microsoft/dynwinrt';

function report(err) {
  const info = inspectError(err);
  console.error(info.surface, info.code, info.hresultHex, info.win32Error,
                info.stage, info.remediation);
  return info.retryable && info.code === 'ERR_TRANSIENT_BUSY';
}
```

```python
from dynwinrt import inspect_error

def report(exc: BaseException) -> bool:
    info = inspect_error(exc)
    print(info.surface, info.code, info.hresult_hex, info.win32_error,
          info.stage, info.remediation)
    return info.retryable and info.code == "ERR_TRANSIENT_BUSY"
```

`surface` is `winrt`, `com`, `win32` or `unknown`. A recognized number
doesn't prove the source. `hresult` is signed; numeric details, stage and
remediation may be absent. Check nonthrowing result records separately.

For a missing file in an existing directory, `loadIconFromFile` throws
`ERR_WINDOWS_HRESULT` (`0x80070002`, `win32Error: 2`), while `createFileW`
with `OPEN_EXISTING` returns `result: null` and `lastError: 2`.

## Check teardown

Compare `getRuntimeDiagnostics()` / `get_runtime_diagnostics()` before and
after cleanup. `com.references` returning to zero confirms no tracked owned COM
references remain. After release, JS `values` may still count temporary wrapper
shells until V8 collects them. WinRT has no `references` counter; compare resource-specific
counts such as `winrt.delegates` against their baseline.

## Retry policy

- **Busy:** retry only if replay is safe. Bound attempts and elapsed time,
  back off, honor cancellation and recheck state before any write.
- **Cleanup failed:** the inspector's record cannot release resources.
  Preserve the original `DynWin32CallError` and retry only retained cleanup
  with `DynWin32CallError.retryCleanup(err)` or `exc.retry_cleanup()`.
  Surface any remaining failure. Never repeat the native operation.
- **Otherwise:** correct the cause or propagate. Don't retry cancellation,
  switch apartments on a live thread or silently use unsafe bindings.

## Inspector catalog

Only entries marked **yes** set `retryable`. The inspector preserves either
spelling of each scope code. Unrecognized codes such as `ERR_SCOPE_OTHER`
map to `ERR_UNKNOWN`; don't invent additional scope categories.

| Code | Retry | Action |
| --- | --- | --- |
| `ERR_COM_NOT_INITIALIZED` | No | Initialize the required apartment on this thread. |
| `ERR_COM_CHANGED_MODE` | No | Use a separate thread for a different apartment model. |
| `ERR_COM_WRONG_THREAD` | No | Dispatch to the object's owner. |
| `ERR_APPMODEL_NO_PACKAGE` | No | Provide package identity or use supported desktop interop. |
| `ERR_CLASS_NOT_REGISTERED` | No | COM: check the CLSID, registration and process bitness. WinRT: check package registration or Windows App SDK bootstrap. |
| `ERR_NO_INTERFACE` | No | Check the actual object and OS version. |
| `ERR_ACCESS_DENIED` | No | Check permissions and declared capabilities. |
| `ERR_INVALID_WINDOW_HANDLE` | No | Reacquire a live HWND and verify its owner. |
| `ERR_WINRT_CLOSED` | No | Acquire a fresh instance. |
| `ERR_WINRT_ILLEGAL_METHOD_CALL` | No | Verify state and call order. |
| `ERR_TRANSIENT_BUSY` | **yes** | Wait; replay only if safe. |
| `ERR_INVALID_ARGUMENT` | No | Check types, ranges and nullability. |
| `ERR_OUT_OF_MEMORY` | No | Reduce allocation size or release unused resources. |
| `ERR_NOT_IMPLEMENTED` | No | Check implementation support. |
| `ERR_WINRT_CANCELED` | No | Respect cancellation. |
| `ERR_WINRT_MEMORY_BUFFER_IN_USE` | No | Release exported views before closing. |
| `ERR_WIN32_CLEANUP_FAILED` | **yes** | Retry retained cleanup only. |
| `ERR_WINDOWS_HRESULT` | No | Record the unclassified HRESULT. |
| `ERR_WIN32_LAST_ERROR` | No | Record the unclassified Win32 error. |
| `ERR_SCOPE_DISPOSED` / `DYNWINRT_SCOPE_DISPOSED` | No | Create a new scope and reacquire values. |
| `ERR_SCOPE_LIFO_VIOLATION` / `DYNWINRT_SCOPE_LIFO_VIOLATION` | No | Dispose nested scopes inside out. |
| `ERR_SCOPE_PENDING_ASYNC` / `DYNWINRT_SCOPE_PENDING_ASYNC` | No | Await outstanding work before disposal. |
| `ERR_SCOPE_ASYNC_TIMEOUT` / `DYNWINRT_SCOPE_ASYNC_TIMEOUT` | No | Inspect pending work and the scope timeout. |
| `ERR_UNKNOWN` | No | Propagate with original context. |
