// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { setImmediate } from 'node:timers/promises'

const runtime = createRequire(import.meta.url)('../dist/index.js')
const apartment = runtime.enterRoApartment(1)
let callbacks = 0
const delegate = runtime.DynWinRtDelegate.create(
  runtime.WinGuid.parse('e2923908-eac9-44f4-b05a-891a84728a18'),
  [],
  () => {
    callbacks++
  },
)
runtime.tsfnTestRetainDelegate(delegate)
try {
  // The producer joins before JS can drain anything, so saturation is deterministic.
  assert.deepEqual(runtime.tsfnTestInvokeRetainedDelegateOnThreadMany(1_030), { succeeded: 1_024, failed: 6 })
  assert.equal(runtime.tsfnTestInvokeRetainedDelegateOnThread(), 0x80004005 | 0)
  assert.equal(callbacks, 0)
  while (callbacks < 1_024) await setImmediate()
  assert.deepEqual(runtime.tsfnTestInvokeRetainedDelegateOnThreadMany(256), { succeeded: 256, failed: 0 })
  while (callbacks < 1_280) await setImmediate()
} finally {
  runtime.tsfnTestReleaseRetainedDelegate()
  delegate.release()
}
while (runtime.tsfnTestRegisteredHandleCount() !== 0) await setImmediate()
assert.equal(callbacks, 1_280)
apartment.dispose()
