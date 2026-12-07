// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'

const runtime = createRequire(import.meta.url)(process.env.DYNWINRT_TEST_RUNTIME)
runtime.roInitialize(1)

let unhandledRejections = 0
process.on('unhandledRejection', () => {
  unhandledRejections += 1
})

const uncaught = []
process.on('uncaughtException', (error) => {
  uncaught.push(error)
})

const iid = runtime.WinGuid.parse('4a43c86f-1e5a-47d6-93d4-88e5b27cf499')
const delegate = runtime.DynWinRtDelegate.create(iid, [], () => Promise.reject(new Error('rejected-from-void-delegate')))
runtime.tsfnTestRetainDelegate(delegate)
assert.equal(runtime.tsfnTestInvokeRetainedDelegateOnThread(), 0)

const deadline = Date.now() + 2_000
while (uncaught.length === 0 && Date.now() < deadline) {
  await new Promise((resolve) => setTimeout(resolve, 10))
}
await new Promise((resolve) => setTimeout(resolve, 30))

runtime.tsfnTestReleaseRetainedDelegate()
delegate.release()

assert.equal(unhandledRejections, 0, 'rejected Promise returned by cross-thread void delegate must be observed')
assert.equal(uncaught.length, 1)
assert.match(uncaught[0].message, /Promise\/thenable/)
console.log('tsfn-void-delegate-thenable-ok')
