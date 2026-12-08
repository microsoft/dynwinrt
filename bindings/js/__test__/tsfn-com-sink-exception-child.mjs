// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { registerTestComSinkInterface } from './tsfn-com-sink-helpers.mjs'

const runtime = createRequire(import.meta.url)(process.env.DYNWINRT_TEST_RUNTIME)
const uncaught = []
const unhandled = []
process.on('uncaughtException', (error) => {
  uncaught.push(error)
})
process.on('unhandledRejection', (reason) => {
  unhandled.push(reason)
})

async function main() {
  const E_FAIL = 0x80004005 | 0
  const E_ACCESSDENIED = 0x80070005 | 0
  const iface = registerTestComSinkInterface(runtime)

  // 1. Plain JS throw is caught cleanly (never fires uncaughtException), returns E_FAIL, and records error.
  const sink = runtime.DynCom.createIUnknownSink(iface, () => {
    throw new Error('COM sink callback failure')
  })
  runtime.tsfnTestRetainComSink(sink)
  assert.equal(runtime.tsfnTestRegisteredHandleCount(), 1)

  const hr = runtime.tsfnTestInvokeRetainedComSink()
  assert.equal(hr, E_FAIL)
  const diag = runtime.DynCom.takeSinkError(sink)
  assert.match(diag ?? '', /COM sink callback failure/)
  assert.equal(runtime.DynCom.takeSinkError(sink), null)
  runtime.tsfnTestReleaseRetainedComSink()
  sink.release()

  // 2. Failing error.hresult propagates directly; non-failing hresult (0) fails closed to E_FAIL.
  let mode = 'access-denied'
  const hrSink = runtime.DynCom.createIUnknownSink(iface, () => {
    if (mode === 'access-denied') {
      throw Object.assign(new Error('denied'), { hresult: E_ACCESSDENIED })
    }
    throw Object.assign(new Error('fake-ok'), { hresult: 0 })
  })
  runtime.tsfnTestRetainComSink(hrSink)
  assert.equal(runtime.tsfnTestInvokeRetainedComSink(), E_ACCESSDENIED)
  assert.match(runtime.DynCom.takeSinkError(hrSink) ?? '', /denied/)
  mode = 'fake-ok'
  assert.equal(runtime.tsfnTestInvokeRetainedComSink(), E_FAIL)
  assert.match(runtime.DynCom.takeSinkError(hrSink) ?? '', /fake-ok/)
  runtime.tsfnTestReleaseRetainedComSink()
  hrSink.release()

  // 3. Raw Void sink returning a rejected Promise observes rejection (zero unhandledRejection).
  const voidIid = runtime.WinGuid.parse('45f461cb-fb8a-4d3d-98ea-1f49788b532f')
  const voidIface = runtime.DynCom.registerIUnknownInterface('Tests.IVoidPromiseSink', voidIid).addMethodAt(
    3,
    'Notify',
    new runtime.DynComMethodSig().addIn(runtime.DynCom.i32Type()).returnsVoid(),
  )
  const voidHandle = runtime.DynCom.createIUnknownSinkHandle(voidIface, () =>
    Promise.reject(new Error('void-sink-rejected-promise')),
  )
  const voidObj = voidHandle.toValue()
  voidIface.method(3).invoke(voidObj, [runtime.DynCom.i32(7)])
  assert.match(voidHandle.takeError() ?? '', /Promise\/thenable/)
  voidObj.release()
  voidHandle.dispose()
  assert.equal(voidHandle.isClosed, true)

  const deadline = Date.now() + 2_000
  while (runtime.tsfnTestRegisteredHandleCount() !== 0 && Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 5))
  }
  await new Promise((resolve) => setTimeout(resolve, 30))

  assert.equal(uncaught.length, 0, `unexpected uncaughtException: ${uncaught[0]}`)
  assert.equal(unhandled.length, 0, `unexpected unhandledRejection: ${unhandled[0]}`)
  assert.equal(runtime.tsfnTestRegisteredHandleCount(), 0)
  console.log(`com-sink-caught:${diag};hr:${hr}`)
}

main().catch((error) => {
  console.error(error)
  process.exit(1)
})
