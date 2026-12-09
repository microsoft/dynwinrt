// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import fs from 'node:fs'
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

const activationFactory = DynWinRtType.registerInterface(
  'IActivationFactory',
  WinGuid.parse('00000035-0000-0000-C000-000000000046'),
).addMethod('ActivateInstance', new DynWinRtMethodSig().addOut(DynWinRtType.object()))

const outputStream = DynWinRtType.registerInterface(
  'IOutputStream',
  WinGuid.parse('905A0FE6-BC53-11DF-8C49-001E4FC686DA'),
).addMethod(
  'WriteAsync',
  new DynWinRtMethodSig()
    .addIn(DynWinRtType.interface(WinGuid.parse('905A0FE0-BC53-11DF-8C49-001E4FC686DA')))
    .addOut(DynWinRtType.iAsyncOperationWithProgress(DynWinRtType.u32(), DynWinRtType.u32())),
)

const owned = []
function own(value) {
  owned.push(value)
  return value
}

try {
  // 1. Exercise WinRT async + DYNWINRT_ASYNC_TRACE=1 + onProgress with broken stderr.
  const factory = own(DynWinRtValue.activationFactory('Windows.Storage.Streams.InMemoryRandomAccessStream'))
  const factoryView = own(factory.cast(WinGuid.parse('00000035-0000-0000-C000-000000000046')))
  const stream = own(activationFactory.method(6).invoke(factoryView, []))
  const streamOutput = own(stream.cast(WinGuid.parse('905A0FE6-BC53-11DF-8C49-001E4FC686DA')))

  for (const length of [1024, 4096]) {
    const buffer = own(DynWinRtValue.fromBuffer(Buffer.alloc(length, 0x5a)))
    const operation = own(outputStream.method(6).invoke(streamOutput, [buffer]))
    const progress = []
    operation.onProgress((value) => progress.push(value.toNumber()))

    const result = own(await operation.toPromise())
    assert.equal(result.toNumber(), length)
    await setImmediate()

    for (const value of progress) {
      assert.ok(Number.isInteger(value) && value >= 0 && value <= length)
    }
  }

  // 2. Exercise delegate diagnostic logging inside a COM callback with broken stderr.
  const delegateIid = WinGuid.parse('88888888-4444-4444-8888-111122223333')
  const delegate = DynWinRtDelegate.create(delegateIid, [], () => {
    throw new Error('intentional delegate error on broken stderr')
  })
  try {
    const delegateValue = own(delegate.toValue())
    assert.throws(() => {
      delegateValue.invokeDelegate(delegateIid, new DynWinRtMethodSig(), [])
    })
  } finally {
    delegate.release()
  }
} finally {
  for (const value of owned.reverse()) value.release()
}

console.log('broken-stderr-ok')
