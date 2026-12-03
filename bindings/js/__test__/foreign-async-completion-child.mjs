// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import createOwnerAsync from './fixtures/owner-async.cjs'

const mode = process.argv[2]
assert.ok(mode === 'sta' || mode === 'sta-winui-queue' || mode === 'mta', `Unexpected mode: ${mode}`)

const require = createRequire(import.meta.url)
const runtime = require(process.env.DYNWINRT_TEST_RUNTIME ?? '../dist/index.js')
const {
  DynWinRtMethodSig,
  DynWinRtType,
  WinGuid,
  registerWinuiDispatcherQueue,
  roInitialize,
  unregisterWinuiDispatcherQueue,
  winrtImplementationTestInvokeAsyncHandlerForeign,
} = runtime

assert.equal(typeof winrtImplementationTestInvokeAsyncHandlerForeign, 'function')

roInitialize(mode === 'mta' ? 1 : 0)

const stringableIid = WinGuid.parse('96369f54-8eb6-48f0-abce-c1b211e627c3')
const stringableType = DynWinRtType.registerInterface(
  'Windows.Foundation.IStringableForeignAsync',
  stringableIid,
).addMethod('ToString', new DynWinRtMethodSig().addOut(DynWinRtType.hstring()))

if (mode === 'sta-winui-queue') {
  registerWinuiDispatcherQueue()
}

const fixtures = [
  createOwnerAsync(runtime, { kind: 'action' }),
  createOwnerAsync(runtime, { kind: 'actionWithProgress' }),
  createOwnerAsync(runtime, { kind: 'operationString', resultText: `foreign-string-${mode}` }),
  createOwnerAsync(runtime, { kind: 'operationObject', resultText: `foreign-object-${mode}` }),
  createOwnerAsync(runtime, { kind: 'operationWithProgress', resultText: `foreign-progress-${mode}` }),
  createOwnerAsync(runtime, { kind: 'action', fail: true }),
  createOwnerAsync(runtime, { kind: 'operationString', fail: true }),
]
const lateFixtures =
  mode === 'sta-winui-queue'
    ? [
        createOwnerAsync(runtime, { kind: 'action', fail: true }),
        createOwnerAsync(runtime, { kind: 'operationObject', resultText: 'foreign-late-non-agile' }),
      ]
    : []

try {
  const [action, actionProgress, opString, opObject, opProgress, failingAction, failingOp] = fixtures
  const actionPromise = action.operation.toPromise()
  const actionProgressPromise = actionProgress.operation.toPromise()
  const opStringPromise = opString.operation.toPromise()
  const opObjectPromise = opObject.operation.toPromise()
  const opProgressPromise = opProgress.operation.toPromise()
  const failingActionPromise = assert.rejects(failingAction.operation.toPromise(), /0x80004005/i)
  const failingOpPromise = assert.rejects(failingOp.operation.toPromise(), /0x80004005/i)

  const latePromises =
    mode === 'sta-winui-queue'
      ? [assert.rejects(lateFixtures[0].operation.toPromise(), /0x80004005/i), lateFixtures[1].operation.toPromise()]
      : []

  // Fire every completion handler from a real background MTA OS thread.
  // GetResults must NOT execute on that foreign thread (which would return
  // RPC_E_WRONG_THREAD); it must run once on this owning JS thread.
  for (const fixture of fixtures) {
    assert.ok(fixture.handler, 'toPromise must register a Completed handler')
    const status = fixture.markCompleted()
    winrtImplementationTestInvokeAsyncHandlerForeign(fixture.handler, fixture.completedHandlerIid, status)
    assert.equal(fixture.resultCalls, 0)
  }

  if (mode === 'sta-winui-queue') {
    unregisterWinuiDispatcherQueue()
    for (const fixture of fixtures) {
      assert.equal(fixture.resultCalls, 1)
    }
    for (const fixture of lateFixtures) {
      assert.equal(fixture.resultCalls, 0)
      const status = fixture.markCompleted()
      winrtImplementationTestInvokeAsyncHandlerForeign(fixture.handler, fixture.completedHandlerIid, status)
    }
  }

  assert.equal((await actionPromise).toNumber(), 0)
  assert.equal((await actionProgressPromise).toNumber(), 0)
  assert.equal((await opStringPromise).toString(), `foreign-string-${mode}`)
  const nonAgileResult = await opObjectPromise
  assert.equal(stringableType.method(6).getString(nonAgileResult), `foreign-object-${mode}`)
  nonAgileResult.release()
  assert.equal((await opProgressPromise).toString(), `foreign-progress-${mode}`)
  await failingActionPromise
  await failingOpPromise

  for (const fixture of fixtures) {
    assert.equal(fixture.resultCalls, 1)
  }

  if (mode === 'sta-winui-queue') {
    await latePromises[0]
    const lateNonAgile = await latePromises[1]
    assert.equal(stringableType.method(6).getString(lateNonAgile), 'foreign-late-non-agile')
    lateNonAgile.release()
    for (const fixture of lateFixtures) {
      assert.equal(fixture.resultCalls, 1)
    }
  }
} finally {
  for (const fixture of [...fixtures, ...lateFixtures]) {
    fixture.dispose()
  }
}

console.log(`foreign-async-${mode}-ok`)
