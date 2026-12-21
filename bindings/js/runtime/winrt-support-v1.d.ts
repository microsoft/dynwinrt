// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import type { DynWinRtValue, WinRtObject } from '@microsoft/dynwinrt'

/** Clone a live value. The caller owns and releases the returned handle. */
export declare function unwrapNativeValue(value: DynWinRtValue | WinRtObject): DynWinRtValue

export declare const WINRT_SUPPORT_VERSION: 1
export type WinrtSupportCapability =
  | 'arrays'
  | 'structs'
  | 'implementations'
  | 'array-release'
  | 'uncounted-fill'
  | 'delegate-arrays'
  | 'delegate-structs'
  | 'delegates'
  | 'async'
  | 'progress'
  | 'scheduled'
  | 'composition'
  | 'full-methods'

export interface ProjectedType<T extends WinRtObject> {
  readonly prototype: T
}

type _DisposableProjectedLifetimeScope = SymbolConstructor extends {
  readonly dispose: infer DisposeSymbol extends symbol
}
  ? { [K in DisposeSymbol]: () => void }
  : {}
type _AsyncDisposableProjectedLifetimeScope = SymbolConstructor extends {
  readonly asyncDispose: infer AsyncDisposeSymbol extends symbol
}
  ? { [K in AsyncDisposeSymbol]: () => Promise<void> }
  : {}

export type ProjectedLifetimeScope = {
  readonly disposed: boolean
  readonly pendingAsyncCount: number
  readonly hasPendingAsync: boolean
  createChildScope(): ProjectedLifetimeScope
  run<T>(fn: (scope: ProjectedLifetimeScope) => T): T
  dispose(): void
  disposeAsync(timeoutMs?: number): Promise<void>
} & _DisposableProjectedLifetimeScope &
  _AsyncDisposableProjectedLifetimeScope

/** Non-owning lifecycle and diagnostics controller for a composed instance. */
export type ProjectedCompositionOwner = {
  disconnect(): void
  dispose(): void
  readonly isClosed: boolean
  readonly isAlive: boolean
  takeError(): string | null
} & _DisposableProjectedLifetimeScope

type ErrorCodes = {
  readonly SCOPE_DISPOSED: 'DYNWINRT_SCOPE_DISPOSED'
  readonly SCOPE_LIFO_VIOLATION: 'DYNWINRT_SCOPE_LIFO_VIOLATION'
  readonly SCOPE_PENDING_ASYNC: 'DYNWINRT_SCOPE_PENDING_ASYNC'
  readonly SCOPE_ASYNC_TIMEOUT: 'DYNWINRT_SCOPE_ASYNC_TIMEOUT'
}
export type ProjectedLifetimeErrorCode = ErrorCodes[keyof ErrorCodes]

/** The same public subset as a generated lifetime.d.ts; other helpers are for generated JS only. */
export interface WinrtSupport {
  readonly ProjectedLifetimeErrorCode: ErrorCodes
  trackProjectedValue<T extends object>(value: T, typeName: string): T
  withoutProjectedLifetimeScope<T>(fn: () => T): T
  castProjectedValue<T extends object>(value: T, iid: unknown, typeName: string): T
  castProjectedValueOwned<T extends object>(value: T, iid: unknown, typeName: string): T
  castProjectedValueBorrowed<T extends object>(value: T, iid: unknown, typeName: string): T
  projectOwnedDelegate<T extends object>(value: DynWinRtValue, fromValue: (value: DynWinRtValue) => T | null): T | null
  projectOwnedDelegateArray<T extends object>(
    arrayValue: DynWinRtValue,
    fromValue: (value: DynWinRtValue) => T | null,
    limit?: number,
  ): Array<T | null>
  /** Borrows the input. The returned view owns an independent reference. */
  projectAs<T extends WinRtObject>(value: DynWinRtValue | WinRtObject, type: ProjectedType<T>): T
  unwrapNativeValue(value: DynWinRtValue | WinRtObject): DynWinRtValue
  releaseProjected(...values: Array<WinRtObject | DynWinRtValue | null | undefined>): void
  createProjectedLifetimeScope(): ProjectedLifetimeScope
  withProjectedLifetimeScope<T>(fn: (scope: ProjectedLifetimeScope) => PromiseLike<T>): Promise<T>
  withProjectedLifetimeScope<T>(fn: (scope: ProjectedLifetimeScope) => T): T
  isTypedArray(value: unknown, tag: string): boolean
  getCompositionOwner(value: WinRtObject): ProjectedCompositionOwner | null
  /** Disconnect override callbacks without releasing the instance. */
  disposeComposition(value: WinRtObject): void
}

/** Validate the shim's literal version and required capabilities against the loaded native runtime. */
export declare function requireWinrtSupport(
  runtime: typeof import('@microsoft/dynwinrt'),
  version: typeof WINRT_SUPPORT_VERSION,
  capabilities?: readonly WinrtSupportCapability[],
): void

/** Create once per generated package, not once per projected type. */
export declare function createWinrtSupport(
  runtime: typeof import('@microsoft/dynwinrt'),
  version: typeof WINRT_SUPPORT_VERSION,
  capabilities?: readonly WinrtSupportCapability[],
): WinrtSupport
