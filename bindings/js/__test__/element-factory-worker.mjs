// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { createRequire } from 'node:module'
import { parentPort, workerData } from 'node:worker_threads'

const runtime = createRequire(import.meta.url)(workerData.runtimePath)
runtime.roInitialize(1)
const stringableIid = runtime.WinGuid.parse('96369f54-8eb6-48f0-abce-c1b211e627c3')
const factory = runtime.DynWinRtElementFactory.create(
  stringableIid,
  (args) => args,
  () => {},
)
runtime.tsfnTestRetainElementFactory(factory)
parentPort.postMessage('retained')

Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5_000)
