// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

'use strict'

const assert = require('node:assert/strict')
const { spawnSync } = require('node:child_process')
const { createHash } = require('node:crypto')
const { copyFileSync, existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } = require('node:fs')
const { tmpdir } = require('node:os')
const { join, resolve } = require('node:path')
const { test } = require('node:test')

const packageRoot = resolve(__dirname, '..')
const distDir = join(packageRoot, 'dist')
const asar = require('../runtime/asar.cjs')
const nativeLoader = require('../runtime/native-loader.cjs')

test('asar path helper maps .asar segments to .asar.unpacked without double-rewriting', () => {
  assert.equal(asar.isInsideAsar('C:\\app\\resources\\app.asar\\dist\\foo.node'), true)
  assert.equal(
    asar.toAsarUnpackedPath('C:\\app\\resources\\app.asar\\dist\\foo.node'),
    'C:\\app\\resources\\app.asar.unpacked\\dist\\foo.node',
  )
  assert.equal(
    asar.toAsarUnpackedPath('/opt/app/resources/APP.ASAR/node_modules/@microsoft/dynwinrt/dist'),
    '/opt/app/resources/APP.ASAR.unpacked/node_modules/@microsoft/dynwinrt/dist',
  )
  // Already unpacked or non-ASAR paths must remain untouched.
  assert.equal(asar.isInsideAsar('C:\\app\\resources\\app.asar.unpacked\\dist\\foo.node'), false)
  assert.equal(asar.toAsarUnpackedPath('C:\\app\\resources\\app.asar.unpacked\\dist\\foo.node'), null)
  assert.equal(asar.isInsideAsar('C:\\app\\resources\\app.asar.backup\\dist\\foo.node'), false)
  assert.equal(asar.toAsarUnpackedPath('C:\\app\\node_modules\\@microsoft\\dynwinrt\\dist'), null)
})

test('resolveNativeBinding prefers app.asar.unpacked before virtual app.asar and provides asarUnpack guidance on failure', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'dynwinrt-asar-loader-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))

  const fakeAsarDist = join(root, 'resources', 'app.asar', 'node_modules', '@microsoft', 'dynwinrt', 'dist')
  const unpackedDist = join(root, 'resources', 'app.asar.unpacked', 'node_modules', '@microsoft', 'dynwinrt', 'dist')
  mkdirSync(fakeAsarDist, { recursive: true })
  mkdirSync(unpackedDist, { recursive: true })

  const addonFile = nativeLoader.ARCH_ADDON_FILES[process.arch]
  assert.ok(addonFile, `expected addon mapping for ${process.arch}`)
  const realAddon = join(distDir, addonFile)

  const attempted = []
  const fakeBinding = { ok: true }
  writeFileSync(join(fakeAsarDist, addonFile), 'packed-placeholder')
  writeFileSync(join(unpackedDist, addonFile), 'unpacked-placeholder')

  const loaded = nativeLoader.resolveNativeBinding(fakeAsarDist, {
    platform: 'win32',
    arch: process.arch,
    load: (candidate) => {
      attempted.push(candidate)
      return fakeBinding
    },
  })
  assert.equal(loaded, fakeBinding)
  assert.deepEqual(attempted, [join(unpackedDist, addonFile)])

  // If the actual built `.node` exists, verify real `process.dlopen` from app.asar.unpacked
  // in a child process so Windows releases the loaded DLL lock before cleanup.
  if (existsSync(realAddon)) {
    copyFileSync(realAddon, join(unpackedDist, addonFile))
    const child = spawnSync(
      process.execPath,
      [
        '-e',
        `const assert = require('node:assert/strict');
         const { resolveNativeBinding } = require(process.argv[1]);
         const binding = resolveNativeBinding(process.argv[2]);
         assert.equal(typeof binding.WinGuid.parse, 'function');
         assert.equal(typeof binding.addComponentDllDirectory, 'function');
         console.log('asar-dlopen-ok');`,
        join(packageRoot, 'runtime', 'native-loader.cjs'),
        fakeAsarDist,
      ],
      { encoding: 'utf8', windowsHide: true },
    )
    assert.equal(child.status, 0, `${child.stdout}\n${child.stderr}`)
    assert.match(child.stdout, /asar-dlopen-ok/)
  }

  // When unpacked copy is missing and packed load fails, error includes actionable asarUnpack hint.
  rmSync(join(unpackedDist, addonFile))
  assert.throws(
    () =>
      nativeLoader.resolveNativeBinding(fakeAsarDist, {
        platform: 'win32',
        arch: process.arch,
        load: () => {
          throw new Error('dlopen failed inside asar')
        },
      }),
    (error) => {
      assert.match(error.message, /asarUnpack/)
      assert.ok(error.message.includes(join(unpackedDist, addonFile)))
      return true
    },
  )
})

test('resolveNativeBinding supports bundled consumer fallback and rejects unsupported platforms', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'dynwinrt-bundler-fallback-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))

  const bundledOutDir = join(root, 'out', 'main')
  const pkgDir = join(root, 'node_modules', '@microsoft', 'dynwinrt')
  const pkgDist = join(pkgDir, 'dist')
  mkdirSync(bundledOutDir, { recursive: true })
  mkdirSync(pkgDist, { recursive: true })
  writeFileSync(join(pkgDir, 'package.json'), '{"name":"@microsoft/dynwinrt"}')
  writeFileSync(join(pkgDist, 'dynwinrt.win32-x64-msvc.node'), 'stub')

  const seen = []
  const fakeLoad = (candidate) => {
    seen.push(candidate)
    if (candidate === join(pkgDist, 'dynwinrt.win32-x64-msvc.node')) return { bundled: true }
    const err = new Error(`not found: ${candidate}`)
    err.code = 'MODULE_NOT_FOUND'
    throw err
  }
  fakeLoad.resolve = (id) => {
    assert.equal(id, '@microsoft/dynwinrt/package.json')
    return join(pkgDir, 'package.json')
  }

  const result = nativeLoader.resolveNativeBinding(bundledOutDir, {
    platform: 'win32',
    arch: 'x64',
    load: fakeLoad,
  })
  assert.deepEqual(result, { bundled: true })
  assert.deepEqual(seen, [join(pkgDist, 'dynwinrt.win32-x64-msvc.node')])

  assert.throws(
    () => nativeLoader.resolveNativeBinding(bundledOutDir, { platform: 'linux', arch: 'x64' }),
    /only supports Windows/,
  )
  assert.throws(
    () => nativeLoader.resolveNativeBinding(bundledOutDir, { platform: 'win32', arch: 'riscv64' }),
    /does not support Windows architecture/,
  )
})

test('winappsdk runtime resolves unpacked Bootstrap DLLs from app.asar.unpacked and fails closed when packed', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'dynwinrt-winappsdk-asar-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))

  const modulePath = require.resolve('../runtime/winappsdk.cjs')
  delete require.cache[modulePath]
  const helpers = require(modulePath)

  const prevEnv = process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH
  delete process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH
  t.after(() => {
    if (prevEnv === undefined) delete process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH
    else process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH = prevEnv
  })

  const asarPkg = join(root, 'resources', 'app.asar', 'node_modules', '@winapp', 'bindings')
  const unpackedDllDir = join(
    root,
    'resources',
    'app.asar.unpacked',
    'node_modules',
    '@winapp',
    'bindings',
    '_native',
    'winappsdk',
    process.arch,
  )
  mkdirSync(unpackedDllDir, { recursive: true })
  const dllName = 'Microsoft.WindowsAppRuntime.Bootstrap.dll'
  const content = Buffer.from('unpacked-bootstrap-bytes')
  const unpackedDll = join(unpackedDllDir, dllName)
  writeFileSync(unpackedDll, content)
  const digest = createHash('sha256').update(content).digest('hex')

  helpers.registerConfig(join(asarPkg, '_winappsdk.cjs'), {
    schema_version: 1,
    major: 2,
    minor: 5,
    dlls: { [process.arch]: digest },
  })

  const calls = []
  const init = helpers.createInitializer((...args) => calls.push(args))
  init()
  assert.deepEqual(calls, [[2, 5, unpackedDll]])

  // Removing unpacked copy fails closed with explicit asarUnpack guidance.
  rmSync(unpackedDll)
  assert.throws(() => init(), /asarUnpack/)
})

test('built dist entrypoints have bundler-safe static requires and no nonexistent cross-OS platform requires', (t) => {
  if (!existsSync(join(distDir, 'index.js'))) {
    t.skip('dist/ has not been built yet')
    return
  }
  const indexJs = readFileSync(join(distDir, 'index.js'), 'utf8')
  assert.match(indexJs, /resolveNativeBinding\(__dirname\)/)
  for (const forbidden of [
    'darwin-x64',
    'darwin-arm64',
    'linux-x64',
    'android-arm64',
    '@emnapi/runtime',
    'wasi.cjs',
  ]) {
    assert.equal(indexJs.includes(forbidden), false, `dist/index.js must not reference ${forbidden}`)
  }

  for (const file of [
    'index.js',
    'winrt.js',
    'com.js',
    'win32.js',
    'asar.cjs',
    'native-loader.cjs',
    'winappsdk-internal.cjs',
    'winappsdk-config.js',
    'auto-init.js',
  ]) {
    const content = readFileSync(join(distDir, file), 'utf8')
      .replace(/\/\*[\s\S]*?\*\//g, '')
      .replace(/^\s*\/\/.*$/gm, '')
    const requires = [...content.matchAll(/\brequire\(([^)]+)\)/g)].map((m) => m[1].trim())
    for (const arg of requires) {
      assert.match(arg, /^['"][^'"]+['"]$/, `${file} contains non-literal require(${arg})`)
    }
  }
})
