// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { readFileSync, realpathSync, statSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { verifyAddonImports, verifyUiHelperImports } from './pe-imports.mjs'

const args = process.argv.slice(2)
if (args.length !== 1 && !(args.length === 2 && args[1] === '--test-hooks')) {
  throw new Error('Usage: node verify-runtime-artifact.mjs <downloaded-artifact-directory> [--test-hooks]')
}

const artifact = realpathSync(args[0])
const source = dirname(fileURLToPath(import.meta.url))
const manifest = JSON.parse(readFileSync(join(source, '..', 'package.json'), 'utf8'))
const require = createRequire(join(artifact, 'artifact-consumer.cjs'))
const modules = new Map()
const testHooksAddon = args[1] === '--test-hooks' ? `dynwinrt.win32-${process.arch}-msvc.node` : undefined
const addons = verifyAddonImports(artifact, { testHooksAddon })
if (!testHooksAddon) verifyUiHelperImports(artifact)
if (testHooksAddon) {
  assert.equal(
    typeof require(join(artifact, testHooksAddon)).DynComBorrowedCopyTestFixture,
    'function',
    '--test-hooks requires the actual native COM borrowed-copy fixture export',
  )
}
console.log(
  `Verified ordinary PE imports for ${addons.join(', ')}${testHooksAddon ? ' (explicit test-hooks mode)' : ''}`,
)

function artifactFile(target) {
  assert.ok(target.startsWith('./dist/'), `Unexpected runtime export target: ${target}`)
  const path = join(artifact, target.slice('./dist/'.length))
  assert.ok(statSync(path).isFile(), `Missing artifact file: ${target}`)
  return path
}

for (const [name, target] of Object.entries(manifest.exports)) {
  if (name === './package.json') continue
  if (name === './llms.txt' || name === './skill') {
    artifactFile(target)
    continue
  }
  artifactFile(target.types)
  if (name === './auto-init' && !modules.get('.').hasPackageIdentity()) {
    // Unlike passive facades, this entry requires application configuration without identity.
    const missingConfiguration = /No generated Windows App SDK configuration/
    assert.throws(() => require(artifactFile(target.require)), missingConfiguration)
    await assert.rejects(import(pathToFileURL(artifactFile(target.import)).href), missingConfiguration)
    console.log('Verified opt-in auto-init reports missing application configuration in CJS and ESM')
    continue
  }
  const commonjs = require(artifactFile(target.require))
  const esm = await import(pathToFileURL(artifactFile(target.import)).href)
  for (const key of Object.keys(commonjs)) {
    assert.equal(esm[key], commonjs[key], `${name}: inconsistent ESM export ${key}`)
  }
  modules.set(name, commonjs)
}

assert.equal(typeof modules.get('.').WinGuid.parse, 'function')
assert.equal(typeof modules.get('./com').initializeCom, 'function')
assert.equal(typeof modules.get('./com').enterComApartment, 'function')
assert.equal(typeof modules.get('./com').coUninitialize, 'function')
if (!testHooksAddon) {
  assert.equal(
    modules.get('./com/unsafe').DynCom.createTestHwnd,
    undefined,
    'Production /com/unsafe must not expose DynCom.createTestHwnd',
  )
}
const win32Safe = modules.get('./win32')
const win32Abi = modules.get('./win32/abi')
const win32Unsafe = modules.get('./win32/unsafe')
assert.equal(win32Safe.DynWin32Function, undefined)
assert.equal(win32Safe.DynWin32Unsafe, undefined)
assert.equal(win32Safe.DynWin32.initializeMapiUtilities, undefined)
assert.equal(win32Safe.DynWin32.createNativeStruct, undefined)
assert.equal(typeof win32Abi.DynWin32.createNativeStruct, 'function')
assert.equal(win32Abi.DynWin32Unsafe, undefined)
assert.equal(win32Abi.DynWin32.initializeMapiUtilities, undefined)
assert.equal(win32Abi.DynWin32.markNativeStructCallResult, undefined)
assert.equal(win32Abi.DynWin32.prepareNativeStructCall, undefined)
assert.equal(typeof win32Unsafe.DynWin32Unsafe, 'function')
assert.equal(typeof win32Unsafe.DynWin32.initializeMapiUtilities, 'function')
const tickCount = win32Abi.DynWin32Function.bind({
  dll: 'kernel32.dll',
  entryPoint: 'GetTickCount',
  parameters: [],
  returnType: 'u32',
}).invoke([])
assert.ok(Number.isInteger(win32Abi.DynWin32.toNumber(tickCount.returnValue)))
console.log(`Verified ${modules.size} downloaded runtime entrypoints through CommonJS, ESM and native dispatch`)
