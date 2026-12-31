// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import test from 'ava'
import { spawnSync } from 'node:child_process'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'

import {
  DynComAudioFormat,
  DynComClsCtx,
  DynComDispatch,
  DynComDispatchInvokeResult,
  DynComDispatchParams,
  DynComError,
  DynComFormatEtc,
  DynComPropVariant,
  DynComSafeArray,
  DynComSink,
  DynComStgMedium,
  DynComVariant,
  WinGuid,
  getErrorInfo,
  initializeCom,
} from '../dist/com.js'
import { DynCom, DynComMethodSig } from '../dist/com-abi.js'
import { inspectError } from '../dist/winrt.js'
import {
  DynComRawCleanup,
  DynComRawMemory,
  DynComRawOwnedComPointer,
  DynComRawPointer,
  DynComRawStructLayout,
  DynComRawUnionLayout,
  DynComUnsafe,
} from '../dist/com-unsafe.js'

const REGDB_E_CLASSNOTREG = 0x80040154 | 0
const E_NOINTERFACE = 0x80004002 | 0
const E_ACCESSDENIED = 0x80070005 | 0
const E_FAIL = 0x80004005 | 0
const CLSID_SHELL_LINK = '00021401-0000-0000-c000-000000000046'
const IID_IUNKNOWN = WinGuid.parse('00000000-0000-0000-c000-000000000046')
const IID_ISHELL_LINK_W = WinGuid.parse('000214f9-0000-0000-c000-000000000046')
const IID_BOGUS = WinGuid.parse('bbbbbbbb-cccc-dddd-eeee-ffffffffffff')

test.serial('dynamic dispatch borrows inputs and releases temporary variants even on failure', t => {
  const raw = DynComUnsafe.coCreateInstance(
    '88d96a05-f192-11d4-a65f-0040963251e5', WinGuid.parse('00020400-0000-0000-c000-000000000046'),
  )
  const released: number[] = []
  const release = DynComVariant.prototype.release
  try {
    using doc = new DynComDispatch(raw)
    using missing = DynComVariant.missing()
    DynComVariant.prototype.release = function () {
      released.push(this.vt)
      release.call(this)
    }
    using loaded = doc.call('loadXML', '<root/>')
    t.true(loaded?.toBool())
    t.deepEqual(released.splice(0), [8])
    const error = t.throws<Error & { hresult: number; excepInfo: { description: string } }>(
      () => doc.call('createElement', '123 invalid xml tag'),
    )
    t.true(error.hresult < 0)
    t.truthy(error.excepInfo.description)
    t.deepEqual(released.splice(0), [8])
    using array = DynComSafeArray.i32([1])
    const mismatch = t.throws<Error & { hresult: number; argErr: number }>(() => doc.put('async', array))
    t.is(mismatch.hresult, 0x80020005 | 0) // DISP_E_TYPEMISMATCH
    t.is(mismatch.argErr, 0)
    t.deepEqual(released.splice(0), [0x2003])
    // @ts-expect-error Host arrays must be rejected even after earlier arguments were boxed.
    t.throws(() => doc.call('loadXML', 'extra', missing, null, undefined, 1, 2.5, raw, array, []), { instanceOf: TypeError })
    t.deepEqual(array.toNumbers(), [1])
    t.is(missing.toError(), -2147352572)
    t.deepEqual(released, [0x2003, 13, 5, 3, 0, 0, 8])
    doc.close()
    t.throws(() => doc.get('xml'))
  } finally {
    DynComVariant.prototype.release = release
    raw.release()
  }
})

test.serial('dispatch cleanup preserves Invoke errors and releases unpublished results', t => {
  const iid = WinGuid.parse('00020400-0000-0000-c000-000000000046')
  const activate = (clsid: string) => {
    const raw = DynCom.coCreateInstance(clsid, iid)
    try {
      return new DynComDispatch(raw)
    } finally {
      raw.release()
    }
  }
  using doc = activate('88d96a05-f192-11d4-a65f-0040963251e5')
  using dict = activate('ee09b103-97e0-11cf-978f-00a02463e06f')
  dict.putRef('Item', doc, 'key')

  const failure = new Error('injected release failure')
  const released: DynComVariant[] = []
  const release = DynComVariant.prototype.release
  try {
    DynComVariant.prototype.release = function () {
      released.push(this)
      release.call(this)
      throw failure
    }
    const primary = t.throws<Error & { hresult: number; excepInfo: { description: string }; cleanupErrors: Error[] }>(
      () => doc.call('createElement', '123 invalid xml tag'),
    )
    t.is(primary.hresult, 0x80020009 | 0)
    t.truthy(primary.excepInfo.description)
    t.deepEqual(primary.cleanupErrors, [failure])
    released.length = 0
    const cleanup = t.throws<AggregateError>(() => dict.get('Item', 'key'), { instanceOf: AggregateError })
    t.deepEqual(cleanup.errors, [failure, failure])
    t.is(released.length, 2)
    t.throws(() => released[1].toInterface(), { message: /released/i })
  } finally {
    DynComVariant.prototype.release = release
  }
})

const POD_DESCRIPTOR = JSON.stringify({
  name: 'Test.HardeningPod',
  x86: {
    size: 8,
    alignment: 4,
    fields: [
      { name: 'a', offset: 0, count: 1, type: { kind: 'u32' } },
      { name: 'b', offset: 4, count: 1, type: { kind: 'u32' } },
    ],
  },
  x64: {
    size: 8,
    alignment: 4,
    fields: [
      { name: 'a', offset: 0, count: 1, type: { kind: 'u32' } },
      { name: 'b', offset: 4, count: 1, type: { kind: 'u32' } },
    ],
  },
  arm64: {
    size: 8,
    alignment: 4,
    fields: [
      { name: 'a', offset: 0, count: 1, type: { kind: 'u32' } },
      { name: 'b', offset: 4, count: 1, type: { kind: 'u32' } },
    ],
  },
})

const UNION_DESCRIPTOR = JSON.stringify({
  name: 'Test.HardeningUnion',
  x86: {
    size: 8,
    alignment: 8,
    fields: [
      { name: 'u64Val', count: 1, type: { kind: 'u64' } },
      { name: 'u32Val', count: 1, type: { kind: 'u32' } },
    ],
  },
  x64: {
    size: 8,
    alignment: 8,
    fields: [
      { name: 'u64Val', count: 1, type: { kind: 'u64' } },
      { name: 'u32Val', count: 1, type: { kind: 'u32' } },
    ],
  },
  arm64: {
    size: 8,
    alignment: 8,
    fields: [
      { name: 'u64Val', count: 1, type: { kind: 'u64' } },
      { name: 'u32Val', count: 1, type: { kind: 'u32' } },
    ],
  },
})

test.before(() => {
  initializeCom(1)
})

test('Classic COM structured errors attach .hresult and .code while preserving .message', (t) => {
  const bogusClsid = 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee'

  const coCreateErr = t.throws(() =>
    DynCom.coCreateInstance(bogusClsid, IID_ISHELL_LINK_W),
  ) as DynComError
  t.is(coCreateErr.hresult, REGDB_E_CLASSNOTREG)
  t.is(coCreateErr.dynwinrtCode, 'ERR_CLASS_NOT_REGISTERED')
  t.is(coCreateErr.surface, 'com')
  t.is(coCreateErr.hresultHex, '0x80040154')
  t.is(coCreateErr.retryable, false)
  const info = inspectError(coCreateErr)
  t.is(info.surface, 'com')
  t.is(info.remediation, coCreateErr.remediation)
  t.regex(info.remediation!, /HKCR\\CLSID.*x64.*ARM64.*x86/)
  t.true(coCreateErr.message.includes(info.remediation!))
  t.notRegex(coCreateErr.message, /Windows App SDK|addComponentDllDirectory/)
  t.is(coCreateErr.code, 'GenericFailure')
  t.regex(coCreateErr.message, /0x80040154/i)

  const coFactoryErr = t.throws(() =>
    DynCom.coGetClassObject(bogusClsid, IID_IUNKNOWN),
  ) as DynComError
  t.is(coFactoryErr.hresult, REGDB_E_CLASSNOTREG)
  t.is(coFactoryErr.code, 'GenericFailure')

  const unsafeCreateErr = t.throws(() =>
    DynComUnsafe.coCreateInstance(bogusClsid, IID_ISHELL_LINK_W),
  ) as DynComError
  t.is(unsafeCreateErr.hresult, REGDB_E_CLASSNOTREG)

  // Raw COM QI failure attaches E_NOINTERFACE .hresult.
  const shellLink = DynCom.coCreateInstance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W)
  try {
    const qi = t.throws(() => shellLink.cast(IID_BOGUS)) as DynComError
    t.is(inspectError(qi).surface, 'com')
    const rawQiErr = t.throws(() =>
      DynComRawOwnedComPointer.queryInterface(shellLink, IID_BOGUS),
    ) as DynComError
    t.is(rawQiErr.hresult, E_NOINTERFACE)
    t.is(rawQiErr.surface, 'com')
    t.is(rawQiErr.code, 'GenericFailure')
  } finally {
    shellLink.release()
  }

  // Method invocation HRESULT error attaches .hresult.
  const iid = WinGuid.parse('4905958a-4e28-4d6f-a39d-c549d294ef90')
  const iface = DynCom.registerIUnknownInterface('Tests.IHResultInvoke', iid).addMethodAt(
    3,
    'Fail',
    new DynComMethodSig(),
  )
  const sink = DynCom.createIUnknownSink(iface, () => E_ACCESSDENIED)
  try {
    const invokeErr = t.throws(() => iface.method(3).invoke(sink, [])) as DynComError
    t.is(invokeErr.hresult, E_ACCESSDENIED)
    t.is(invokeErr.win32Error, 5)
    t.is(inspectError(invokeErr).code, 'ERR_ACCESS_DENIED')
    t.is(invokeErr.code, 'GenericFailure')
    t.regex(invokeErr.message, /0x80070005/i)
  } finally {
    sink.release()
  }
})

test('configurable CLSCTX supports DynComClsCtx.All and rejects invalid masks', (t) => {
  t.is(DynComClsCtx.InprocServer, 1)
  t.is(DynComClsCtx.InprocHandler, 2)
  t.is(DynComClsCtx.LocalServer, 4)
  t.is(DynComClsCtx.RemoteServer, 16)
  t.is(DynComClsCtx.All, 23)

  const link = DynCom.coCreateInstance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W, DynComClsCtx.All)
  link.release()

  const factory = DynCom.coGetClassObject(CLSID_SHELL_LINK, IID_IUNKNOWN, DynComClsCtx.InprocServer)
  factory.release()

  for (const invalid of [0, -1, 1.5, Number.NaN, Number.POSITIVE_INFINITY, 0x1_0000_0000]) {
    t.throws(() => DynCom.coCreateInstance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W, invalid))
    t.throws(() => DynCom.coGetClassObject(CLSID_SHELL_LINK, IID_IUNKNOWN, invalid))
  }
})

test('enterComApartment and coUninitialize balance apartments and switch STA/MTA cleanly', (t) => {
  const child = spawnSync(
    process.execPath,
    [fileURLToPath(new URL('./com-apartment-child.mjs', import.meta.url))],
    { encoding: 'utf8', windowsHide: true },
  )
  t.is(child.status, 0, `${child.stdout}\n${child.stderr}`)
  t.regex(child.stdout, /com-apartment-ok/)
})

test('Automation scalar tags and exact payloads survive nested VARIANT copies', (t) => {
  const originals = [
    DynComVariant.date(-1.25),
    DynComVariant.currency(-(1n << 63n)),
    DynComVariant.decimal(28, true, 0xffffffff, (1n << 64n) - 1n),
    DynComVariant.error(-2147483648),
    DynComVariant.missing(),
  ]
  const array = DynComSafeArray.variant(originals)
  for (const value of originals) value.release()
  const outer = DynComVariant.safeArray(array)
  array.release()
  const carrier = DynCom.variant(outer)
  outer.release()
  const copy = DynCom.takeVariant(carrier)
  t.throws(() => DynCom.takeVariant(carrier))
  carrier.release()
  const nested = copy.toSafeArray()
  copy.release()
  const values = nested.toVariants()
  nested.release()
  try {
    t.deepEqual(values.map((value) => value.vt), [7, 6, 14, 10, 10])
    t.deepEqual(values.map((value) => value.kind), ['date', 'currency', 'decimal', 'error', 'error'])
    for (const value of values) t.is(value.vt, value.vartype)
    t.is(values[0].toDate(), -1.25)
    t.is(values[1].toCurrency(), -(1n << 63n))
    t.deepEqual(values[2].toDecimal(), { scale: 28, sign: true, hi32: 0xffffffff, lo64: (1n << 64n) - 1n })
    t.is(values[3].toError(), -2147483648)
    t.is(values[4].toError(), 0x80020004 | 0)
    t.throws(() => values[0].toNumber())
    t.throws(() => values[1].toBigint())
    t.throws(() => values[2].toCurrency())
    t.throws(() => values[3].toDecimal())
    t.throws(() => values[4].toDate())
    t.throws(() => values[0].toError())
  } finally {
    for (const value of values) value.release()
  }
  t.throws(() => values[0].vt, { message: /released/ })
  t.throws(() => values[2].toDecimal(), { message: /released/ })
})

test('Automation scalar constructors reject invalid ranges without narrowing', (t) => {
  for (const value of [NaN, Infinity, -Infinity, -657435, 2958466]) t.throws(() => DynComVariant.date(value))
  for (const value of [-(1n << 63n) - 1n, 1n << 63n]) t.throws(() => DynComVariant.currency(value))
  for (const value of [-1, 29, 256, 0.5, NaN]) t.throws(() => DynComVariant.decimal(value, false, 0, 0n))
  for (const value of [-1, 0x100000000, 0.5, Infinity]) t.throws(() => DynComVariant.decimal(0, false, value, 0n))
  for (const value of [-1n, 1n << 64n]) t.throws(() => DynComVariant.decimal(0, false, 0, value))
  for (const value of [-2147483649, 2147483648, 0.5, NaN]) t.throws(() => DynComVariant.error(value))
  t.throws(() => DynComVariant.decimal(0, 1 as unknown as boolean, 0, 0n))
  t.throws(() => DynComVariant.currency(1 as unknown as bigint))
})

test('strict numeric validation closes Classic COM coercion holes', (t) => {
  // char16 rejects out-of-range, negative, fractional, and non-finite inputs.
  t.is(DynCom.toNumber(DynCom.char16(0)), 0)
  t.is(DynCom.toNumber(DynCom.char16(65535)), 65535)
  for (const invalid of [-1, 65536, 1.5, Number.NaN, Number.POSITIVE_INFINITY]) {
    t.throws(() => DynCom.char16(invalid))
  }

  // DynComAudioFormat rejects fractional, negative, NaN, and out-of-range fields.
  t.throws(() => DynComAudioFormat.pcm(2, 48000.9, 16))
  t.throws(() => DynComAudioFormat.pcm(-1, 48000, 16))
  t.throws(() => DynComAudioFormat.pcm(2, Number.NaN, 16))
  t.throws(() => DynComAudioFormat.waveFormatEx(1.5, 2, 48000, 192000, 4, 16))
  t.throws(() => DynComFormatEtc.hglobal(Number.NaN))
  t.throws(() => DynComFormatEtc.hglobal(13, 1.5))
  t.throws(() => DynComFormatEtc.hglobal(13, 1, -0.5))

  // f32 factories reject finite overflow into Infinity.
  t.throws(() => DynComVariant.f32(1e40))
  t.throws(() => DynComPropVariant.f32(1e40))
  t.throws(() => DynComPropVariant.f32Vector([1.0, 1e40]))
  t.throws(() => DynComSafeArray.f32([1.0, 1e40]))
  // IEEE specials remain preserved.
  const infVar = DynComVariant.f32(Number.POSITIVE_INFINITY)
  t.is(infVar.toNumber(), Number.POSITIVE_INFINITY)
  infVar.dispose()

  // Interface vtable slot validation rejects NaN, negative, fractional.
  const iid = WinGuid.parse('03a5be1c-d7bb-461e-bd34-c29b3fc50c2b')
  const iface = DynCom.registerIUnknownInterface('Tests.ISlotValidation', iid).addMethodAt(
    3,
    'Ping',
    new DynComMethodSig(),
  )
  for (const invalid of [Number.NaN, -1, 3.5, Number.POSITIVE_INFINITY]) {
    t.throws(() => iface.method(invalid))
    t.throws(() => iface.addMethodAt(invalid, 'Bad', new DynComMethodSig()))
  }
})

test('SharedArrayBuffer views are rejected and plain Uint8Array views are accepted across COM byte APIs', (t) => {
  const sab = new SharedArrayBuffer(32)
  const sabBuffer = Buffer.from(sab)
  const sabU8 = new Uint8Array(sab)

  const mem = DynComRawMemory.allocate(32, 8)
  try {
    t.throws(() => mem.writeBytes(0, sabBuffer), { message: /SharedArrayBuffer/ })
    t.throws(() => mem.writeBytes(0, sabU8), { message: /SharedArrayBuffer/ })
    mem.writeBytes(0, new Uint8Array([1, 2, 3, 4]))
    t.deepEqual(mem.readBytes(0, 4), Buffer.from([1, 2, 3, 4]))
  } finally {
    mem.dispose()
  }

  t.throws(() => DynComStgMedium.hglobal(sabBuffer), { message: /SharedArrayBuffer/ })
  t.throws(() => DynComStgMedium.hglobal(sabU8), { message: /SharedArrayBuffer/ })
  const medium = DynComStgMedium.hglobal(new Uint8Array([9, 8, 7, 6]))
  t.deepEqual(medium.toBuffer(), Buffer.from([9, 8, 7, 6]))

  const pcmBytes = DynComAudioFormat.pcm(2, 48000, 16).toBuffer()
  const sabAudio = Buffer.from(new SharedArrayBuffer(pcmBytes.length))
  pcmBytes.copy(sabAudio)
  t.throws(() => DynComAudioFormat.fromBuffer(sabAudio), { message: /SharedArrayBuffer/ })
  const fromU8 = DynComAudioFormat.fromBuffer(new Uint8Array(pcmBytes))
  t.is(fromU8.samplesPerSecond, 48000)
  t.throws(() => DynComAudioFormat.waveFormatEx(1, 2, 48000, 192000, 4, 16, sabBuffer), {
    message: /SharedArrayBuffer/,
  })

  t.throws(() => DynComPropVariant.blob(sabBuffer), { message: /SharedArrayBuffer/ })
  const blobProp = DynComPropVariant.blob(new Uint8Array([5, 6, 7]))
  t.deepEqual(blobProp.toBlob(), Buffer.from([5, 6, 7]))
  blobProp.dispose()

  const sab8 = Buffer.from(new SharedArrayBuffer(8))
  t.throws(() => DynCom.createNativeStruct(POD_DESCRIPTOR, sab8), { message: /SharedArrayBuffer/ })
  t.throws(() => DynCom.createNativeStructArray(POD_DESCRIPTOR, sab8), {
    message: /SharedArrayBuffer/,
  })
  t.throws(() => DynCom.createNativeUnion(UNION_DESCRIPTOR, 'u64Val', sab8), {
    message: /SharedArrayBuffer/,
  })
  const structU8 = DynCom.createNativeStruct(POD_DESCRIPTOR, new Uint8Array([1, 0, 0, 0, 2, 0, 0, 0]))
  t.is(structU8.length, 8)

  const rawStruct = DynComRawStructLayout.fromDescriptor(POD_DESCRIPTOR)
  t.throws(() => rawStruct.createValue(sab8), { message: /SharedArrayBuffer/ })
  const rawStructVal = rawStruct.createValue(new Uint8Array([3, 0, 0, 0, 4, 0, 0, 0]))
  t.deepEqual(rawStruct.readValueBytes(rawStructVal), Buffer.from([3, 0, 0, 0, 4, 0, 0, 0]))

  const rawUnion = DynComRawUnionLayout.fromDescriptor(UNION_DESCRIPTOR)
  t.throws(() => rawUnion.createValue('u64Val', sab8), { message: /SharedArrayBuffer/ })
  const rawUnionVal = rawUnion.createValue('u32Val', new Uint8Array([5, 0, 0, 0, 0, 0, 0, 0]))
  t.is(rawUnion.readValueBytes(rawUnionVal).length, 8)
})

test('wideStringPointer and ansiStringPointer reject embedded NUL and accept odd-offset UTF-16 buffers', (t) => {
  t.throws(() => DynCom.safeWideStringPointer('C:\\ok.txt\0evil'), { message: /NUL/ })
  t.throws(() => DynCom.wideStringPointer('C:\\ok.txt\0evil'), { message: /NUL/ })
  t.throws(() => DynCom.safeAnsiStringPointer('ok\0evil'), { message: /NUL/ })
  t.throws(() => DynCom.ansiStringPointer('ok\0evil'), { message: /NUL/ })

  // Construct an odd-offset UTF-16LE NUL-terminated Buffer slice and verify it works end-to-end.
  const utf16 = Buffer.from('hello\0', 'utf16le')
  const backing = Buffer.alloc(utf16.length + 2)
  utf16.copy(backing, 1)
  const oddSlice = backing.subarray(1, 1 + utf16.length)
  const widePtr = DynCom.safeWideStringPointer(oddSlice)

  const iid = WinGuid.parse('b35a1d9d-0c49-4138-9c35-b5bf2d2f49af')
  const iface = DynCom.registerIUnknownInterface('Tests.IWideEcho', iid).addMethodAt(
    3,
    'Echo',
    new DynComMethodSig().addIn(DynCom.pointerType()),
  )
  let received: string | null = null
  const sink = DynCom.createIUnknownSink(iface, (_slot, ptrVal) => {
    received = DynCom.copyCallbackWideString(ptrVal)
    return 0
  })
  try {
    iface.method(3).invoke(sink, [widePtr])
    t.is(received as string | null, 'hello')
  } finally {
    sink.release()
  }
})

test('COM sinks bind apartment directly, reject async/generator callbacks, and support DynComSink disposal', (t) => {
  const iid = WinGuid.parse('f9b5e76d-619f-4086-98dc-e39b385f9937')
  const iface = DynCom.registerIUnknownInterface('Tests.ISinkHardening', iid).addMethodAt(
    3,
    'Invoke',
    new DynComMethodSig().addIn(DynCom.i32Type()),
  )

  // Eager rejection of async & generator callbacks.
  t.throws(
    () =>
      DynCom.createIUnknownSink(iface, (async () => 0) as unknown as (v: number) => number),
    { message: /synchronous/ },
  )
  t.throws(
    () =>
      DynCom.createIUnknownSink(
        iface,
        (function* () {
          yield 0
        }) as unknown as (v: number) => number,
      ),
    { message: /synchronous/ },
  )

  // Direct createIUnknownSink returns an immediately apartment-bound value.
  let seen = 0
  const directSink = DynCom.createIUnknownSink(iface, (_slot, arg) => {
    seen = DynCom.toNumber(arg)
    return 0
  })
  try {
    iface.method(3).invoke(directSink, [DynCom.i32(123)])
    t.is(seen, 123)
  } finally {
    directSink.release()
  }

  // DynComSink handle supports disconnect(), dispose(), [Symbol.dispose](), and takeError().
  const handle = DynCom.createIUnknownSinkHandle(iface, () => {
    throw Object.assign(new Error('sink-boom'), { hresult: E_ACCESSDENIED })
  })
  const obj = handle.toValue()
  try {
    const err = t.throws(() => iface.method(3).invoke(obj, [DynCom.i32(1)])) as DynComError
    t.is(err.hresult, E_ACCESSDENIED)
    t.regex(handle.takeError() ?? '', /sink-boom/)
    t.is(handle.takeError(), null)
    t.false(handle.isClosed)

    if (typeof Symbol.dispose === 'symbol') {
      ;(handle as unknown as { [Symbol.dispose](): void })[Symbol.dispose]()
    } else {
      handle.dispose()
    }
    t.true(handle.isClosed)
    const closedErr = t.throws(() => iface.method(3).invoke(obj, [DynCom.i32(2)])) as DynComError
    t.is(closedErr.hresult, E_FAIL)
  } finally {
    obj.release()
  }
})

test('COM resources expose dispose() and [Symbol.dispose]()', (t) => {
  const disposeSym = Symbol.dispose
  const assertDisposable = (obj: { dispose(): void }) => {
    t.is(typeof obj.dispose, 'function')
    if (typeof disposeSym === 'symbol') {
      t.is(typeof (obj as unknown as Record<symbol, unknown>)[disposeSym], 'function')
      ;(obj as unknown as Record<symbol, () => void>)[disposeSym]()
    } else {
      obj.dispose()
    }
  }

  const mem = DynComRawMemory.allocate(16, 8)
  assertDisposable(mem)
  t.true(mem.released)

  let scopedMem: DynComRawMemory
  {
    using usingMem = DynComRawMemory.allocate(16, 8)
    scopedMem = usingMem
    t.false(usingMem.released)
  }
  t.true(scopedMem.released)

  const link = DynCom.coCreateInstance(CLSID_SHELL_LINK, IID_ISHELL_LINK_W)
  try {
    const ownedPtr = DynComRawOwnedComPointer.addRef(link)
    assertDisposable(ownedPtr)
    t.true(ownedPtr.released)

    let scopedOwned: DynComRawOwnedComPointer
    {
      using usingOwned = DynComRawOwnedComPointer.addRef(link)
      scopedOwned = usingOwned
      t.false(usingOwned.released)
    }
    t.true(scopedOwned.released)
  } finally {
    link.release()
  }

  // DynComDispatchInvokeResult supports release(), dispose(), [Symbol.dispose](), and `using`.
  const dispatchIid = WinGuid.parse('00020400-0000-0000-c000-000000000046')
  const invokeSig = new DynComMethodSig()
    .addIn(DynCom.i32Type())
    .addIn(DynCom.pointerType())
    .addIn(DynCom.u32Type())
    .addIn(DynCom.u16Type())
    .addIn(DynCom.dispatchParamsType())
    .addOptionalOut(DynCom.variantType())
    .addOptionalOut(DynCom.excepInfoType())
    .addOptionalOut(DynCom.u32Type())
    .captureDispatchInvokeHresult()
  const dispatchIface = DynCom.registerIUnknownInterface(
    'Windows.Win32.System.Com.IDispatch',
    dispatchIid,
  ).addMethodAt(6, 'Invoke', invokeSig)
  const shellDispatch = DynCom.coCreateInstance(
    '13709620-c279-11ce-a49e-444553540000',
    dispatchIid,
  )
  const iidNull = WinGuid.parse('00000000-0000-0000-c000-000000000000')
  const emptyParams = new DynComDispatchParams([])
  try {
    const invokeArgs = () => [
      DynCom.i32(0x7fffffff),
      DynCom.iidPointer(iidNull),
      DynCom.u32(0),
      DynCom.u16(2),
      DynCom.dispatchParams(emptyParams),
      DynCom.boolValue(true),
      DynCom.boolValue(true),
      DynCom.boolValue(true),
    ]
    const invokeResult = dispatchIface.method(6).invokeDispatch(shellDispatch, invokeArgs())
    t.true(invokeResult instanceof DynComDispatchInvokeResult)
    t.false(invokeResult.released)
    t.true(invokeResult.hresult < 0)
    assertDisposable(invokeResult)
    t.true(invokeResult.released)
    t.true(invokeResult.hresult < 0)
    t.throws(() => invokeResult.takeResult(), { message: /released/ })
    t.throws(() => invokeResult.takeExcepInfo(), { message: /released/ })
    t.notThrows(() => invokeResult.release())
    t.notThrows(() => invokeResult.dispose())

    let scopedInvokeResult: DynComDispatchInvokeResult
    {
      using usingResult = dispatchIface.method(6).invokeDispatch(shellDispatch, invokeArgs())
      scopedInvokeResult = usingResult
      t.false(usingResult.released)
    }
    t.true(scopedInvokeResult.released)
    t.throws(() => scopedInvokeResult.takeResult(), { message: /released/ })
  } finally {
    emptyParams.dispose()
    shellDispatch.release()
  }

  // getErrorInfo is promoted to Tier 1 @microsoft/dynwinrt/com and round-trips thread error info.
  DynCom.setErrorInfo(null)
  t.is(getErrorInfo(), null)
  const createErrorInfo = DynCom.createErrorInfo()
  try {
    const iidErrorInfo = WinGuid.parse('1cf2b120-547d-101b-8e65-08002b2bd119')
    const errorInfo = createErrorInfo.cast(iidErrorInfo)
    try {
      DynCom.setErrorInfo(errorInfo)
      const fetched = getErrorInfo()
      t.truthy(fetched)
      fetched?.release()
      t.is(getErrorInfo(), null)
    } finally {
      errorInfo.release()
    }
  } finally {
    createErrorInfo.release()
  }

  // DynComSink is promoted to Tier 1 @microsoft/dynwinrt/com.
  t.is(typeof DynComSink, 'function')

  const variant = DynComVariant.i32(42)
  assertDisposable(variant)
  t.throws(() => variant.toNumber(), { message: /released/ })

  const safeArray = DynComSafeArray.i32([1, 2, 3])
  assertDisposable(safeArray)
  t.throws(() => safeArray.toNumbers(), { message: /released/ })

  const prop = DynComPropVariant.i32(7)
  assertDisposable(prop)
  t.throws(() => prop.toNumber(), { message: /released/ })

  const v1 = DynComVariant.i32(1)
  const params = new DynComDispatchParams([v1])
  assertDisposable(params)
  t.throws(() => params.argumentCount, { message: /released/ })
  v1.dispose()

  // Raw cleanup errors attach .hresult when Windows API fails.
  const badHandle = DynComRawPointer.fromAddress(0xdeadbeefn)
  const cleanupErr = t.throws(() => DynComRawCleanup.closeHandle(badHandle)) as DynComError
  t.is(typeof cleanupErr.hresult, 'number')
})

test('DynCom.createTestHwnd is absent from production /com/unsafe builds', (t) => {
  const require = createRequire(import.meta.url)
  const native = require('../dist/index.js') as Record<string, unknown>
  const hasTestHooks = typeof native.tsfnTestStartUnbounded === 'function'
  if (!hasTestHooks) {
    t.is((DynCom as unknown as Record<string, unknown>).createTestHwnd, undefined)
  } else {
    t.is(typeof (DynCom as unknown as Record<string, unknown>).createTestHwnd, 'function')
  }
})

test.serial('COM structured error projection drops DynWinRtValue borrows before napi_create_error sets .code', (t) => {
  const buf = DynCom.buffer(new Uint8Array(3))
  const original = Object.getOwnPropertyDescriptor(Object.prototype, 'code')
  let setterCalls = 0
  try {
    Object.defineProperty(Object.prototype, 'code', {
      configurable: true,
      set(this: Record<string, unknown>, value: unknown) {
        setterCalls++
        buf.release()
        Object.defineProperty(this, 'code', {
          value,
          writable: true,
          enumerable: true,
          configurable: true,
        })
      },
    })
    const err = t.throws(() => DynCom.bufferElementCount(buf, DynCom.u32Type())) as DynComError
    t.is(setterCalls, 1)
    t.is(typeof err.hresult, 'number')
    t.true(buf.isNull())
  } finally {
    if (original) {
      Object.defineProperty(Object.prototype, 'code', original)
    } else {
      delete (Object.prototype as Record<string, unknown>).code
    }
    buf.release()
  }
})
