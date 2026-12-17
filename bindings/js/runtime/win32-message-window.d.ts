// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

export interface DynWin32WindowMessage {
  readonly hwnd: import('./win32-handles.js').DynWin32Handle<'HWND'>
  readonly message: number
  readonly wParam: bigint
  readonly lParam: bigint
}

type _WindowDisposal = SymbolConstructor extends { readonly dispose: infer Key extends symbol }
  ? { [K in Key]: () => void }
  : {}
declare const _WindowBase: abstract new () => _WindowDisposal

/** An unreferenced hidden window. Keep the owner alive until close. */
export declare class DynWin32MessageWindow extends _WindowBase {
  constructor(callback: (event: DynWin32WindowMessage) => void)
  readonly hwnd: import('./win32-handles.js').DynWin32Handle<'HWND'>
  readonly closed: boolean
  subscribe(messageId: number): void
  unsubscribe(messageId: number): void
  registerWindowMessage(name: string): number
  postMessage(messageId: number, wParam?: bigint, lParam?: bigint): void
  close(): void
  dispose(): void
}
