// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import test from 'ava'
import { AsyncLocalStorage } from 'node:async_hooks'
import { spawnSync } from 'node:child_process'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'

import {
  DynWinRtArray,
  DynWinRtInterfacePlan,
  DynWinRtMethodSig,
  DynWinRtStruct,
  DynWinRtType,
  DynWinRtValue,
  WinGuid,
  roInitialize,
} from '../dist/winrt.js'
import { DynCom } from '../dist/com-unsafe.js'

roInitialize(1)

const runtimePath = fileURLToPath(new URL('../dist/winrt.js', import.meta.url))
const testRuntime = createRequire(import.meta.url)(runtimePath)
const hasTestHooks = typeof testRuntime.TestComposablePanelFixture === 'function'

const E_ACCESSDENIED = 0x80070005 | 0
const E_FAIL = 0x80004005 | 0
const E_INVALIDARG = 0x80070057 | 0
const RPC_E_WRONG_THREAD = 0x8001010e | 0
const RO_E_CLOSED = 0x80000013 | 0

const sizeType = DynWinRtType.structType('Windows.Foundation.Size', [DynWinRtType.f32(), DynWinRtType.f32()])
const i32Array = DynWinRtType.arrayType(DynWinRtType.i32())

function makeSize(width: number, height: number): DynWinRtValue {
  const s = DynWinRtStruct.create(sizeType)
  try {
    s.setF32(0, width)
    s.setF32(1, height)
    return s.toValue()
  } finally {
    s.release()
  }
}

function readSize(value: DynWinRtValue): [number, number] {
  const s = value.asStruct()
  try {
    return [s.getF32(0), s.getF32(1)]
  } finally {
    s.release()
  }
}

function buildPanelInterfaces() {
  const TestComposablePanelFixture = testRuntime.TestComposablePanelFixture
  const iidPanel: WinGuid = TestComposablePanelFixture.iidPanel()
  const iidOverrides: WinGuid = TestComposablePanelFixture.iidOverrides()
  const iidFactory: WinGuid = TestComposablePanelFixture.iidFactory()

  const panelType = DynWinRtType.registerInterface('Tests.IPanel', iidPanel)
    .addMethod('get_Tag', new DynWinRtMethodSig().addOut(DynWinRtType.hstring()))
    .addMethod('TriggerMeasure', new DynWinRtMethodSig().addIn(sizeType).addOut(sizeType))
    .addMethod('TriggerArrange', new DynWinRtMethodSig().addIn(sizeType).addOut(sizeType))
    .addMethod('TriggerApplyTemplate', new DynWinRtMethodSig())
    .addMethod(
      'TriggerGoToState',
      new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addIn(DynWinRtType.boolType()).addOut(DynWinRtType.boolType()),
    )
    .addMethod(
      'TriggerSlot15',
      new DynWinRtMethodSig().addIn(DynWinRtType.i32()).addIn(DynWinRtType.hstring()).addOut(DynWinRtType.hstring()),
    )
    .addMethod('TriggerTransformArray', new DynWinRtMethodSig().addIn(i32Array).addOut(i32Array))
    .addMethod('TriggerEchoObject', new DynWinRtMethodSig().addIn(DynWinRtType.object()).addOut(DynWinRtType.object()))

  const factoryType = DynWinRtType.registerInterface('Tests.IPanelFactory', iidFactory)
    .addMethod(
      'CreateInstance',
      new DynWinRtMethodSig().addIn(DynWinRtType.object()).addOut(DynWinRtType.object()).addOut(DynWinRtType.object()),
    )
    .addMethod(
      'CreateInstanceWithTag',
      new DynWinRtMethodSig()
        .addIn(DynWinRtType.hstring())
        .addIn(DynWinRtType.object())
        .addOut(DynWinRtType.object())
        .addOut(DynWinRtType.object()),
    )

  const overridesPlan = DynWinRtInterfacePlan.create(
    'Tests.IPanelOverrides',
    DynWinRtType.interface(iidOverrides),
    [
      { name: 'MeasureOverride', vtableIndex: 6, signature: new DynWinRtMethodSig().addIn(sizeType).addOut(sizeType) },
      { name: 'ArrangeOverride', vtableIndex: 7, signature: new DynWinRtMethodSig().addIn(sizeType).addOut(sizeType) },
      { name: 'OnApplyTemplate', vtableIndex: 8, signature: new DynWinRtMethodSig() },
      {
        name: 'GoToElementStateCore',
        vtableIndex: 9,
        signature: new DynWinRtMethodSig()
          .addIn(DynWinRtType.hstring())
          .addIn(DynWinRtType.boolType())
          .addOut(DynWinRtType.boolType()),
      },
      { name: 'Reserved10', vtableIndex: 10, signature: new DynWinRtMethodSig().addOut(DynWinRtType.i32()) },
      { name: 'Reserved11', vtableIndex: 11, signature: new DynWinRtMethodSig().addOut(DynWinRtType.i32()) },
      { name: 'Reserved12', vtableIndex: 12, signature: new DynWinRtMethodSig().addOut(DynWinRtType.i32()) },
      { name: 'Reserved13', vtableIndex: 13, signature: new DynWinRtMethodSig().addOut(DynWinRtType.i32()) },
      { name: 'Reserved14', vtableIndex: 14, signature: new DynWinRtMethodSig().addOut(DynWinRtType.i32()) },
      {
        name: 'FormatAtSlot15',
        vtableIndex: 15,
        signature: new DynWinRtMethodSig()
          .addIn(DynWinRtType.i32())
          .addIn(DynWinRtType.hstring())
          .addOut(DynWinRtType.hstring()),
      },
      { name: 'TransformArray', vtableIndex: 16, signature: new DynWinRtMethodSig().addIn(i32Array).addOut(i32Array) },
      {
        name: 'EchoObject',
        vtableIndex: 17,
        signature: new DynWinRtMethodSig().addIn(DynWinRtType.object()).addOut(DynWinRtType.object()),
      },
      {
        name: 'FillAndSplit',
        vtableIndex: 18,
        signature: new DynWinRtMethodSig()
          .addOut(DynWinRtType.i32())
          .addOutFill(i32Array)
          .addIn(DynWinRtType.i32())
          .addOut(DynWinRtType.boolType()),
      },
    ],
  )

  return { iidPanel, iidOverrides, iidFactory, panelType, factoryType, overridesPlan }
}

test('bindSlot validates slot bounds and binds private handles independent of global IID registry', (t) => {
  const sig = new DynWinRtMethodSig().addOut(DynWinRtType.i32())
  t.throws(() => sig.bindSlot(5), { message: /must be >= 6/ })
  t.throws(() => sig.bindSlot(-1), { message: /non-negative|vtableIndex/i })
  const handle = sig.bindSlot(6)
  t.is(typeof handle.invokeAll, 'function')
})

test('castBase rejects identity and marshaling IIDs fail-closed', (t) => {
  if (!hasTestHooks) {
    t.pass()
    return
  }
  const { factoryType } = buildPanelInterfaces()
  const fixture = new testRuntime.TestComposablePanelFixture(true, false)
  const { value, owner } = factoryType.method(6).invokeComposed(fixture.factory(), [], 0, 0, 1, false)
  t.is(owner, null)
  try {
    for (const forbidden of [
      '00000000-0000-0000-0000-000000000000', // zero
      '00000000-0000-0000-c000-000000000046', // IUnknown
      'af86e2e0-b12d-4c6a-9c5a-d7aa65101e90', // IInspectable
      '00000038-0000-0000-c000-000000000046', // IWeakReferenceSource
      '94ea2b94-e9cc-49e0-c0ff-ee64ca8f5b90', // IAgileObject
      '00000003-0000-0000-c000-000000000046', // IMarshal
    ]) {
      const err = t.throws(() => value.castBase(WinGuid.parse(forbidden))) as Error & { hresult?: number }
      t.is(err.hresult, E_INVALIDARG)
    }
  } finally {
    value.release()
  }
  t.is(fixture.innerDrops, 1)
})

test('protected-only factory rejects null outer and succeeds with GenericOuter and DynamicOuter', (t) => {
  if (!hasTestHooks) {
    t.pass()
    return
  }
  const { iidOverrides, panelType, factoryType, overridesPlan } = buildPanelInterfaces()
  const fixture = new testRuntime.TestComposablePanelFixture(true, true)

  // Direct call with null outer must fail with E_ACCESSDENIED.
  const directErr = t.throws(() =>
    factoryType.method(6).invokeAll(fixture.factory(), [DynWinRtValue.nullValue()]),
  ) as Error & { hresult?: number }
  t.is(directErr.hresult, E_ACCESSDENIED)

  // Composed without overrides uses GenericOuter (owner === null).
  const generic = factoryType
    .method(7)
    .invokeComposed(fixture.factory(), [DynWinRtValue.hstring('generic-tag')], 1, 0, 1, false)
  t.is(generic.owner, null)
  t.is(panelType.method(6).getString(generic.value), 'generic-tag')
  const genericMeasure = panelType.method(7).invoke(generic.value, [makeSize(40, 20)])
  t.deepEqual(readSize(genericMeasure), [20, 10])
  generic.value.release()
  t.is(fixture.innerDrops, 1)

  // Composed with overrides uses DynamicOuter, calls overrides, forwards un-overridden slots,
  // supports super() via castBase + private bindSlot, and preserves ALS.
  const als = new AsyncLocalStorage<string>()
  const baseMeasureSlot = new DynWinRtMethodSig().addIn(sizeType).addOut(sizeType).bindSlot(6)
  const baseFillSplitSlot = new DynWinRtMethodSig()
    .addOut(DynWinRtType.i32())
    .addOutFill(i32Array)
    .addIn(DynWinRtType.i32())
    .addOut(DynWinRtType.boolType())
    .bindSlot(18)

  let alsObserved: string | undefined
  let composedVal: DynWinRtValue | null = null
  const result = als.run('compose-als', () =>
    factoryType.method(7).invokeComposed(
      fixture.factory(),
      [DynWinRtValue.hstring('dyn-tag')],
      1,
      0,
      1,
      false,
      [{ plan: overridesPlan, overriddenSlots: [6, 15, 16, 17] }],
      (_ifaceIdx, slot, args) => {
        if (slot === 6) {
          alsObserved = als.getStore()
          const base = composedVal!.castBase(iidOverrides)
          try {
            const [baseOut] = baseMeasureSlot.invokeAll(base, [args[0]])
            const [bw, bh] = readSize(baseOut)
            return [makeSize(bw + 10, bh + 5)]
          } finally {
            base.release()
          }
        }
        if (slot === 15) {
          return [DynWinRtValue.hstring(`ovr:${args[0].toNumber()}:${args[1].toString()}`)]
        }
        if (slot === 16) {
          const vals = args[0].asArray().toI32Vec().map((v) => v * 3)
          return [DynWinRtArray.fromI32Values(vals).toValue()]
        }
        if (slot === 17) {
          const identity = args[0].identityRaw()
          args[0].release()
          t.is(identity, composedVal!.identityRaw())
          return [composedVal!]
        }
        throw new Error(`unexpected slot ${slot}`)
      },
    ),
  )
  composedVal = result.value
  t.truthy(result.owner)
  t.is(result.owner!.isClosed, false)
  t.is(result.owner!.isAlive, true)

  // Non-agile blocking even though inner exposes IAgileObject + IMarshal!
  const probe = testRuntime.winrtCompositionTestProbeInterfaces(result.value)
  t.is(probe.hasAgileObject, false)
  t.is(probe.hasMarshal, false)
  t.is(probe.hasWeakReferenceSource, true)
  t.is(probe.foreignWeakResolveHresult, RPC_E_WRONG_THREAD)

  // Overridden slot 6 (MeasureOverride) calls super via castBase + preserves ALS.
  const outMeasure = panelType.method(7).invoke(result.value, [makeSize(80, 40)])
  t.deepEqual(readSize(outMeasure), [50, 25])
  t.is(alsObserved, 'compose-als')
  t.is(fixture.baseMeasureCalls, 2)

  // Un-overridden slots 7 & 8 forward directly to inner via libffi.
  const outArrange = panelType.method(8).invoke(result.value, [makeSize(10, 20)])
  t.deepEqual(readSize(outArrange), [11, 22])
  t.is(fixture.baseArrangeCalls, 1)
  panelType.method(9).invoke(result.value, [])
  t.is(fixture.baseApplyTemplateCalls, 1)

  // High slot 15 + array slot 16 + object slot 17.
  const s15 = panelType.method(11).invoke(result.value, [DynWinRtValue.i32(7), DynWinRtValue.hstring('hi')])
  t.is(s15.toString(), 'ovr:7:hi')
  const arrOut = panelType.method(12).invoke(result.value, [DynWinRtArray.fromI32Values([2, 4]).toValue()])
  t.deepEqual(arrOut.asArray().toI32Vec(), [6, 12])
  const echoed = panelType.method(13).invoke(result.value, [result.value])
  t.is(echoed.identityRaw(), result.value.identityRaw())
  echoed.release()

  // Interleaved Out + OutFill + In via castBase + bindSlot(18).
  const base18 = result.value.castBase(iidOverrides)
  try {
    const fillBuf = DynWinRtArray.fromI32Values([0, 0, 0]).toValue()
    const [outCount, filled, ok] = baseFillSplitSlot.invokeAll(base18, [fillBuf, DynWinRtValue.i32(5)])
    t.is(outCount.toNumber(), 3)
    t.deepEqual(filled.asArray().toI32Vec(), [0, 5, 10])
    t.is(ok.toBool(), true)
  } finally {
    base18.release()
  }

  // Deterministic Symbol.dispose on owner disconnects callbacks -> RO_E_CLOSED!
  if (typeof Symbol.dispose === 'symbol') {
    const disposable = result.owner as unknown as { [Symbol.dispose]: () => void }
    disposable[Symbol.dispose]()
  } else {
    result.owner!.dispose()
  }
  t.is(result.owner!.isClosed, true)
  const closedErr = t.throws(() => panelType.method(7).invoke(result.value, [makeSize(1, 1)])) as Error & {
    hresult?: number
  }
  t.is(closedErr.hresult, RO_E_CLOSED)

  result.value.release()
  t.is(result.owner!.isAlive, false)
  t.is(fixture.innerDrops, 2)
})

test('invokeComposed rejects agile=true with overrides, async/generator callbacks, Classic COM payloads, and Promise/thenable results', (t) => {
  if (!hasTestHooks) {
    t.pass()
    return
  }
  const { panelType, factoryType, overridesPlan } = buildPanelInterfaces()
  const fixture = new testRuntime.TestComposablePanelFixture(true, false)

  // agile: true with non-empty overrides must fail closed.
  t.throws(
    () =>
      factoryType
        .method(6)
        .invokeComposed(fixture.factory(), [], 0, 0, 1, true, [{ plan: overridesPlan, overriddenSlots: [8] }], () => []),
    { message: /owner-thread only/i },
  )

  // Callback without overrides fails closed.
  t.throws(
    () => factoryType.method(6).invokeComposed(fixture.factory(), [], 0, 0, 1, false, [], () => []),
    { message: /callback cannot be supplied/i },
  )

  // Async and generator callbacks rejected eagerly.
  t.throws(
    () =>
      factoryType
        .method(6)
        .invokeComposed(
          fixture.factory(),
          [],
          0,
          0,
          1,
          false,
          [{ plan: overridesPlan, overriddenSlots: [8] }],
          (async () => []) as unknown as () => DynWinRtValue[],
        ),
    { message: /synchronous/i },
  )
  function* gen() {
    yield []
  }
  t.throws(
    () =>
      factoryType
        .method(6)
        .invokeComposed(
          fixture.factory(),
          [],
          0,
          0,
          1,
          false,
          [{ plan: overridesPlan, overriddenSlots: [8] }],
          gen as unknown as () => DynWinRtValue[],
        ),
    { message: /synchronous/i },
  )

  // Classic COM payload rejected as factory or argument.
  const bstr = DynCom.bstr('not winrt')
  try {
    t.throws(() => factoryType.method(6).invokeComposed(bstr, [], 0, 0, 1, false), {
      message: /Classic COM payload/,
    })
  } finally {
    bstr.release()
  }

  // Runtime errors: thrown Error -> E_FAIL, thrown error with failing .hresult -> preserved HRESULT,
  // rejected Promise & thenable -> E_FAIL with zero unhandledRejection.
  let unhandled = 0
  const onUnhandled = () => {
    unhandled += 1
  }
  process.on('unhandledRejection', onUnhandled)
  t.teardown(() => process.off('unhandledRejection', onUnhandled))

  const cases: Array<[() => unknown, number, RegExp]> = [
    [
      () => {
        throw new Error('plain override boom')
      },
      E_FAIL,
      /plain override boom/,
    ],
    [
      () => {
        const e = new Error('access denied from override') as Error & { hresult?: number }
        e.hresult = E_ACCESSDENIED
        throw e
      },
      E_ACCESSDENIED,
      /access denied from override/,
    ],
    [() => Promise.reject(new Error('rejected promise')), E_FAIL, /Promise\/thenable/],
    // oxlint-disable-next-line unicorn/no-thenable -- Deliberately testing thenable rejection.
    [() => ({ then() {} }), E_FAIL, /Promise\/thenable/],
  ]

  for (const [cb, expectedHr, expectedMsg] of cases) {
    const { value, owner } = factoryType
      .method(6)
      .invokeComposed(
        fixture.factory(),
        [],
        0,
        0,
        1,
        false,
        [{ plan: overridesPlan, overriddenSlots: [8] }],
        cb as () => DynWinRtValue[],
      )
    try {
      const err = t.throws(() => panelType.method(9).invoke(value, [])) as Error & { hresult?: number }
      t.is(err.hresult, expectedHr)
      t.regex(owner!.takeError() ?? '', expectedMsg)
      t.is(owner!.takeError(), null)
    } finally {
      owner!.dispose()
      value.release()
    }
  }
  t.is(unhandled, 0)
})

test('composition retention, cycle disposal, worker teardown, and natural exit stay leak- and UAF-free', (t) => {
  if (!hasTestHooks) {
    t.pass()
    return
  }
  const child = fileURLToPath(new URL('./winrt-composition-child.mjs', import.meta.url))
  for (const mode of ['worker-teardown', 'cycle-dispose', 'retention', 'natural-exit', 'apartment-drain']) {
    const result = spawnSync(process.execPath, ['--expose-gc', child, mode], {
      encoding: 'utf8',
      env: { ...process.env, DYNWINRT_TEST_RUNTIME: runtimePath },
      timeout: 30_000,
    })
    t.is(
      result.status,
      0,
      `composition child (${mode}) failed:\nstdout:\n${result.stdout}\nstderr:\n${result.stderr}`,
    )
    t.regex(result.stdout, new RegExp(`winrt-composition-${mode}-ok`))
  }
})
