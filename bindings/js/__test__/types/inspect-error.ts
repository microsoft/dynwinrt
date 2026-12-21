// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { inspectError, type DynApiSurface, type DynErrorInfo, type DynWinRtError } from '../../dist/winrt.js'
import * as com from '../../dist/com.js'
import * as win32 from '../../dist/win32.js'

export function diagnostics(input: unknown, native: DynWinRtError | com.DynComError | win32.DynWin32CallError) {
  const info: DynErrorInfo = inspectError(input)
  const surface: DynApiSurface = info.surface
  const hex: string | undefined = native.hresultHex
  const code: string | undefined = native.dynwinrtCode
  const winrtError: DynWinRtError = new Error()
  const comError: com.DynComError = new Error()
  const retryable: boolean = info.retryable
  // @ts-expect-error An arbitrary error may not have an HRESULT.
  const hr: number = info.hresult
  // @ts-expect-error Diagnostics are read-only.
  info.code = 'other'
  // @ts-expect-error The cross-surface inspector is root-only.
  com.inspectError(input)
  // @ts-expect-error The cross-surface inspector is root-only.
  win32.inspectError(input)
  return { surface, hex, code, retryable, hr, winrtError, comError }
}
