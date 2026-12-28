// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

type DispatchSource = import('./index.js').DynWinRtValue | DynComDispatch | {
  getIDsOfNames(riid: string, names: string[], lcid: number): number[]
  release(): void
}
type DispatchArgument = DispatchSource | import('./index.js').DynComVariant |
  import('./index.js').DynComSafeArray | null | undefined | boolean | number | string

/** Independent IDispatch view. The caller owns every non-null result. */
export declare class DynComDispatch extends _DisposableComResourceBase {
  constructor(value: DispatchSource)
  getDispId(name: string): number
  call(name: string, ...args: DispatchArgument[]): import('./index.js').DynComVariant | null
  get(name: string, ...args: DispatchArgument[]): import('./index.js').DynComVariant | null
  put(name: string, value: DispatchArgument, ...indexArgs: DispatchArgument[]): void
  putRef(name: string, value: DispatchArgument, ...indexArgs: DispatchArgument[]): void
  release(): void
  close(): void
  dispose(): void
}
