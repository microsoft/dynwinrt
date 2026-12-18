// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

const native = require('./index.js')
const { isAsyncFunction, isGeneratorFunction } = require('node:util').types
const windows = new WeakMap()

function word(value, shift, signed) {
  if (typeof value !== 'bigint') {
    if (!Number.isSafeInteger(value)) throw new TypeError('Expected a bigint or safe integer')
    value = BigInt(value)
  }
  return Number(signed ? BigInt.asIntN(16, value >> shift) : BigInt.asUintN(16, value >> shift))
}

module.exports.loword = (value) => word(value, 0n, false)
module.exports.hiword = (value) => word(value, 16n, false)
module.exports.signedLoword = (value) => word(value, 0n, true)
module.exports.signedHiword = (value) => word(value, 16n, true)
module.exports.loadIconFromFile = function loadIconFromFile(path, width = 0, height = 0) {
  if (typeof path !== 'string' || !path.length) throw new TypeError('Expected a nonempty icon path')
  return runtime.loadIconFromFile(path, width, height)
}

module.exports.readClipboardText = (ownerHwnd) => native.win32ReadClipboardText(ownerHwnd) ?? null
module.exports.writeClipboardText = (text, ownerHwnd) => {
  if (typeof text !== 'string') throw new TypeError('Expected clipboard text to be a string')
  native.win32WriteClipboardText(text, ownerHwnd)
}
module.exports.clearClipboard = (ownerHwnd) => native.win32ClearClipboard(ownerHwnd)

function checkedMessage(id) {
  if (!Number.isInteger(id) || id < 0 || id > 0xffff) throw new RangeError('Invalid window message ID')
  return id
}

// The TSFN roots this closure, not the window or a listener capturing it.
function windowDispatch(ref) {
  return (hwnd, message, wParam, lParam) => {
    const callback = ref.deref()?.callback
    if (!callback) return
    try {
      const result = callback({ hwnd, message, wParam, lParam })
      if (result && typeof result.then === 'function') Promise.resolve(result).catch(reportWindowError)
    } catch (error) {
      reportWindowError(error)
    }
  }
}

function reportWindowError(error) {
  process.emitWarning(error instanceof Error ? error : 'Window callback threw a non-Error value', 'Win32MessageWindowWarning')
}

class DynWin32MessageWindow {
  constructor(callback) {
    if (typeof callback !== 'function' || isAsyncFunction(callback) || isGeneratorFunction(callback)) {
      throw new TypeError('Expected a synchronous window message callback')
    }
    const state = { callback }
    state.window = native.win32WindowCreate(windowDispatch(new WeakRef(state)))
    windows.set(this, state)
  }
  get hwnd() { return native.win32WindowHwnd(windows.get(this).window) }
  get closed() { return native.win32WindowClosed(windows.get(this).window) }
  subscribe(id) { native.win32WindowSubscription(windows.get(this).window, checkedMessage(id), true) }
  unsubscribe(id) { native.win32WindowSubscription(windows.get(this).window, checkedMessage(id), false) }
  registerWindowMessage(name) { return native.win32WindowRegister(windows.get(this).window, name) }
  registerHotKey(id, modifiers, vk) {
    native.win32WindowRegisterHotKey(windows.get(this).window, id, modifiers, vk)
  }
  unregisterHotKey(id) { native.win32WindowUnregisterHotKey(windows.get(this).window, id) }
  postMessage(id, wParam = 0n, lParam = 0n) {
    native.win32WindowPost(windows.get(this).window, checkedMessage(id), wParam, lParam)
  }
  trackPopupMenu(menu, x, y, flags = 0) {
    return new Promise((resolve, reject) => {
      native.win32WindowTrackPopupMenu(windows.get(this).window, menu, x, y, flags, (result) => {
        if (typeof result === 'number') resolve(result)
        else reject(new Error(result))
      })
    })
  }
  close() {
    const state = windows.get(this)
    state.callback = undefined
    native.win32WindowClose(state.window)
  }
  dispose() { this.close() }
}
if (typeof Symbol.dispose === 'symbol') {
  DynWin32MessageWindow.prototype[Symbol.dispose] = DynWin32MessageWindow.prototype.dispose
}
module.exports.DynWin32MessageWindow = DynWin32MessageWindow
