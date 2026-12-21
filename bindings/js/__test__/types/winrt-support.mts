// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import * as runtime from '@microsoft/dynwinrt'
import {
  createWinrtSupport,
  unwrapNativeValue,
  requireWinrtSupport,
  WINRT_SUPPORT_VERSION,
  type ProjectedLifetimeErrorCode,
  type ProjectedLifetimeScope,
  type ProjectedCompositionOwner,
  type ProjectedType,
} from '@microsoft/dynwinrt/winrt-support/v1'

requireWinrtSupport(runtime, WINRT_SUPPORT_VERSION, ['arrays', 'uncounted-fill', 'structs', 'implementations', 'full-methods'])
export const support = createWinrtSupport(runtime, 1, ['delegate-arrays', 'delegate-structs'])
export const { withProjectedLifetimeScope, releaseProjected, ProjectedLifetimeErrorCode: codes } = support
const scope: ProjectedLifetimeScope = support.createProjectedLifetimeScope()
const code: ProjectedLifetimeErrorCode = support.ProjectedLifetimeErrorCode.SCOPE_DISPOSED
const answer: number = support.withProjectedLifetimeScope(() => 42)
const asyncAnswer: Promise<number> = support.withProjectedLifetimeScope(async () => 42)
declare const type: ProjectedType<runtime.WinRtObject>
const view = support.projectAs(runtime.DynWinRtValue.nullValue(), type)
unwrapNativeValue(view).release()
support.unwrapNativeValue(view).release()
// @ts-expect-error native window handles are not projected values
unwrapNativeValue(123)
const owner: ProjectedCompositionOwner | null = support.getCompositionOwner(view)
support.releaseProjected(view)
scope[Symbol.dispose]()
await scope[Symbol.asyncDispose]()

// @ts-expect-error Shim requires a different support contract.
createWinrtSupport(runtime, 2)
// @ts-expect-error Unknown capability.
requireWinrtSupport(runtime, 1, ['unknown'])
// @ts-expect-error Internal tracking is not public.
scope._track(view, 'Test')
// @ts-expect-error Internal untracking is not public.
scope._untrack(view)
// @ts-expect-error A promise cannot escape the asynchronous overload as a number.
const invalid: number = support.withProjectedLifetimeScope(async () => 42)
// @ts-expect-error Not a root export.
runtime.createWinrtSupport(runtime, 1)
