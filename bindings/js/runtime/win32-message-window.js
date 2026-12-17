// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

const native = require('./index.js')
const { isAsyncFunction, isGeneratorFunction } = require('node:util').types
const windows = new WeakMap()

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
  postMessage(id, wParam = 0n, lParam = 0n) {
    native.win32WindowPost(windows.get(this).window, checkedMessage(id), wParam, lParam)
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
