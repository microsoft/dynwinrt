// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { Worker } from 'node:worker_threads'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const require = createRequire(import.meta.url)
const distDir = join(dirname(fileURLToPath(import.meta.url)), '..', 'dist')
const runtimePath = join(distDir, 'index.js')
// Keep the test addon loaded in the parent process while background fixture
// threads from terminated workers are still winding down, and inspect the
// global N-API Promise resource counter after each Worker exits.
const parentNative = require(runtimePath)

for (let round = 0; round < 5; round += 1) {
  const worker = new Worker(
    `
    const { parentPort, workerData } = require('node:worker_threads');
    const native = require(workerData.runtimePath);
    native.roInitialize(1);
    const resource = new native.TestSlowCancelResource();
    const ops = [];
    for (let i = 0; i < 8; i += 1) {
      const handle = resource.startOperation({
        mode: 'ignore_cancel',
        agile: true,
        progressIntervalMs: 2,
        resultText: 'worker-teardown',
      });
      const op = handle.takeValue();
      const probe = handle.takeProbe();
      op.toPromise().catch(() => {});
      op.waitTerminal(5 + i * 3).catch(() => {});
      ops.push({ op, probe });
    }
    parentPort.postMessage('armed');
    setTimeout(() => {
      for (const item of ops) item.probe.releaseHung();
    }, 5000);
    `,
    { eval: true, workerData: { runtimePath } },
  )
  await new Promise((resolve, reject) => {
    worker.once('message', resolve)
    worker.once('error', reject)
  })
  await new Promise((resolve) => setTimeout(resolve, 10))
  const exitCode = await worker.terminate()
  assert.equal(typeof exitCode, 'number')
  assert.equal(
    parentNative.testLiveAsyncPromiseResourceCount(),
    0,
    `round ${round}: expected all abandoned Worker Promise N-API resources to be freed`,
  )
}

assert.equal(parentNative.testLiveAsyncPromiseResourceCount(), 0)
console.log('js-async-worker-teardown-ok')
process.exit(0)
