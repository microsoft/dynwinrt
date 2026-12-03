// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import createOwnerAsync from './fixtures/owner-async.cjs'

const require = createRequire(import.meta.url)
const runtime = require(process.env.DYNWINRT_TEST_RUNTIME ?? '../dist/winrt.js')
const { DynWinRtMethodSig, DynWinRtType, DynWinRtValue, WinGuid, roInitialize } = runtime

roInitialize(0)

const staticsIid = WinGuid.parse('5984c710-daf2-43c8-8bb4-a4d3eacfd03f')
const storageFileIid = WinGuid.parse('fa3f6186-4214-428c-a64c-14c9ac7315ea')
const storageFileType = DynWinRtType.runtimeClass(
  'Windows.Storage.StorageFile',
  DynWinRtType.interface(storageFileIid),
)
const staticsType = DynWinRtType.registerInterface('IStorageFileStaticsStaAsyncTest', staticsIid).addMethod(
  'GetFileFromPathAsync',
  new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.iAsyncOperation(storageFileType)),
)
const statics = DynWinRtValue.activationFactory('Windows.Storage.StorageFile').cast(staticsIid)
const operation = staticsType
  .methodByName('GetFileFromPathAsync')
  .invoke(statics, [DynWinRtValue.hstring(process.execPath)])

const file = await operation.toPromise()
file.cast(storageFileIid)

// Owner-thread WinRT actions and data-returning operations must also run
// GetResults on this STA thread without any registered WinUI DispatcherQueue.
const stringableIid = WinGuid.parse('96369f54-8eb6-48f0-abce-c1b211e627c3')
const stringableType = DynWinRtType.registerInterface(
  'Windows.Foundation.IStringableStaAsync',
  stringableIid,
).addMethod('ToString', new DynWinRtMethodSig().addOut(DynWinRtType.hstring()))

const ownerFixtures = [
  createOwnerAsync(runtime, { kind: 'action', completed: true }),
  createOwnerAsync(runtime, { kind: 'actionWithProgress', completed: true }),
  createOwnerAsync(runtime, { kind: 'operationString', completed: true, resultText: 'sta-string' }),
  createOwnerAsync(runtime, { kind: 'operationObject', completed: true, resultText: 'sta-non-agile-object' }),
  createOwnerAsync(runtime, { kind: 'operationWithProgress', completed: true, resultText: 'sta-progress-string' }),
  createOwnerAsync(runtime, { kind: 'action', fail: true }),
  createOwnerAsync(runtime, { kind: 'operationString', fail: true }),
]
try {
  const [action, actionProgress, opString, opObject, opProgress, failingAction, failingOp] = ownerFixtures
  const actionPromise = action.operation.toPromise()
  const actionProgressPromise = actionProgress.operation.toPromise()
  const opStringPromise = opString.operation.toPromise()
  const opObjectPromise = opObject.operation.toPromise()
  const opProgressPromise = opProgress.operation.toPromise()
  const failingActionPromise = assert.rejects(failingAction.operation.toPromise(), /0x80004005/i)
  const failingOpPromise = assert.rejects(failingOp.operation.toPromise(), /0x80004005/i)

  for (const fixture of ownerFixtures) {
    assert.equal(fixture.resultCalls, 0)
  }
  failingAction.finish()
  failingOp.finish()

  assert.equal((await actionPromise).toNumber(), 0)
  assert.equal((await actionProgressPromise).toNumber(), 0)
  assert.equal((await opStringPromise).toString(), 'sta-string')
  const nonAgileResult = await opObjectPromise
  assert.equal(stringableType.method(6).getString(nonAgileResult), 'sta-non-agile-object')
  nonAgileResult.release()
  assert.equal((await opProgressPromise).toString(), 'sta-progress-string')
  await failingActionPromise
  await failingOpPromise

  for (const fixture of ownerFixtures) {
    assert.equal(fixture.resultCalls, 1)
  }
} finally {
  for (const fixture of ownerFixtures) {
    fixture.dispose()
  }
}

console.log('sta-async-ok')
