// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import fs from 'node:fs'
import { createServer } from 'node:http'
import { setImmediate } from 'node:timers/promises'
import {
  DynWinRtDelegate,
  DynWinRtMethodSig,
  DynWinRtType,
  DynWinRtValue,
  WinGuid,
  roInitialize,
} from '../dist/winrt.js'

// Wait for the parent to close the read end of our stderr pipe before proceeding.
const signal = await new Promise((resolve, reject) => {
  let chunks = ''
  process.stdin.setEncoding('utf8')
  process.stdin.on('data', (chunk) => {
    chunks += chunk
  })
  process.stdin.on('end', () => resolve(chunks))
  process.stdin.on('error', reject)
})
assert.ok(signal.includes('go'), `unexpected stdin signal: ${JSON.stringify(signal)}`)

// Confirm stderr is genuinely broken so raw Rust `eprintln!` would panic.
assert.throws(() => fs.writeSync(2, 'probe\n'), 'expected stderr write to fail on a closed/broken pipe')

roInitialize(1)

const uriFactoryIid = WinGuid.parse('44a9796f-723e-4fdf-a218-033e75b0c084')
const uriFactory = DynWinRtType.registerInterface('IUriRuntimeClassFactoryBrokenStderrTest', uriFactoryIid).addMethod(
  'CreateUri',
  new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.object()),
)

const activationFactoryIid = WinGuid.parse('00000035-0000-0000-C000-000000000046')
const activationFactory = DynWinRtType.registerInterface(
  'IActivationFactoryBrokenStderrTest',
  activationFactoryIid,
).addMethod('ActivateInstance', new DynWinRtMethodSig().addOut(DynWinRtType.object()))

const progressStage = DynWinRtType.enumType('Windows.Web.Http.HttpProgressStage')
const referenceU64 = DynWinRtType.parameterized(WinGuid.parse('61c17706-2d65-11e0-9ae8-d48564015472'), [
  DynWinRtType.u64(),
])
const httpProgress = DynWinRtType.structType('Windows.Web.Http.HttpProgress', [
  progressStage,
  DynWinRtType.u64(),
  referenceU64,
  DynWinRtType.u64(),
  referenceU64,
  DynWinRtType.u32(),
])

const clientIid = WinGuid.parse('7fda1151-3574-4880-a8ba-e6b1e0061f3d')
const clientType = DynWinRtType.registerInterface('IHttpClientBrokenStderrTest', clientIid)
for (const name of ['DeleteAsync', 'GetAsync', 'GetWithOptionAsync', 'GetBufferAsync', 'GetInputStreamAsync']) {
  clientType.addMethod(name, new DynWinRtMethodSig())
}
clientType.addMethod(
  'GetStringAsync',
  new DynWinRtMethodSig()
    .addIn(DynWinRtType.object())
    .addOut(DynWinRtType.iAsyncOperationWithProgress(DynWinRtType.hstring(), httpProgress)),
)

const payload = 'dynwinrt-broken-stderr-progress-'.repeat(4096)
const server = createServer((_request, response) => {
  response.writeHead(200, {
    'Content-Length': Buffer.byteLength(payload),
    'Content-Type': 'text/plain; charset=utf-8',
    Connection: 'close',
  })
  let offset = 0
  const writeNext = () => {
    if (offset >= payload.length) {
      response.end()
      return
    }
    const end = Math.min(offset + 8192, payload.length)
    response.write(payload.slice(offset, end))
    offset = end
    setTimeout(writeNext, 5)
  }
  writeNext()
})

await new Promise((resolve, reject) => {
  server.once('error', reject)
  server.listen(0, '127.0.0.1', resolve)
})

const owned = []
function own(value) {
  owned.push(value)
  return value
}

try {
  // 1. Exercise WinRT async + DYNWINRT_ASYNC_TRACE=1 + real onProgress notifications with broken stderr.
  const address = server.address()
  assert.ok(address && typeof address !== 'string')
  const uriFactoryObj = own(DynWinRtValue.activationFactory('Windows.Foundation.Uri'))
  const uriFactoryView = own(uriFactoryObj.cast(uriFactoryIid))
  const uri = own(
    uriFactory.method(6).invoke(uriFactoryView, [DynWinRtValue.hstring(`http://127.0.0.1:${address.port}/progress`)]),
  )

  const clientFactoryObj = own(DynWinRtValue.activationFactory('Windows.Web.Http.HttpClient'))
  const clientFactoryView = own(clientFactoryObj.cast(activationFactoryIid))
  const client = own(activationFactory.method(6).invoke(clientFactoryView, []))
  const clientView = own(client.cast(clientIid))

  const operation = own(clientType.method(11).invoke(clientView, [uri]))
  const progress = []
  operation.onProgress((value) => {
    const structVal = value.asStruct()
    progress.push(structVal.getU64(3))
  })

  const result = own(await operation.toPromise())
  await setImmediate()

  assert.equal(result.toString(), payload)
  assert.ok(progress.length > 0, 'expected onProgress to fire at least once under broken stderr')
  assert.ok(
    progress.some((bytesReceived) => bytesReceived > 0n),
    `expected non-zero received bytes in progress callbacks, got ${progress.map(String)}`,
  )

  // 2. Exercise delegate diagnostic logging inside a COM callback with broken stderr.
  const delegateIid = WinGuid.parse('88888888-4444-4444-8888-111122223333')
  let delegateInvoked = false
  const delegate = DynWinRtDelegate.create(delegateIid, [], () => {
    delegateInvoked = true
    throw new Error('intentional delegate error on broken stderr')
  })
  try {
    const delegateValue = own(delegate.toValue())
    assert.throws(() => {
      delegateValue.invokeDelegate(delegateIid, new DynWinRtMethodSig(), [])
    })
    assert.equal(delegateInvoked, true, 'expected throwing DynWinRtDelegate callback to execute')
  } finally {
    delegate.release()
  }
} finally {
  await new Promise((resolve) => server.close(resolve))
  for (const value of owned.reverse()) value.release()
}

console.log('broken-stderr-ok')
