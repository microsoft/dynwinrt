// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, unlinkSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { createComSupport } from '../dist/com-support-v1.mjs'
import { DynComClsCtx, DynComSafeArray, DynComVariant, setProxyImpersonation } from '../dist/com.js'

const require = createRequire(import.meta.url)
const native = require('../dist/index.js')
const { DynCom, DynComMethodSig, WinGuid, enterComApartment } = require('../dist/com-abi.js')
const { getRuntimeDiagnostics } = require('../dist/winrt.js')

test('native caller arrays copy POD elements and trim a scalar prefix', () => {
  const layout = { size: 8, alignment: 4, fields: ['x', 'y'].map((name, i) =>
    ({ name, offset: i * 4, count: 1, type: { kind: 'i32' } })) }
  const descriptor = JSON.stringify({ name: 'Test.Point', x86: layout, x64: layout, arm64: layout })
  const pod = DynCom.nativeStructType(descriptor)
  const iid = WinGuid.parse('5ff461d8-205d-4976-9080-10aef5aeb75a')
  const iface = DynCom.registerIUnknownInterface('Test.IOutput', iid)
    .addMethodAt(3, 'Points', new DynComMethodSig().addCallerOutputBuffer(pod, 1, undefined, false, false).addIn(DynCom.u32Type()))
    .addMethodAt(4, 'Floats', new DynComMethodSig().addCallerOutputBuffer(DynCom.f32Type(), 1, 2, false, false)
      .addIn(DynCom.u32Type()).addOut(DynCom.u32Type()))
  assert.throws(() => DynCom.callerOutputArray(pod, -1n))
  assert.throws(() => DynCom.callerOutputArray(pod, 1n << 63n))
  const apartment = enterComApartment(1)
  const sink = DynCom.createIUnknownSink(iface, (slot, capacity) => {
    assert.equal(capacity.toNumber(), 2)
    const values = slot === 3 ? new Int32Array([10, 20, -30, 40]) : new Float32Array([1.25])
    return [0, DynCom.buffer(values)]
  })
  try {
    const points = DynCom.takeNativeStructArray(iface.method(3).invoke(sink, [DynCom.callerOutputArray(pod, 2n)]), descriptor)
    try {
      assert.deepEqual(points.map(p => [p.getField('x'), p.getField('y')]), [[10, 20], [-30, 40]])
    } finally {
      points.forEach(p => p.release())
    }
    const values = iface.method(4).invoke(sink, [DynCom.callerOutputArray(DynCom.f32Type(), 2n)])
    assert.deepEqual(DynCom.takeF32Array(values), [1.25])
  } finally {
    sink.release()
    apartment.dispose()
  }
})

test('CoTaskMem children transfer each reference once and roll back holes and failures', {
  skip: !native.createTestCalleeArray && 'requires test-hooks',
}, () => {
  const apartment = enterComApartment(1)
  const before = getRuntimeDiagnostics().com.references
  const child = WinGuid.parse('352ffba8-0973-437c-a61f-f64cafd81df9')
  try {
    for (const [kind, iid] of [['and', 'a7d0af36-b912-45fe-9855-091ddc174aec'], ['or', '8753f032-3db1-47b5-a1fc-6e34a266c712']]) {
      const method = DynCom.registerIUnknownInterface(kind, WinGuid.parse(iid))
        .addMethodAt(4, 'GetChildrenAsNativeArray', new DynComMethodSig()
          .addCoTaskMemOutputBuffer(DynCom.interfaceType(child), 1, false).addOut(DynCom.i32Type())).method(4)
      for (const [mode, status, count] of [
        ['normal', 0, 2], ['empty', 0, 0], ['allocatedEmpty', 0, 0], ['hole', 0],
        ['negative', 0], ['overflow', 0], ['null', 0], ['normal', -2147467259],
      ]) {
        const owner = native.createTestCalleeArray(kind, status, mode)
        try {
          const call = () => method.invoke(owner, [])
          if (count === undefined) {
            assert.throws(call, status < 0 ? { hresult: status } : { hresult: -2147024809 })
          } else {
            const result = call()
            const items = DynCom.takeComArray(result)
            try {
              assert.equal(items.length, count)
              assert.throws(() => DynCom.takeComArray(result))
              for (const item of items) item.cast(child).release()
            } finally {
              items.forEach(item => item.release())
            }
          }
        } finally {
          owner.release()
        }
        assert.equal(getRuntimeDiagnostics().com.references, before)
      }
    }
  } finally {
    apartment.dispose()
  }
})

test('CoTaskMem scalar and POD copies retain exact layouts', {
  skip: !native.createTestCalleeArray && 'requires test-hooks',
}, () => {
  const descriptor = (name, fields, kind, alignment) => {
    const layout = { size: 16, alignment, fields: fields.map((name, i) =>
      ({ name, offset: i * alignment, count: 1, type: { kind } })) }
    return JSON.stringify({ name: `Windows.Win32.Foundation.${name}`, x86: layout, x64: layout, arm64: layout })
  }
  const rect = descriptor('RECT', ['left', 'top', 'right', 'bottom'], 'i32', 4)
  const time = descriptor('SYSTEMTIME', ['wYear', 'wMonth', 'wDayOfWeek', 'wDay', 'wHour', 'wMinute', 'wSecond', 'wMilliseconds'], 'u16', 2)
  const signature = (kind, element) => new DynComMethodSig().addIn(DynCom.safeArrayType(kind))
    .addCoTaskMemOutputBuffer(element, 2, false).addOut(DynCom.i32Type())
  const automation = DynCom.registerIUnknownInterface('IUIAutomation', WinGuid.parse('30cbe57d-d9d0-452a-ab13-7ac5ac4825ee'))
    .addMethodAt(43, 'IntSafeArrayToNativeArray', signature('i32', DynCom.i32Type()))
    .addMethodAt(46, 'SafeArrayToRectNativeArray', signature('f64', DynCom.nativeStructType(rect)))
  const apartment = enterComApartment(1)
  const before = getRuntimeDiagnostics().com.references
  const owner = native.createTestCalleeArray('automation', 0, 'normal')
  const ints = DynComSafeArray.i32([-7, 42])
  const doubles = DynComSafeArray.f64([-10, 20, 40, 20, 50, 60, 20, 20])
  const intArg = DynCom.safeArray(ints)
  const rectArg = DynCom.safeArray(doubles)
  try {
    assert.deepEqual(DynCom.takeI32Array(automation.method(43).invoke(owner, [intArg])), [-7, 42])
    const result = automation.method(46).invoke(owner, [rectArg])
    assert.throws(() => DynCom.takeNativeStructArray(result, time), /layout identity/)
    const rects = DynCom.takeNativeStructArray(result, rect)
    try {
      assert.deepEqual(rects.map(item => item.getField('left')), [-10, 50])
    } finally {
      rects.forEach(item => item.release())
    }
    for (const [slot, arg] of [[43, intArg], [46, rectArg]]) {
      for (const [mode, status] of [['empty', 0], ['allocatedEmpty', 0], ['negative', 0], ['null', 0], ['normal', -2147467259]]) {
        const fixture = native.createTestCalleeArray('automation', status, mode)
        try {
          const call = () => automation.method(slot).invoke(fixture, [arg])
          if (mode === 'empty' || mode === 'allocatedEmpty') {
            assert.deepEqual(slot === 43 ? DynCom.takeI32Array(call()) : DynCom.takeNativeStructArray(call(), rect), [])
          } else {
            assert.throws(call, { hresult: status || -2147024809 })
          }
        } finally {
          fixture.release()
        }
      }
    }
  } finally {
    for (const value of [owner, intArg, rectArg, ints, doubles]) value.release()
    apartment.dispose()
  }
  assert.equal(getRuntimeDiagnostics().com.references, before)
})

test('CoTaskMem generated IRegisteredTask registers inherited Invoke and preserves GetRunTimes status', {
  skip: (!native.createTestCalleeArray || !process.env.DYNWINRT_CODEGEN || !process.env.DYNWINRT_WIN32_WINMD)
    && 'requires test-hooks, codegen and Win32 metadata',
}, (t) => {
  const output = mkdtempSync(join(tmpdir(), 'dynwinrt-task-'))
  t.after(() => rmSync(output, { recursive: true, force: true }))
  execFileSync(process.env.DYNWINRT_CODEGEN, [
    'generate', '--winmd', process.env.DYNWINRT_WIN32_WINMD,
    '--class-name', 'Windows.Win32.System.TaskScheduler.IRegisteredTask',
    '--import-name', require.resolve('../dist/com.js').replaceAll('\\', '/'), '--output', output,
  ])
  const { IRegisteredTask, SYSTEMTIME } = require(join(output, 'com'))
  const apartment = enterComApartment(1)
  const before = getRuntimeDiagnostics().com.references
  const start = new SYSTEMTIME({ wYear: 2025 })
  const end = new SYSTEMTIME({ wYear: 2026 })
  try {
    for (const [status, requested] of [[0, 3], [1, 2], [0, 1], [2, 2], [-2147467259, 2]]) {
      const raw = native.createTestCalleeArray('task', status, 'normal')
      const task = IRegisteredTask._fromNative(raw)
      try {
        const call = () => task.getRunTimes(start, end, requested)
        if (status < 0 || status === 2 || requested === 1) {
          assert.throws(call)
        } else {
          const [hr, runs] = call()
          try {
            assert.equal(hr, status)
            assert.deepEqual(runs.map(run => run.wYear), [2025, 2026])
          } finally {
            runs.forEach(item => item.release())
          }
        }
      } finally {
        task.release()
        raw.release()
      }
    }
  } finally {
    start.release()
    end.release()
    apartment.dispose()
  }
  assert.equal(getRuntimeDiagnostics().com.references, before)
})

test('proxy impersonation blocks apartment disposal during the preflight Release', {
  skip: !native.createGeneratedIwbemServicesFake && 'requires test-hooks',
}, () => {
  const apartment = enterComApartment(1)
  const proxy = native.createGeneratedIwbemServicesFake()
  try {
    let attempted = false
    native.withTestWbemRelease(() => {
      attempted = true
      assert.throws(() => apartment.dispose(), /active native call/)
    }, () => {
      // The fixture has no IClientSecurity; the call must reach COM with a live receiver.
      assert.throws(() => setProxyImpersonation(proxy), { hresult: -2147467262 })
    })
    assert.equal(attempted, true)
    assert.equal(apartment.disposed, false)
    proxy.cast(WinGuid.parse('00000000-0000-0000-c000-000000000046')).release()
    assert.equal(native.generatedUnsafeComStats().currentRefCount, 1)
  } finally {
    proxy.release()
    apartment.dispose()
  }
  assert.equal(native.generatedUnsafeComStats().currentRefCount, 0)
})

test('timed WMI Next releases owned rows on success, timeout and failure', {
  skip: !native.createTestWbemEnumerator && 'requires test-hooks',
}, () => {
  const apartment = enterComApartment(1)
  const row = DynCom.interfaceType(WinGuid.parse('dc12a681-737f-11cf-884d-00aa004b2e24'))
  const next = DynCom.registerIUnknownInterface('IEnumWbemClassObject', WinGuid.parse('027947e1-d731-11ce-a357-000000000001'))
    .addMethodAt(4, 'Next', new DynComMethodSig().addIn(DynCom.i32Type()).addIn(DynCom.u32Type())
      .addEnumeratorNextBuffer(row, 1, 3).addOut(DynCom.u32Type()).preserveEnumeratorNextHresultAt(4)).method(4)
  const before = getRuntimeDiagnostics().com.references
  try {
    for (const [status, fetched] of [[0, 2], [1, 1], [0x40004, 1], [1, 3], [-2147467259, 1]]) {
      const rows = native.createTestWbemEnumerator(status, fetched)
      try {
        const call = () => next.invokeAll(rows, [DynCom.i32(-1), DynCom.enumeratorOutputArray(row, 2n)])
        if (status < 0 || fetched > 2) {
          assert.throws(call)
        } else {
          const [hr, batch] = call()
          assert.equal(DynCom.toNumber(hr), status)
          const items = DynCom.takeComArray(batch)
          assert.equal(items.length, fetched)
          items.forEach(item => item.release())
        }
      } finally {
        rows.release()
      }
      assert.equal(getRuntimeDiagnostics().com.references, before)
    }
  } finally {
    apartment.dispose()
  }
})

test('timed WMI rows expose generated property and method outputs only on S_OK', {
  skip: (!native.createTestWbemEnumerator || !process.env.DYNWINRT_CODEGEN || !process.env.DYNWINRT_WIN32_WINMD)
    && 'requires test-hooks, codegen and Win32 metadata',
}, (t) => {
  const cwd = mkdtempSync(join(process.cwd(), 'target-generated-wmi-'))
  t.after(() => rmSync(cwd, { recursive: true, force: true }))
  const output = join(cwd, 'generated')
  execFileSync(process.env.DYNWINRT_CODEGEN, [
    'generate', '--winmd', process.env.DYNWINRT_WIN32_WINMD,
    '--class-name', 'Windows.Win32.System.Wmi.IEnumWbemClassObject,Windows.Win32.System.Wmi.IWbemClassObject',
    '--import-name', require.resolve('../dist/com.js').replaceAll('\\', '/'),
    '--output', output,
  ])
  const { IEnumWbemClassObject } = require(join(output, 'com'))
  const apartment = enterComApartment(1)
  const before = getRuntimeDiagnostics().com.references
  const owned = []
  try {
    const raw = native.createTestWbemEnumerator(0, 2)
    owned.push(raw)
    const rows = IEnumWbemClassObject._fromNative(raw)
    owned.push(rows)
    const [status, items] = rows.next(-1, 2)
    owned.push(...items)
    assert.equal(status, 0)
    const [row, failing] = items
    for (const [key, vt, cim, expected] of [
      ['Caption', 8, 8, 'Windows\0fixture'],
      ['Count', 3, 3, -42],
      ['Absent', 1, 8, null],
    ]) {
      const [value, type, flavor] = row.get(key, 0)
      owned.push(value)
      assert.deepEqual([value.vt, type, flavor], [vt, cim, 32])
      if (vt === 8) assert.equal(value.toStringValue(), expected)
      if (vt === 3) assert.equal(value.toNumber(), expected)
    }
    assert.throws(() => row.get('Caption\0truncated', 0), /embedded NUL/)
    row.put('NewCount', 0, null, 3)
    const count = DynComVariant.i32(-42)
    owned.push(count)
    row.put('Count', 0, count, 0)
    assert.equal(count.toNumber(), -42)

    const [hr, name, value, type, flavor] = row.next(0)
    owned.push(value)
    assert.deepEqual([hr, name, value.vt, type, flavor], [0, 'Child', 13, 13, 32])
    const child = value.toInterface()
    owned.push(child)
    assert.equal(child.isNull(), false)
    const [methodHr, method, input, outputSignature] = row.nextMethod(0)
    owned.push(input, outputSignature)
    assert.deepEqual([methodHr, method, input.isNull(), outputSignature.isNull()], [0, 'Run', false, false])

    const active = getRuntimeDiagnostics().com.references
    assert.deepEqual(row.next(0), [0x40005])
    assert.deepEqual(row.nextMethod(0), [0x40005])
    assert.equal(getRuntimeDiagnostics().com.references, active)
    for (const call of [() => failing.get('Caption', 0), () => failing.next(0), () => failing.nextMethod(0)]) {
      assert.throws(call, { hresult: 0x80004005 | 0 })
      assert.equal(getRuntimeDiagnostics().com.references, active)
    }
  } finally {
    for (const value of owned.reverse()) value?.release()
    apartment.dispose()
  }
  assert.equal(getRuntimeDiagnostics().com.references, before)
})

test('COM support preserves two-argument activation and forwards explicit CLSCTX masks', () => {
  const calls = []
  const support = createComSupport({
    DynCom: { coCreateInstance(...args) { calls.push(args); return {} } },
  })
  support._coCreateOwned('clsid', 'iid')
  support._coCreateOwned('clsid', 'iid', undefined)
  for (const flags of [DynComClsCtx.InprocServer, DynComClsCtx.LocalServer, DynComClsCtx.All, 0]) {
    support._coCreateOwned('clsid', 'iid', flags)
  }
  assert.deepEqual(calls.map(args => args.slice(2)), [[], [], [1], [4], [23], [0]])
})

test('pending owned references cannot be claimed by another generated package', () => {
  const cast = {}
  const owned = { cast: () => cast }
  const abi = { DynCom: { coCreateInstance: () => owned, bindComObject() {} } }
  const first = createComSupport(abi)
  const second = createComSupport(abi)
  const value = first._coCreateOwned('clsid', 'iid')
  assert.equal(second._claimOwnedOrCast(value, 'iid'), cast)
  assert.equal(first._claimOwnedOrCast(value, 'iid'), owned)
  assert.equal(first._claimOwnedOrCast(value, 'iid'), cast)
})

test('packed COM support resolves from strict TypeScript, ESM and standalone CJS', (t) => {
  const cwd = mkdtempSync(join(tmpdir(), 'dynwinrt-com-support-'))
  t.after(() => rmSync(cwd, { recursive: true, force: true }))
  const pkg = join(cwd, 'node_modules', '@microsoft', 'dynwinrt')
  mkdirSync(pkg, { recursive: true })
  const [pack] = JSON.parse(
    execFileSync(process.execPath, [process.env.npm_execpath, 'pack', '--json', '--pack-destination', cwd]),
  )
  execFileSync('tar', ['-xf', join(cwd, pack.filename), '--strip-components=1', '-C', pkg])
  const run = (...args) => execFileSync(process.execPath, args, { cwd, stdio: 'inherit' })
  writeFileSync(
    join(cwd, 'consumer.mts'),
    `
    import { createComSupport } from '@microsoft/dynwinrt/com-support/v1'
    import * as abi from '@microsoft/dynwinrt/com/abi'
    createComSupport(abi)
    // @ts-expect-error registration is required
    createComSupport({ DynCom: abi.DynCom })
  `,
  )
  run(
    require.resolve('typescript/bin/tsc'),
    '--noEmit',
    '--strict',
    '--skipLibCheck',
    'false',
    '--target',
    'ESNext',
    '--module',
    'NodeNext',
    '--typeRoots',
    join(process.cwd(), 'node_modules', '@types'),
    'consumer.mts',
  )
  const probe = `
    import { createRequire } from 'node:module'
    import { createComSupport } from '@microsoft/dynwinrt/com-support/v1'
    const require = createRequire(import.meta.url)
    if (Object.keys(require.cache).some(p => p.endsWith('.node'))) throw Error('eager native import')
    if (!createComSupport(require('@microsoft/dynwinrt/com/abi'))._claimOwnedOrCast) throw Error('missing helper')
  `
  run('--input-type=module', '-e', probe)
  run('--conditions=module', '--input-type=module', '-e', probe)
  for (const suffix of ['mjs', 'esm.mjs']) unlinkSync(join(pkg, 'dist', `com-support-v1.${suffix}`))
  run('-e', `require('@microsoft/dynwinrt/com-support/v1').createComSupport(require('@microsoft/dynwinrt/com/abi'))`)

  if (process.env.DYNWINRT_CODEGEN && process.env.DYNWINRT_WIN32_WINMD) {
    execFileSync(process.env.DYNWINRT_CODEGEN, [
      'generate',
      '--winmd',
      process.env.DYNWINRT_WIN32_WINMD,
      '--namespace',
      'Windows.Win32.System.Com',
      '--class-name',
      'IMalloc',
      '--output',
      join(cwd, 'generated'),
    ])
    run(
      '-e',
      `
      const { DynCom } = require('@microsoft/dynwinrt/com/abi')
      const { IMalloc } = require('./generated/com')
      DynCom.initialize(1)
      const raw = DynCom.coGetMalloc()
      const allocator = IMalloc._fromNative(raw)
      raw.release()
      const value = allocator.alloc(32)
      if (allocator.getSize(value) < 32n) throw Error('invalid allocation')
      allocator.free(value)
      allocator.release()
    `,
    )
  }
})
