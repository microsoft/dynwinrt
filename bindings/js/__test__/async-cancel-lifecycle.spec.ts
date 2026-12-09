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

  test('deterministic onProgress delivery and Status::Closing teardown survive a broken stderr pipe', async (t) => {
    const child = spawn(
      process.execPath,
      [fileURLToPath(new URL('./broken-stderr-async-hooks-child.mjs', import.meta.url))],
      {
        stdio: ['pipe', 'pipe', 'pipe'],
        env: { ...process.env, DYNWINRT_ASYNC_TRACE: '1' },
        windowsHide: true,
      },
    )

    let stdout = ''
    child.stdout.setEncoding('utf8')
    child.stdout.on('data', (chunk) => {
      stdout += chunk
    })

    let timedOut = false
    const timeout = setTimeout(() => {
      timedOut = true
      child.kill()
    }, 15_000)
    t.teardown(() => {
      clearTimeout(timeout)
      if (child.exitCode === null && child.signalCode === null) {
        child.kill()
      }
    })

    await new Promise<void>((resolve) => {
      if (child.stderr.destroyed && child.stderr.closed) {
        resolve()
        return
      }
      child.stderr.once('close', () => resolve())
      child.stderr.destroy()
    })
    child.stdin.end('go\n')

    const [code, signal] = await new Promise<[number | null, NodeJS.Signals | null]>((resolve, reject) => {
      child.once('error', reject)
      child.once('close', (exitCode, exitSignal) => resolve([exitCode, exitSignal]))
    })
    clearTimeout(timeout)

    t.false(timedOut, 'broken-stderr async-hooks child timed out')
    t.is(signal, null)
    t.is(code, 0, `expected exit code 0 on broken stderr, got ${code}; stdout=${stdout}`)
    t.true(stdout.includes('broken-stderr-async-hooks-ok'), stdout)
  })
}
