# Diagnose failures without parsing messages

Use the root runtime inspector for WinRT, Classic COM and flat Win32.
Keep the original exception: a diagnostic record cannot release a resource.
Never match localized text or assume a JS `error.code` is a catalog code.

```js
import { inspectError } from '@microsoft/dynwinrt'

function report(err) {
  const info = inspectError(err)
  console.error(info.surface, info.code, info.hresultHex, info.win32Error,
                info.stage, info.remediation)
  return info.retryable && info.code === 'ERR_TRANSIENT_BUSY'
}
```

```python
from dynwinrt import DynErrorInfo, inspect_error

def report(exc: BaseException) -> bool:
    info: DynErrorInfo = inspect_error(exc)
    print(info.surface, info.code, info.hresult_hex, info.win32_error,
          info.stage, info.remediation)
    return info.retryable and info.code == "ERR_TRANSIENT_BUSY"
```

Numeric details, stage and remediation may be absent. `surface` is `winrt`,
`com`, `win32` or `unknown`; a recognized numeric error does not prove origin.
`hresult` is signed. Preserve the original error and stack when propagating.

## Decide before retrying

- Only retry a busy operation if replay is safe. Bound attempts and elapsed
  time, back off and observe cancellation. Recheck state before any write.
- Cleanup failure is **not** permission to repeat a call. Keep the original
  `DynWin32CallError`, inspect retained failures and retry only cleanup with
  `DynWin32CallError.retryCleanup(err)` or `exc.retry_cleanup()`. Surface any further failure.
- Otherwise stop. Correct the cause or propagate the error. Do not turn
  cancellation into a generic retry or silently fall back to unsafe bindings.

## Catalog

Only the two rows marked **yes** are retryable. The JS lifetime support
module's `DYNWINRT_SCOPE_*` spelling and the `ERR_SCOPE_*` alias are both
recognized; the inspector preserves the spelling it receives. An invented
suffix such as `ERR_SCOPE_OTHER` is not a catalog entry; it maps to `ERR_UNKNOWN`.

| Code | Retry | Action |
|---|---|---|
| `ERR_COM_NOT_INITIALIZED` | No | Initialize the required apartment on this thread. |
| `ERR_COM_CHANGED_MODE` | No | Use a different thread for a different apartment model. |
| `ERR_COM_WRONG_THREAD` | No | Dispatch to the object's owner thread. |
| `ERR_APPMODEL_NO_PACKAGE` | No | Provide package identity or use supported desktop interop. |
| `ERR_CLASS_NOT_REGISTERED` | No | Check registration, architecture and SDK bootstrap. |
| `ERR_NO_INTERFACE` | No | Check the object's actual interfaces and OS version. |
| `ERR_ACCESS_DENIED` | No | Check permissions and declared capabilities. |
| `ERR_INVALID_WINDOW_HANDLE` | No | Reacquire a live HWND and verify its owner. |
| `ERR_WINRT_CLOSED` | No | Acquire a fresh instance. |
| `ERR_WINRT_ILLEGAL_METHOD_CALL` | No | Verify state and call order. |
| `ERR_TRANSIENT_BUSY` | **yes** | Wait; replay only if safe. |
| `ERR_INVALID_ARGUMENT` | No | Verify types, ranges and nullability. |
| `ERR_OUT_OF_MEMORY` | No | Reduce allocations and release unused resources. |
| `ERR_NOT_IMPLEMENTED` | No | Check implementation support. |
| `ERR_WINRT_CANCELED` | No | Respect cancellation. |
| `ERR_WINRT_MEMORY_BUFFER_IN_USE` | No | Release exported memory views before closing. |
| `ERR_WIN32_CLEANUP_FAILED` | **yes** | Retry retained cleanup only. |
| `ERR_WINDOWS_HRESULT` | No | Record the unclassified HRESULT. |
| `ERR_WIN32_LAST_ERROR` | No | Record the unclassified Win32 error. |
| `ERR_SCOPE_DISPOSED` / `DYNWINRT_SCOPE_DISPOSED` | No | Create a new scope and reacquire values. |
| `ERR_SCOPE_LIFO_VIOLATION` / `DYNWINRT_SCOPE_LIFO_VIOLATION` | No | Dispose nested scopes inside out. |
| `ERR_SCOPE_PENDING_ASYNC` / `DYNWINRT_SCOPE_PENDING_ASYNC` | No | Await outstanding work before disposal. |
| `ERR_SCOPE_ASYNC_TIMEOUT` / `DYNWINRT_SCOPE_ASYNC_TIMEOUT` | No | Inspect pending work and the scope timeout. |
| `ERR_UNKNOWN` | No | Propagate with original context. |
