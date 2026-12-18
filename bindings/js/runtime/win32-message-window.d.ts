// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

export declare function loword(value: number | bigint): number
export declare function hiword(value: number | bigint): number
export declare function signedLoword(value: number | bigint): number
export declare function signedHiword(value: number | bigint): number
/** Load a private file icon. Close the owner after its last use. */
export declare function loadIconFromFile(
  path: string,
  width?: number,
  height?: number,
): import('./index.js').DynWin32Resource<'HICON'>

type ClipboardOwner = import('./win32-handles.js').DynWin32HandleInput<'HWND'> | null
/** Return null if Unicode text is unavailable. */
export declare function readClipboardText(ownerHwnd?: ClipboardOwner): string | null
/** Replace all clipboard formats with Unicode text. */
export declare function writeClipboardText(text: string, ownerHwnd?: ClipboardOwner): void
/** Remove all clipboard formats. */
export declare function clearClipboard(ownerHwnd?: ClipboardOwner): void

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
  registerHotKey(id: number, modifiers: number, vk: number): void
  unregisterHotKey(id: number): void
  postMessage(messageId: number, wParam?: bigint, lParam?: bigint): void
  /** Track at screen coordinates and resolve to the selected command ID, or zero on dismissal. */
  trackPopupMenu(menu: import('./index.js').DynWin32Resource<'HMENU'>, x: number, y: number, flags?: number): Promise<number>
  close(): void
  dispose(): void
}
