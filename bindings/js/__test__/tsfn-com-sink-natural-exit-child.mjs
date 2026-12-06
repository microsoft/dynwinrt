// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { registerTestComSinkInterface } from './tsfn-com-sink-helpers.mjs'

const runtime = createRequire(import.meta.url)(process.env.DYNWINRT_TEST_RUNTIME)
const mode = process.argv[2]

if (mode === 'sink-js-retained') {
  globalThis.retainedComSink = runtime.DynCom.createIUnknownSink(registerTestComSinkInterface(runtime), () => 0)
  assert.equal(runtime.tsfnTestRegisteredHandleCount(), 1)
} else if (mode === 'sink-native-retained') {
  const sink = runtime.DynCom.createIUnknownSink(registerTestComSinkInterface(runtime), () => 0)
  runtime.tsfnTestRetainComSink(sink)
  sink.release()
  assert.equal(runtime.tsfnTestRegisteredHandleCount(), 1)
} else if (mode === 'com-object-js-retained') {
  const firstIid = runtime.WinGuid.parse('a4c5b87d-f5cc-420b-93bd-a01b9415de83')
  const secondIid = runtime.WinGuid.parse('8a28f0f7-8d77-46aa-a9d1-95d01f6b3179')
  const register = (name, iid) =>
    runtime.DynCom.registerIUnknownInterface(name, iid).addMethodAt(
      3,
      'Invoke',
      new runtime.DynComMethodSig().addIn(runtime.DynCom.i32Type()),
    )
  globalThis.retainedComObject = runtime.DynCom.createComObject(
    [register('Tests.IFirstExit', firstIid), register('Tests.ISecondExit', secondIid)],
    () => 0,
  )
  assert.equal(runtime.tsfnTestRegisteredHandleCount(), 1)
} else {
  throw new Error(`Unknown COM sink natural-exit mode: ${mode}`)
}

process.once('beforeExit', () => {
  console.log(`com-sink-natural-exit:${mode}`)
})

const watchdog = setTimeout(() => {
  console.error(`COM sink kept the event loop alive (${mode})`)
  process.exit(1)
}, 2_000)
watchdog.unref()
