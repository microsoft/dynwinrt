// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, unlinkSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { build, buildSync } from 'esbuild'
import * as esm from '../dist/winrt-support-v1.mjs'

const root = fileURLToPath(new URL('..', import.meta.url))
const require = createRequire(join(root, 'package.json'))
const runtime = require('@microsoft/dynwinrt')
const cjs = require('@microsoft/dynwinrt/winrt-support/v1')
const create = () => cjs.createWinrtSupport(runtime, 1)

test('support is not part of the runtime root', () => {
  const baseline = `
    AsyncStatus DynWinRTArray DynWinRTFactoryMethodHandle DynWinRTMethodHandle DynWinRTMethodSig DynWinRTStruct DynWinRTType DynWinRTValue
    DynWinRtApartment DynWinRtArray DynWinRtCompositionOwner DynWinRtDelegate DynWinRtDelegateMethod
    DynWinRtElementFactory DynWinRtFactoryMethodHandle DynWinRtImplementation DynWinRtImplementationHandle DynWinRtInterfacePlan
    DynWinRtMethodHandle DynWinRtMethodSig DynWinRtStruct DynWinRtType DynWinRtValue DynWinRtWinAppSdkContext
    MutableObjectValueView ObjectValueView PropertyType RO_INIT_MULTITHREADED RO_INIT_SINGLETHREADED RustStaticBench
    StaticObj StaticUri WINRT_EPOCH_OFFSET_TICKS WINRT_TICKS_PER_MILLISECOND WINRT_TICKS_PER_SECOND
    WinAppSdkInitializeOptions WinGUID WinGuid WinRtPropertyValue addComponentDllDirectory componentDllDirectories
    dateToWinrtDateTime enterRoApartment enterWinappsdk findWinappsdkBootstrapDll getComputerName getDisplayIdFromMonitor getIconFromIconId
    getIconIdFromIcon getMonitorFromDisplayId getRuntimeDiagnostics getWinappsdkResourcePriPath getWindowFromWindowId getWindowIdFromWindow
    getWindowsDirectory hasPackageIdentity initWinappsdk initializeWithWindow inspectError isTypedPropertyValue msToWinrtTimeSpan
    objectValueView rawGetI32 rawGetString registerWinuiDispatcherQueue roInitialize roUninitialize sameWinrtObject
    shutdownWinappsdk toWinrtObject toWinrtObjectWithOwnership typedPropertyValue unboxObject unregisterWinuiDispatcherQueue
    createGraphicsCaptureItemForWindow createGraphicsCaptureItemForMonitor getDataTransferManagerForWindow
    getForWindow getSystemMediaTransportControlsForWindow getWindowNativeHandle showShareUiForWindow unwrapNativeValue
    winrtDateTimeToDate winrtDateTimeToEpochMs winrtTimeSpanToMs withByteView`
  assert.deepEqual(Object.keys(runtime).sort(), baseline.trim().split(/\s+/).sort())
})

test('bound factories survive cache eviction and balanced apartment exit on main and worker threads', () => {
  const child = fileURLToPath(new URL('./fixtures/factory-handles.cjs', import.meta.url))
  const output = execFileSync(process.execPath, [child], { encoding: 'utf8', timeout: 30000 })
  assert.match(output, /worker completed/)
  assert.match(output, /main completed/)
})

test('legacy factory adapter passes the receiver and releases it on failure', () => {
  const support = create()
  const receiver = {
    release() {
      released++
    },
  }
  let released = 0
  const Value = { _cachedActivationFactory: () => receiver }
  const at = support.bindFactoryMethodHandle(
    () => ({
      invoke(obj, args) {
        assert.equal(obj, receiver)
        return args[0]
      },
      getBool() {
        throw Error('failed')
      },
    }),
    'Class',
    null,
    (fn) => support.withActivationFactory(Value, 'Class', null, fn),
  )
  assert.equal(at(6).invoke([42]), 42)
  assert.throws(() => at(7).getBool(), /failed/)
  assert.equal(released, 2)
})

test('both entries check the actual addon against the generated contract', () => {
  assert.deepEqual({ ...esm }, cjs)
  for (const api of [cjs, esm]) {
    assert.deepEqual(Object.keys(api).sort(), [
      'WINRT_SUPPORT_VERSION',
      'createWinrtSupport',
      'requireWinrtSupport',
      'unwrapNativeValue',
    ])
    const raw = runtime.DynWinRtValue.activationFactory('Windows.Foundation.Uri')
    api.unwrapNativeValue(raw).release()
    raw.release()
    assert.throws(() => api.unwrapNativeValue(raw), /released/)
    assert.equal(api.WINRT_SUPPORT_VERSION, 1)
    api.requireWinrtSupport(runtime, 1, [
      'arrays',
      'structs',
      'struct-fields',
      'implementations',
      'array-release',
      'uncounted-fill',
      'delegate-arrays',
      'delegate-structs',
      'delegates',
      'async',
      'progress',
      'scheduled',
      'composition',
      'full-methods',
    ])
    assert.throws(() => api.createWinrtSupport(runtime, 2), /require support v2, installed v1.*regenerate/)
    assert.throws(() => api.createWinrtSupport(runtime, 1, ['future']), /unsupported native capability 'future'/)
    assert.throws(() => api.createWinrtSupport({}, 1), /DynWinRtValue.*\.node/)
  }
})

// Shadow one member at a time without mutating a native class shared by other tests.
function without(path) {
  const [name, member, method] = path.split('.')
  if (!member) return { ...runtime, [name]: undefined }
  class Incomplete extends runtime[name] {}
  Object.defineProperty(method ? Incomplete.prototype : Incomplete, method ?? member, { value: undefined })
  return { ...runtime, [name]: Incomplete }
}

test('capability checks name each missing dependency and leave unrelated features optional', () => {
  function rejects(capability, ...paths) {
    for (const path of paths) {
      const stale = without(path)
      if (capability) cjs.requireWinrtSupport(stale, 1)
      for (const check of [cjs.requireWinrtSupport, esm.createWinrtSupport]) {
        assert.throws(
          () => check(stale, 1, capability ? [capability] : []),
          (error) => error.message.includes(path) && error.message.includes('Install matching'),
          `${capability ?? 'base'}: ${path}`,
        )
      }
    }
  }
  rejects(
    null,
    'DynWinRtValue.prototype.release',
    'DynWinRtValue.prototype.cast',
    'DynWinRtValue.prototype.isNull',
    'DynWinRtValue.activationFactory',
    'DynWinRtValue.nullValue',
    'DynWinRtValue.hstring',
    'DynWinRtValue.prototype.toString',
    ...['toNumber', 'toBool', 'toF64', 'toI64Bigint', 'toU64Bigint'].map((name) => `DynWinRtValue.prototype.${name}`),
    ...[
      'boolValue',
      'i8Value',
      'u8Value',
      'i16',
      'u16',
      'i32',
      'u32',
      'i64',
      'u64',
      'f32',
      'f64',
      'guid',
      'enumValue',
      'hresult',
    ].map((name) => `DynWinRtValue.${name}`),
    'DynWinRtMethodHandle.prototype.invoke',
    'DynWinRtMethodHandle.prototype.invokeAll',
    'WinGuid.parse',
    'WinGuid.prototype.toString',
    'DynWinRtMethodSig.prototype.addIn',
    'DynWinRtMethodSig.prototype.addOut',
    'DynWinRtType.registerInterface',
    'DynWinRtType.prototype.method',
    'DynWinRtType.prototype.addMethod',
    'DynWinRtType.prototype.iid',
    ...[
      'parameterized',
      'runtimeClass',
      'interface',
      'object',
      'boolType',
      'char16',
      'i8Type',
      'u8',
      'i16',
      'u16',
      'i32',
      'u32',
      'i64',
      'u64',
      'f32',
      'f64',
      'guidType',
      'enumType',
      'hresult',
      'hstring',
    ].map((name) => `DynWinRtType.${name}`),
  )
  rejects(
    'delegates',
    'sameWinrtObject',
    'DynWinRtDelegateMethod',
    'DynWinRtDelegateMethod.create',
    'DynWinRtDelegateMethod.prototype.invoke',
    'DynWinRtDelegate.create',
    'DynWinRtDelegate.createWithSignature',
    'DynWinRtDelegate.prototype.release',
    'DynWinRtDelegate.prototype.toValue',
    'DynWinRtValue.prototype.invokeDelegate',
    'DynWinRtType.delegate',
  )
  rejects(
    'composition',
    'DynWinRtInterfacePlan',
    'DynWinRtInterfacePlan.create',
    'DynWinRtMethodSig.prototype.bindSlot',
    'DynWinRtMethodHandle.prototype.invokeComposed',
    'DynWinRtValue.prototype.castBase',
    'DynWinRtCompositionOwner.prototype.dispose',
    'DynWinRtCompositionOwner.prototype.disconnect',
    'DynWinRtCompositionOwner.prototype.takeError',
  )
  rejects('array-release', 'DynWinRtArray.prototype.release')
  rejects('uncounted-fill', 'DynWinRtMethodSig.prototype.withoutFillCount')
  rejects('implementations', 'DynWinRtInterfacePlan.create', 'DynWinRtImplementationHandle.prototype.value')
  for (const name of ['DynWinRtImplementation', 'DynWinRtImplementationHandle']) {
    rejects(
      'implementations',
      `${name}.create`,
      ...['toValue', 'release', 'disconnect', 'dispose', 'isClosed', 'takeError'].map(
        (method) => `${name}.prototype.${method}`,
      ),
    )
  }
  rejects(
    'arrays',
    'DynWinRtType.arrayType',
    'DynWinRtMethodSig.prototype.addOutFill',
    'DynWinRtValue.prototype.asArray',
    'DynWinRtArray.fromObjectValues',
    'DynWinRtArray.fromStringValues',
    'DynWinRtArray.fromHresultValues',
    'DynWinRtArray.fromI32Values',
    'DynWinRtArray.fromUint8Array',
    'DynWinRtArray.prototype.toBuffer',
    'DynWinRtArray.prototype.toStringVec',
    'DynWinRtArray.prototype.toF32Vec',
    'DynWinRtArray.prototype.toValue',
    'DynWinRtArray.prototype.toValues',
  )
  rejects(
    'struct-fields',
    'DynWinRtStruct.fromFields',
    'DynWinRtStruct.prototype.toFields',
    'DynWinRtValue.prototype.toStructFields',
  )
  rejects(
    'structs',
    'DynWinRtType.structType',
    'DynWinRtStruct.create',
    'DynWinRtStruct.prototype.release',
    'DynWinRtValue.prototype.asStruct',
  )
  rejects(
    'delegate-arrays',
    'DynWinRtValue.prototype.arrayValues',
    'DynWinRtValue.prototype.asArray',
    'DynWinRtArray.fromObjectValues',
    'DynWinRtArray.prototype.toValue',
    'DynWinRtArray.prototype.toValues',
    'DynWinRtType.arrayType',
    'DynWinRtMethodSig.prototype.addOutFill',
  )
  rejects(
    'delegate-structs',
    'DynWinRtValue.prototype.asStruct',
    'DynWinRtStruct.create',
    'DynWinRtStruct.prototype.release',
    'DynWinRtStruct.prototype.toValue',
    ...Object.getOwnPropertyNames(runtime.DynWinRtStruct.prototype)
      .filter((name) => /^(get|set)/.test(name))
      .map((name) => `DynWinRtStruct.prototype.${name}`),
    'DynWinRtType.structType',
  )
  rejects(
    'async',
    'DynWinRtValue.prototype.toPromise',
    'DynWinRtValue.prototype.cancel',
    'DynWinRtType.iAsyncAction',
    'DynWinRtType.iAsyncOperation',
  )
  rejects(
    'progress',
    'DynWinRtValue.prototype.toPromise',
    'DynWinRtValue.prototype.cancel',
    'DynWinRtValue.prototype.onProgress',
    'DynWinRtValue.prototype.asyncId',
    'DynWinRtValue.prototype.asyncStatus',
    'DynWinRtValue.prototype.asyncErrorCode',
    'DynWinRtType.iAsyncActionWithProgress',
    'DynWinRtType.iAsyncOperationWithProgress',
  )
  rejects('scheduled', 'DynWinRtMethodHandle.prototype.invokeScheduled')
  rejects(
    'full-methods',
    ...Object.getOwnPropertyNames(runtime.DynWinRtMethodHandle.prototype)
      .filter(
        (name) =>
          /^(get|set|invoke)/.test(name) &&
          !['invoke', 'invokeAll', 'invokeScheduled', 'invokeComposed'].includes(name),
      )
      .map((name) => `DynWinRtMethodHandle.prototype.${name}`),
  )
  cjs.requireWinrtSupport(without('DynWinRtValue._cachedActivationFactory'), 1)
  cjs.requireWinrtSupport(without('DynWinRtValue.prototype.waitTerminal'), 1, ['async', 'progress'])
  cjs.requireWinrtSupport(without('DynWinRtValue.prototype.isTerminal'), 1, ['async', 'progress'])
  cjs.requireWinrtSupport(without('DynWinRtArray.prototype.release'), 1, ['delegate-arrays'])
  for (const optional of [
    'DynWinRtValue.prototype.arrayValues',
    'DynWinRtMethodHandle.prototype.invokeComposed',
    'DynWinRtValue.prototype.castBase',
    'DynWinRtCompositionOwner',
    'DynWinRtMethodHandle.prototype.getString',
  ]) {
    cjs.requireWinrtSupport(without(optional), 1, ['arrays', 'structs', 'implementations'])
  }
  cjs.requireWinrtSupport(without('DynWinRtInterfacePlan.create'), 1, ['delegates'])
  cjs.requireWinrtSupport(without('sameWinrtObject'), 1, ['composition'])
})

test('temporary arrays still convert on addons without early release', () => {
  const legacy = without('DynWinRtArray.prototype.release')
  const { impl } = cjs.createWinrtSupport(legacy, 1, ['arrays'])
  const array = Object.create(legacy.DynWinRtArray.prototype, { toValue: { value: () => 42 } })
  assert.equal(impl.tempValue(array), 42)
})

test('nested packages and concurrent async runs own only their own projections', async () => {
  const a = create()
  const b = create()
  const log = []
  const value = (id) => ({ release: () => log.push(id) })
  const outer = a.createProjectedLifetimeScope()
  a.trackProjectedValue(value('outer'), 'A')
  b.trackProjectedValue(value('escaped'), 'B')
  const inner = b.createProjectedLifetimeScope()
  await Promise.resolve()
  b.trackProjectedValue(value('inner'), 'B')
  a.trackProjectedValue(value('outer2'), 'A')
  const manual = a.trackProjectedValue(value('manual'), 'A')
  a.releaseProjected(manual)
  const child = outer.createChildScope()
  child.run(() => a.trackProjectedValue(value('child'), 'A'))
  child.dispose()
  inner.dispose()
  assert.deepEqual(log, ['manual', 'child', 'inner'])
  const nested = a.createProjectedLifetimeScope()
  assert.throws(() => outer.dispose(), (error) => {
    assert.equal(error.code, a.ProjectedLifetimeErrorCode.SCOPE_LIFO_VIOLATION)
    const info = runtime.inspectError(error)
    assert.equal(info.code, error.code)
    assert.equal(info.surface, 'winrt')
    assert.equal(info.retryable, false)
    assert.equal(typeof info.remediation, 'string')
    return true
  })
  nested.dispose()
  outer.dispose()
  outer.dispose()
  assert.deepEqual(log, ['manual', 'child', 'inner', 'outer2', 'outer'])
  await Promise.all(
    [a, b].map((api, i) =>
      api.withProjectedLifetimeScope(async () => {
        await Promise.resolve()
        api.trackProjectedValue(value(i), 'concurrent')
        ;[b, a][i].trackProjectedValue(value('escaped'), 'other')
      }),
    ),
  )
  assert.deepEqual(log.slice(5).sort(), [0, 1])
  const raw = runtime.DynWinRtValue.i32(42)
  a.releaseProjected(raw)
  a.releaseProjected(raw)
})

test('temporaries and output rollback preserve ownership', () => {
  const s = create()
  const log = []
  const raw = (id) => ({ release: () => log.push(id) })
  assert.throws(
    () =>
      s.withOwnedInputs((own) => {
        own(raw('a'))
        own(raw('b'))
        throw new Error('invoke')
      }),
    /invoke/,
  )
  const Value = { activationFactory: () => ({ ...raw('base'), cast: () => raw('cast') }) }
  assert.equal(
    s.withActivationFactory(Value, 'Class', 'iid', () => 7),
    7,
  )
  assert.deepEqual(log, ['b', 'a', 'base', 'cast'])
  const array = { ...raw('array'), arrayValues: () => [raw('first'), raw('tail')] }
  const result = s.projectOwnedOutputs([array], [(_, take) => s.projectOwnedArrayValue(take(), (v) => v, 1)])
  assert.deepEqual(log.slice(4), ['array', 'tail'])
  s.releaseProjected(...result)
  assert.equal(
    s.consumeOwnedArrayValue({ ...raw('raw'), asArray: () => raw('container') }, () => 12),
    12,
  )
  assert.deepEqual(log.slice(6), ['first', 'container', 'raw'])
  assert.throws(
    () =>
      s.projectOwnedOutputs(
        [raw(1), raw(2), raw(3)],
        [
          (v) => v,
          () => {
            throw new Error('read')
          },
        ],
      ),
    /read/,
  )
  assert.deepEqual(log.slice(9), [1, 2, 3])
})

test('events, async operations and composition clean up independently', async () => {
  const s = create()
  const log = []
  const raw = (id) => ({ release: () => log.push(id) })
  const unsub = s.ev.sub(
    () => raw('token'),
    () => log.push('off'),
    s,
    'Changed',
    raw('handler'),
  )
  s.ev.off(unsub, assert.fail, undefined, s, 'Changed')
  unsub()
  assert.equal(
    await s.awaitAbortableAsync(
      undefined,
      () => ({ ...raw('async'), toPromise: async () => 3 }),
      (x) => x + 1,
    ),
    4,
  )
  let notify
  const op = s.createProgressAsync(
    undefined,
    () => ({
      ...raw('progress'),
      toPromise: async () => 11,
      onProgress(fn) {
        notify = fn
      },
    }),
    (x) => x,
    () => 'step',
  )
  op.progress((x) => log.push(x))
  notify(raw('update'))
  assert.equal(await op, 11)
  assert.deepEqual(log, ['handler', 'off', 'token', 'async', 'update', 'step', 'progress'])
  const instance = { close: () => log.push('close') }
  const owner = { dispose: () => log.push('owner') }
  s.composeWinRtSubclass(
    instance,
    Object,
    'Test',
    [],
    [],
    null,
    null,
    () => ({ value: raw('instance'), owner }),
    (x) => x,
  )
  assert.equal(create().getCompositionOwner(instance), null)
  assert.equal(s.getCompositionOwner(instance), owner)
  s.disposeClosableComposedInstance(instance)
  s.disposeComposition(instance)
  assert.deepEqual(log.slice(7), ['close', 'owner', 'instance'])
})

test('Node SEA loads the external addon in the embedded entry and a bundled Worker', (t) => {
  if (!execFileSync(process.execPath, ['--help'], { encoding: 'utf8' }).includes('--build-sea')) {
    return t.skip('Node lacks --build-sea; executable layout tests still run in asar-bundler.e2e.cjs')
  }
  const cwd = mkdtempSync(join(tmpdir(), 'dynwinrt-sea-'))
  t.after(() => rmSync(cwd, { recursive: true, force: true }))
  const exe = join(cwd, 'MyApp.exe')
  const file = `dynwinrt.win32-${process.arch}-msvc.node`
  const bundle = (name, contents) =>
    buildSync({
      stdin: { contents, resolveDir: root },
      // A normal sibling lookup must not be enough for the embedded entry.
      define: name === 'main.cjs' ? { __dirname: JSON.stringify(join(cwd, 'virtual')) } : {},
      platform: 'node',
      format: 'cjs',
      bundle: true,
      outfile: join(cwd, name),
    })
  bundle(
    'main.cjs',
    `const assert = require('node:assert/strict')
     const { dirname, join } = require('node:path')
     const { Worker } = require('node:worker_threads')
     assert.equal(require('node:sea').isSea(), true)
     const runtime = require('@microsoft/dynwinrt')
     const factory = runtime.DynWinRtValue.activationFactory('Windows.Foundation.Uri')
     factory.release()
     assert.equal(runtime.RustStaticBench.uriGetHost('https://example.org/'), 'example.org')
     const worker = new Worker(join(dirname(process.execPath), 'worker.cjs'))
     let result
     worker.once('message', value => { result = value })
     worker.once('exit', code => {
       assert.equal(code, 0)
       assert.equal(result, runtime.getWindowsDirectory())
       console.log('sea-worker-ok')
     })`,
  )
  bundle(
    'worker.cjs',
    `const { parentPort } = require('node:worker_threads')
     const runtime = require('@microsoft/dynwinrt')
     parentPort.postMessage(runtime.getWindowsDirectory())`,
  )
  writeFileSync(join(cwd, 'sea.json'), JSON.stringify({ main: 'main.cjs', output: 'MyApp.exe' }))
  execFileSync(process.execPath, ['--build-sea', 'sea.json'], { cwd, timeout: 60000 })
  unlinkSync(join(cwd, 'main.cjs'))
  unlinkSync(join(cwd, 'sea.json'))
  copyFileSync(join(root, 'dist', file), join(cwd, file))
  assert.match(execFileSync(exe, [], { cwd: tmpdir(), encoding: 'utf8', timeout: 30000 }), /sea-worker-ok/)
})

test('packed consumer resolves types, named ESM, bundled ESM and SEA-style CommonJS', async (t) => {
  const cwd = mkdtempSync(join(tmpdir(), 'dynwinrt-support-'))
  t.after(() => rmSync(cwd, { recursive: true, force: true }))
  const pkg = join(cwd, 'node_modules', '@microsoft', 'dynwinrt')
  mkdirSync(pkg, { recursive: true })
  const pack = (...flags) =>
    JSON.parse(
      execFileSync(
        process.execPath,
        [process.env.npm_execpath, 'pack', '--json', '--pack-destination', cwd, ...flags],
        { cwd: root, encoding: 'utf8' },
      ),
    )[0]
  const files = pack('--dry-run').files.map((f) => f.path)
  for (const file of [
    'winrt-support-v1.cjs',
    'winrt-support-v1.mjs',
    'winrt-support-v1.esm.mjs',
    'winrt-support-v1.d.ts',
  ]) {
    assert.ok(files.includes(`dist/${file}`), file)
  }
  execFileSync('tar', ['-xf', join(cwd, pack().filename), '--strip-components=1', '-C', pkg])
  copyFileSync(join(root, '__test__', 'types', 'winrt-support.mts'), join(cwd, 'consumer.mts'))
  const run = (...args) => execFileSync(process.execPath, args, { cwd, stdio: 'inherit' })
  const typecheck = (...flags) =>
    run(
      require.resolve('typescript/bin/tsc'),
      ...flags,
      '--strict',
      '--skipLibCheck',
      'false',
      '--target',
      'ESNext',
      '--module',
      'NodeNext',
      '--typeRoots',
      join(root, 'node_modules', '@types'),
      'consumer.mts',
    )
  typecheck('--noEmit')
  typecheck('--declaration', '--emitDeclarationOnly')
  const entry = `import { createWinrtSupport, WINRT_SUPPORT_VERSION } from '@microsoft/dynwinrt/winrt-support/v1';
    import * as runtime from '@microsoft/dynwinrt';
    if (WINRT_SUPPORT_VERSION !== 1 || Object.keys(createWinrtSupport(runtime, 1)).length !== 44) throw Error('contract');`
  run('--input-type=module', '-e', entry)
  const bundle = (contents, format = 'esm') =>
    buildSync({
      stdin: { contents, resolveDir: cwd },
      platform: 'node',
      format,
      bundle: true,
      write: false,
    }).outputFiles[0].text
  const versionOnly = bundle(`import { WINRT_SUPPORT_VERSION } from '@microsoft/dynwinrt/winrt-support/v1';
    console.log(WINRT_SUPPORT_VERSION)`)
  assert.doesNotMatch(versionOnly, /createProgressAsync|composeWinRtSubclass|DYNWINRT_SCOPE_DISPOSED/)
  const bundled = bundle(`import { createWinrtSupport } from '@microsoft/dynwinrt/winrt-support/v1';
    import { createRequire } from 'node:module';
    const runtime = createRequire(import.meta.url)('@microsoft/dynwinrt');
    const support = createWinrtSupport(runtime, 1);
    await support.withProjectedLifetimeScope(async () => {
      await Promise.resolve();
      if (runtime.getRuntimeDiagnostics().thread.activeProjectedScopes !== 1) throw Error('bundled scope missing');
    });
    if (runtime.getRuntimeDiagnostics().thread.activeProjectedScopes !== 0) throw Error('bundled scope still active');`)
  writeFileSync(join(cwd, 'bundle.mjs'), bundled)
  run('bundle.mjs')
  const unwrap = `import { unwrapNativeValue } from '@microsoft/dynwinrt/winrt-support/v1';
    import { createRequire } from 'node:module';
    const raw = createRequire(__filename)('@microsoft/dynwinrt').DynWinRtValue.i32(42);
    unwrapNativeValue(raw).release();
    if (raw.toNumber() !== 42) throw Error('lost original value');`
  writeFileSync(join(cwd, 'unwrap.cjs'), bundle(unwrap, 'cjs'))
  run('unwrap.cjs')
  const check = `const raw = runtime.DynWinRtValue.i32(42);
    support.unwrapNativeValue(raw).release();
    if (raw.toNumber() !== 42) throw Error('lost original value');`
  run(
    '--input-type=module',
    '-e',
    `import * as support from '@microsoft/dynwinrt/winrt-support/v1';
    import * as runtime from '@microsoft/dynwinrt'; ${check}`,
  )
  const consumer = `const support = require('@microsoft/dynwinrt/winrt-support/v1');
    const runtime = require('@microsoft/dynwinrt'); ${check}`
  run('-e', consumer)
  assert.doesNotMatch(
    readFileSync(join(pkg, 'dist', 'winrt-support-v1.cjs'), 'utf8'),
    /require\(['"]\.\/(?:winrt|index)\.js['"]\)/,
  )
  const { metafile } = await build({
    stdin: { contents: consumer, resolveDir: cwd },
    platform: 'node',
    bundle: true,
    metafile: true,
    outfile: join(cwd, 'external.cjs'),
    // esbuild's external array also excludes subpaths, which would skip the shim.
    plugins: [
      {
        name: 'external-runtime-only',
        setup(build) {
          build.onResolve({ filter: /^@microsoft\/dynwinrt$/ }, ({ path }) => ({ path, external: true }))
        },
      },
    ],
  })
  const inputs = Object.keys(metafile.inputs).join('\n')
  assert.match(inputs, /dist\/winrt-support-v1\.cjs/)
  assert.doesNotMatch(inputs, /dist\/(?:winrt\.js|native-loader\.cjs)|\.node$/m)
  run('external.cjs')
  run(
    '--input-type=module',
    '-e',
    `
    import { createRequire } from 'node:module';
    import { createWinrtSupport } from '@microsoft/dynwinrt/winrt-support/v1';
    const require = createRequire(import.meta.url);
    if (createWinrtSupport !== require('@microsoft/dynwinrt/winrt-support/v1').createWinrtSupport) throw Error('identity');
    if (Object.keys(require.cache).some(path => path.endsWith('.node'))) throw Error('eager addon load');`,
  )
  unlinkSync(join(pkg, 'dist', 'winrt-support-v1.mjs'))
  unlinkSync(join(pkg, 'dist', 'winrt-support-v1.esm.mjs'))
  run(
    '-e',
    `const s = require('@microsoft/dynwinrt/winrt-support/v1');
    s.createWinrtSupport(require('@microsoft/dynwinrt'), 1).createProjectedLifetimeScope().dispose()`,
  )
})
