// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import type { DynWinRtMethodHandle, DynWinRtValue } from '../../dist/winrt.js'
import {
  RO_INIT_MULTITHREADED,
  RO_INIT_SINGLETHREADED,
  enterRoApartment,
  roInitialize,
  roUninitialize,
  withByteView,
} from '../../dist/winrt.js'
import type { DynWin32Function, DynWin32Value } from '../../dist/win32-abi.js'

declare const method: DynWinRtMethodHandle
declare const receiver: DynWinRtValue
declare const fn: DynWin32Function
declare const wrapped: DynWin32Value

roInitialize(RO_INIT_SINGLETHREADED)
roUninitialize()
enterRoApartment(RO_INIT_MULTITHREADED).dispose()
withByteView(receiver, (view) => view.byteLength).toFixed()
withByteView({ _obj: receiver }, (view) => view.slice()).subarray(1)
// @ts-expect-error Projected buffers must carry a native value.
withByteView({ _obj: 42 }, () => {})
// @ts-expect-error A scoped byte view cannot cross an async boundary.
withByteView({ _obj: receiver }, async () => 1)

const inputs = ['text', 42, 42n, false, null, receiver] as const
method.invoke(receiver, inputs)
method.invokeAll(receiver, inputs)
fn.invoke([wrapped, 42, 42n, false, null, undefined, new Uint8Array(8)] as const)
// @ts-expect-error Projected objects are not native values.
method.invoke(receiver, [{ _obj: receiver }])
// @ts-expect-error No implicit undefined reference.
method.invokeAll(receiver, [undefined])
// @ts-expect-error Generic pointers have no string encoding.
fn.invoke(['text'])
