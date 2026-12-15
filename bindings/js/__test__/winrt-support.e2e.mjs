// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { copyFileSync, mkdirSync, mkdtempSync, rmSync, unlinkSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { buildSync } from 'esbuild'
import * as esm from '../dist/winrt-support-v1.mjs'

const root = fileURLToPath(new URL('..', import.meta.url))
const require = createRequire(join(root, 'package.json'))
const runtime = require('@microsoft/dynwinrt')
const cjs = require('@microsoft/dynwinrt/winrt-support/v1')
const create = () => cjs.createWinrtSupport(runtime, 1)

test('support is not part of the runtime root', () => {
  const baseline = `
    AsyncStatus DynWinRTArray DynWinRTMethodHandle DynWinRTMethodSig DynWinRTStruct DynWinRTType DynWinRTValue
    DynWinRtApartment DynWinRtArray DynWinRtCompositionOwner DynWinRtDelegate DynWinRtDelegateMethod
    DynWinRtElementFactory DynWinRtImplementation DynWinRtImplementationHandle DynWinRtInterfacePlan
    DynWinRtMethodHandle DynWinRtMethodSig DynWinRtStruct DynWinRtType DynWinRtValue DynWinRtWinAppSdkContext
    MutableObjectValueView ObjectValueView PropertyType RO_INIT_MULTITHREADED RO_INIT_SINGLETHREADED RustStaticBench
    StaticObj StaticUri WINRT_EPOCH_OFFSET_TICKS WINRT_TICKS_PER_MILLISECOND WINRT_TICKS_PER_SECOND
    WinAppSdkInitializeOptions WinGUID WinGuid WinRtPropertyValue addComponentDllDirectory componentDllDirectories
    dateToWinrtDateTime enterRoApartment enterWinappsdk getComputerName getDisplayIdFromMonitor getIconFromIconId
    getIconIdFromIcon getMonitorFromDisplayId getWinappsdkResourcePriPath getWindowFromWindowId getWindowIdFromWindow
    getWindowsDirectory hasPackageIdentity initWinappsdk initializeWithWindow isTypedPropertyValue msToWinrtTimeSpan
    objectValueView rawGetI32 rawGetString registerWinuiDispatcherQueue roInitialize roUninitialize sameWinrtObject
    shutdownWinappsdk toWinrtObject toWinrtObjectWithOwnership typedPropertyValue unboxObject unregisterWinuiDispatcherQueue
    winrtDateTimeToDate winrtDateTimeToEpochMs winrtTimeSpanToMs withByteView`
  assert.deepEqual(Object.keys(runtime).sort(), baseline.trim().split(/\s+/).sort())
})

test('both entries check the actual addon against the generated contract', () => {
  assert.deepEqual({ ...esm }, cjs)
  for (const api of [cjs, esm]) {
    assert.deepEqual(Object.keys(api).sort(), ['WINRT_SUPPORT_VERSION', 'createWinrtSupport', 'requireWinrtSupport'])
    assert.equal(api.WINRT_SUPPORT_VERSION, 1)
    api.requireWinrtSupport(runtime, 1, [
      'array-release',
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
    const stale = { ...runtime, DynWinRtStruct: class {} }
    assert.throws(
      () => api.createWinrtSupport(stale, 1, ['delegate-structs']),
      /DynWinRtStruct.prototype.release.*\.node/,
    )
    assert.throws(() => api.createWinrtSupport({}, 1), /DynWinRtValue.prototype.release.*\.node/)
    const legacy = {
      ...runtime,
      DynWinRtMethodHandle: class {
        invoke() {}
        invokeAll() {}
      },
    }
    api.requireWinrtSupport(legacy, 1)
    assert.throws(() => api.requireWinrtSupport(legacy, 1, ['full-methods']), /full method handle/)
  }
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
  assert.throws(() => outer.dispose(), { code: a.ProjectedLifetimeErrorCode.SCOPE_LIFO_VIOLATION })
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

test('packed consumer resolves types, named ESM, bundled ESM and SEA-style CommonJS', (t) => {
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
    if (WINRT_SUPPORT_VERSION !== 1 || Object.keys(createWinrtSupport(runtime, 1)).length !== 43) throw Error('contract');`
  run('--input-type=module', '-e', entry)
  const bundle = (contents) =>
    buildSync({
      stdin: { contents, resolveDir: cwd },
      platform: 'node',
      format: 'esm',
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
    await support.withProjectedLifetimeScope(async () => { await Promise.resolve() });`)
  writeFileSync(join(cwd, 'bundle.mjs'), bundled)
  run('bundle.mjs')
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
