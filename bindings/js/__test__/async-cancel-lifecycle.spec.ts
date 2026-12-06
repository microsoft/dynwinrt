// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import test from 'ava'
import { spawn } from 'node:child_process'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'

const runtime = createRequire(import.meta.url)('../dist/index.js') as Record<string, unknown>
const hasTestHooks = typeof runtime.TestSlowCancelResource === 'function'

function runChild(scriptUrl: URL): Promise<{ code: number | null; stdout: string; stderr: string }> {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [fileURLToPath(scriptUrl)], {
      stdio: ['ignore', 'pipe', 'pipe'],
    })
    let stdout = ''
    let stderr = ''
    child.stdout.on('data', (chunk) => {
      stdout += chunk.toString()
    })
    child.stderr.on('data', (chunk) => {
      stderr += chunk.toString()
    })
    child.on('error', reject)
    child.on('close', (code) => resolve({ code, stdout, stderr }))
  })
}

if (!hasTestHooks) {
  test.skip('slow-cancel native test hooks require the test-hooks Cargo feature', () => {})
} else {
  test('slow-canceling WinRT async operation drains before close and stops post-cancel progress', async (t) => {
    const result = await runChild(new URL('./async-cancel-lifecycle-child.mjs', import.meta.url))
    t.is(result.code, 0, `${result.stdout}\n${result.stderr}`)
    t.true(result.stdout.includes('js-async-cancel-lifecycle-ok'), `${result.stdout}\n${result.stderr}`)
  })

  test('Worker termination while waitTerminal timers fire cleans up dispatcher safely', async (t) => {
    const result = await runChild(new URL('./async-worker-teardown-child.mjs', import.meta.url))
    t.is(result.code, 0, `${result.stdout}\n${result.stderr}`)
    t.true(result.stdout.includes('js-async-worker-teardown-ok'), `${result.stdout}\n${result.stderr}`)
  })
}
