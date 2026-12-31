// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import test from 'ava'
import { AsyncLocalStorage } from 'node:async_hooks'
import { spawnSync } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { cpSync, mkdtempSync, rmSync, writeFileSync, unlinkSync } from 'node:fs'
import { createRequire } from 'node:module'
import { createServer, type Socket } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Worker } from 'node:worker_threads'
import { fileURLToPath } from 'node:url'
import { DynCom, DynComMethodSig, DynWinRtValue, initializeCom } from '../dist/com-unsafe.js'
import { DynWinRtType, WinGuid, inspectError } from '../dist/winrt.js'
import {
  DynWin32,
  DynWin32Callback,
  DynWin32CallError,
  DynWin32Function,
  DynWin32NativeStruct,
  DynWin32Resource,
  DynWin32SubsystemContext,
  DynWin32Unsafe,
  type DynWin32CleanupFailure,
  type DynWin32OverlappedOperation,
  type DynWin32ResultTarget,
} from '../dist/win32-unsafe.js'
import * as abi from '../dist/win32-abi.js'
import * as safe from '../dist/win32.js'

const require = createRequire(import.meta.url)

test('unsafe Win32 callbacks stop EnumWindows, retain async context and release reentrantly', (t) => {
  for (const facade of [safe, abi, require('../dist/winrt.js')]) {
    t.false('DynWin32Callback' in facade)
  }
  const enumerate = DynWin32Unsafe.bind({
    dll: 'user32.dll',
    entryPoint: 'EnumWindows',
    parameters: [{ type: 'pointer', direction: 'in' }, { type: 'pointer', direction: 'in' }],
    returnType: 'bool32',
  })
  const spec = { parameters: ['handle', 'pointer'], returnType: 'bool32' } as const
  const invoke = (cb: DynWin32Callback) =>
    enumerate.invokeBool32([DynWin32Unsafe.pointer(cb.address), DynWin32Unsafe.pointer(42n)])
  const storage = new AsyncLocalStorage<string>()
  let calls = 0
  const cb: DynWin32Callback = storage.run('owner', () => DynWin32Unsafe.createCallback(spec, (hwnd, data) => {
    calls++
    t.is(storage.getStore(), 'owner')
    t.true(typeof hwnd === 'bigint' && hwnd !== 0n)
    t.is(data, 42n)
    cb.release()
    return 0
  }))
  t.true(cb instanceof DynWin32Callback)
  t.is(cb.pointer, cb.address)
  t.false(invoke(cb))
  t.is(calls, 1)
  t.is(cb.takeError(), null)
  t.true(cb.isClosed)
  t.is(cb.address, 0n)
  cb.dispose()
  const failed = DynWin32Unsafe.createCallback(spec, () => { throw new Error('enumeration failed') })
  t.false(invoke(failed))
  t.regex(failed.takeError() ?? '', /enumeration failed/)
  t.is(failed.takeError(), null)
  failed[Symbol.dispose]()
  t.true(failed.isClosed)
  const create = (handler: Function) => Reflect.apply(DynWin32Unsafe.createCallback, DynWin32Unsafe, [spec, handler])
  t.throws(() => create(async () => 0), { message: /synchronous/ })
  t.throws(() => create(function* () { yield 0 }), { message: /synchronous/ })
  t.throws(() => DynWin32Unsafe.createCallback({ ...spec, parameters: new Array(1000000) }, () => 0), { message: /8/ })
  t.throws(() => DynWin32Unsafe.createCallback({ ...spec, fallback: 0.5 }, () => 0))
})

test('Worker exits naturally with a live unsafe Win32 callback', async (t) => {
  const worker = new Worker(`
    const { workerData } = require('node:worker_threads')
    const { DynWin32Unsafe } = require(workerData)
    globalThis.live = DynWin32Unsafe.createCallback({ parameters: [], returnType: 'void' }, () => {})
    if (!globalThis.live.address) throw new Error('missing callback')
  `, { eval: true, workerData: require.resolve('../dist/win32-unsafe.js') })
  const [code] = await once(worker, 'exit')
  t.is(code, 0)
})

test('Win32 DPAPI rejects inherited options without evaluating getters', (t) => {
  const data = Buffer.from('example')
  const entropy = Buffer.from('context')
  class Options {
    get entropy() {
      t.fail('inherited entropy getter must not run')
      return entropy
    }
  }
  const inherited = new Options()
  const error = { instanceOf: TypeError, message: /'entropy' must be an own property/ }
  t.throws(() => safe.protectData(data, inherited), error)
  class Scope {
    get scope() { return safe.DpapiScope.LocalMachine }
  }
  class Description {
    get description() { return 'settings' }
  }
  t.throws(() => safe.protectData(data, new Scope()), { instanceOf: TypeError, message: /'scope' must be an own property/ })
  t.throws(() => safe.protectData(data, new Description()), {
    instanceOf: TypeError, message: /'description' must be an own property/,
  })
  const blob = safe.protectData(data, { entropy })
  t.throws(() => safe.unprotectData(blob, inherited), error)
  t.throws(() => safe.unprotectData(blob))
  t.deepEqual(safe.unprotectData(blob, { entropy }).data, data)
})

test('Win32 DPAPI validates options and preserves sliced byte views', (t) => {
  const data = Uint8Array.of(1, 0, 255).subarray(1)
  const entropy = Buffer.from('salt')
  const blob: Buffer = safe.protectData(data, { entropy, description: 'key', scope: safe.DpapiScope.CurrentUser })
  t.true(Buffer.isBuffer(blob))
  t.deepEqual(safe.unprotectData(blob, { entropy }), { data: Buffer.from([0, 255]), description: 'key' })
  t.throws(() => safe.unprotectData(blob, { entropy: Buffer.from('wrong') }))
  t.throws(() => safe.protectData(data, { description: 'bad\0text' }), { message: /NUL/ })
  t.throws(() => safe.protectData(new Uint8Array(new SharedArrayBuffer(1))), { message: /Shared/ })
  // @ts-expect-error flags cannot be passed as a scope
  t.throws(() => safe.protectData(data, { scope: 4 }), { instanceOf: TypeError })
  // @ts-expect-error entropy must be bytes
  t.throws(() => safe.protectData(data, { entropy: 'salt' }), { instanceOf: TypeError })
  // @ts-expect-error scope is encoded in the blob
  t.throws(() => safe.unprotectData(blob, { scope: safe.DpapiScope.LocalMachine }))
})

test('Win32 selection guards lease both owners and read back independent bitmap buffers', (t) => {
  const createDc = DynWin32Function.bind({
    dll: 'gdi32.dll', entryPoint: 'CreateCompatibleDC',
    parameters: [{ type: 'handle', direction: 'in', nullable: true }],
    returnType: 'handle', returnCleanup: 'deleteDC', successRule: 'nonnull',
  })
  const createBitmap = DynWin32Function.bind({
    dll: 'gdi32.dll', entryPoint: 'CreateCompatibleBitmap',
    parameters: [
      { type: 'handle', direction: 'in', resourceCleanup: 'deleteDC' },
      { type: 'i32', direction: 'in' },
      { type: 'i32', direction: 'in' },
    ],
    returnType: 'handle', returnCleanup: 'deleteObject', successRule: 'nonnull',
  })
  using dc = DynWin32.toResource(createDc.invoke([DynWin32.handle(0n, true)]).returnValue!) as DynWin32Resource<'HDC'>
  const result = createBitmap.invoke([DynWin32.handle(dc), DynWin32.i32(3), DynWin32.i32(2)])
  using bitmap = DynWin32.toResource(result.returnValue!) as DynWin32Resource<'HBITMAP'>
  const guard = safe.selectBitmap(dc, bitmap)
  t.true(guard instanceof safe.DynWin32SelectedBitmap)
  t.throws(() => {
    using selected = guard
    t.false(selected.restored)
    t.throws(() => dc.close(), { message: /in use/ })
    t.throws(() => bitmap.close(), { message: /in use/ })
    t.throws(() => safe.DynWin32.selectBitmap(dc, bitmap), { message: /in use/ })
    t.throws(() => safe.readBitmapBgra(dc.value, bitmap), { message: /in use/ })
    throw new Error('unwind')
  }, { message: 'unwind' })
  t.true(guard.restored)
  guard.close()
  guard.restore()
  const image = safe.DynWin32.readBitmapBgra(dc, bitmap)
  t.deepEqual([image.width, image.height, image.stride, image.pixels.length], [3, 2, 12, 24])
  t.true(Buffer.isBuffer(image.pixels))
  const original = image.pixels[0]
  image.pixels[0] ^= 255
  t.is(safe.readBitmapBgra(dc.value, bitmap).pixels[0], original)
  for (const bad of [bitmap.value, Object.create(DynWin32Resource.prototype), dc, null]) {
    t.throws(() => safe.selectBitmap(dc, bad))
    t.throws(() => safe.readBitmapBgra(dc, bad))
    t.throws(() => safe.DynWin32SelectedBitmap.prototype.restore.call(bad))
  }
  const forged = Object.create(safe.DynWin32SelectedBitmap.prototype)
  t.throws(() => forged.close())
  t.throws(() => forged.restored)
  for (const bad of [0, NaN, true, Buffer.alloc(8), 1n << 70n]) {
    t.throws(() => safe.readBitmapBgra(bad as number, bitmap))
  }
  bitmap.close()
  t.throws(() => safe.selectBitmap(dc, bitmap))
  t.throws(() => safe.readBitmapBgra(dc, bitmap))
})

test('Win32 word helpers extract unsigned words and signed screen coordinates without precision loss', (t) => {
  for (const packed of [0x8000ffff, -2147418113, (1n << 100n) | 0x8000ffffn, -2147418113n]) {
    t.is(safe.loword(packed), 65535)
    t.is(safe.hiword(packed), 32768)
    t.is(safe.signedLoword(packed), -1)
    t.is(safe.signedHiword(packed), -32768)
  }
  t.is(safe.signedHiword(Number.MAX_SAFE_INTEGER), -1)
  t.is(safe.signedLoword(0x7fff), 32767)
  t.deepEqual([safe.signedLoword(-65537n), safe.signedHiword(-65537n)], [-1, -2])
  for (const fn of [safe.loword, safe.hiword, safe.signedLoword, safe.signedHiword]) {
    t.is(fn(0), 0)
    for (const bad of [NaN, Infinity, 1.5, 2 ** 53, '42', null, true]) {
      t.throws(() => fn(bad as number), { instanceOf: TypeError })
    }
  }
})

test('Win32 clipboard validates text and owners before opening', (t) => {
  t.throws(() => safe.writeClipboardText('bad\0text'), { message: /NUL/ })
  t.throws(() => safe.writeClipboardText('\ud800'), { message: /UTF-16/ })
  // @ts-expect-error text must be a string
  t.throws(() => safe.writeClipboardText(1), { instanceOf: TypeError })
  for (const bad of [true, '1', {}, 0, 0.5, 1n << 65n]) {
    t.throws(() => safe.readClipboardText(bad as number))
  }
})

const liveClipboard = process.env.DYNWINRT_TEST_CLIPBOARD === '1' || process.env.GITHUB_ACTIONS === 'true'
  ? test.serial
  : test.skip
liveClipboard('Win32 live clipboard round trip on a disposable clipboard', (t) => {
  const win = new safe.DynWin32MessageWindow(() => {})
  t.teardown(() => win.close())
  const saved = safe.readClipboardText()
  try {
    for (const text of ['ASCII', '中文 🌍', '']) {
      safe.writeClipboardText(text, win.hwnd)
      t.is(safe.readClipboardText(null), text)
    }
    safe.writeClipboardText('ownerless')
    t.is(safe.readClipboardText(win.hwnd), 'ownerless')
    safe.clearClipboard()
    t.is(safe.readClipboardText(), null)
  } finally {
    if (saved === null) safe.clearClipboard(win.hwnd)
    else safe.writeClipboardText(saved, win.hwnd)
  }
})

test('Win32 loadIconFromFile returns a disposable, private HICON and validates before loading', (t) => {
  // ICO directory, one 1x1 32-bit DIB, BGRA pixel and padded AND mask.
  const bytes = Buffer.from(
    '00000100010001010000010020003000000016000000' +
      '28000000010000000200000001002000' + '00'.repeat(24) + 'ff0000ff00000000',
    'hex',
  )
  const path = join(tmpdir(), `icon-图-${randomUUID()}.ico`)
  t.throws(() => safe.loadIconFromFile(path))
  writeFileSync(path, 'corrupt')
  t.teardown(() => unlinkSync(path))
  const error = t.throws(() => safe.loadIconFromFile(path))
  t.notRegex(error.message, /completed successfully/i)
  writeFileSync(path, bytes)
  const icon: safe.DynWin32Resource<'HICON'> = safe.loadIconFromFile(path)
  const sized = safe.loadIconFromFile(path, 16, 16)
  t.teardown(() => { icon.close(); sized.close() })
  t.true(icon instanceof safe.DynWin32Resource)
  t.not(icon.value, 0n)
  t.not(icon.value, sized.value)
  // @ts-expect-error an HICON owner cannot be used as an HWND
  t.throws(() => safe.readClipboardText(icon), { message: /cleanup/ })
  icon.dispose()
  t.true(icon.closed)
  t.false(sized.closed)
  for (const bad of [-1, NaN, Infinity, 0.5, 2 ** 31]) {
    t.throws(() => safe.loadIconFromFile(path, bad))
    t.throws(() => safe.loadIconFromFile(path, 0, bad))
  }
  t.throws(() => safe.loadIconFromFile(''))
  t.throws(() => safe.loadIconFromFile(`${path}\0ignored`), { message: /NUL/ })
  t.throws(() => safe.loadIconFromFile(`${path}\ud800`), { message: /UTF-16/ })
  if (false) {
    // @ts-expect-error packed values cannot be strings
    safe.loword('123')
    // @ts-expect-error icon dimensions are numbers, not bigint
    safe.loadIconFromFile(path, 16n)
    // @ts-expect-error a managed HICON is not a raw handle
    const raw: safe.DynWin32Handle<'HICON'> = icon
    void raw
  }
})

test.serial('Win32 global hotkeys belong to the window and deliver WM_HOTKEY', async (t) => {
  t.timeout(10000)
  let deliver!: (event: safe.DynWin32WindowMessage) => void
  const received = new Promise<safe.DynWin32WindowMessage>((resolve) => { deliver = resolve })
  const first = new safe.DynWin32MessageWindow(deliver)
  const second = new safe.DynWin32MessageWindow(() => {})
  t.teardown(() => { first.close(); second.close() })
  first.subscribe(0x0312)
  const flags = 0x4007
  let vk = 0x87
  for (;; --vk) {
    try {
      first.registerHotKey(42, flags, vk)
      break
    } catch (error) {
      if (vk === 0x7c || !(error instanceof Error) || !/80070581/i.test(error.message)) throw error
    }
  }
  t.throws(() => second.registerHotKey(1, flags, vk), { message: /80070581/i })
  first.postMessage(0x0312, 42n, BigInt((vk << 16) | 7))
  const event = await received
  t.deepEqual([event.hwnd, event.message, event.wParam, safe.loword(event.lParam), safe.hiword(event.lParam)],
    [first.hwnd, 0x0312, 42n, 7, vk])
  first.unregisterHotKey(42)
  second.registerHotKey(1, flags, vk)
  second.close()
  first.registerHotKey(42, flags, vk)
  t.throws(() => second.registerHotKey(1, flags, vk), { message: /closed/ })
  t.throws(() => second.unregisterHotKey(1), { message: /closed/ })
})

test('Win32 hotkey operations reject invalid integers, flags and reserved messages', (t) => {
  const win = new safe.DynWin32MessageWindow(() => {})
  t.teardown(() => win.close())
  for (const bad of [NaN, Infinity, 1.5, -1, 2 ** 32 + 1, true, '1']) {
    t.throws(() => win.registerHotKey(bad as number, 7, 0x87))
    t.throws(() => win.unregisterHotKey(bad as number))
    t.throws(() => win.registerHotKey(1, bad as number, 0x87))
    t.throws(() => win.registerHotKey(1, 7, bad as number))
  }
  t.throws(() => win.registerHotKey(0xc000, 7, 0x87))
  t.throws(() => win.unregisterHotKey(0xc000))
  t.throws(() => win.unregisterHotKey(1), { message: /8007058b/i })
  for (const flags of [0x10, 0x8000]) t.throws(() => win.registerHotKey(1, flags, 0x87))
  for (const vk of [0, 0xff]) t.throws(() => win.registerHotKey(1, 7, vk))
  t.throws(() => win.subscribe(0x7401))
  t.throws(() => win.postMessage(0x7401))
  if (false) {
    // @ts-expect-error modifiers are numeric flags
    win.registerHotKey(1, 'CTRL', 65)
    // @ts-expect-error hotkey IDs are numbers, not WPARAMs
    win.unregisterHotKey(1n)
  }
})

test('Win32 trackPopupMenu requires a live managed HMENU and returns a promise on the JS thread', async (t) => {
  t.timeout(10000)
  const win = new safe.DynWin32MessageWindow(() => {})
  t.teardown(() => win.close())
  const result = DynWin32Function.bind({
    dll: 'user32.dll',
    entryPoint: 'CreatePopupMenu',
    parameters: [],
    returnType: 'handle',
    returnCleanup: 'destroyMenu',
    successRule: 'nonnull',
  }).invoke([])
  const menu = DynWin32.toResource(result.returnValue!) as safe.DynWin32Resource<'HMENU'>
  t.teardown(() => menu.close())
  // @ts-expect-error a menu is not a clipboard owner
  t.throws(() => safe.readClipboardText(menu), { message: /cleanup/ })
  if (false) {
    const text: string | null = safe.readClipboardText(win.hwnd)
    safe.writeClipboardText(text ?? '', null)
    safe.clearClipboard(undefined)
    // @ts-expect-error wrong raw handle brand
    safe.clearClipboard(menu.value)
  }
  const key = openKey()
  t.teardown(() => key.close())
  for (const bad of [key, menu.value, Object.create(safe.DynWin32Resource.prototype), null]) {
    await t.throwsAsync(win.trackPopupMenu(bad, 0, 0))
  }
  for (const bad of [0.5, NaN, Infinity, 2 ** 31, -(2 ** 31) - 1]) {
    await t.throwsAsync(win.trackPopupMenu(menu, bad, 0))
    await t.throwsAsync(win.trackPopupMenu(menu, 0, bad))
  }
  for (const bad of [-1, 1.5, 2 ** 32, 0x100]) {
    await t.throwsAsync(win.trackPopupMenu(menu, 0, 0, bad))
  }
  const command: Promise<number> = win.trackPopupMenu(menu, -1, -1, 2)
  win.close()
  t.is(await command, 0)
  t.false(menu.busy)
  await t.throwsAsync(win.trackPopupMenu(menu, 0, 0), { message: /closed/ })
  menu.close()
  const other = new safe.DynWin32MessageWindow(() => {})
  t.teardown(() => other.close())
  await t.throwsAsync(other.trackPopupMenu(menu, 0, 0))
  if (false) {
    // @ts-expect-error popup menus require managed resources, not raw handles
    win.trackPopupMenu(menu.value, 0, 0)
    // @ts-expect-error icon owners cannot stand in for menu owners
    win.trackPopupMenu(safe.loadIconFromFile('icon.ico'), 0, 0)
    // @ts-expect-error flags must be numbers
    win.trackPopupMenu(menu, 0, 0, 2n)
  }
})

test('Win32 hidden window filters messages and preserves pointer-width values', async (t) => {
  t.timeout(10000)
  const events: safe.DynWin32WindowMessage[] = []
  let finish!: () => void
  const done = new Promise<void>((resolve) => { finish = resolve })
  const window = new safe.DynWin32MessageWindow((event) => {
    events.push(event)
    if (event.message === registered) finish()
  })
  t.teardown(() => window.close())
  const hwnd: safe.DynWin32Handle<'HWND'> = window.hwnd
  const registered = window.registerWindowMessage('dynwinrt-test-msg')
  const high = process.arch === 'ia32' ? 0xffffffffn : 0xffffffffffffffffn
  window.subscribe(registered)
  window.subscribe(0x8001)
  window.unsubscribe(0x8001)
  window.postMessage(0x8001)
  window.postMessage(registered, high, -17n)
  await done
  t.deepEqual(events, [{ hwnd, message: registered, wParam: high, lParam: -17n }])
  t.throws(() => window.subscribe(0x100008001))
  t.throws(() => window.postMessage(registered, -1n))
  t.throws(() => window.postMessage(registered, 0n, 1n << 63n))
  if (typeof Symbol.dispose === 'symbol') window[Symbol.dispose]()
  else window.dispose()
  window.close()
  t.true(window.closed)
  t.throws(() => window.hwnd, { message: /closed/ })
  t.throws(() => window.subscribe(registered), { message: /closed/ })
  t.throws(() => new safe.DynWin32MessageWindow(async () => {}))
  if (false) {
    // @ts-expect-error HWND is not an owning or interchangeable HICON
    const icon: safe.DynWin32Handle<'HICON'> = hwnd
    // @ts-expect-error pointer-width payloads require bigint
    window.postMessage(registered, 12)
    void icon
  }
})

test('Win32 hidden window permits natural process and worker exit with pending notifications', (t) => {
  const body = `
    const { DynWin32MessageWindow } = require(${JSON.stringify(require.resolve('../dist/win32.js'))})
    const win = globalThis.win = new DynWin32MessageWindow(() => {})
    win.subscribe(0x8001)
    for (let i = 0; i < 512; ++i) win.postMessage(0x8001)
  `
  for (const close of ['', 'win.close()']) {
    const source = body + close
    const result = spawnSync(process.execPath, ['-e', `
      ${source}
      new (require('node:worker_threads').Worker)(${JSON.stringify(source)}, { eval: true })
        .on('exit', code => { if (code !== 0) process.exitCode = 1; console.log('exit', code) })
    `], { encoding: 'utf8', timeout: 15000 })
    t.is(result.status, 0, result.error?.message ?? result.stderr)
    t.regex(result.stdout, /exit 0/)
  }
})

test('Win32 hidden window reports callback errors and allows close inside a callback', (t) => {
  const result = spawnSync(process.execPath, ['-e', `
    const { DynWin32MessageWindow } = require(${JSON.stringify(require.resolve('../dist/win32.js'))})
    const timeout = setTimeout(() => { process.exitCode = 1 }, 5000)
    const win = new DynWin32MessageWindow(({ wParam }) => {
      if (wParam === 1n) throw new Error('window listener failed')
      win.close()
      clearTimeout(timeout)
    })
    win.subscribe(0x8001)
    win.postMessage(0x8001, 1n)
    win.postMessage(0x8001, 2n)
  `], { encoding: 'utf8', timeout: 10000 })
  t.is(result.status, 0, result.error?.message ?? result.stderr)
  t.regex(result.stderr, /window listener failed/)
})

const machine = () => DynWin32.handle(0x80000002n)
const openKey = (path = DynWin32.wideString('SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion')) => {
  const open = DynWin32Function.bind({
    dll: 'advapi32.dll',
    entryPoint: 'RegOpenKeyExW',
    parameters: [
      { type: 'handle', direction: 'in' },
      { type: 'pointer', direction: 'in' },
      { type: 'u32', direction: 'in' },
      { type: 'u32', direction: 'in' },
      { type: 'handle', direction: 'out', cleanup: 'regCloseKey' },
    ],
    returnType: 'i32',
    successRule: 'zero',
  })
  const result = open.invoke([machine(), path, DynWin32.u32(0), DynWin32.u32(1)])
  if (!result.succeeded) throw new Error(`RegOpenKeyExW: ${DynWin32.toNumber(result.returnValue!)}`)
  return DynWin32.toResource(result.outputs[0])!
}
const consumeKey = () =>
  DynWin32Function.bind({
    dll: 'advapi32.dll',
    entryPoint: 'RegCloseKey',
    parameters: [
      {
        type: 'handle',
        direction: 'in',
        consumesResource: true,
        resourceCleanup: 'regCloseKey',
      },
    ],
    returnType: 'i32',
    successRule: 'zero',
  })
const pointDescriptor = () => {
  const layout = {
    size: 8,
    alignment: 4,
    fields: [
      { name: 'x', offset: 0, count: 1, type: { kind: 'i32' } },
      { name: 'y', offset: 4, count: 1, type: { kind: 'i32' } },
    ],
  }
  return JSON.stringify({ name: 'Tests.POINT', kind: 'struct', x86: layout, x64: layout, arm64: layout })
}

test('Win32 facades retain the full isolated runtime without manual safe descriptors', (t) => {
  t.deepEqual(
    Object.keys(safe)
      .filter((key) => !['default', 'module.exports'].includes(key))
      .sort(),
    [
      'DynWin32',
      'DynWin32CallError',
      'DynWin32MessageWindow',
      'DynWin32NativeStruct',
      'DynWin32OverlappedOperation',
      'DynWin32Resource',
      'DynWin32SelectedBitmap',
      'selectBitmap',
      'readBitmapBgra',
      'DynWin32SubsystemContext',
      'DynWin32Value',
      'DynWinRtValue',
      'asWin32Handle',
      'asWin32Hwnd',
      'loword',
      'hiword',
      'signedLoword',
      'signedHiword',
      'loadIconFromFile',
      'DpapiScope',
      'protectData',
      'unprotectData',
      'readClipboardText',
      'writeClipboardText',
      'clearClipboard',
    ].sort(),
  )
  t.deepEqual(
    Object.keys(abi)
      .filter((key) => !['default', 'module.exports'].includes(key))
      .sort(),
    [
      'DynWin32',
      'DynWin32CallError',
      'DynWin32CallResult',
      'DynWin32Function',
      'DynWin32NativeStruct',
      'DynWin32OverlappedOperation',
      'DynWin32Resource',
      'DynWin32SubsystemContext',
      'DynWin32Value',
      'DynWinRtValue',
      'asWin32Handle',
      'asWin32Hwnd',
    ].sort(),
  )
  for (const facade of ['winrt', 'com', 'com-abi', 'com-unsafe', 'com-unsafe-raw']) {
    t.false(Object.keys(require(`../dist/${facade}.js`)).some((name) => /win32/i.test(name)))
  }
  t.false('createNativeStruct' in safe.DynWin32)
  t.false('assertNativeStructLayout' in safe.DynWin32)
  t.false('getNativeStructField' in safe.DynWin32)
  t.false('setNativeStructField' in safe.DynWin32)
  t.false('getNativeStructNestedView' in safe.DynWin32)
  t.false('readNativeStructUtf16Field' in safe.DynWin32)
  t.false('writeNativeStructUtf16Field' in safe.DynWin32)
  t.false('readNativeStructAnsiField' in safe.DynWin32)
  t.false('writeNativeStructAnsiField' in safe.DynWin32)
  t.false('cloneNativeStruct' in safe.DynWin32)
  t.false('initializeMapiUtilities' in safe.DynWin32)
  t.false('DynWin32Unsafe' in abi)
  t.is(typeof abi.DynWin32.createNativeStruct, 'function')
  t.is(typeof abi.DynWin32.assertNativeStructLayout, 'function')
  t.is(typeof abi.DynWin32.getNativeStructField, 'function')
  t.is(typeof abi.DynWin32.setNativeStructField, 'function')
  t.is(typeof abi.DynWin32.getNativeStructNestedView, 'function')
  t.is(typeof abi.DynWin32.readNativeStructUtf16Field, 'function')
  t.is(typeof abi.DynWin32.writeNativeStructUtf16Field, 'function')
  t.is(typeof abi.DynWin32.readNativeStructAnsiField, 'function')
  t.is(typeof abi.DynWin32.writeNativeStructAnsiField, 'function')
  t.is(typeof abi.DynWin32.cloneNativeStruct, 'function')
  t.is(typeof abi.DynWin32.nativeStruct, 'function')
  t.is(typeof abi.DynWin32.nativeStructValue, 'function')
  t.is(typeof abi.DynWin32.toNativeStruct, 'function')
  t.false('initializeMapiUtilities' in abi.DynWin32)
  t.false('markNativeStructCallResult' in abi.DynWin32)
  t.false('prepareNativeStructCall' in abi.DynWin32)
  t.is(typeof DynWin32.initializeMapiUtilities, 'function')
  for (const [entryPoint, returnType, expected] of [
    ['GetTickCount', 'u32', 'number'],
    ['GetTickCount64', 'u64', 'bigint'],
  ] as const) {
    const result = abi.DynWin32Function.bind({ dll: 'kernel32.dll', entryPoint, parameters: [], returnType }).invoke([])
    t.is(
      typeof (returnType === 'u64'
        ? abi.DynWin32.toBigint(result.returnValue!)
        : abi.DynWin32.toNumber(result.returnValue!)),
      expected,
    )
    t.deepEqual(result.outputs, [])
  }
})

test('Win32 cleanup errors have a read-only typed recovery surface on both Win32 subpaths', (t) => {
  t.is(safe.DynWin32CallError, DynWin32CallError)
  t.true(DynWin32CallError.prototype instanceof Error)
  t.throws(() => Reflect.construct(DynWin32CallError, []), { instanceOf: TypeError, message: /native dispatch/ })
  const getter = Object.getOwnPropertyDescriptor(DynWin32CallError.prototype, 'cleanupFailures')!
  t.is(getter.set, undefined)
  for (const forged of [
    {},
    new Error('ordinary error'),
    Object.create(DynWin32CallError.prototype),
    Object.setPrototypeOf(DynWin32.i32(1), DynWin32CallError.prototype),
    Object.setPrototypeOf(Buffer.alloc(8), DynWin32CallError.prototype),
  ]) {
    t.throws(() => getter.get!.call(forged), { message: /native DynWin32CallError/ })
    t.throws(() => DynWin32CallError.prototype.retryCleanup.call(forged), { message: /native DynWin32CallError/ })
    t.throws(() => DynWin32CallError.getCleanupFailures(forged), { message: /native DynWin32CallError/ })
    t.throws(() => DynWin32CallError.retryCleanup(forged), { message: /native DynWin32CallError/ })
  }

  const typecheck = (error: DynWin32CallError) => {
    const ordinary: Error = error
    const records: readonly DynWin32CleanupFailure[] = error.cleanupFailures
    const target: DynWin32ResultTarget = records[0].target
    const resource: DynWin32Resource = records[0].resource
    const diagnostic: { readonly code: number; readonly message: string } = records[0].error
    const safeError: safe.DynWin32CallError = error
    const safeRecord: safe.DynWin32CleanupFailure = records[0]
    const safeTarget: safe.DynWin32ResultTarget = target
    const unprojected: unknown = error
    const recovered: readonly DynWin32CleanupFailure[] = DynWin32CallError.getCleanupFailures(unprojected)
    safe.DynWin32CallError.retryCleanup(unprojected)
    // @ts-expect-error recovery records cannot be replaced
    error.cleanupFailures = []
    // @ts-expect-error the recovery list is immutable
    records.push(records[0])
    // @ts-expect-error targets are immutable
    records[0].target.kind = 'return'
    // @ts-expect-error original diagnostics are immutable
    records[0].error.message = 'changed'
    // @ts-expect-error managed owners cannot be replaced
    records[0].resource = resource
    return [ordinary, diagnostic, safeError, safeRecord, safeTarget, recovered]
  }
  t.is(typeof typecheck, 'function')
})

test('Win32 bind errors retain HRESULT and legacy code without a cleanup carrier', (t) => {
  const error = t.throws(() =>
    DynWin32Function.bind({
      dll: 'kernel32.dll',
      entryPoint: 'DynWinrtNonexistentExport',
      parameters: [],
      returnType: 'u32',
    }),
  ) as Error & { code: string; dynwinrtCode: string }
  t.is(error.code, 'GenericFailure')
  t.is(error.dynwinrtCode, 'ERR_WINDOWS_HRESULT')
  t.deepEqual(inspectError(error), {
    code: 'ERR_WINDOWS_HRESULT',
    surface: 'win32',
    retryable: false,
    hresult: 0x8007007f | 0,
    hresultHex: '0x8007007F',
    win32Error: 127,
  })
})

test('Win32 cleanup error facade retains recovery on projection failures without native fixtures', (t) => {
  const child = spawnSync(
    process.execPath,
    [fileURLToPath(new URL('./fixtures/win32-cleanup-facade.cjs', import.meta.url))],
    { encoding: 'utf8', timeout: 15000, windowsHide: true },
  )
  t.is(child.status, 0, `${child.error}\n${child.stdout}\n${child.stderr}`)
  t.regex(child.stdout, /PASS Win32 cleanup error facade/)
})

const cleanupNativeTest = typeof require('../dist/index.js').win32TestCleanupFailure === 'function' ? test : test.skip
cleanupNativeTest('Win32 cleanup failure native owners survive transport, retries, aliases and GC', (t) => {
  const child = spawnSync(
    process.execPath,
    ['--expose-gc', fileURLToPath(new URL('./fixtures/win32-cleanup-errors.cjs', import.meta.url))],
    { encoding: 'utf8', timeout: 30000, windowsHide: true },
  )
  t.is(child.status, 0, `${child.error}\n${child.stdout}\n${child.stderr}`)
  t.regex(child.stdout, /PASS Win32 cleanup error native recovery and lifetime/)
})

test('Win32 plain inputs follow the bound slot and never infer pointer addresses', (t) => {
  const spec = {
    dll: 'kernel32.dll', entryPoint: 'MulDiv', returnType: 'i32',
    parameters: Array.from({ length: 3 }, () => ({ type: 'i32', direction: 'in' })),
  }
  for (const fn of [DynWin32Function.bind(spec), DynWin32Unsafe.bind(spec)]) {
    t.is(DynWin32.toNumber(fn.invoke([6, 7, 2]).returnValue!), 21)
    t.is(DynWin32.toNumber(fn.invoke([6, DynWin32.i32(7), 2]).returnValue!), 21)
    for (const bad of [NaN, Infinity, 1.5, 2 ** 31, -(2 ** 31) - 1, false, 1n, null]) {
      t.throws(() => fn.invoke([6, bad, 2]), { instanceOf: TypeError, message: /argument 1.*I32/ })
    }
  }
  const length = DynWin32Unsafe.bind({
    ...spec, entryPoint: 'lstrlenW', parameters: [{ type: 'pointer', direction: 'in' }],
  })
  t.is(DynWin32.toNumber(length.invoke([Buffer.from('hello\0', 'utf16le')]).returnValue!), 5)
  t.is(DynWin32.toNumber(length.invoke([DynWin32.wideString('hello')]).returnValue!), 5)
  for (const bad of [0, 0n, null]) {
    t.throws(() => length.invoke([bad]), { instanceOf: TypeError, message: /argument 0.*Pointer/ })
  }
  const moduleHandle = DynWin32Unsafe.bind({
    ...spec, entryPoint: 'GetModuleHandleW', returnType: 'handle',
    parameters: [{ type: 'pointer', direction: 'in', nullable: true }],
  })
  t.not(DynWin32.toBigint(moduleHandle.invoke([null]).returnValue!), 0n)
  const isWindow = (nullable: boolean) => DynWin32Unsafe.bind({
    dll: 'user32.dll', entryPoint: 'IsWindow', returnType: 'bool32',
    parameters: [{ type: 'handle', direction: 'in', nullable }],
  })
  for (const nullable of [false, true]) {
    const fn = isWindow(nullable)
    for (const handle of [0, 0n, DynWin32.handle(0n)]) {
      t.false(DynWin32.toBoolean(fn.invoke([handle]).returnValue!))
    }
  }
  for (const handle of [null, undefined]) {
    t.false(DynWin32.toBoolean(isWindow(true).invoke([handle]).returnValue!))
  }
  for (const bad of [null, undefined, -1, -1n, 2 ** 53, 1n << 64n]) {
    t.throws(() => isWindow(false).invoke([bad]), { instanceOf: TypeError, message: /argument 0.*Handle/ })
  }
})

test('Win32 plain integers preserve wide bits and reject overflow before dispatch', (t) => {
  const mask = DynWin32Unsafe.bind({
    dll: 'kernel32.dll', entryPoint: 'VerSetConditionMask', returnType: 'u64',
    parameters: ['u64', 'u32', 'u8'].map(type => ({ type, direction: 'in' })),
  })
  for (const input of [8, 1n << 56n]) {
    const wrapped = mask.invoke([DynWin32.u64(BigInt(input)), DynWin32.u32(1), DynWin32.u8(1)])
    t.is(DynWin32.toBigint(mask.invoke([input, 1, 1]).returnValue!), DynWin32.toBigint(wrapped.returnValue!))
  }
  for (const args of [[-1n, 1, 1], [1n << 64n, 1, 1], [2 ** 53, 1, 1], [0, -1, 1], [0, 1, 256]]) {
    t.throws(() => mask.invoke(args), { instanceOf: TypeError })
  }
})

test('Win32 invocation errors without cleanup retain their messages and user-thrown values', (t) => {
  const mulDiv = DynWin32Function.bind({
    dll: 'kernel32.dll',
    entryPoint: 'MulDiv',
    parameters: Array.from({ length: 3 }, () => ({ type: 'i32', direction: 'in' })),
    returnType: 'i32',
  })
  const ordinary = t.throws(() => mulDiv.invoke([DynWin32.u32(1), DynWin32.i32(2), DynWin32.i32(3)]))!
  t.false(ordinary instanceof DynWin32CallError)
  t.is(inspectError(ordinary).code, 'ERR_INVALID_ARGUMENT')
  t.is(inspectError(ordinary).surface, 'win32')
  t.is(inspectError(ordinary).win32Error, 87)
  t.regex(ordinary.message, /^DynWin32Function kernel32\.dll!MulDiv: /)
  t.false('cleanupFailures' in ordinary)
  t.false('retryCleanup' in ordinary)

  let coercions = 0
  const hostile = {
    toString() {
      coercions++
      throw new Error('User toString must not run')
    },
    get cause() {
      coercions++
      throw new Error('User cause must not run')
    },
  }
  const revoked = Proxy.revocable({}, {})
  revoked.revoke()
  const context = DynWin32.initializeWinsock()
  try {
    for (const thrown of [
      ordinary,
      hostile,
      Object.create(DynWin32CallError.prototype),
      revoked.proxy,
      'plain string',
      7,
      2n,
      Symbol('thrown'),
      null,
      undefined,
      false,
      () => {},
    ]) {
      const args = [DynWin32.i32(1)]
      Object.defineProperty(args, 0, {
        get() {
          throw thrown
        },
      })
      for (const invoke of [() => mulDiv.invoke(args), () => mulDiv.invokeWithSubsystem(context, 'winsock', args)]) {
        let caught = false
        try {
          invoke()
        } catch (error) {
          caught = true
          t.is(error, thrown)
        }
        t.true(caught)
      }
    }
    t.is(coercions, 0)
  } finally {
    context.close()
  }
})

test('Win32 artifact consumers require the complete runtime dependency tree', (t) => {
  const artifact = mkdtempSync(fileURLToPath(new URL('../target-artifact-', import.meta.url)))
  const consumer = fileURLToPath(new URL('../scripts/verify-runtime-artifact.mjs', import.meta.url))
  const hostAddon = fileURLToPath(new URL(`../dist/dynwinrt.win32-${process.arch}-msvc.node`, import.meta.url))
  const testHooks = typeof require(hostAddon).DynComBorrowedCopyTestFixture === 'function'
  const consumerArgs = [consumer, artifact, ...(testHooks ? ['--test-hooks'] : [])]
  try {
    cpSync(fileURLToPath(new URL('../dist/', import.meta.url)), artifact, { recursive: true })
    const complete = spawnSync(process.execPath, consumerArgs, { encoding: 'utf8', timeout: 15000 })
    t.is(complete.status, 0, `${complete.error}\n${complete.stdout}\n${complete.stderr}`)
    unlinkSync(join(artifact, 'win32-internal.js'))
    const incomplete = spawnSync(process.execPath, consumerArgs, { encoding: 'utf8', timeout: 15000 })
    t.is(incomplete.status, 1, `${incomplete.error}\n${incomplete.stdout}\n${incomplete.stderr}`)
    t.regex(incomplete.stderr, /Cannot find module '\.\/win32-internal\.js'/)
  } finally {
    rmSync(artifact, { recursive: true, force: true })
  }
})

test('Win32 native tags reject forged handles, structs, values and receivers', (t) => {
  const resource = openKey()
  const descriptor = pointDescriptor()
  const point = DynWin32.createNativeStruct(descriptor)
  try {
    t.true(resource instanceof DynWin32Resource)
    for (const forged of [
      0x80000002n,
      { value: resource.value },
      Object.create(DynWin32Resource.prototype),
      Object.setPrototypeOf(DynWin32.i32(1), DynWin32Resource.prototype),
      Object.setPrototypeOf(Buffer.alloc(8), DynWin32Resource.prototype),
      Object.setPrototypeOf(DynWin32.createNativeStruct(descriptor), DynWin32Resource.prototype),
    ]) {
      t.throws(() => DynWin32.resource(forged as never, 'regCloseKey'))
      t.throws(() => DynWin32Resource.prototype.close.call(forged))
    }
    for (const forged of [
      {},
      Object.create(DynWin32NativeStruct.prototype),
      Object.setPrototypeOf(DynWin32.i32(1), DynWin32NativeStruct.prototype),
    ]) {
      t.throws(() => DynWin32.nativeStruct(forged as never, descriptor), { message: /native DynWin32NativeStruct/ })
      const getter = Object.getOwnPropertyDescriptor(DynWin32NativeStruct.prototype, 'bytes')!.get!
      t.throws(() => getter.call(forged))
    }
    t.throws(() => DynWin32.toNumber(point as never), { message: /native DynWin32Value/ })
    t.throws(() => DynWin32Function.prototype.invoke.call(point, []), { message: /native DynWin32Function/ })
    const alias = DynWin32.toResource(DynWin32.handle(resource))!
    t.true(consumeKey().invoke([DynWin32.resource(resource, 'regCloseKey')]).succeeded)
    t.true(resource.closed)
    t.true(alias.closed)
    t.notThrows(() => alias.close())
    t.throws(() => DynWin32.resource(resource, 'regCloseKey'), { message: /closed/ })
  } finally {
    resource.close()
  }
})

test('Win32 native alias contracts share HKEY ownership and preserve borrowed inputs', (t) => {
  for (const suffix of ['A', 'W']) {
    const open = DynWin32Function.bind({
      dll: 'advapi32.dll',
      entryPoint: `RegOpenKey${suffix}`,
      parameters: [
        { type: 'handle', direction: 'in', resourceCleanup: 'regCloseKey' },
        { type: 'pointer', direction: 'in', nullable: true },
        { type: 'handle', direction: 'out', cleanup: 'regCloseKey' },
      ],
      returnType: 'i32',
      successRule: 'zero',
      callContractDescriptor: JSON.stringify({
        outputs: [
          {
            parameter: 2,
            when: { inputs: [{ kind: 'null-or-empty', parameter: 1, elementWidth: suffix === 'W' ? 2 : 1 }] },
            action: { kind: 'alias-input', parameter: 0 },
          },
        ],
      }),
    })
    for (const empty of [null, '']) {
      const text =
        empty === null
          ? DynWin32.nullPointer()
          : suffix === 'W'
            ? DynWin32.wideString(empty)
            : DynWin32.ansiString(empty)
      const owner = openKey()
      try {
        const result = open.invoke([DynWin32.resource(owner, 'regCloseKey'), text])
        t.true(result.succeeded)
        const alias = DynWin32.toResourceOrHandle(result.outputs[0])
        if (!(alias instanceof DynWin32Resource)) throw new Error('Expected a shared managed HKEY')
        t.is(alias.value, owner.value)
        alias.close()
        t.true(owner.closed)
        t.true(alias.closed)
        t.throws(() => DynWin32.resource(owner, 'regCloseKey'), { message: /closed/ })
        t.notThrows(() => alias.close())
      } finally {
        owner.close()
      }
      const borrowed = open.invoke([machine(), text])
      t.true(borrowed.succeeded)
      t.is(DynWin32.toResourceOrHandle(borrowed.outputs[0]), 0x80000002n)
    }
  }
})

test('Win32 owned outputs preserve retained byte and string input validation', (t) => {
  for (const construct of [DynWin32.dataPointer, DynWin32.wideString]) {
    const bytes = new Uint8Array(Buffer.from('SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\0', 'utf16le'))
    const pointer = construct(bytes)
    const resource = openKey(pointer)
    try {
      const alias = DynWin32.toResource(DynWin32.handle(resource))!
      alias.close()
      t.true(resource.closed)
      t.true(alias.closed)
    } finally {
      resource.close()
    }
    if (construct === DynWin32.wideString) {
      bytes[bytes.length - 2] = 65
      t.throws(() => openKey(pointer), { message: /NUL-terminated/ })
    }
    structuredClone(bytes.buffer, { transfer: [bytes.buffer] })
    const error = t.throws(() => openKey(pointer), { message: /detached/ })!
    t.false(error instanceof DynWin32CallError)
    t.false('cleanupFailures' in error)
  }
})

test('Win32 predefined HKEY aliases use native pointer-width values, not truncated bits', (t) => {
  for (const suffix of ['A', 'W']) {
    const open = DynWin32Function.bind({
      dll: 'advapi32.dll',
      entryPoint: `RegOpenKeyEx${suffix}`,
      parameters: [
        { type: 'handle', direction: 'in', resourceCleanup: 'regCloseKey' },
        { type: 'pointer', direction: 'in', nullable: true },
        { type: 'u32', direction: 'in' },
        { type: 'u32', direction: 'in' },
        { type: 'handle', direction: 'out', cleanup: 'regCloseKey' },
      ],
      returnType: 'i32',
      successRule: 'zero',
      callContractDescriptor: JSON.stringify({
        outputs: [
          {
            parameter: 4,
            when: {
              inputs: [
                { kind: 'handle-in', parameter: 0, values: [-2147483646] },
                { kind: 'null-or-empty', parameter: 1, elementWidth: suffix === 'W' ? 2 : 1 },
              ],
            },
            action: { kind: 'alias-input', parameter: 0 },
          },
        ],
      }),
    })
    for (const key of [-2147483646n, 0x80000002n]) {
      for (const empty of [null, '']) {
        const text =
          empty === null
            ? DynWin32.nullPointer()
            : suffix === 'W'
              ? DynWin32.wideString(empty)
              : DynWin32.ansiString(empty)
        const result = open.invoke([DynWin32.handle(key), text, DynWin32.u32(0), DynWin32.u32(0x20019)])
        t.true(result.succeeded)
        const output = DynWin32.toResourceOrHandle(result.outputs[0])
        if (key < 0n) {
          t.is(output, DynWin32.toBigint(DynWin32.handle(key)))
        } else {
          if (!(output instanceof DynWin32Resource)) throw new Error('Expected a new owned HKEY')
          t.not(output.value, key)
          output.close()
          t.true(output.closed)
        }
      }
    }
  }
})

test('Win32 buffer lengths come from native backing storage and never truncate success', (t) => {
  let getterCalls = 0
  const backing = Buffer.from([1, 2, 3, 4, 5, 6])
  const value = backing.subarray(1, 5)
  for (const property of ['length', 'byteLength']) {
    Object.defineProperty(value, property, {
      get() {
        getterCalls++
        return 0xffffffff
      },
    })
  }
  t.is(DynWin32.bufferLength(value), 4)
  t.is(DynWin32.byteLength(value), 4)
  t.is(DynWin32.bufferByteLength(value), 4)
  t.is(safe.DynWin32.byteLength(value), 4)
  t.is(safe.DynWin32.bufferByteLength(value), 4)
  t.deepEqual(DynWin32.copyBuffer(value), Buffer.from([2, 3, 4, 5]))
  t.deepEqual(DynWin32.copyBuffer(value, 2), Buffer.from([2, 3]))
  t.throws(() => DynWin32.copyBuffer(value, 5), { message: /exceeds native buffer capacity/ })
  t.truthy(DynWin32.dataPointer(value))
  t.is(getterCalls, 0)
  for (const length of [-1, 0.5, NaN, Infinity, 64 * 1024 * 1024 + 1]) {
    t.throws(() => DynWin32.allocateBuffer(length), { message: /64 MiB/ })
  }
  t.deepEqual(DynWin32.allocateBuffer(4), Buffer.alloc(4))
  for (const alignment of [0, 3, 0.5, 2 ** 32 + 1]) {
    t.throws(() => DynWin32.alignedDataPointer(Buffer.alloc(8), alignment))
  }
  const detached = new Uint8Array(8)
  structuredClone(detached.buffer, { transfer: [detached.buffer] })
  for (const invalid of [detached, new Uint8Array(new SharedArrayBuffer(8)), new Uint16Array(8), { length: 8 }]) {
    t.throws(() => DynWin32.bufferLength(invalid as never))
    t.throws(() => DynWin32.byteLength(invalid as never))
    t.throws(() => DynWin32.bufferByteLength(invalid as never))
    t.throws(() => DynWin32.dataPointer(invalid as never))
    t.throws(() => DynWin32.createNativeStruct(pointDescriptor(), invalid as never))
  }
})

test('Win32 counted registry buffers preserve status, exact sizes and immediate LastError', (t) => {
  const key = openKey()
  const query = DynWin32Function.bind({
    dll: 'advapi32.dll',
    entryPoint: 'RegQueryValueExW',
    parameters: [
      { type: 'handle', direction: 'in', resourceCleanup: 'regCloseKey' },
      { type: 'pointer', direction: 'in' },
      { type: 'pointer', direction: 'in', nullable: true },
      { type: 'u32', direction: 'out' },
      { type: 'pointer', direction: 'in', nullable: true },
      { type: 'u32', direction: 'inout' },
    ],
    returnType: 'i32',
    successRule: 'zero',
  })
  const read = (buffer: Buffer | null) =>
    query.invoke([
      DynWin32.handle(key),
      DynWin32.wideString('ProductName'),
      DynWin32.nullPointer(),
      buffer === null ? DynWin32.nullPointer() : DynWin32.dataPointer(buffer),
      DynWin32.u32(buffer === null ? 0 : DynWin32.bufferLength(buffer)),
    ])
  try {
    const probe = read(null)
    t.true(probe.succeeded)
    const size = DynWin32.toNumber(probe.outputs[1])
    t.true(size > 2)
    const small = read(Buffer.alloc(1))
    t.false(small.succeeded)
    t.is(DynWin32.toNumber(small.returnValue!), 234)
    t.is(DynWin32.toNumber(small.outputs[1]), size)
    const buffer = DynWin32.allocateBuffer(size)
    Object.defineProperty(buffer, 'byteLength', { value: 0xffffffff })
    const result = read(buffer)
    t.true(result.succeeded)
    const actual = DynWin32.toNumber(result.outputs[1])
    t.is(actual, size)
    t.true(DynWin32.copyBuffer(buffer, actual).toString('utf16le').includes('Windows'))
    t.throws(() => DynWin32.copyBuffer(buffer, actual + 1), { message: /exceeds native buffer capacity/ })
  } finally {
    key.close()
  }
  const missingModule = DynWin32Function.bind({
    dll: 'kernel32.dll',
    entryPoint: 'GetModuleHandleW',
    parameters: [{ type: 'pointer', direction: 'in' }],
    returnType: 'handle',
    successRule: 'nonnull',
    captureLastError: true,
  }).invoke([DynWin32.wideString(`dynwinrt-missing-${randomUUID()}.dll`)])
  t.false(missingModule.succeeded)
  t.is(missingModule.lastError, 126)
  t.is(DynWin32.toBigint(missingModule.returnValue!), 0n)
})

test.serial('Win32 performance-data queries preserve success without failure-size inference', (t) => {
  const performanceKey = DynWin32.handle(-2147483644n)
  const normalKey = openKey()
  const closePerformance = DynWin32Function.bind({
    dll: 'advapi32.dll',
    entryPoint: 'RegCloseKey',
    parameters: [{ type: 'handle', direction: 'in' }],
    returnType: 'i32',
    successRule: 'zero',
  })
  try {
    for (const name of ['RegQueryValueExA', 'RegQueryValueExW', 'RegGetValueA', 'RegGetValueW']) {
      const get = name.startsWith('RegGetValue')
      const wide = name.endsWith('W')
      const query = DynWin32Function.bind({
        dll: 'advapi32.dll',
        entryPoint: name,
        parameters: [
          { type: 'handle', direction: 'in', resourceCleanup: 'regCloseKey' },
          { type: 'pointer', direction: 'in', nullable: get },
          { type: 'pointer', direction: 'in', nullable: true },
          ...(get ? [{ type: 'u32', direction: 'in' }] : []),
          { type: 'u32', direction: 'out' },
          { type: 'pointer', direction: 'in', nullable: true },
          { type: 'u32', direction: 'inout' },
        ],
        returnType: 'i32',
        successRule: 'zero',
        callContractDescriptor: JSON.stringify({
          outputs: [
            {
              parameter: get ? 6 : 5,
              when: {
                inputs: [{ kind: 'bits-in', parameter: 0, mask: 0xffffffff, values: [0x80000004] }],
                returnValue: 234,
              },
              action: { kind: 'unavailable' },
            },
          ],
        }),
      })
      const read = (performance: boolean, buffer: Buffer | null) => {
        const name = wide
          ? DynWin32.wideString(performance ? '2' : 'ProductName')
          : DynWin32.ansiString(performance ? '2' : 'ProductName')
        return query.invoke([
          performance ? performanceKey : DynWin32.handle(normalKey),
          ...(get ? [DynWin32.nullPointer(), name, DynWin32.u32(0xffff)] : [name, DynWin32.nullPointer()]),
          buffer === null ? DynWin32.nullPointer() : DynWin32.dataPointer(buffer),
          DynWin32.u32(buffer === null ? 0 : DynWin32.byteLength(buffer)),
        ])
      }

      // ERROR_MORE_DATA does not authorize reading the performance-data size.
      for (const buffer of [DynWin32.allocateBuffer(1), DynWin32.allocateBuffer(64)]) {
        const result = read(true, buffer)
        t.is(DynWin32.toNumber(result.returnValue!), 234)
        t.false(result.succeeded)
        const count = result.outputs[1]
        t.true(DynWin32.isUnavailable(count))
        t.throws(() => DynWin32.toNumber(count), { message: /not a JavaScript number/ })
      }

      let succeeded = false
      for (let capacity = 64 * 1024; capacity <= 64 * 1024 * 1024; capacity *= 2) {
        const buffer = DynWin32.allocateBuffer(capacity)
        const result = read(true, buffer)
        const status = DynWin32.toNumber(result.returnValue!)
        if (status === 234) continue
        t.is(status, 0)
        t.true(result.succeeded)
        const size = DynWin32.toNumber(result.outputs[1])
        t.true(size >= 8 && size <= DynWin32.byteLength(buffer))
        t.deepEqual(DynWin32.copyBuffer(buffer, 8), Buffer.from('PERF', 'utf16le'))
        succeeded = true
        break
      }
      t.true(succeeded, `${name}: performance data must remain queryable by growing capacity`)

      const normalProbe = read(false, null)
      t.true(normalProbe.succeeded)
      const required = DynWin32.toNumber(normalProbe.outputs[1])
      t.true(required > 1)
      const normalSmall = read(false, DynWin32.allocateBuffer(1))
      t.is(DynWin32.toNumber(normalSmall.returnValue!), 234)
      t.is(DynWin32.toNumber(normalSmall.outputs[1]), required)
      const normalData = DynWin32.allocateBuffer(required)
      const normalSuccess = read(false, normalData)
      t.true(normalSuccess.succeeded)
      const actual = DynWin32.toNumber(normalSuccess.outputs[1])
      t.true(actual > 0 && actual <= required)
      t.regex(normalData.toString(wide ? 'utf16le' : 'latin1', 0, actual), /Windows/i)
      if (!get) t.is(actual, required)
    }
  } finally {
    normalKey.close()
    t.is(DynWin32.toNumber(closePerformance.invoke([performanceKey]).returnValue!), 0)
  }
})

test('Win32 semantic descriptors reject unknown fields and invalid native relationships', (t) => {
  const spec = {
    dll: 'absent-dynwinrt-test.dll',
    entryPoint: 'Missing',
    parameters: [{ type: 'u32', direction: 'inout' }],
    returnType: 'u32',
  }
  for (const descriptor of [
    '{',
    '{"outputs":[],"unknown":true}',
    '{"outputs":[{"parameter":0,"when":{},"action":{"kind":"invented"}}]}',
    '{"outputs":[{"parameter":0,"when":{"inputs":[{"kind":"null-or-empty","parameter":0,"elementWidth":2}]},"action":{"kind":"unavailable"}}]}',
    '{"outputs":[{"parameter":0,"when":{"inputs":[{"kind":"handle-in","parameter":0,"values":[-1]}]},"action":{"kind":"unavailable"}}]}',
    '{"outputs":[{"parameter":0,"when":{},"action":{"kind":"alias-input","parameter":0}}]}',
    '{"resourceEffects":[{"kind":"add-file-completion-modes","handleParameter":0,"flagsParameter":0}]}',
  ]) {
    const error = t.throws(() => DynWin32Function.bind({ ...spec, callContractDescriptor: descriptor }))!
    t.notRegex(error.message, /Failed to load|cannot find the file/i)
  }
})

test('Win32 integer, string and aggregate guards fail before native invocation', (t) => {
  const scalarSpec = { dll: 'kernel32.dll', entryPoint: 'GetTickCount', parameters: [], returnType: 'u32' }
  const oversized: never[] = []
  oversized.length = 0xffffffff
  t.throws(() => DynWin32Function.bind(scalarSpec).invoke(oversized), { message: /1024/ })
  t.throws(() => DynWin32Function.bind({ ...scalarSpec, unknown: true } as never), { message: /[Uu]nknown/ })
  t.throws(() => DynWin32Unsafe.bind({ ...scalarSpec, parameters: oversized }), { message: /1024/ })
  t.throws(
    () =>
      DynWin32Function.bind({
        ...scalarSpec,
        parameters: [{ type: 'u32', direction: 'in', countParamIndex: 9 }],
      } as never),
    { message: /[Uu]nknown/ },
  )
  t.throws(
    () =>
      DynWin32Function.bind({
        ...scalarSpec,
        returnType: 'handle',
        returnCleanup: 'notCloseHandle',
      }),
    { message: /Unsupported flat Win32 cleanup/ },
  )
  for (const [convert, low, high] of [
    [DynWin32.i8, -128, 127],
    [DynWin32.u8, 0, 255],
    [DynWin32.i16, -32768, 32767],
    [DynWin32.u16, 0, 65535],
    [DynWin32.i32, -2147483648, 2147483647],
    [DynWin32.u32, 0, 4294967295],
  ] as const) {
    t.is(DynWin32.toNumber(convert(low)), low)
    t.is(DynWin32.toNumber(convert(high)), high)
    for (const invalid of [low - 1, high + 1, 0.5, NaN, Infinity]) t.throws(() => convert(invalid))
  }
  t.is(DynWin32.toBigint(DynWin32.i64(-(1n << 63n))), -(1n << 63n))
  t.is(DynWin32.toBigint(DynWin32.u64((1n << 64n) - 1n)), (1n << 64n) - 1n)
  t.throws(() => DynWin32.i64(1n << 63n))
  t.throws(() => DynWin32.u64(-1n))
  t.throws(() => DynWin32.u64(1n << 64n))
  t.is(DynWin32.toNumber(DynWin32.f32(Math.PI)), Math.fround(Math.PI))
  t.is(DynWin32.toNumber(DynWin32.f64(Math.PI)), Math.PI)
  t.throws(() => DynWin32.wideString('nul\0suffix'), { message: /NUL/ })
  t.throws(() => DynWin32.wideString('\ud800'), { message: /UTF-16/ })
  t.throws(() => DynWin32.ansiString('é'), { message: /ASCII/ })
  t.throws(() => DynWin32.wideMultiString(['first', '', 'hidden']), { message: /truncate/ })
  const mutableString = Buffer.from('ok\0')
  const retainedString = DynWin32.ansiString(mutableString)
  mutableString[2] = 1
  t.throws(() => DynWin32Unsafe.pointerAddress(retainedString), { message: /NUL-terminated/ })
  const original = JSON.parse(pointDescriptor())
  for (const mutate of [
    (layout: any) => {
      layout.fields[0].offset = 2 ** 40
    },
    (layout: any) => {
      layout.fields[0].count = 2 ** 40
    },
    (layout: any) => {
      layout.fields[0].type.kind = 'unknown'
    },
    (layout: any) => {
      layout.fields[1].offset = 0
    },
  ]) {
    const invalid = structuredClone(original)
    for (const architecture of ['x86', 'x64', 'arm64']) mutate(invalid[architecture])
    t.throws(() => DynWin32.createNativeStruct(JSON.stringify(invalid)))
    t.throws(() =>
      DynWin32Function.bind({
        dll: 'kernel32.dll',
        entryPoint: 'GetTickCount',
        parameters: [
          {
            type: 'pointer',
            direction: 'in',
            aggregateDescriptor: JSON.stringify(invalid),
          },
        ],
        returnType: 'u32',
      }),
    )
  }
  t.throws(
    () =>
      DynWin32Function.bind({
        dll: 'kernel32.dll',
        entryPoint: 'GetTickCount',
        parameters: [],
        returnType: 'f64',
        successRule: 'nonzero',
      }),
    { message: /floating-point/ },
  )
})

test('Win32 by-value aggregate and explicit subsystem plans call real exports', (t) => {
  const descriptor = pointDescriptor()
  const pointBytes = Buffer.alloc(8)
  pointBytes.writeInt32LE(5, 0)
  pointBytes.writeInt32LE(7, 4)
  const point = DynWin32.createNativeStruct(descriptor, pointBytes)
  const rectLayout = {
    size: 16,
    alignment: 4,
    fields: [
      { name: 'left', offset: 0, count: 1, type: { kind: 'i32' } },
      { name: 'top', offset: 4, count: 1, type: { kind: 'i32' } },
      { name: 'right', offset: 8, count: 1, type: { kind: 'i32' } },
      { name: 'bottom', offset: 12, count: 1, type: { kind: 'i32' } },
    ],
  }
  const rectDescriptor = JSON.stringify({
    name: 'Tests.RECT',
    kind: 'struct',
    x86: rectLayout,
    x64: rectLayout,
    arm64: rectLayout,
  })
  const rect = Buffer.alloc(16)
  rect.writeInt32LE(10, 8)
  rect.writeInt32LE(10, 12)
  const rectStruct = DynWin32.createNativeStruct(rectDescriptor, rect)
  const rectPointer = DynWin32.nativeStruct(rectStruct, rectDescriptor)
  const rectAddress = DynWin32Unsafe.pointerAddress(rectPointer)
  t.true(rectAddress > 0n && rectAddress % 8n === 0n)
  const contains = DynWin32Function.bind({
    dll: 'user32.dll',
    entryPoint: 'PtInRect',
    parameters: [
      { type: 'pointer', direction: 'in' },
      { type: 'pointer', direction: 'in', aggregateDescriptor: descriptor },
    ],
    returnType: 'bool32',
  })
  t.true(
    DynWin32.toBoolean(
      contains.invoke([DynWin32.dataPointer(rect), DynWin32.nativeStructValue(point, descriptor)]).returnValue!,
    ),
  )
  t.true(
    DynWin32.toBoolean(
      contains.invoke([rectPointer, DynWin32.nativeStructValue(point, descriptor)]).returnValue!,
    ),
  )
  const context = DynWin32.initializeWinsock()
  const getError = DynWin32Function.bind({
    dll: 'ws2_32.dll',
    entryPoint: 'WSAGetLastError',
    parameters: [],
    returnType: 'i32',
  })
  t.is(typeof DynWin32.toNumber(getError.invokeWithSubsystem(context, 'winsock', []).returnValue!), 'number')
  context.close()
  t.throws(() => getError.invokeWithSubsystem(context, 'winsock', []), { message: /closed/ })
})

test('Win32 COM inputs borrow an exact IID and retain the independent reference', (t) => {
  initializeCom(0)
  const object = DynCom.createErrorInfo()
  try {
    t.throws(() => DynWin32.comObject(object, '00000000-0000-0000-0000-000000000000'), {
      message: /required Win32 interface/,
    })
    const borrowed = DynWin32.comObject(object, '22f03340-547d-101b-8e65-08002b2bd119', false, true)
    if (false) {
      // @ts-expect-error The call-scoped borrow opt-in is boolean.
      DynWin32.comObject(object, '22f03340-547d-101b-8e65-08002b2bd119', false, 'true')
    }
    const spoofed = Object.setPrototypeOf(DynWin32.createNativeStruct(pointDescriptor()), DynWinRtValue.prototype)
    t.throws(() => DynWin32.comObject(spoofed, '00000000-0000-0000-c000-000000000046'), {
      message: /not managed COM references/,
    })
    const original = Object.getOwnPropertyDescriptor(DynWinRtValue.prototype, 'isNull')!
    try {
      Object.defineProperty(DynWinRtValue.prototype, 'isNull', { ...original, value: () => false })
      for (const foreign of [DynWinRtType.i32(), WinGuid.parse('00000000-0000-0000-0000-000000000000')]) {
        Object.setPrototypeOf(foreign, DynWinRtValue.prototype)
        t.throws(() => DynWin32.comObject(foreign as never, '00000000-0000-0000-c000-000000000046'), {
          message: /native managed COM carrier/,
        })
      }
    } finally {
      Object.defineProperty(DynWinRtValue.prototype, 'isNull', original)
    }
    object.release()
    t.true(DynWin32Unsafe.pointerAddress(borrowed) > 0n)
    const connected = DynWin32Function.bind({
      dll: 'ole32.dll',
      entryPoint: 'CoIsHandlerConnected',
      parameters: [{ type: 'pointer', direction: 'in' }],
      returnType: 'bool32',
    })
    t.true(DynWin32.toBoolean(connected.invoke([borrowed]).returnValue!))
    DynWin32.releaseComInput(borrowed)
    t.throws(() => connected.invoke([borrowed]), { message: /released/ })
    t.throws(() => DynWin32Unsafe.pointerAddress(borrowed), { message: /released/ })
  } finally {
    object.release()
  }
})

test.serial('Win32 protects a borrowed COM input during a synchronous SetSite callback', (t) => {
  initializeCom(0)
  const iid = '00000000-0000-0000-c000-000000000046'
  const iface = DynCom.registerIUnknownInterface(
    'Tests.IObjectWithSite',
    WinGuid.parse('fc4801a3-2ba9-11cf-a229-00aa003d7352'),
  )
    .addMethodAt(3, 'SetSite', new DynComMethodSig().addIn(DynCom.pointerType()))
    .addMethodAt(4, 'GetSite', new DynComMethodSig().addIn(DynCom.pointerType()).addIn(DynCom.pointerType()))
  const object = DynCom.createErrorInfo()
  const site = DynWin32.comObject(object, iid)
  let called = false
  const sink = DynCom.createComObject([iface], (_iid, slot) => {
    if (slot !== 3) return -2147467263 // E_NOTIMPL
    called = true
    t.throws(() => DynWin32.releaseComInput(site), { message: /active native call/ })
    return 0
  })
  const receiver = DynWin32.comObject(sink, iid)
  try {
    const setSite = DynWin32Function.bind({
      dll: 'shlwapi.dll',
      entryPoint: 'IUnknown_SetSite',
      parameters: [
        { type: 'pointer', direction: 'in' },
        { type: 'pointer', direction: 'in' },
      ],
      returnType: 'i32',
    })
    t.is(DynWin32.toNumber(setSite.invoke([receiver, site]).returnValue!), 0)
    t.true(called)
    t.true(DynWin32Unsafe.pointerAddress(site) > 0n)
  } finally {
    DynWin32.releaseComInput(site)
    DynWin32.releaseComInput(receiver)
    sink.release()
    object.release()
  }
})

test('Win32 descriptors reject hidden contract fields and propagate getter failures', (t) => {
  const base = { dll: 'kernel32.dll', entryPoint: 'GetLastError', parameters: [], returnType: 'u32' }
  const hidden = { ...base }
  Object.defineProperty(hidden, 'callingConventon', { value: 'cdecl', enumerable: false })
  t.throws(() => DynWin32Function.bind(hidden), { message: /[Uu]nknown/ })
  const symbol = { ...base, [Symbol('unmodeled contract')]: true }
  t.throws(() => DynWin32Function.bind(symbol), { message: /[Uu]nknown|specification/ })
  for (const change of [
    { parameters: {} },
    { parameters: [null] },
    { returnType: true },
    { callingConvention: 'fastcall' },
    { captureLastError: 'true' },
    { dll: 'x'.repeat(1025) },
    { dll: 'kernel32.dll\0' },
    { parameters: [{ type: 'u32', direction: 'sideways' }] },
    { parameters: [{ type: 'u32', direction: 'out', cleanup: 'closeHandle' }] },
  ]) {
    t.throws(() => DynWin32Function.bind({ ...base, ...change } as never))
  }
  for (const property of ['dll', 'parameters', 'captureLastError']) {
    const failure = new Error(`native descriptor getter: ${property}`)
    const descriptor = { ...base }
    Object.defineProperty(descriptor, property, {
      get() {
        throw failure
      },
      enumerable: true,
    })
    t.throws(() => DynWin32Function.bind(descriptor), { is: failure })
  }
  const parameterFailure = new Error('native parameter getter')
  t.throws(
    () =>
      DynWin32Function.bind({
        ...base,
        parameters: [
          {
            get type(): string {
              throw parameterFailure
            },
            direction: 'in',
          },
        ],
      }),
    { is: parameterFailure },
  )
  const argumentFailure = new Error('native argument getter')
  const args = [DynWin32.u32(0)]
  Object.defineProperty(args, 0, {
    get() {
      throw argumentFailure
    },
  })
  t.throws(() => DynWin32Function.bind(base).invoke(args), { is: argumentFailure })
  const nonEnumerable = Object.create(null)
  for (const [name, value] of Object.entries(base)) Object.defineProperty(nonEnumerable, name, { value })
  t.is(typeof DynWin32.toNumber(DynWin32Function.bind(nonEnumerable).invoke([]).returnValue!), 'number')
})

test('Win32 prepared plans do not follow later descriptor mutations', (t) => {
  const spec = {
    dll: 'kernel32.dll',
    entryPoint: 'MulDiv',
    parameters: Array.from({ length: 3 }, () => ({ type: 'i32', direction: 'in' })),
    returnType: 'i32',
    successRule: 'always',
  }
  const plan = DynWin32Function.bind(spec)
  spec.entryPoint = 'GetLastError'
  spec.parameters[0].type = 'pointer'
  spec.parameters.length = 0
  spec.returnType = 'pointer'
  const result = plan.invoke([DynWin32.i32(8), DynWin32.i32(9), DynWin32.i32(2)])
  t.is(plan.entryPoint, 'MulDiv')
  t.is(DynWin32.toNumber(result.returnValue!), 36)
  t.is(result.returnValue, null)
  t.deepEqual(result.outputs, [])
  t.throws(() => result.outputs, { message: /already consumed/ })
})

test('Win32 string encodings and pointer slots retain validated native storage', (t) => {
  for (const wide of [false, true]) {
    const length = DynWin32Function.bind({
      dll: 'kernel32.dll',
      entryPoint: wide ? 'lstrlenW' : 'lstrlenA',
      parameters: [{ type: 'pointer', direction: 'in' }],
      returnType: 'i32',
    })
    const construct = wide ? DynWin32.wideString : DynWin32.ansiString
    t.is(DynWin32.toNumber(length.invoke([construct('')]).returnValue!), 0)
    t.is(DynWin32.toNumber(length.invoke([construct('hello')]).returnValue!), 5)
    const bytes = Buffer.from('abc\0', wide ? 'utf16le' : 'ascii')
    const pointer = construct(bytes)
    bytes[0] = 90
    t.is(DynWin32.toNumber(length.invoke([pointer]).returnValue!), 3)
    bytes.fill(1, bytes.length - (wide ? 2 : 1))
    t.throws(() => DynWin32Unsafe.pointerAddress(pointer), { message: /NUL-terminated/ })
    const detached = new Uint8Array(wide ? [65, 0, 0, 0] : [65, 0])
    const held = construct(detached)
    structuredClone(detached.buffer, { transfer: [detached.buffer] })
    t.throws(() => DynWin32Unsafe.pointerAddress(held), { message: /detached/ })
    const multi = wide ? DynWin32.wideMultiString : DynWin32.ansiMultiString
    t.truthy(multi([]))
    t.truthy(multi(['one', 'two']))
    t.throws(() => multi(['one\0two']), { message: /NUL/ })
    t.throws(() => multi(['one', 2] as never))
    t.truthy(multi(null, true))
    t.throws(() => multi(null), { message: /nullable/ })
    const encoded = Buffer.from(wide ? [65, 0, 0, 0, 0, 0] : [65, 0, 0])
    const list = multi(encoded)
    encoded[encoded.length - 1] = 1
    t.throws(() => DynWin32Unsafe.pointerAddress(list), { message: /two NUL/ })
  }
  t.truthy(DynWin32.ansiString(Buffer.from([0xe9, 0])))
  const wideLength = DynWin32Function.bind({
    dll: 'kernel32.dll',
    entryPoint: 'lstrlenW',
    parameters: [{ type: 'pointer', direction: 'in' }],
    returnType: 'i32',
  })
  t.is(DynWin32.toNumber(wideLength.invoke([DynWin32.wideString('😀A')]).returnValue!), 3)
  const width = process.arch === 'ia32' ? 4 : 8
  const copy = DynWin32Function.bind({
    dll: 'msvcrt.dll',
    entryPoint: 'memcpy',
    callingConvention: 'cdecl',
    parameters: [
      { type: 'pointer', direction: 'in' },
      { type: 'pointer', direction: 'in' },
      { type: width === 8 ? 'u64' : 'u32', direction: 'in' },
    ],
    returnType: 'pointer',
  })
  const slot = DynWin32.wideStringPointerPointer('owned slot')
  const pointerBytes = DynWin32.allocateBuffer(width)
  copy.invoke([
    DynWin32.dataPointer(pointerBytes),
    slot,
    width === 8 ? DynWin32.u64(BigInt(width)) : DynWin32.u32(width),
  ])
  const pointer = width === 8 ? pointerBytes.readBigUInt64LE() : BigInt(pointerBytes.readUInt32LE())
  t.not(pointer, DynWin32Unsafe.pointerAddress(slot))
  t.is(DynWin32.toNumber(wideLength.invoke([DynWin32Unsafe.pointer(pointer)]).returnValue!), 10)
  t.throws(() => DynWin32.wideStringPointerPointer(null), { message: /nullable/ })
  t.is(DynWin32Unsafe.pointerAddress(DynWin32.wideStringPointerPointer(null, true)), 0n)
})

test('Win32 buffers keep byte-view offsets, alignment and exact native argument counts', (t) => {
  const backing = Buffer.alloc(32)
  const base = DynWin32Unsafe.pointerAddress(DynWin32.dataPointer(backing))
  const offset = Number(-base & 7n)
  const aligned = backing.subarray(offset, offset + 16)
  t.is(DynWin32Unsafe.pointerAddress(DynWin32.alignedDataPointer(aligned, 8)), base + BigInt(offset))
  t.throws(() => DynWin32.alignedDataPointer(backing.subarray(offset + 1, offset + 9), 4), {
    message: /not aligned/,
  })
  t.deepEqual(DynWin32.copyBuffer(aligned, 0), Buffer.alloc(0))
  for (const length of [-1, 0.5, Infinity, NaN, 17]) {
    t.throws(() => DynWin32.copyBuffer(aligned, length))
  }
  const scalar = DynWin32Function.bind({
    dll: 'kernel32.dll',
    entryPoint: 'GetTickCount',
    parameters: [],
    returnType: 'u32',
  })
  t.throws(() => scalar.invoke([DynWin32.u32(0)]), { message: /expects 0/ })
  t.throws(() => scalar.invoke({ length: 0 } as never), { message: /array/ })
})

test('Win32 aliased resources and aggregates cannot deadlock dispatch', (t) => {
  const child = spawnSync(process.execPath, [fileURLToPath(new URL('./fixtures/win32-aliases.cjs', import.meta.url))], {
    timeout: 15000,
    encoding: 'utf8',
    windowsHide: true,
  })
  t.is(child.error, undefined)
  t.is(child.status, 0, child.stderr)
  t.regex(child.stdout, /native-alias-guards-ok/)
})

test('Win32 aggregate field access checks state, identity and copy isolation', (t) => {
  const layout = {
    size: 8,
    alignment: 4,
    fields: [
      { name: 'value', offset: 0, count: 1, type: { kind: 'u32' } },
      { name: 'flag', offset: 4, count: 1, type: { kind: 'i32' } },
    ],
  }
  const descriptor = JSON.stringify({ name: 'Tests.Mutable', kind: 'struct', x86: layout, x64: layout, arm64: layout })
  const value = DynWin32.createNativeStruct(descriptor)
  DynWin32.setNativeStructU32(value, descriptor, 'value', 42)
  DynWin32.setNativeStructBool32(value, descriptor, 'flag', true)
  const copy = value.bytes
  copy.fill(0xff)
  t.is(value.bytes.readUInt32LE(0), 42)
  t.is(value.bytes.readInt32LE(4), 1)
  t.throws(() => DynWin32.getNativeStructU32(value, descriptor, 'value'), { message: /before a successful/ })
  DynWin32.markNativeStructCallResult(value, descriptor, false)
  t.throws(() => DynWin32.getNativeStructU32(value, descriptor, 'value'), { message: /call failed/ })
  DynWin32.markNativeStructCallResult(value, descriptor, true)
  t.is(DynWin32.getNativeStructU32(value, descriptor, 'value'), 42)
  t.throws(() => DynWin32.setNativeStructU32(value, descriptor, 'flag', 1), { message: /not u32/ })
  t.throws(() => DynWin32.setNativeStructU32(value, descriptor, 'missing', 1), { message: /unknown native field/ })
  t.throws(() => DynWin32.getNativeStructU32(value, descriptor.replace('Mutable', 'Other'), 'value'), {
    message: /type mismatch/,
  })
  DynWin32.prepareNativeStructCall(value, descriptor)
  t.throws(() => DynWin32.getNativeStructU32(value, descriptor, 'value'), { message: /call failed/ })
  t.throws(() => DynWin32.toResource(DynWin32.handle(1n)), { message: /not an owned resource/ })
  t.is(DynWin32.toResource(DynWin32.handle(0n)), null)
})

const createEvent = () => {
  const result = DynWin32Function.bind({
    dll: 'kernel32.dll',
    entryPoint: 'CreateEventW',
    parameters: [
      { type: 'pointer', direction: 'in', nullable: true },
      { type: 'bool32', direction: 'in' },
      { type: 'bool32', direction: 'in' },
      { type: 'pointer', direction: 'in', nullable: true },
    ],
    returnType: 'handle',
    returnCleanup: 'closeHandle',
    successRule: 'nonnull',
    captureLastError: true,
  }).invoke([DynWin32.nullPointer(), DynWin32.bool32(true), DynWin32.bool32(false), DynWin32.nullPointer()])
  if (!result.succeeded) throw new Error(`CreateEventW: ${result.lastError}`)
  return DynWin32.toResource(result.returnValue!)!
}

test('Win32 argument getters cannot close a captured resource and still dispatch', (t) => {
  const event = createEvent()
  const wait = DynWin32Function.bind({
    dll: 'kernel32.dll',
    entryPoint: 'WaitForSingleObject',
    parameters: [
      { type: 'handle', direction: 'in', resourceCleanup: 'closeHandle' },
      { type: 'u32', direction: 'in' },
    ],
    returnType: 'u32',
  })
  try {
    const args = [DynWin32.handle(event), DynWin32.u32(0)]
    Object.defineProperty(args, 1, {
      get() {
        event.close()
        return DynWin32.u32(0)
      },
    })
    t.throws(() => wait.invoke(args), { message: /closed/ })
    t.true(event.closed)
  } finally {
    event.close()
  }
})

const start = (operation: DynWin32OverlappedOperation) =>
  new Promise<number>((resolve, reject) => {
    operation.start((error, transferred) => (error ? reject(error) : resolve(transferred!)))
  })
const fileSpec = {
  dll: 'kernel32.dll',
  entryPoint: 'CreateFileW',
  parameters: [
    { type: 'pointer', direction: 'in' },
    { type: 'u32', direction: 'in' },
    { type: 'u32', direction: 'in' },
    { type: 'pointer', direction: 'in', nullable: true },
    { type: 'u32', direction: 'in' },
    { type: 'u32', direction: 'in' },
    { type: 'handle', direction: 'in', nullable: true },
  ],
  returnType: 'handle',
  returnCleanup: 'closeHandle',
  successRule: 'validHandle',
  captureLastError: true,
}
const openFile = (path: string, access = 0xc0000000) => {
  const result = DynWin32Function.bind(fileSpec).invoke([
    DynWin32.wideString(path),
    DynWin32.u32(access),
    DynWin32.u32(7),
    DynWin32.nullPointer(),
    DynWin32.u32(3),
    DynWin32.u32(0x40000000),
    DynWin32.handle(0n, true),
  ])
  if (!result.succeeded) throw new Error(`CreateFileW: ${result.lastError}`)
  return DynWin32.toResource(result.returnValue!)!
}

test.serial('Win32 IOCP completion modes preserve immediate, pending and cancelled operations', (t) => {
  t.timeout(40000)
  const result = spawnSync(
    process.execPath,
    [fileURLToPath(new URL('./fixtures/win32-completion-modes.cjs', import.meta.url)), JSON.stringify(fileSpec)],
    { encoding: 'utf8', timeout: 30000 },
  )
  t.is(result.error, undefined, `${result.error}\n${result.stdout}\n${result.stderr}`)
  t.is(result.status, 0, `${result.stdout}\n${result.stderr}`)
  t.is(result.stderr, '')
  t.regex(result.stdout, /PASS completion modes/)
})

test('Win32 POD field codecs support all scalars, live nested sub-views, UTF-16/ANSI, clone, and layout checks', (t) => {
  const ptrSize = process.arch === 'ia32' ? 4 : 8
  const pointLayout = {
    size: 8,
    alignment: 4,
    fields: [
      { name: 'x', offset: 0, count: 1, type: { kind: 'i32' } },
      { name: 'y', offset: 4, count: 1, type: { kind: 'i32' } },
    ],
  }
  const rectLayout = {
    size: 16,
    alignment: 4,
    fields: [
      { name: 'left', offset: 0, count: 1, type: { kind: 'i32' } },
      { name: 'top', offset: 4, count: 1, type: { kind: 'i32' } },
      { name: 'right', offset: 8, count: 1, type: { kind: 'i32' } },
      { name: 'bottom', offset: 12, count: 1, type: { kind: 'i32' } },
    ],
  }
  const makeRichLayout = (width: number) => ({
    size: width === 8 ? 136 : 128,
    alignment: 8,
    fields: [
      { name: 'fI8', offset: 0, count: 1, type: { kind: 'i8' } },
      { name: 'fU8', offset: 1, count: 1, type: { kind: 'u8' } },
      { name: 'fI16', offset: 2, count: 1, type: { kind: 'i16' } },
      { name: 'fU16', offset: 4, count: 1, type: { kind: 'u16' } },
      { name: 'fI32', offset: 8, count: 1, type: { kind: 'i32' } },
      { name: 'fU32', offset: 12, count: 1, type: { kind: 'u32' } },
      { name: 'fI64', offset: 16, count: 1, type: { kind: 'i64' } },
      { name: 'fU64', offset: 24, count: 1, type: { kind: 'u64' } },
      { name: 'fF32', offset: 32, count: 1, type: { kind: 'f32' } },
      { name: 'fF64', offset: 40, count: 1, type: { kind: 'f64' } },
      { name: 'fGuid', offset: 48, count: 1, type: { kind: 'guid' } },
      { name: 'fNested', offset: 64, count: 1, type: { kind: 'struct', name: 'Tests.POINT', layout: pointLayout } },
      { name: 'fWide', offset: 72, count: 8, type: { kind: 'u16' } },
      { name: 'fAnsi', offset: 88, count: 8, type: { kind: 'u8' } },
      { name: 'fI32Arr', offset: 96, count: 2, type: { kind: 'i32' } },
      { name: 'fIsize', offset: 104, count: 1, type: { kind: 'isize' } },
      { name: 'fUsize', offset: 104 + width, count: 1, type: { kind: 'usize' } },
      { name: 'fRect', offset: 104 + width * 2, count: 1, type: { kind: 'struct', name: 'Tests.RECT', layout: rectLayout } },
    ],
  })
  const pointDesc = JSON.stringify({
    name: 'Tests.POINT',
    kind: 'struct',
    outputFields: [],
    x86: pointLayout,
    x64: pointLayout,
    arm64: pointLayout,
  })
  const rectDesc = JSON.stringify({
    name: 'Tests.RECT',
    kind: 'struct',
    outputFields: [],
    x86: rectLayout,
    x64: rectLayout,
    arm64: rectLayout,
  })
  const richDesc = JSON.stringify({
    name: 'Tests.RichPod',
    kind: 'struct',
    outputFields: [],
    x86: makeRichLayout(4),
    x64: makeRichLayout(8),
    arm64: makeRichLayout(8),
  })

  const rich = abi.DynWin32.createNativeStruct(richDesc)
  t.is(rich.byteSize, ptrSize === 8 ? 136 : 128)
  t.is(rich.alignment, 8)
  t.true(rich.fieldNames.includes('fNested'))

  // All POD scalars roundtrip by name and by O(1) index
  abi.DynWin32.setNativeStructField(rich, richDesc, 0, -120)
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fU8', 250)
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fI16', -32000)
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fU16', 65000)
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fI32', -123456)
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fU32', 4_000_000_000)
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fI64', -9_000_000_000_000_000_000n)
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fU64', 18_000_000_000_000_000_000n)
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fF32', 1.5)
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fF64', 3.141592653589793)
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fGuid', '12345678-1234-5678-9abc-def012345678')
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fI32Arr', [10, -20])
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fIsize', -4096n)
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fUsize', 8192n)

  t.is(abi.DynWin32.getNativeStructField(rich, richDesc, 0), -120)
  t.is(abi.DynWin32.getNativeStructField(rich, richDesc, 'fU8'), 250)
  t.is(abi.DynWin32.getNativeStructField(rich, richDesc, 'fI16'), -32000)
  t.is(abi.DynWin32.getNativeStructField(rich, richDesc, 'fU16'), 65000)
  t.is(abi.DynWin32.getNativeStructField(rich, richDesc, 'fI32'), -123456)
  t.is(abi.DynWin32.getNativeStructField(rich, richDesc, 'fU32'), 4_000_000_000)
  t.is(abi.DynWin32.getNativeStructField(rich, richDesc, 'fI64'), -9_000_000_000_000_000_000n)
  t.is(abi.DynWin32.getNativeStructField(rich, richDesc, 'fU64'), 18_000_000_000_000_000_000n)
  t.is(abi.DynWin32.getNativeStructField(rich, richDesc, 'fF32'), 1.5)
  t.is(abi.DynWin32.getNativeStructField(rich, richDesc, 'fF64'), 3.141592653589793)
  t.is(
    String(abi.DynWin32.getNativeStructField(rich, richDesc, 'fGuid')).toLowerCase(),
    '12345678-1234-5678-9abc-def012345678',
  )
  t.deepEqual(abi.DynWin32.getNativeStructField(rich, richDesc, 'fI32Arr'), [10, -20])
  t.is(abi.DynWin32.getNativeStructField(rich, richDesc, 'fIsize'), -4096n)
  t.is(abi.DynWin32.getNativeStructField(rich, richDesc, 'fUsize'), 8192n)

  // Borrowed handle field supports checked get/set while blocking raw bytes/clone
  const handleHolderDesc = JSON.stringify({
    name: 'Tests.HandleHolder',
    kind: 'struct',
    outputFields: [],
    x86: { size: 4, alignment: 4, fields: [{ name: 'hWnd', offset: 0, count: 1, type: { kind: 'handle', cleanup: 'none' } }] },
    x64: { size: 8, alignment: 8, fields: [{ name: 'hWnd', offset: 0, count: 1, type: { kind: 'handle', cleanup: 'none' } }] },
    arm64: { size: 8, alignment: 8, fields: [{ name: 'hWnd', offset: 0, count: 1, type: { kind: 'handle', cleanup: 'none' } }] },
  })
  const handleHolder = abi.DynWin32.createNativeStruct(handleHolderDesc)
  abi.DynWin32.setNativeStructField(handleHolder, handleHolderDesc, 'hWnd', 0x1234n)
  t.is(abi.DynWin32.getNativeStructField(handleHolder, handleHolderDesc, 'hWnd'), 0x1234n)
  t.throws(() => handleHolder.bytes, { message: /pointer-bearing/ })
  t.throws(() => abi.DynWin32.cloneNativeStruct(handleHolder, handleHolderDesc), { message: /cannot be cloned/ })

  // BOOL convenience on i32/u8
  rich.setField('fI32', true)
  t.is(rich.getField('fI32'), 1)
  rich.setField('fU8', false)
  t.is(rich.getField('fU8'), 0)

  // Strict integer bounds & NaN/Infinity/fractional rejection
  for (const bad of [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY, 1.5, -1, 256]) {
    t.throws(() => abi.DynWin32.setNativeStructField(rich, richDesc, 'fU8', bad))
  }
  for (const bad of [Number.NaN, Number.POSITIVE_INFINITY, 0.5, -1, 0x1_0000_0000]) {
    t.throws(() => abi.DynWin32.setNativeStructField(rich, richDesc, 'fU32', bad))
  }
  t.throws(() => abi.DynWin32.setNativeStructField(rich, richDesc, 'fU64', -1n))
  t.throws(() => abi.DynWin32.setNativeStructField(rich, richDesc, 'fU64', 1n << 64n))
  t.throws(() => abi.DynWin32.setNativeStructField(rich, richDesc, 'fI64', 1n << 63n))

  // UTF-16 & ANSI fixed array codecs
  abi.DynWin32.writeNativeStructUtf16Field(rich, richDesc, 'fWide', 'Hello')
  t.is(abi.DynWin32.readNativeStructUtf16Field(rich, richDesc, 'fWide'), 'Hello')
  t.is(rich.readUtf16Field('fWide'), 'Hello')
  t.throws(() => abi.DynWin32.writeNativeStructUtf16Field(rich, richDesc, 'fWide', '12345678'), { message: /fit/ })
  t.throws(() => abi.DynWin32.writeNativeStructUtf16Field(rich, richDesc, 'fWide', 'a\0b'), { message: /NUL/ })
  t.throws(() => abi.DynWin32.readNativeStructUtf16Field(rich, richDesc, 'fAnsi'), { message: /u16/ })

  abi.DynWin32.writeNativeStructAnsiField(rich, richDesc, 'fAnsi', 'WIN32')
  t.is(abi.DynWin32.readNativeStructAnsiField(rich, richDesc, 'fAnsi'), 'WIN32')
  t.is(rich.readAnsiField('fAnsi'), 'WIN32')
  t.throws(() => abi.DynWin32.writeNativeStructAnsiField(rich, richDesc, 'fAnsi', '12345678'), { message: /fit/ })
  t.throws(() => abi.DynWin32.writeNativeStructAnsiField(rich, richDesc, 'fAnsi', 'a\0b'), { message: /NUL/ })
  t.throws(() => abi.DynWin32.writeNativeStructAnsiField(rich, richDesc, 'fAnsi', 'café'), { message: /ASCII/ })
  // u8 fixed array also accepts exact-length Buffer/Uint8Array
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fAnsi', Buffer.from([65, 66, 0, 0, 0, 0, 0, 0]))
  t.is(rich.readAnsiField('fAnsi'), 'AB')

  // Live nested sub-view mutates parent in place!
  const nestedPoint = abi.DynWin32.getNativeStructNestedView(rich, richDesc, 'fNested')
  t.true(nestedPoint instanceof DynWin32NativeStruct)
  t.is(nestedPoint.byteSize, 8)
  t.is(nestedPoint.alignment, 4)
  t.notThrows(() => abi.DynWin32.assertNativeStructLayout(nestedPoint, pointDesc))
  t.throws(() => abi.DynWin32.assertNativeStructLayout(nestedPoint, rectDesc), { instanceOf: TypeError })

  abi.DynWin32.setNativeStructField(nestedPoint, pointDesc, 'x', 42)
  nestedPoint.setField('y', 7)
  t.is(rich.bytes.readInt32LE(64), 42)
  t.is(rich.bytes.readInt32LE(68), 7)
  t.is((rich.getField('fNested') as DynWin32NativeStruct).getField('x'), 42)

  // Self-copy does not deadlock, and clone detaches cleanly
  abi.DynWin32.setNativeStructField(rich, richDesc, 'fNested', nestedPoint)
  const detached = abi.DynWin32.cloneNativeStruct(nestedPoint, pointDesc)
  detached.setField('x', 999)
  t.is(nestedPoint.getField('x'), 42)
  t.is(rich.bytes.readInt32LE(64), 42)
  t.is(detached.getField('x'), 999)

  // Live nested sub-view passed to real user32!PtInRect (by value & by pointer!)
  const nestedRect = abi.DynWin32.getNativeStructNestedView(rich, richDesc, 'fRect')
  nestedRect.setField('left', 0)
  nestedRect.setField('top', 0)
  nestedRect.setField('right', 100)
  nestedRect.setField('bottom', 100)
  const ptInRect = abi.DynWin32Function.bind({
    dll: 'user32.dll',
    entryPoint: 'PtInRect',
    parameters: [
      { type: 'pointer', direction: 'in' },
      { type: 'pointer', direction: 'in', aggregateDescriptor: pointDesc },
    ],
    returnType: 'bool32',
    successRule: 'always',
  })
  const standalonePoint = abi.DynWin32.createNativeStruct(pointDesc)
  standalonePoint.setField('x', 42)
  standalonePoint.setField('y', 7)
  const standaloneRect = abi.DynWin32.createNativeStruct(rectDesc)
  standaloneRect.setField('right', 100)
  standaloneRect.setField('bottom', 100)
  // Pass subview by value with standalone rect
  t.true(
    ptInRect.invokeBool32([
      abi.DynWin32.nativeStruct(standaloneRect, rectDesc, false),
      abi.DynWin32.nativeStructValue(nestedPoint, pointDesc),
    ]),
  )
  // Pass subview by pointer with standalone point
  t.true(
    ptInRect.invokeBool32([
      abi.DynWin32.nativeStruct(nestedRect, rectDesc, false),
      abi.DynWin32.nativeStructValue(standalonePoint, pointDesc),
    ]),
  )
  // Passing two sub-views of the SAME backing aggregate in one call fails closed (anti-aliasing guard)
  t.throws(
    () =>
      ptInRect.invokeBool32([
        abi.DynWin32.nativeStruct(nestedRect, rectDesc, false),
        abi.DynWin32.nativeStructValue(nestedPoint, pointDesc),
      ]),
    { message: /same native aggregate/ },
  )

  // Nominal layout validation rejects wrong struct & non-struct carriers
  t.throws(() => abi.DynWin32.assertNativeStructLayout(standalonePoint, rectDesc), {
    instanceOf: TypeError,
    message: /mismatch/,
  })
  t.throws(() => abi.DynWin32.assertNativeStructLayout({} as unknown as DynWin32NativeStruct, rectDesc), {
    instanceOf: TypeError,
  })

  // Pointer-bearing and owned-output structs fail closed for generic POD codecs/clone
  const ptrLayout = {
    size: ptrSize,
    alignment: ptrSize,
    fields: [{ name: 'lpData', offset: 0, count: 1, type: { kind: 'pointer' } }],
  }
  const ptrDesc = JSON.stringify({
    name: 'Tests.PtrHolder',
    kind: 'struct',
    outputFields: [],
    x86: ptrLayout,
    x64: ptrLayout,
    arm64: ptrLayout,
  })
  const ptrStruct = abi.DynWin32.createNativeStruct(ptrDesc)
  t.throws(() => abi.DynWin32.getNativeStructField(ptrStruct, ptrDesc, 'lpData'), { message: /pointer field/ })
  t.throws(() => abi.DynWin32.setNativeStructField(ptrStruct, ptrDesc, 'lpData', 123n), { message: /pointer field/ })
  t.throws(() => abi.DynWin32.cloneNativeStruct(ptrStruct, ptrDesc), { message: /cannot be cloned/ })
})

test('asWin32Handle and asWin32Hwnd enforce pointer-width bounds and HWND-only Buffer conversion', (t) => {
  const ptrSize = process.arch === 'ia32' ? 4 : 8
  const buf = Buffer.alloc(ptrSize)
  if (ptrSize === 8) {
    buf.writeBigUInt64LE(0x00123456n, 0)
  } else {
    buf.writeUInt32LE(0x00123456, 0)
  }

  t.is(safe.asWin32Hwnd(buf) as bigint, 0x00123456n)
  t.is(safe.asWin32Hwnd(new Uint8Array(buf)) as bigint, 0x00123456n)
  t.is(safe.asWin32Hwnd(0x00123456n) as bigint, 0x00123456n)
  t.is(safe.asWin32Hwnd(0x00123456) as bigint, 0x00123456n)
  t.throws(() => safe.asWin32Hwnd(Buffer.alloc(ptrSize - 1)))

  t.is(safe.asWin32Handle<'HKEY'>(-2147483646n) as bigint, -2147483646n)
  t.is(safe.asWin32Handle<'HANDLE'>(-1n) as bigint, -1n)
  t.is(safe.asWin32Handle<'HKEY'>(0x80000000) as bigint, 0x80000000n)
  t.is(safe.asWin32Handle<'HKEY'>(0x80000000n) as bigint, 0x80000000n)
  t.is(safe.asWin32Handle<'HKEY'>(0xffffffff) as bigint, 0xffffffffn)
  t.is(safe.asWin32Handle<'HKEY'>(0xffffffffn) as bigint, 0xffffffffn)
  if (ptrSize === 8) {
    t.is(safe.asWin32Handle<'HANDLE'>(0xffffffffffffffffn) as bigint, 0xffffffffffffffffn)
    t.is(safe.asWin32Handle<'HANDLE'>(-9223372036854775808n) as bigint, -9223372036854775808n)
    t.throws(() => safe.asWin32Handle<'HANDLE'>(-9223372036854775809n))
  } else {
    t.throws(() => safe.asWin32Handle<'HANDLE'>(0x100000000n))
  }
  t.is(safe.asWin32Handle<'HICON'>(0xabcden) as bigint, 0xabcden)
  t.is(safe.asWin32Handle<'HBITMAP'>(42) as bigint, 42n)
  t.throws(() => safe.asWin32Handle<'HICON'>(buf as unknown as bigint), {
    instanceOf: TypeError,
    message: /Buffer\/Uint8Array is only accepted for HWND/,
  })
  t.throws(() => safe.asWin32Handle<'HKEY'>(1n << 64n))
  t.throws(() => safe.asWin32Handle<'HKEY'>(1.5))
  t.throws(() => safe.asWin32Handle<'HKEY'>(Number.NaN))
})

test.serial('Win32 IOCP relay survives owner-thread GC, exceptions and environment teardown', (t) => {
  t.timeout(50000)
  const result = spawnSync(
    process.execPath,
    [
      '--expose-gc',
      fileURLToPath(new URL('./fixtures/win32-io-lifecycle.cjs', import.meta.url)),
      JSON.stringify(fileSpec),
    ],
    { encoding: 'utf8', timeout: 45000 },
  )
  t.is(result.error, undefined, `${result.error}\n${result.stdout}\n${result.stderr}`)
  t.is(result.status, 0, `${result.stdout}\n${result.stderr}`)
  t.is(result.stderr, '')
  t.regex(result.stdout, /PASS IOCP owner-thread lifecycle/)
})

test.serial('Win32 IOCP AbortSignal cancels active native pipe I/O through CancelIoEx', async (t) => {
  t.timeout(20000)
  const pipe = `\\\\.\\pipe\\dynwinrt-iocp-${randomUUID()}`
  let peer: Socket | undefined
  const server = createServer((socket) => {
    peer = socket
  })
  server.listen(pipe)
  await once(server, 'listening')
  let file: DynWin32Resource | undefined
  let operation: DynWin32OverlappedOperation | undefined
  let completion: Promise<number> | undefined
  try {
    const connected = once(server, 'connection')
    file = openFile(pipe)
    await connected
    const cancelledOutput = Buffer.alloc(16, 0x5a)
    operation = DynWin32.beginReadFile(file, cancelledOutput)
    const abort = new AbortController()
    abort.signal.addEventListener('abort', () => operation!.cancel(), { once: true })
    completion = start(operation)
    await new Promise<void>((resolve) => setImmediate(resolve))
    t.true(file.active)
    t.true(file.busy)
    abort.abort()
    await t.throwsAsync(completion, { message: /Win32 error 995/ })
    t.false(file.active)
    t.false(file.busy)
    t.deepEqual(cancelledOutput, Buffer.alloc(16, 0x5a))
    operation.cancel()
    const recovered = Buffer.alloc(4)
    operation = DynWin32.beginReadFile(file, recovered)
    completion = start(operation)
    peer!.write(Buffer.from('next'))
    t.is(await completion, 4)
    t.is(recovered.toString(), 'next')
    operation.cancel()
    t.false(file.busy)
  } finally {
    operation?.cancel()
    await completion?.catch(() => {})
    file?.close()
    peer?.destroy()
    await new Promise<void>((resolve, reject) => server.close((error) => (error ? reject(error) : resolve())))
  }
})

test('Win32 builder handle leases, counted buffers, and owned string outputs enforce ABI contracts', (t) => {
  const ptrSize = process.arch === 'ia32' ? 4 : 8
  const handleLayout = {
    size: ptrSize,
    alignment: ptrSize,
    fields: [{ name: 'hStdOutput', offset: 0, count: 1, type: { kind: 'handle', cleanup: 'none' } }],
  }
  const handleDesc = JSON.stringify({
    name: 'Tests.HandleHolder',
    kind: 'struct',
    outputFields: [],
    x86: handleLayout,
    x64: handleLayout,
    arm64: handleLayout,
  })
  const holder = abi.DynWin32.createNativeStruct(handleDesc)

  // Open an HKEY resource and verify mismatched cleanup is rejected for a CloseHandle field.
  const openKey = DynWin32Function.bind({
    dll: 'advapi32.dll',
    entryPoint: 'RegOpenKeyExW',
    parameters: [
      { type: 'handle', direction: 'in', resourceCleanup: 'regCloseKey' },
      { type: 'pointer', direction: 'in', nullable: true },
      { type: 'u32', direction: 'in' },
      { type: 'u32', direction: 'in' },
      { type: 'handle', direction: 'out', cleanup: 'regCloseKey' },
    ],
    returnType: 'i32',
    successRule: 'zero',
  })
  const regKey = DynWin32.toResource(
    openKey.invoke([
      DynWin32.handle(-2147483646n),
      DynWin32.wideString('SOFTWARE'),
      DynWin32.u32(0),
      DynWin32.u32(1),
    ]).outputs[0],
  )!
  try {
    t.throws(() => abi.DynWin32.setNativeStructHandle(holder, handleDesc, 'hStdOutput', regKey, 'closeHandle', true), {
      message: /cleanup does not match/,
    })
    t.notThrows(() =>
      abi.DynWin32.setNativeStructHandle(holder, handleDesc, 'hStdOutput', regKey, 'regCloseKey', true),
    )
  } finally {
    regKey.close()
  }
  t.throws(() => abi.DynWin32.setNativeStructHandle(holder, handleDesc, 'hStdOutput', regKey, 'regCloseKey', true), {
    message: /closed/i,
  })
  t.throws(() => abi.DynWin32.setNativeStructHandle(holder, handleDesc, 'hStdOutput', null, 'closeHandle', false), {
    message: /nullable/i,
  })

  // Counted buffer builder couples pointer + u32 length and rejects non-nullable null.
  const blobLayout = {
    size: ptrSize === 8 ? 16 : 8,
    alignment: ptrSize,
    fields: [
      { name: 'cbData', offset: 0, count: 1, type: { kind: 'u32' } },
      { name: 'pbData', offset: ptrSize, count: 1, type: { kind: 'pointer' } },
    ],
  }
  const blobDesc = JSON.stringify({
    name: 'Tests.CountedBlob',
    kind: 'struct',
    outputFields: [],
    x86: blobLayout,
    x64: blobLayout,
    arm64: blobLayout,
  })
  const blob = abi.DynWin32.createNativeStruct(blobDesc)
  t.notThrows(() =>
    abi.DynWin32.setNativeStructCountedBuffer(blob, blobDesc, 'pbData', 'cbData', Buffer.from('abcde'), true),
  )
  t.throws(() => abi.DynWin32.setNativeStructCountedBuffer(blob, blobDesc, 'pbData', 'cbData', null, false), {
    message: /non-nullable/,
  })
  t.notThrows(() => abi.DynWin32.setNativeStructCountedBuffer(blob, blobDesc, 'pbData', 'cbData', null, true))

  // Output aggregate overwrite clears stale JS owners on overwritten output fields
  // and blocks overwriting untaken owned native byte results until extracted.
  const outBlobLayout = {
    size: ptrSize === 8 ? 16 : 8,
    alignment: ptrSize,
    fields: [
      { name: 'cbData', offset: 0, count: 1, type: { kind: 'u32' } },
      { name: 'pbData', offset: ptrSize, count: 1, type: { kind: 'pointer', cleanup: 'localFree' } },
    ],
  }
  const outBlobDesc = JSON.stringify({
    name: 'Tests.DpapiBlob',
    kind: 'struct',
    outputFields: ['cbData', 'pbData'],
    x86: outBlobLayout,
    x64: outBlobLayout,
    arm64: outBlobLayout,
  })
  const cryptProtect = DynWin32Function.bind({
    dll: 'crypt32.dll',
    entryPoint: 'CryptProtectData',
    parameters: [
      { type: 'pointer', direction: 'in' },
      { type: 'pointer', direction: 'in', nullable: true },
      { type: 'pointer', direction: 'in', nullable: true },
      { type: 'pointer', direction: 'in', nullable: true },
      { type: 'pointer', direction: 'in', nullable: true },
      { type: 'u32', direction: 'in' },
      { type: 'pointer', direction: 'in', pointeeDescriptor: outBlobDesc },
    ],
    returnType: 'bool32',
    successRule: 'nonZero',
    callContractDescriptor: JSON.stringify({
      version: 3,
      results: [
        {
          target: { kind: 'return' },
          onSuccess: { kind: 'defined', ownership: { kind: 'value' }, delivery: 'deliver' },
          onFailure: { kind: 'defined', ownership: { kind: 'value' }, delivery: 'deliver' },
          overrides: [],
        },
        {
          target: { kind: 'aggregate-field', parameter: 6, field: 0 },
          onSuccess: { kind: 'defined', ownership: { kind: 'value' }, delivery: 'deliver' },
          onFailure: { kind: 'undefined' },
          overrides: [],
        },
        {
          target: { kind: 'aggregate-field', parameter: 6, field: 1 },
          onSuccess: { kind: 'defined', ownership: { kind: 'owned', cleanup: 'local-free' }, delivery: 'deliver' },
          onFailure: { kind: 'undefined' },
          overrides: [],
        },
      ],
      resourceEffects: [],
    }),
  })
  const plainBlob = abi.DynWin32.createNativeStruct(outBlobDesc)
  abi.DynWin32.setNativeStructCountedBuffer(plainBlob, outBlobDesc, 'pbData', 'cbData', Buffer.from('dpapi-msg'), true)
  const reusedOutBlob = abi.DynWin32.createNativeStruct(outBlobDesc)
  const staleBacking = new Uint8Array(new ArrayBuffer(8))
  abi.DynWin32.setNativeStructCountedBuffer(reusedOutBlob, outBlobDesc, 'pbData', 'cbData', staleBacking, true)
  const enc1 = cryptProtect.invoke([
    DynWin32.nativeStruct(plainBlob, outBlobDesc, false),
    DynWin32.nullPointer(),
    DynWin32.nullPointer(),
    DynWin32.nullPointer(),
    DynWin32.nullPointer(),
    DynWin32.u32(1),
    DynWin32.nativeStruct(reusedOutBlob, outBlobDesc, false),
  ])
  t.true(enc1.succeeded)
  // Detach the previously-assigned JS buffer; stale JS owner was cleared on output overwrite.
  structuredClone(staleBacking.buffer, { transfer: [staleBacking.buffer] })
  t.is(staleBacking.buffer.byteLength, 0)
  // Overwriting pbData/cbData while the LocalFree output is untaken fails closed!
  t.throws(
    () =>
      abi.DynWin32.setNativeStructCountedBuffer(
        reusedOutBlob,
        outBlobDesc,
        'pbData',
        'cbData',
        Buffer.from('overwrite'),
        true,
      ),
    { message: /untaken owned resource/ },
  )
  const cipherBytes = abi.DynWin32.takeNativeStructBytes(reusedOutBlob, outBlobDesc, 'pbData', 'cbData', 'localFree')
  t.true(Buffer.isBuffer(cipherBytes) && cipherBytes.length > 0)
  // Re-invoking with reusedOutBlob now succeeds without falsely tripping on detached staleBacking!
  const enc2 = cryptProtect.invoke([
    DynWin32.nativeStruct(plainBlob, outBlobDesc, false),
    DynWin32.nullPointer(),
    DynWin32.nullPointer(),
    DynWin32.nullPointer(),
    DynWin32.nullPointer(),
    DynWin32.u32(1),
    DynWin32.nativeStruct(reusedOutBlob, outBlobDesc, false),
  ])
  t.true(enc2.succeeded)
  const cipherBytes2 = abi.DynWin32.takeNativeStructBytes(reusedOutBlob, outBlobDesc, 'pbData', 'cbData', 'localFree')
  t.true(Buffer.isBuffer(cipherBytes2) && cipherBytes2.length > 0)
  // After extraction, writing a new counted buffer succeeds cleanly.
  const preDetachBacking = new Uint8Array(new ArrayBuffer(8))
  t.notThrows(() =>
    abi.DynWin32.setNativeStructCountedBuffer(
      reusedOutBlob,
      outBlobDesc,
      'pbData',
      'cbData',
      preDetachBacking,
      true,
    ),
  )
  // Detaching the input buffer BEFORE invoking, then calling standalone
  // prepareNativeStructCall(), must prune the stale JS owner so reuse succeeds!
  structuredClone(preDetachBacking.buffer, { transfer: [preDetachBacking.buffer] })
  t.is(preDetachBacking.buffer.byteLength, 0)
  DynWin32.prepareNativeStructCall(reusedOutBlob, outBlobDesc)
  const enc3 = cryptProtect.invoke([
    DynWin32.nativeStruct(plainBlob, outBlobDesc, false),
    DynWin32.nullPointer(),
    DynWin32.nullPointer(),
    DynWin32.nullPointer(),
    DynWin32.nullPointer(),
    DynWin32.u32(1),
    DynWin32.nativeStruct(reusedOutBlob, outBlobDesc, false),
  ])
  t.true(enc3.succeeded)
  const cipherBytes3 = abi.DynWin32.takeNativeStructBytes(reusedOutBlob, outBlobDesc, 'pbData', 'cbData', 'localFree')
  t.true(Buffer.isBuffer(cipherBytes3) && cipherBytes3.length > 0)

  // OwnedWideString output via StringFromCLSID (CoTaskMemFree) decodes and frees immediately.
  const stringFromClsid = DynWin32Function.bind({
    dll: 'ole32.dll',
    entryPoint: 'StringFromCLSID',
    parameters: [
      { type: 'pointer', direction: 'in' },
      { type: 'ownedWideString', direction: 'out', cleanup: 'coTaskMemFree' },
    ],
    returnType: 'i32',
    successRule: 'hresult',
  })
  const guidBytes = Buffer.alloc(16)
  guidBytes.writeUInt32LE(0xf38bf404, 0)
  guidBytes.writeUInt16LE(0x1d43, 4)
  guidBytes.writeUInt16LE(0x42f2, 6)
  Buffer.from('930567de0b28fc23', 'hex').copy(guidBytes, 8)
  const call = stringFromClsid.invoke([DynWin32.alignedDataPointer(guidBytes, 4, false)])
  t.true(call.succeeded)
  t.is(DynWin32.toStringValue(call.outputs[0]), '{F38BF404-1D43-42F2-9305-67DE0B28FC23}')

  // ABI-only builder primitives stay hidden from the safe /win32 entrypoint.
  for (const hidden of [
    'setNativeStructU16',
    'setNativeStructI32',
    'setNativeStructHandle',
    'setNativeStructCountedBuffer',
    'takeNativeStructBytes',
  ]) {
    t.is((safe.DynWin32 as Record<string, unknown>)[hidden], undefined)
    t.is(typeof (abi.DynWin32 as Record<string, unknown>)[hidden], 'function')
  }
})


test.serial('Win32 IOCP retires pending native work when its Node environment closes', async (t) => {
  t.timeout(20000)
  const pipe = `\\\\.\\pipe\\dynwinrt-iocp-teardown-${randomUUID()}`
  let peer: Socket | undefined
  const server = createServer((socket) => {
    peer = socket
  })
  server.listen(pipe)
  await once(server, 'listening')
  const connected = once(server, 'connection')
  const worker = new Worker(
    `
    const { parentPort, workerData } = require('node:worker_threads');
    const { DynWin32, DynWin32Function } = require(workerData.runtime);
    const result = DynWin32Function.bind(workerData.spec).invoke([
      DynWin32.wideString(workerData.pipe), DynWin32.u32(0xc0000000), DynWin32.u32(7),
      DynWin32.nullPointer(), DynWin32.u32(3), DynWin32.u32(0x40000000), DynWin32.handle(0n, true)
    ]);
    if (!result.succeeded) throw new Error('CreateFileW failed: ' + result.lastError);
    const file = DynWin32.toResource(result.returnValue);
    const operation = DynWin32.beginReadFile(file, Buffer.alloc(16));
    operation.start(() => {});
    parentPort.postMessage({ active: file.active });
  `,
    { eval: true, workerData: { runtime: join(process.cwd(), 'dist', 'win32-unsafe.js'), spec: fileSpec, pipe } },
  )
  let timeout: ReturnType<typeof setTimeout> | undefined
  try {
    const [message] = await once(worker, 'message')
    await connected
    t.true(message.active)
    const closed = once(peer!, 'close')
    await worker.terminate()
    await Promise.race([
      closed,
      new Promise<never>((_, reject) => {
        timeout = setTimeout(() => reject(new Error('IOCP teardown did not release the native pipe')), 10000)
      }),
    ])
    t.pass()
  } finally {
    clearTimeout(timeout)
    await worker.terminate()
    peer?.destroy()
    await new Promise<void>((resolve, reject) => server.close((error) => (error ? reject(error) : resolve())))
  }
})

test.serial('Win32 IOCP retires prepared and queued deliveries on the Node owner thread', async (t) => {
  t.timeout(30000)
  for (const phase of ['prepared', 'queued']) {
    const pipe = `\\\\.\\pipe\\dynwinrt-iocp-${phase}-${randomUUID()}`
    let peer: Socket | undefined
    const server = createServer((socket) => {
      peer = socket
    })
    server.listen(pipe)
    await once(server, 'listening')
    const connected = once(server, 'connection')
    const worker = new Worker(
      `
      const { parentPort, workerData } = require('node:worker_threads');
      const { DynWin32, DynWin32Function } = require(workerData.runtime);
      const result = DynWin32Function.bind(workerData.spec).invoke([
        DynWin32.wideString(workerData.pipe), DynWin32.u32(0xc0000000), DynWin32.u32(7),
        DynWin32.nullPointer(), DynWin32.u32(3), DynWin32.u32(0x40000000), DynWin32.handle(0n, true)
      ]);
      if (!result.succeeded) throw new Error('CreateFileW failed: ' + result.lastError);
      const file = DynWin32.toResource(result.returnValue);
      parentPort.postMessage('opened');
      parentPort.once('message', () => {
        const buffer = Buffer.alloc(4);
        const operation = DynWin32.beginReadFile(file, buffer);
        let delivered = false;
        if (workerData.phase === 'queued') operation.start(() => { delivered = true; });
        const wait = new Int32Array(new SharedArrayBuffer(4));
        const deadline = Date.now() + 5000;
        while (file.active) {
          if (Date.now() > deadline) throw new Error('native completion did not become terminal');
          Atomics.wait(wait, 0, 0, 1);
        }
        parentPort.postMessage({
          busy: file.busy, active: file.active, delivered, unchanged: buffer.every(byte => byte === 0)
        });
        Atomics.wait(wait, 0, 0);
      });
    `,
      {
        eval: true,
        workerData: { runtime: join(process.cwd(), 'dist', 'win32-unsafe.js'), spec: fileSpec, pipe, phase },
      },
    )
    let timeout: ReturnType<typeof setTimeout> | undefined
    try {
      t.deepEqual(await once(worker, 'message'), ['opened'])
      await connected
      if (phase === 'queued') {
        await new Promise<void>((resolve, reject) =>
          peer!.write('hold', (error) => (error ? reject(error) : resolve())),
        )
      }
      const settled = once(worker, 'message')
      worker.postMessage('start')
      const [state] = await settled
      t.deepEqual(state, { busy: true, active: false, delivered: false, unchanged: true })
      const closed = once(peer!, 'close')
      await worker.terminate()
      await Promise.race([
        closed,
        new Promise<never>((_, reject) => {
          timeout = setTimeout(() => reject(new Error(`${phase} IOCP teardown retained the native pipe`)), 10000)
        }),
      ])
      t.pass()
    } finally {
      clearTimeout(timeout)
      await worker.terminate()
      peer?.destroy()
      await new Promise<void>((resolve, reject) => server.close((error) => (error ? reject(error) : resolve())))
    }
  }
})

test.serial('Win32 IOCP owns buffers through completion, cancellation, EOF and capacity checks', async (t) => {
  t.timeout(20000)
  const path = join(process.cwd(), '__test__', `win32-iocp-${randomUUID()}.bin`)
  writeFileSync(path, Buffer.from('native-iocp'))
  t.teardown(() => unlinkSync(path))
  const file = openFile(path)
  try {
    const output = Buffer.alloc(11)
    const read = DynWin32.beginReadFile(file, output, 0n)
    t.true(file.busy)
    t.throws(() => file.close(), { message: /asynchronous I\/O/ })
    const close = DynWin32Function.bind({
      dll: 'kernel32.dll',
      entryPoint: 'CloseHandle',
      parameters: [{ type: 'handle', direction: 'in', consumesResource: true, resourceCleanup: 'closeHandle' }],
      returnType: 'bool32',
      successRule: 'nonzero',
    })

    t.throws(() => close.invoke([DynWin32.resource(file, 'closeHandle')]), { message: /asynchronous I\/O/ })
    t.is(await start(read), 11)
    t.is(output.toString(), 'native-iocp')
    t.false(file.busy)
    read.cancel()
    t.throws(() => read.start(() => {}), { message: /already started/ })
    const short = Buffer.alloc(20, 0xa5)
    t.is(await start(DynWin32.beginReadFile(file, short, 7n)), 4)
    t.is(short.subarray(0, 4).toString(), 'iocp')
    t.true(short.subarray(4).every((byte) => byte === 0xa5))
    for (const offset of [-1n, 1n << 64n]) {
      t.throws(() => DynWin32.beginReadFile(file, Buffer.alloc(1), offset), { message: /unsigned 64-bit/ })
      t.throws(() => DynWin32.beginWriteFile(file, Buffer.alloc(1), offset), { message: /unsigned 64-bit/ })
      t.false(file.busy)
    }
    t.is(await start(DynWin32.beginReadFile(file, Buffer.alloc(4), 100n)), 0)
    t.is(await start(DynWin32.beginWriteFile(file, Buffer.from('IOCP'), 0n)), 4)
    const written = Buffer.alloc(4)
    t.is(await start(DynWin32.beginReadFile(file, written, 0n)), 4)
    t.is(written.toString(), 'IOCP')
    const cancelled = DynWin32.beginReadFile(file, Buffer.alloc(1))
    cancelled.cancel()
    await t.throwsAsync(start(cancelled), { message: /aborted/ })
    t.false(file.busy)
    const detachedBacking = new ArrayBuffer(4)
    const detachedBefore = Buffer.from(detachedBacking)
    structuredClone(detachedBacking, { transfer: [detachedBacking] })
    t.throws(() => DynWin32.beginReadFile(file, detachedBefore), { message: /detached/ })
    t.false(file.busy)
    const backing = new ArrayBuffer(16)
    const detached = DynWin32.beginReadFile(file, Buffer.from(backing), 0n)
    structuredClone(backing, { transfer: [backing] })
    await t.throwsAsync(start(detached), { message: /detached|changed/ })
    t.false(file.busy)
    t.throws(() => DynWin32.beginReadFile(file, Buffer.from(new SharedArrayBuffer(4))), {
      message: /SharedArrayBuffer/,
    })
    const pending = Array.from({ length: 1024 }, () => DynWin32.beginReadFile(file, Buffer.alloc(0)))
    try {
      t.throws(() => DynWin32.beginReadFile(file, Buffer.alloc(0)), { message: /operation limit/ })
    } finally {
      for (const operation of pending) {
        operation.cancel()
        t.throws(() => operation.start(() => {}), { message: /aborted/ })
      }
    }
    t.false(file.busy)
    const resumed = Buffer.alloc(1)
    t.is(await start(DynWin32.beginReadFile(file, resumed, 0n)), 1)
    t.is(resumed[0], 'I'.charCodeAt(0))
    file.close()
    t.true(file.closed)
  } finally {
    file.close()
  }
})

test.serial('Win32 IOCP cancel() immediately releases pre-start leases and capacity without start() or GC', async (t) => {
  t.timeout(20000)
  const path = join(process.cwd(), '__test__', `win32-iocp-cancel-prestart-${randomUUID()}.bin`)
  writeFileSync(path, Buffer.from('prestart'))
  t.teardown(() => unlinkSync(path))

  // Pre-start cancel() on beginReadFile immediately clears file.busy and permits file.close().
  const readFile = openFile(path)
  try {
    const op = DynWin32.beginReadFile(readFile, Buffer.alloc(8), 0n)
    t.true(readFile.busy)
    op.cancel()
    t.false(readFile.busy)
    // Repeated cancel is idempotent.
    op.cancel()
    readFile.close()
    t.true(readFile.closed)
    t.throws(() => op.start(() => {}), { message: /aborted/ })
    t.throws(() => op.start(() => {}), { message: /aborted/ })
  } finally {
    readFile.close()
  }

  // Pre-start cancel() on beginWriteFile immediately clears file.busy and permits file.close().
  const writeFile = openFile(path)
  try {
    const op = DynWin32.beginWriteFile(writeFile, Buffer.from('abcd'), 0n)
    t.true(writeFile.busy)
    op.cancel()
    t.false(writeFile.busy)
    writeFile.close()
    t.true(writeFile.closed)
    t.throws(() => op.start(() => {}), { message: /aborted/ })
  } finally {
    writeFile.close()
  }

  // Cancelling 1024 unstarted operations without calling start() or GC immediately releases all capacity permits.
  const capFile = openFile(path)
  try {
    const pending = Array.from({ length: 1024 }, () => DynWin32.beginReadFile(capFile, Buffer.alloc(0)))
    t.true(capFile.busy)
    t.throws(() => DynWin32.beginReadFile(capFile, Buffer.alloc(0)), { message: /operation limit/ })
    for (const operation of pending) {
      operation.cancel()
    }
    t.false(capFile.busy)
    const fresh = Buffer.alloc(8)
    t.is(await start(DynWin32.beginReadFile(capFile, fresh, 0n)), 8)
    t.is(fresh.toString(), 'prestart')
    t.throws(() => pending[0].start(() => {}), { message: /aborted/ })
    capFile.close()
    t.true(capFile.closed)
  } finally {
    capFile.close()
  }
})

test.serial('Win32 IOCP pipe and directory preparation validates inputs and releases leases on cancel', (t) => {
  const event = createEvent()
  try {
    const buffer = Buffer.alloc(128)
    for (const filter of [-1, 2 ** 32, 1.5, NaN, Infinity]) {
      t.throws(() => DynWin32.beginReadDirectoryChanges(event, buffer, false, filter), { message: /notifyFilter/ })
    }
    t.throws(() => DynWin32.beginReadDirectoryChanges(event, Buffer.alloc(0), true, 1), { message: /non-empty/ })
    t.false(event.busy)
    const connect = DynWin32.beginConnectNamedPipe(event)
    t.true(event.busy)
    connect.cancel()
    t.false(event.busy)
    const changes = DynWin32.beginReadDirectoryChanges(event, buffer, true, 0xffffffff)
    t.true(event.busy)
    changes.cancel()
    t.false(event.busy)
  } finally {
    event.close()
  }
})

test.serial('Win32 IOCP submission errors release reservations and leave resources usable', async (t) => {
  t.timeout(20000)
  const event = createEvent()
  try {
    const invalidFile = DynWin32.beginReadFile(event, Buffer.alloc(1))
    t.true(event.busy)
    await t.throwsAsync(start(invalidFile), { message: /associate.*IOCP/ })
    t.false(event.busy)
    t.false(event.active)
    t.false(event.closed)
    t.throws(() => invalidFile.start(() => {}), { message: /already started/ })
  } finally {
    event.close()
  }
  const path = join(process.cwd(), '__test__', `win32-readonly-${randomUUID()}.bin`)
  writeFileSync(path, Buffer.from('read-only'))
  let file: DynWin32Resource | undefined
  try {
    file = openFile(path, 0x80000000)
    await t.throwsAsync(start(DynWin32.beginWriteFile(file, Buffer.from('bad'))), {
      message: /WriteFile failed|Win32 error/,
    })
    t.false(file.busy)
    t.false(file.active)
    t.false(file.closed)
    const output = Buffer.alloc(9)
    const operation = DynWin32.beginReadFile(file, output)
    t.throws(() => operation.start(null as never))
    t.false(file.busy)
    t.false(file.active)
    t.throws(() => operation.start(() => {}), { message: /already started/ })
    t.is(await start(DynWin32.beginReadFile(file, output)), 9)
    t.is(output.toString(), 'read-only')
    t.false(file.busy)
  } finally {
    file?.close()
    unlinkSync(path)
  }
})

test('Win32 primitive calls preserve wide results, signed inputs and borrowed handle bits', (t) => {
  const kernel = (entryPoint: string, returnType: string, parameters: string[] = []) =>
    DynWin32Function.bind({
      dll: 'kernel32.dll',
      entryPoint,
      returnType,
      parameters: parameters.map((type) => ({ type, direction: 'in' })),
    })
  const ticks = kernel('GetTickCount64', 'u64')
  const before = DynWin32.toBigint(ticks.invoke([]).returnValue!)
  const now = ticks.invokeScalar([])
  t.true(typeof now === 'bigint' && now >= before)
  const bits = process.arch === 'ia32' ? 32 : 64
  t.is(kernel('GetCurrentProcess', 'handle').invokeScalar([]), BigInt.asUintN(bits, -1n))
  t.is(kernel('GetCurrentThread', 'handle').invokeScalar([]), BigInt.asUintN(bits, -2n))
  const abs = DynWin32Function.bind({
    dll: 'ucrtbase.dll',
    entryPoint: '_abs64',
    callingConvention: 'cdecl',
    parameters: [{ type: 'i64', direction: 'in' }],
    returnType: 'i64',
  })
  t.is(abs.invokeScalar([-0x7fffffffffffffffn]), 0x7fffffffffffffffn)
  t.throws(() => abs.invokeScalar([1n << 63n]), { message: /signed 64-bit/ })
  t.throws(() => abs.invokeScalar([42]))
  const swap = DynWin32Function.bind({
    dll: 'ucrtbase.dll',
    entryPoint: '_byteswap_uint64',
    callingConvention: 'cdecl',
    parameters: [{ type: 'u64', direction: 'in' }],
    returnType: 'u64',
  })
  t.is(swap.invokeScalar([0xffffffffffffffffn]), 0xffffffffffffffffn)
  t.throws(() => swap.invokeScalar([-1n]), { message: /unsigned 64-bit/ })
  const feature = kernel('IsProcessorFeaturePresent', 'bool32', ['u32'])
  t.is(feature.invokeScalar([10]), feature.invokeBool32([DynWin32.u32(10)]))
  for (const invalid of [-1, 0x100000000, 0.5, NaN, Infinity, true, 10n]) {
    t.throws(() => feature.invokeScalar([invalid]))
  }
  const metrics = DynWin32Function.bind({
    dll: 'user32.dll',
    entryPoint: 'GetSystemMetricsForDpi',
    parameters: [{ type: 'i32', direction: 'in' }, { type: 'u32', direction: 'in' }],
    returnType: 'i32',
  })
  t.is(metrics.invokeScalar([2, 96]), metrics.invokeI32([DynWin32.i32(2), DynWin32.u32(96)]))
  t.throws(() => metrics.invokeScalar([0x80000000, 96]), { message: /exact integer range/ })
  t.throws(() => metrics.invokeScalar([2, -1]), { message: /exact integer range/ })
  t.throws(() => metrics.invokeScalar([2]))
  t.throws(() => ticks.invokeScalar([0]))
  t.throws(() => kernel('GetProcessId', 'u32', ['handle']).invokeScalar([0n]), { message: /scalar input/ })
  const menu = DynWin32Function.bind({
    dll: 'user32.dll',
    entryPoint: 'CreatePopupMenu',
    parameters: [],
    returnType: 'handle',
    returnCleanup: 'destroyMenu',
    successRule: 'nonNull',
  })
  t.throws(() => menu.invokeScalar([]), { message: /guarantees direct scalar return delivery/ })
  t.throws(() => DynWin32Function.prototype.invokeScalar.call(DynWin32.i32(1), []), { message: /native DynWin32Function/ })
  const typecheck = () => {
    const result: number | bigint | boolean | void = metrics.invokeScalar([2, 96])
    // @ts-expect-error raw scalar calls do not accept boxed values
    feature.invokeScalar([DynWin32.u32(10)])
    return result
  }
  t.is(typeof typecheck, 'function')
})

test('Win32 direct scalar fast paths bypass call-result allocation while enforcing contracts and leases', (t) => {
  const getPid = DynWin32Function.bind({
    dll: 'kernel32.dll',
    entryPoint: 'GetCurrentProcessId',
    parameters: [],
    returnType: 'u32',
  })
  const mulDiv = DynWin32Function.bind({
    dll: 'kernel32.dll',
    entryPoint: 'MulDiv',
    parameters: Array.from({ length: 3 }, () => ({ type: 'i32', direction: 'in' })),
    returnType: 'i32',
  })
  const isWindow = DynWin32Function.bind({
    dll: 'user32.dll',
    entryPoint: 'IsWindow',
    parameters: [{ type: 'handle', direction: 'in', nullable: true }],
    returnType: 'bool32',
  })
  const setLastError = DynWin32Function.bind({
    dll: 'kernel32.dll',
    entryPoint: 'SetLastError',
    parameters: [{ type: 'u32', direction: 'in' }],
    returnType: 'void',
  })

  t.is(getPid.invokeU32([]), process.pid)
  t.is(mulDiv.invokeI32([DynWin32.i32(6), DynWin32.i32(7), DynWin32.i32(3)]), 14)
  t.is(isWindow.invokeBool32([DynWin32.handle(0n, true)]), false)
  t.is(setLastError.invokeVoid([DynWin32.u32(0)]), undefined)
  t.is(setLastError.invokeScalar([0]), undefined)
  // @ts-expect-error no third argument, even for a three-input plan
  t.throws(() => mulDiv.invokeScalar([1, 2, 3]), { message: /at most two/ })

  // Resource consumption and lease safety remain enforced on direct scalar invokes.
  const key = openKey()
  try {
    const closePlan = consumeKey()
    t.is(closePlan.invokeI32([DynWin32.resource(key, 'regCloseKey')]), 0)
    t.true(key.closed)
    t.throws(() => closePlan.invokeI32([DynWin32.resource(key, 'regCloseKey')]), { message: /closed/ })
  } finally {
    key.close()
  }

  // v3 call-contract result-delivery admission fails closed BEFORE native dispatch
  // (preventing consuming calls from committing side effects when return delivery is not guaranteed).
  const v3Key = openKey()
  try {
    const deliveredPolicy = { kind: 'defined', ownership: { kind: 'value' }, delivery: 'deliver' }
    const discardedPolicy = { kind: 'defined', ownership: { kind: 'value' }, delivery: 'discard' }
    const undefinedPolicy = { kind: 'undefined' }
    const makeCloseWithContract = (contract: Record<string, unknown>) =>
      DynWin32Function.bind({
        dll: 'advapi32.dll',
        entryPoint: 'RegCloseKey',
        parameters: [
          {
            type: 'handle',
            direction: 'in',
            consumesResource: true,
            resourceCleanup: 'regCloseKey',
          },
        ],
        returnType: 'i32',
        successRule: 'zero',
        callContractDescriptor: JSON.stringify(contract),
      })

    for (const nonGuaranteed of [
      {
        version: 3,
        results: [{ target: { kind: 'return' }, onSuccess: undefinedPolicy, onFailure: deliveredPolicy }],
      },
      {
        version: 3,
        results: [{ target: { kind: 'return' }, onSuccess: deliveredPolicy, onFailure: undefinedPolicy }],
      },
      {
        version: 3,
        results: [{ target: { kind: 'return' }, onSuccess: discardedPolicy, onFailure: deliveredPolicy }],
      },
      {
        version: 3,
        results: [
          {
            target: { kind: 'return' },
            onSuccess: deliveredPolicy,
            onFailure: deliveredPolicy,
            overrides: [{ when: { succeeded: false }, policy: undefinedPolicy }],
          },
        ],
      },
    ]) {
      const blocked = makeCloseWithContract(nonGuaranteed)
      t.throws(() => blocked.invokeI32([DynWin32.resource(v3Key, 'regCloseKey')]), {
        message: /guarantees direct scalar return delivery/,
      })
      // Native RegCloseKey must NOT have executed and the handle must remain open.
      t.false(v3Key.closed)
    }

    const guaranteed = makeCloseWithContract({
      version: 3,
      results: [{ target: { kind: 'return' }, onSuccess: deliveredPolicy, onFailure: deliveredPolicy }],
    })
    t.is(guaranteed.invokeI32([DynWin32.resource(v3Key, 'regCloseKey')]), 0)
    t.true(v3Key.closed)
  } finally {
    v3Key.close()
  }

  // Fail-closed pre-dispatch validation for return-type mismatch, non-zero outputs, and captureLastError.
  t.throws(() => getPid.invokeI32([]), { message: /i32 return type/ })
  t.throws(() => getPid.invokeBool32([]), { message: /bool32 return type/ })
  t.throws(() => getPid.invokeVoid([]), { message: /void return type/ })
  t.throws(() => mulDiv.invokeU32([DynWin32.i32(1), DynWin32.i32(2), DynWin32.i32(1)]), { message: /u32 return type/ })
  t.throws(() => setLastError.invokeU32([DynWin32.u32(0)]), { message: /u32 return type/ })

  const withOutput = DynWin32Function.bind({
    dll: 'advapi32.dll',
    entryPoint: 'RegOpenKeyExW',
    parameters: [
      { type: 'handle', direction: 'in' },
      { type: 'pointer', direction: 'in' },
      { type: 'u32', direction: 'in' },
      { type: 'u32', direction: 'in' },
      { type: 'handle', direction: 'out', cleanup: 'regCloseKey' },
    ],
    returnType: 'i32',
    successRule: 'zero',
  })
  t.throws(() => withOutput.invokeI32([]), { message: /zero-output/ })
  t.throws(() => withOutput.invokeScalar([]), { message: /zero-output/ })

  const withLastError = DynWin32Function.bind({
    dll: 'kernel32.dll',
    entryPoint: 'CloseHandle',
    parameters: [{ type: 'handle', direction: 'in', nullable: true }],
    returnType: 'bool32',
    successRule: 'nonzero',
    captureLastError: true,
  })
  t.throws(() => withLastError.invokeBool32([DynWin32.handle(0n, true)]), { message: /captureLastError/ })
  t.throws(() => withLastError.invokeScalar([0n]), { message: /captureLastError/ })

  // Carrier branding and user-thrown argument errors are preserved.
  t.throws(() => DynWin32Function.prototype.invokeU32.call(DynWin32.i32(1), []), {
    message: /native DynWin32Function/,
  })
  const sentinel = { tag: 'direct-scalar-sentinel' }
  const throwingArgs = [DynWin32.i32(1)]
  Object.defineProperty(throwingArgs, 0, {
    get() {
      throw sentinel
    },
  })
  let caught: unknown
  try {
    mulDiv.invokeI32(throwingArgs)
  } catch (error) {
    caught = error
  }
  t.is(caught, sentinel)

  // Strict declaration checks (positive and @ts-expect-error negative).
  const typecheck = () => {
    const pid: number = getPid.invokeU32([])
    const prod: number = mulDiv.invokeI32([DynWin32.i32(2), DynWin32.i32(3), DynWin32.i32(1)])
    const valid: boolean = isWindow.invokeBool32([DynWin32.handle(0n, true)])
    const nothing: void = setLastError.invokeVoid([DynWin32.u32(0)])
    // @ts-expect-error invokeBool32 returns boolean, not number
    const badBool: number = isWindow.invokeBool32([DynWin32.handle(0n, true)])
    // @ts-expect-error invokeVoid returns void, not number
    const badVoid: number = setLastError.invokeVoid([DynWin32.u32(0)])
    // @ts-expect-error invokeU32 expects DynWin32Value[], not number[]
    getPid.invokeU32([1])
    // @ts-expect-error invokeI32 expects DynWin32Value[], not missing argument
    mulDiv.invokeI32()
    return [pid, prod, valid, nothing, badBool, badVoid]
  }
  t.is(typeof typecheck, 'function')
})

test('Win32 cached aggregate descriptors reject unknown fields and Win64 irregular by-value sizes', (t) => {
  const base = JSON.parse(pointDescriptor())
  for (const mutate of [
    (d: any) => {
      d.unknownKey = true
    },
    (d: any) => {
      d.packed = true
    },
    (d: any) => {
      d.x64.pack = 1
    },
    (d: any) => {
      d.x64.fields[0].bitWidth = 8
    },
    (d: any) => {
      d.x64.fields[0].type.extra = 1
    },
  ]) {
    const invalid = structuredClone(base)
    mutate(invalid)
    t.throws(() => DynWin32.createNativeStruct(JSON.stringify(invalid)), { message: /unknown|unsupported ABI marker/i })
  }

  if (process.arch === 'x64') {
    for (const size of [3, 5, 6, 7]) {
      const layout = {
        size,
        alignment: 1,
        fields: [{ name: 'bytes', offset: 0, count: size, type: { kind: 'u8' } }],
      }
      const descriptor = JSON.stringify({
        name: `Tests.Irregular${size}`,
        kind: 'struct',
        x86: layout,
        x64: layout,
        arm64: layout,
      })
      const instance = DynWin32.createNativeStruct(descriptor)
      t.is(instance.length, size)
      t.throws(() => DynWin32.nativeStructValue(instance, descriptor), { message: /Win64/ })
      t.throws(
        () =>
          DynWin32Function.bind({
            dll: 'kernel32.dll',
            entryPoint: 'GetTickCount',
            parameters: [{ type: 'pointer', direction: 'in', aggregateDescriptor: descriptor }],
            returnType: 'u32',
          }),
        { message: /Win64/ },
      )
    }
  }

  // Repeated struct creation and field reads/writes reuse the cached descriptor cleanly.
  const layout = {
    size: 8,
    alignment: 4,
    fields: [
      { name: 'a', offset: 0, count: 1, type: { kind: 'u32' } },
      { name: 'b', offset: 4, count: 1, type: { kind: 'i32' } },
    ],
  }
  const cachedDesc = JSON.stringify({
    name: 'Tests.CachedFields',
    kind: 'struct',
    x86: layout,
    x64: layout,
    arm64: layout,
  })
  for (let index = 0; index < 8; index++) {
    const s = DynWin32.createNativeStruct(cachedDesc)
    DynWin32.setNativeStructU32(s, cachedDesc, 'a', 100 + index)
    DynWin32.setNativeStructBool32(s, cachedDesc, 'b', index % 2 === 0)
    DynWin32.markNativeStructCallResult(s, cachedDesc, true)
    t.is(DynWin32.getNativeStructU32(s, cachedDesc, 'a'), 100 + index)
    t.is(s.bytes.readInt32LE(4), index % 2 === 0 ? 1 : 0)
  }
})

test('Win32 resources and subsystem contexts support dispose(), [Symbol.dispose](), and using', (t) => {
  t.is(typeof DynWin32Resource.prototype.dispose, 'function')
  t.is(typeof DynWin32SubsystemContext.prototype.dispose, 'function')
  if (typeof Symbol.dispose === 'symbol') {
    t.is(DynWin32Resource.prototype[Symbol.dispose], DynWin32Resource.prototype.dispose)
    t.is(DynWin32SubsystemContext.prototype[Symbol.dispose], DynWin32SubsystemContext.prototype.dispose)
  }

  // DynWin32Resource: explicit dispose() is idempotent and releases the native owner.
  const directKey = openKey()
  t.false(directKey.closed)
  directKey.dispose()
  t.true(directKey.closed)
  t.notThrows(() => directKey.dispose())
  t.notThrows(() => directKey.close())

  // DynWin32Resource: deterministic `using` disposal on normal exit and exception unwind.
  let scopedKey: DynWin32Resource
  {
    using key = openKey()
    scopedKey = key
    t.false(key.closed)
  }
  t.true(scopedKey.closed)

  let unwoundEvent: DynWin32Resource | undefined
  t.throws(
    () => {
      using event = createEvent()
      unwoundEvent = event
      t.false(event.closed)
      throw new Error('unwind-resource')
    },
    { message: 'unwind-resource' },
  )
  t.true(unwoundEvent!.closed)

  // DynWin32SubsystemContext: explicit dispose(), idempotency, and `using` (normal + unwind).
  const directWinsock = safe.DynWin32.initializeWinsock()
  t.false(directWinsock.closed)
  directWinsock.dispose()
  t.true(directWinsock.closed)
  t.notThrows(() => directWinsock.dispose())
  t.notThrows(() => directWinsock.close())
  t.throws(() => safe.DynWin32.requireSubsystem(directWinsock, 'winsock'), { message: /closed/ })

  let scopedGdiPlus: DynWin32SubsystemContext
  {
    using gdiplus = safe.DynWin32.initializeGdiPlus()
    scopedGdiPlus = gdiplus
    t.false(gdiplus.closed)
    t.notThrows(() => safe.DynWin32.requireSubsystem(gdiplus, 'gdiplus'))
  }
  t.true(scopedGdiPlus.closed)
  t.throws(() => safe.DynWin32.requireSubsystem(scopedGdiPlus, 'gdiplus'), { message: /closed/ })

  let unwoundWinsock: DynWin32SubsystemContext | undefined
  t.throws(
    () => {
      using winsock = safe.DynWin32.initializeWinsock()
      unwoundWinsock = winsock
      t.false(winsock.closed)
      throw new Error('unwind-subsystem')
    },
    { message: 'unwind-subsystem' },
  )
  t.true(unwoundWinsock!.closed)

  // Forged receivers are rejected by dispose() and [Symbol.dispose]() even if they supply a fake close().
  for (const forged of [
    {},
    { close() {} },
    Object.create(DynWin32Resource.prototype),
    Object.create(DynWin32SubsystemContext.prototype),
  ]) {
    t.throws(() => DynWin32Resource.prototype.dispose.call(forged), { message: /native DynWin32Resource/ })
    t.throws(() => DynWin32SubsystemContext.prototype.dispose.call(forged), {
      message: /native DynWin32SubsystemContext/,
    })
    if (typeof Symbol.dispose === 'symbol') {
      t.throws(() => DynWin32Resource.prototype[Symbol.dispose].call(forged), { message: /native DynWin32Resource/ })
      t.throws(() => DynWin32SubsystemContext.prototype[Symbol.dispose].call(forged), {
        message: /native DynWin32SubsystemContext/,
      })
    }
  }
})

test.serial('Win32 dispose() and using surface fallible close() errors and keep the resource retryable', async (t) => {
  const path = join(process.cwd(), '__test__', `win32-dispose-retry-${randomUUID()}.bin`)
  writeFileSync(path, Buffer.from('retry-dispose'))
  t.teardown(() => unlinkSync(path))

  const file = openFile(path)
  let operation: DynWin32OverlappedOperation | undefined
  try {
    operation = DynWin32.beginReadFile(file, Buffer.alloc(13), 0n)
    t.true(file.busy)

    // Direct dispose() must surface the close() error and leave the resource open and retryable.
    t.throws(() => file.dispose(), { message: /asynchronous I\/O/ })
    t.false(file.closed)
    if (typeof Symbol.dispose === 'symbol') {
      t.throws(() => file[Symbol.dispose](), { message: /asynchronous I\/O/ })
      t.false(file.closed)
    }

    // `using` exit must also surface the close() error without swallowing it.
    t.throws(
      () => {
        using busyFile = file
        t.false(busyFile.closed)
      },
      { message: /asynchronous I\/O/ },
    )
    t.false(file.closed)

    // Once the pending lease is retired, retrying dispose() / using succeeds cleanly.
    operation.cancel()
    await t.throwsAsync(start(operation), { message: /aborted/ })
    operation = undefined
    t.false(file.busy)
    {
      using retryableFile = file
      t.false(retryableFile.closed)
    }
    t.true(file.closed)
    t.notThrows(() => file.dispose())
    t.notThrows(() => file.close())
  } finally {
    if (operation) {
      operation.cancel()
      await start(operation).catch(() => {})
    }
    file.close()
  }
})
