// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import {
  DynComHandle,
  DynComHandleInput,
  DynComNativeStruct,
  DynComNativeStructArray,
  DynComNativeUnion,
  DynComOwnedHandle,
  HANDLE,
  HBITMAP,
  HBRUSH,
  HDC,
  HFONT,
  HGDIOBJ,
  HICON,
  HINSTANCE,
  HKEY,
  HMENU,
  HMODULE,
  HMONITOR,
  HPALETTE,
  HPEN,
  HRGN,
  HWND,
  HgdiobjInput,
  HmoduleInput,
  HwndInput,
  asHandle,
  asHwnd,
} from '../../dist/com.js'
import type {
  HWND as AbiHwnd,
  HwndInput as AbiHwndInput,
} from '../../dist/com-abi.js'
import type {
  HWND as UnsafeHwnd,
  HICON as UnsafeHicon,
} from '../../dist/com-unsafe.js'

type _PodDisposable = SymbolConstructor extends {
  readonly dispose: infer DisposeSymbol extends symbol
}
  ? { [K in DisposeSymbol]: () => void }
  : {}
declare const _PodDisposableBase: abstract new () => _PodDisposable

// Exact generated shapes mirroring `dynwinrt-codegen` output for RECT, POINT, THUMBBUTTON, BIND_OPTS, and ITaskbarList3.
declare class SampleRECT extends _PodDisposableBase {
  private readonly __dynComNativeStructLayout: 'Windows.Win32.Foundation.RECT'
  left: number
  top: number
  right: number
  bottom: number
  release(): void
  dispose(): void
}

declare class SampleRECTArray extends _PodDisposableBase implements Iterable<SampleRECT> {
  private readonly __dynComNativeStructArrayLayout: 'Windows.Win32.Foundation.RECT'
  at(index: number): SampleRECT
  set(index: number, value: SampleRECT): void
  [Symbol.iterator](): IterableIterator<SampleRECT>
  release(): void
  dispose(): void
}

declare class SamplePOINT {
  private readonly __dynComNativeStructLayout: 'Windows.Win32.Foundation.POINT'
  x: number
  y: number
}

declare class SampleTHUMBBUTTON extends _PodDisposableBase {
  private readonly __dynComNativeStructLayout: 'Windows.Win32.UI.Shell.THUMBBUTTON'
  get hIcon(): HICON
  set hIcon(value: DynComHandleInput<'HICON'>)
  szTipText: string
  release(): void
  dispose(): void
}

declare class SampleTHUMBBUTTONArray extends _PodDisposableBase {
  private readonly __dynComNativeStructArrayLayout: 'Windows.Win32.UI.Shell.THUMBBUTTON'
  at(index: number): SampleTHUMBBUTTON
  release(): void
  dispose(): void
}

declare class SampleBIND_OPTS {
  private readonly __dynComNativeStructLayout: 'Windows.Win32.System.Com.BIND_OPTS'
  readonly cbStruct: number
  grfFlags: number
}

declare class SampleITaskbarList3 {
  setProgressValue(hwnd: HwndInput, ullCompleted: bigint, ullTotal: bigint): void
  setOverlayIcon(hwnd: HwndInput, hIcon: DynComHandleInput<'HICON'>, description: string): void
  setThumbnailClip(hwnd: HwndInput, prcClip: SampleRECT | null): void
}

function acceptHwnd(hwnd: HwndInput): void {
  void hwnd
}

function acceptGdiObj(obj: HgdiobjInput): void {
  void obj
}

function acceptModule(mod: HmoduleInput): void {
  void mod
}

function acceptHicon(icon: DynComHandleInput<'HICON'>): void {
  void icon
}

function acceptRect(rect: SampleRECT): void {
  void rect
}

function positiveHandleAndPodChecks(
  hwnd: HWND,
  abiHwnd: AbiHwnd,
  unsafeHwnd: UnsafeHwnd,
  hicon: HICON,
  unsafeHicon: UnsafeHicon,
  hbitmap: HBITMAP,
  hbrush: HBRUSH,
  hfont: HFONT,
  hpen: HPEN,
  hrgn: HRGN,
  hpalette: HPALETTE,
  hgdiobj: HGDIOBJ,
  hmodule: HMODULE,
  hinstance: HINSTANCE,
  hdc: HDC,
  hkey: HKEY,
  hmenu: HMENU,
  hmonitor: HMONITOR,
  genericHandle: HANDLE,
  ownedBitmap: DynComOwnedHandle<'HBITMAP'>,
  ownedDefault: DynComOwnedHandle,
  electronBuf: Buffer,
  electronU8: Uint8Array,
  taskbar: SampleITaskbarList3,
  rect: SampleRECT,
  rects: SampleRECTArray,
  button: SampleTHUMBBUTTON,
  buttons: SampleTHUMBBUTTONArray,
  bindOpts: SampleBIND_OPTS,
  rawStruct: DynComNativeStruct,
  rawArray: DynComNativeStructArray,
  rawUnion: DynComNativeUnion,
): void {
  // Cross-entrypoint handle brand identity is shared via single unique symbol.
  const sameHwnd1: HWND = abiHwnd
  const sameHwnd2: AbiHwnd = unsafeHwnd
  const sameHicon: HICON = unsafeHicon
  const sameInput: AbiHwndInput = hwnd

  // Branded HWND, unbranded bigint/number literals, and Electron Buffer/Uint8Array all pass HwndInput.
  acceptHwnd(hwnd)
  acceptHwnd(0n)
  acceptHwnd(0)
  acceptHwnd(electronBuf)
  acceptHwnd(electronU8)
  taskbar.setProgressValue(electronBuf, 50n, 100n)
  taskbar.setProgressValue(hwnd, 50n, 100n)
  taskbar.setProgressValue(0n, 50n, 100n)
  taskbar.setProgressValue(0, 50n, 100n)

  // GDI object hierarchy (HGDIOBJ accepts HBITMAP/HBRUSH/HFONT/HPEN/HRGN/HPALETTE).
  acceptGdiObj(hgdiobj)
  acceptGdiObj(hbitmap)
  acceptGdiObj(hbrush)
  acceptGdiObj(hfont)
  acceptGdiObj(hpen)
  acceptGdiObj(hrgn)
  acceptGdiObj(hpalette)
  acceptGdiObj(ownedBitmap.value)
  acceptGdiObj(0n)

  // HMODULE / HINSTANCE equivalence.
  acceptModule(hmodule)
  acceptModule(hinstance)
  acceptModule(0n)

  // HICON accepts branded HICON and unbranded literals.
  acceptHicon(hicon)
  acceptHicon(0n)
  acceptHicon(0)
  taskbar.setOverlayIcon(hwnd, hicon, 'tip')
  taskbar.setOverlayIcon(electronBuf, 0n, 'tip')
  button.hIcon = hicon
  button.hIcon = 0n
  const readIcon: HICON = button.hIcon

  // Explicit runtime handle taggers.
  const taggedHwnd: HWND = asHwnd(electronBuf)
  const taggedHwnd2: HWND = asHwnd(1234n)
  const taggedIcon: HICON = asHandle<'HICON'>(0x1234n)
  const taggedCustom: DynComHandle<'HDC'> = asHandle<'HDC'>(42)

  // Generic DynComOwnedHandle<Tag> preserves handle tag on `.value`.
  const bmpVal: HBITMAP = ownedBitmap.value
  const defaultVal: DynComHandle<string> = ownedDefault.value

  // POD wrappers support named fields, readonly cbStruct read, live array iteration, and `using`.
  rect.left = 10
  rect.top = 20
  const leftVal: number = rect.left
  const cbVal: number = bindOpts.cbStruct
  const firstRect: SampleRECT = rects.at(0)
  firstRect.right = 100
  for (const item of rects) {
    item.bottom = 200
  }
  const firstBtn: SampleTHUMBBUTTON = buttons.at(0)
  firstBtn.szTipText = 'Play'
  acceptRect(rect)

  {
    using dStruct: DynComNativeStruct = rawStruct
    using dArray: DynComNativeStructArray = rawArray
    using dUnion: DynComNativeUnion = rawUnion
    using dRect: SampleRECT = rect
    using dRects: SampleRECTArray = rects
    void [dStruct, dArray, dUnion, dRect, dRects]
  }

  void [
    sameHwnd1,
    sameHwnd2,
    sameHicon,
    sameInput,
    hdc,
    hkey,
    hmenu,
    hmonitor,
    genericHandle,
    readIcon,
    taggedHwnd,
    taggedHwnd2,
    taggedIcon,
    taggedCustom,
    bmpVal,
    defaultVal,
    leftVal,
    cbVal,
  ]
}

function negativeHandleAndPodChecks(
  hwnd: HWND,
  hicon: HICON,
  hbitmap: HBITMAP,
  ownedBitmap: DynComOwnedHandle<'HBITMAP'>,
  electronBuf: Buffer,
  electronU8: Uint8Array,
  taskbar: SampleITaskbarList3,
  point: SamplePOINT,
  button: SampleTHUMBBUTTON,
  bindOpts: SampleBIND_OPTS,
): void {
  // @ts-expect-error HICON must be rejected where HWND is expected.
  acceptHwnd(hicon)
  // @ts-expect-error HBITMAP must be rejected where HWND is expected.
  acceptHwnd(hbitmap)
  // @ts-expect-error DynComOwnedHandle<'HBITMAP'>.value (HBITMAP) must be rejected as HWND.
  acceptHwnd(ownedBitmap.value)
  // @ts-expect-error HICON must be rejected in ITaskbarList3.setProgressValue HWND slot.
  taskbar.setProgressValue(hicon, 1n, 2n)
  // @ts-expect-error HBITMAP must be rejected in ITaskbarList3.setProgressValue HWND slot.
  taskbar.setProgressValue(ownedBitmap.value, 1n, 2n)
  // @ts-expect-error Electron Buffer is ONLY allowed for HWND, never for HICON.
  taskbar.setOverlayIcon(hwnd, electronBuf, 'tip')
  // @ts-expect-error Uint8Array is rejected for HICON.
  acceptHicon(electronU8)
  // @ts-expect-error HWND is rejected where HICON is expected.
  acceptHicon(hwnd)
  // @ts-expect-error Buffer is rejected by asHandle (only asHwnd accepts Buffer).
  asHandle<'HICON'>(electronBuf)
  // @ts-expect-error HICON is rejected by asHwnd.
  asHwnd(hicon)
  // @ts-expect-error HICON is rejected where HGDIOBJ is expected.
  acceptGdiObj(hicon)
  // @ts-expect-error Buffer is rejected on THUMBBUTTON.hIcon setter.
  button.hIcon = electronBuf
  // @ts-expect-error HWND is rejected on THUMBBUTTON.hIcon setter.
  button.hIcon = hwnd

  // @ts-expect-error POINT has a distinct nominal __dynComNativeStructLayout brand from RECT.
  acceptRect(point)
  // @ts-expect-error POINT cannot be passed to ITaskbarList3.setThumbnailClip(hwnd, RECT | null).
  taskbar.setThumbnailClip(hwnd, point)
  // @ts-expect-error cbStruct is readonly (sizeOfLayout) on BIND_OPTS.
  bindOpts.cbStruct = 16
}

void [positiveHandleAndPodChecks, negativeHandleAndPodChecks]
