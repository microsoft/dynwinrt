// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, unlinkSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { createComSupport } from '../dist/com-support-v1.mjs'
import { DynComClsCtx } from '../dist/com.js'

const require = createRequire(import.meta.url)

test('COM support preserves two-argument activation and forwards explicit CLSCTX masks', () => {
  const calls = []
  const support = createComSupport({
    DynCom: { coCreateInstance(...args) { calls.push(args); return {} } },
  })
  support._coCreateOwned('clsid', 'iid')
  support._coCreateOwned('clsid', 'iid', undefined)
  for (const flags of [DynComClsCtx.InprocServer, DynComClsCtx.LocalServer, DynComClsCtx.All, 0]) {
    support._coCreateOwned('clsid', 'iid', flags)
  }
  assert.deepEqual(calls.map(args => args.slice(2)), [[], [], [1], [4], [23], [0]])
})

test('pending owned references cannot be claimed by another generated package', () => {
  const cast = {}
  const owned = { cast: () => cast }
  const abi = { DynCom: { coCreateInstance: () => owned, bindComObject() {} } }
  const first = createComSupport(abi)
  const second = createComSupport(abi)
  const value = first._coCreateOwned('clsid', 'iid')
  assert.equal(second._claimOwnedOrCast(value, 'iid'), cast)
  assert.equal(first._claimOwnedOrCast(value, 'iid'), owned)
  assert.equal(first._claimOwnedOrCast(value, 'iid'), cast)
})

test('packed COM support resolves from strict TypeScript, ESM and standalone CJS', (t) => {
  const cwd = mkdtempSync(join(tmpdir(), 'dynwinrt-com-support-'))
  t.after(() => rmSync(cwd, { recursive: true, force: true }))
  const pkg = join(cwd, 'node_modules', '@microsoft', 'dynwinrt')
  mkdirSync(pkg, { recursive: true })
  const [pack] = JSON.parse(
    execFileSync(process.execPath, [process.env.npm_execpath, 'pack', '--json', '--pack-destination', cwd]),
  )
  execFileSync('tar', ['-xf', join(cwd, pack.filename), '--strip-components=1', '-C', pkg])
  const run = (...args) => execFileSync(process.execPath, args, { cwd, stdio: 'inherit' })
  writeFileSync(
    join(cwd, 'consumer.mts'),
    `
    import { createComSupport } from '@microsoft/dynwinrt/com-support/v1'
    import * as abi from '@microsoft/dynwinrt/com/abi'
    createComSupport(abi)
    // @ts-expect-error registration is required
    createComSupport({ DynCom: abi.DynCom })
  `,
  )
  run(
    require.resolve('typescript/bin/tsc'),
    '--noEmit',
    '--strict',
    '--skipLibCheck',
    'false',
    '--target',
    'ESNext',
    '--module',
    'NodeNext',
    '--typeRoots',
    join(process.cwd(), 'node_modules', '@types'),
    'consumer.mts',
  )
  const probe = `
    import { createRequire } from 'node:module'
    import { createComSupport } from '@microsoft/dynwinrt/com-support/v1'
    const require = createRequire(import.meta.url)
    if (Object.keys(require.cache).some(p => p.endsWith('.node'))) throw Error('eager native import')
    if (!createComSupport(require('@microsoft/dynwinrt/com/abi'))._claimOwnedOrCast) throw Error('missing helper')
  `
  run('--input-type=module', '-e', probe)
  run('--conditions=module', '--input-type=module', '-e', probe)
  for (const suffix of ['mjs', 'esm.mjs']) unlinkSync(join(pkg, 'dist', `com-support-v1.${suffix}`))
  run('-e', `require('@microsoft/dynwinrt/com-support/v1').createComSupport(require('@microsoft/dynwinrt/com/abi'))`)

  if (process.env.DYNWINRT_CODEGEN && process.env.DYNWINRT_WIN32_WINMD) {
    execFileSync(process.env.DYNWINRT_CODEGEN, [
      'generate',
      '--winmd',
      process.env.DYNWINRT_WIN32_WINMD,
      '--namespace',
      'Windows.Win32.System.Com',
      '--class-name',
      'IMalloc',
      '--output',
      join(cwd, 'generated'),
    ])
    run(
      '-e',
      `
      const { DynCom } = require('@microsoft/dynwinrt/com/abi')
      const { IMalloc } = require('./generated/com')
      DynCom.initialize(1)
      const raw = DynCom.coGetMalloc()
      const allocator = IMalloc._fromNative(raw)
      raw.release()
      const value = allocator.alloc(32)
      if (allocator.getSize(value) < 32n) throw Error('invalid allocation')
      allocator.free(value)
      allocator.release()
    `,
    )
  }
})
