// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { Worker } from 'node:worker_threads'

const require = createRequire(import.meta.url)
const {
  DynWinRtMethodSig,
  DynWinRtType,
  DynWinRtValue,
  WinGuid,
  getRuntimeDiagnostics,
  roInitialize,
} = require('../dist/winrt.js')
const { DynWin32, DynWin32Function } = require('../dist/win32-unsafe.js')

const getApartmentType = DynWin32Function.bind({
  dll: 'combase.dll',
  entryPoint: 'CoGetApartmentType',
  parameters: [
    { type: 'i32', direction: 'out' },
    { type: 'i32', direction: 'out' },
  ],
  returnType: 'i32',
})

function apartment() {
  const result = getApartmentType.invoke([])
  const outputs = result.outputs
  return {
    hr: DynWin32.toNumber(result.returnValue),
    type: DynWin32.toNumber(outputs[0]),
    qualifier: DynWin32.toNumber(outputs[1]),
  }
}

// Neither importing the addon nor taking a snapshot may initialize COM.
assert.equal(apartment().hr, -2147221008) // CO_E_NOTINITIALIZED
assert.equal(getRuntimeDiagnostics().thread.managedApartmentDepth, 0)
assert.equal(apartment().hr, -2147221008) // CO_E_NOTINITIALIZED

const factoryIid = WinGuid.parse('44a9796f-723e-4fdf-a218-033e75b0c084')
const uriIid = WinGuid.parse('9e365e57-48b2-4160-956f-c7385120bbfc')
const factoryType = DynWinRtType.registerInterface('ImplicitMtaUriFactory', factoryIid).addMethod(
  'CreateUri',
  new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.object()),
)
const uriType = DynWinRtType.registerInterface('ImplicitMtaUri', uriIid).addMethod(
  'get_AbsoluteUri',
  new DynWinRtMethodSig().addOut(DynWinRtType.hstring()),
)

// First WinRT call lazily initializes implicit MTA without roInitialize(1).
const factory = DynWinRtValue.activationFactory('Windows.Foundation.Uri').cast(factoryIid)
assert.deepEqual(apartment(), { hr: 0, type: 1, qualifier: 1 }) // APTTYPE_MTA, IMPLICIT_MTA

const uri = factoryType
  .method(6)
  .invoke(factory, [DynWinRtValue.hstring('https://example.com/js-implicit')])
  .cast(uriIid)
assert.equal(uriType.method(6).getString(uri), 'https://example.com/js-implicit')

const buffer = DynWinRtValue.fromBuffer(Buffer.from('js-implicit'))
assert.equal(Buffer.from(buffer.toBuffer()).toString('utf8'), 'js-implicit')
buffer.release()

// A worker thread can also call WinRT without roInitialize(1).
const workerHost = await new Promise((resolve, reject) => {
  const worker = new Worker(
    `
    const { parentPort } = require('node:worker_threads');
    const { DynWinRtValue } = require(${JSON.stringify(require.resolve('../dist/winrt.js'))});
    const fac = DynWinRtValue.activationFactory('Windows.Foundation.Uri');
    parentPort.postMessage(!fac.isNull());
    fac.release();
    `,
    { eval: true },
  )
  worker.once('message', resolve)
  worker.once('error', reject)
  worker.once('exit', (code) => {
    if (code !== 0) reject(new Error(`worker exited with ${code}`))
  })
})
assert.equal(workerHost, true)

// Calling roInitialize(0) (STA) later on the same thread succeeds because
// CoIncrementMTAUsage did not lock the thread into an explicit MTA.
roInitialize(0)
const staApartment = apartment()
assert.equal(staApartment.hr, 0)
assert.ok(staApartment.type === 0 || staApartment.type === 3, JSON.stringify(staApartment))
assert.equal(uriType.method(6).getString(uri), 'https://example.com/js-implicit')

uri.release()
factory.release()
console.log('js-implicit-mta-ok')
