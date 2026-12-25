// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import {
  getRuntimeDiagnostics,
  inspectError,
  type DynApiSurface,
  type DynErrorInfo,
  type DynWinRtError,
  type RuntimeDiagnostics,
} from '../../dist/winrt.js'
import * as com from '../../dist/com.js'
import * as win32 from '../../dist/win32.js'

const snapshot: RuntimeDiagnostics = getRuntimeDiagnostics()
snapshot.thread.apartmentOwnersLive.toFixed()
snapshot.winrt.memoryBufferPins.toFixed()
snapshot.com.pendingCompletions.toFixed()
snapshot.win32.allocations.toFixed()
// @ts-expect-error A snapshot does not accept callbacks or options.
getRuntimeDiagnostics(() => {})
// @ts-expect-error Both sections and individual counts are read-only.
snapshot.thread = getRuntimeDiagnostics().thread
// @ts-expect-error Nested counters cannot be assigned.
getRuntimeDiagnostics().winrt.values++
// @ts-expect-error No open-ended index signature.
snapshot.com.address.toFixed()
// @ts-expect-error Diagnostics are only exported from the root.
com.getRuntimeDiagnostics()
// @ts-expect-error Diagnostics are only exported from the root.
win32.getRuntimeDiagnostics()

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
