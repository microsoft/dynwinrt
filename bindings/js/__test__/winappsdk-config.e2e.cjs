// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

'use strict'

const assert = require('node:assert/strict')
const { createHash } = require('node:crypto')
const { mkdtempSync, mkdirSync, symlinkSync, writeFileSync, rmSync } = require('node:fs')
const { tmpdir } = require('node:os')
const { join } = require('node:path')
const { test } = require('node:test')

const environment = 'WINAPPSDK_BOOTSTRAP_DLL_PATH'
const dllName = 'Microsoft.WindowsAppRuntime.Bootstrap.dll'

function fixture(t, label = 'bundle') {
  const root = mkdtempSync(join(tmpdir(), `dynwinrt-${label}-`))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const config = { schema_version: 1, major: 2, minor: 5, dlls: {} }
  for (const arch of ['x64', 'arm64']) {
    const dir = join(root, '_native', 'winappsdk', arch)
    mkdirSync(dir, { recursive: true })
    const content = Buffer.from(`test resource ${arch}`)
    writeFileSync(join(dir, dllName), content)
    config.dlls[arch] = createHash('sha256').update(content).digest('hex')
  }
  return { root, source: join(root, '_winappsdk.cjs'), config }
}

function runtime(t) {
  const module = require.resolve('../runtime/winappsdk.cjs')
  delete require.cache[module]
  const helpers = require(module)
  const previous = process.env[environment]
  delete process.env[environment]
  t.after(() => {
    if (previous === undefined) delete process.env[environment]
    else process.env[environment] = previous
  })
  const calls = []
  const init = helpers.createInitializer((...args) => {
    calls.push(args)
  })
  return { ...helpers, init, calls }
}

test('discovery ranks matching packages without registering or loading a DLL', (t) => {
  const { findWinappsdkBootstrapDll: find, init, calls } = runtime(t)
  const { root } = fixture(t)
  const cache = join(root, '.winapp', 'packages')
  function install(id, arch = 'x64') {
    const dir = join(cache, id, 'runtimes', `win-${arch}`, 'native')
    mkdirSync(dir, { recursive: true })
    const path = join(dir, dllName)
    writeFileSync(path, 'not a DLL')
    return path
  }
  const opts = { searchRoots: [root], arch: 'x64' }
  install(join('microsoft.windowsappsdk', '1.8.9'))
  const preview = install(join('microsoft.windowsappsdk', '1.8.10-preview.10'))
  install('Microsoft.WindowsAppSDK.Foundation.1.8.10-preview.2')
  assert.equal(find(opts), preview)
  const stable = install('Microsoft.WindowsAppSDK.Foundation.1.8.10')
  const newer = install('Microsoft.WindowsAppSDK.2.2.1')
  install('Microsoft.WindowsAppSDK.3.0.0', 'arm64')
  assert.equal(find(opts), newer)
  process.env[environment] = newer
  assert.equal(find({ ...opts, major: 1, minor: 8 }), stable)
  assert.equal(find({ ...opts, major: 65535 }), null)
  assert.throws(() => find({ arch: 'x86' }), /arch/)
  assert.throws(() => find({ minor: -1 }), /minor/)
  assert.throws(() => init(), /No generated Windows App SDK configuration/)
  assert.deepEqual(calls, [])
})

test('only SDK package versions match filters, including junctions without a user profile', (t) => {
  const { findWinappsdkBootstrapDll: find } = runtime(t)
  const { root } = fixture(t)
  const app = join(root, '42.7.0', 'app')
  const bin = join(app, '.winapp', 'bin', 'x64')
  mkdirSync(bin, { recursive: true })
  writeFileSync(join(bin, dllName), '')
  process.env[environment] = join(bin, dllName)
  const cache = join(root, 'nuget')
  const id = join(cache, 'Microsoft.WindowsAppSDK')
  const actual = join(root, 'store')
  const native = join('runtimes', 'win-x64', 'native')
  mkdirSync(join(actual, native), { recursive: true })
  writeFileSync(join(actual, native, dllName), '')
  mkdirSync(id, { recursive: true })
  const version = join(id, '42.7.1')
  symlinkSync(actual, version, 'junction')
  const previous = process.env.NUGET_PACKAGES
  t.after(() => {
    if (previous === undefined) delete process.env.NUGET_PACKAGES
    else process.env.NUGET_PACKAGES = previous
  })
  process.env.NUGET_PACKAGES = cache
  t.mock.method(require('node:os'), 'homedir', () => { throw new Error('no profile') })
  const opts = { searchRoots: [app], arch: 'x64' }
  assert.equal(find(opts), join(bin, dllName))
  assert.equal(find({ ...opts, major: 42, minor: 7 }), join(version, native, dllName))
})

test('discovery respects overrides and resolves physical Electron unpacked paths', (t) => {
  const { findWinappsdkBootstrapDll: find } = runtime(t)
  const { root } = fixture(t)
  const archive = join(root, 'app.asar')
  writeFileSync(archive, '')
  const dir = join(`${archive}.unpacked`, '.winapp', 'bin', 'arm64')
  mkdirSync(dir, { recursive: true })
  writeFileSync(join(dir, dllName), '')
  const opts = { searchRoots: [archive], arch: 'arm64' }
  process.env[environment] = join(root, 'missing.dll')
  assert.equal(find(opts), join(dir, dllName))
  process.env[environment] = join(root, dllName)
  writeFileSync(process.env[environment], '')
  assert.equal(find(opts), process.env[environment])
})

test('missing configuration and partial versions fail without initializing', (t) => {
  const { init, calls } = runtime(t)
  assert.throws(() => init(), /No generated Windows App SDK configuration/)
  assert.throws(() => init(2), /both major and minor/)
  assert.throws(() => init(undefined, 5), /both major and minor/)
  assert.deepEqual(calls, [])
})

test('explicit versions retain native/environment behavior despite registered conflicts', (t) => {
  const { init, calls, registerConfig } = runtime(t)
  const first = fixture(t)
  const second = fixture(t)
  registerConfig(first.source, first.config)
  registerConfig(second.source, { ...second.config, minor: 6 })
  process.env[environment] = 'unchanged relative legacy.dll'
  assert.equal(init(2, 5), undefined)
  assert.deepEqual(calls, [[2, 5]])
  assert.equal(process.env[environment], 'unchanged relative legacy.dll')
})

test('registration is inert and consistent providers merge independently of import order', (t) => {
  const { init, calls, registerConfig } = runtime(t)
  const first = fixture(t)
  const second = fixture(t)
  registerConfig(second.source, second.config)
  registerConfig(first.source, first.config)
  registerConfig(first.source, first.config)
  assert.equal(calls.length, 0)
  init()
  const selected = [first, second].sort((a, b) => a.source.localeCompare(b.source))[0]
  assert.deepEqual(calls, [[2, 5, join(selected.root, '_native', 'winappsdk', process.arch, dllName)]])
  assert.equal(process.env[environment], undefined)
})

test('conflicting versions and payloads name both provider sources', (t) => {
  const { init, calls, registerConfig } = runtime(t)
  const first = fixture(t)
  const second = fixture(t)
  registerConfig(first.source, first.config)
  registerConfig(second.source, { ...second.config, dlls: { ...second.config.dlls, x64: '0'.repeat(64) } })
  assert.throws(init, (error) => {
    assert.match(error.message, /Conflicting generated/)
    assert.ok(error.message.includes(first.source) && error.message.includes(second.source))
    return true
  })
  assert.equal(calls.length, 0)
})

test('explicit path wins over environment and environment wins over generated resources', (t) => {
  const { init, calls, registerConfig } = runtime(t)
  const { root, source, config } = fixture(t)
  registerConfig(source, config)
  const fromEnv = join(root, 'env.dll')
  const explicit = join(root, 'explicit.dll')
  writeFileSync(fromEnv, '')
  writeFileSync(explicit, '')
  process.env[environment] = fromEnv
  init()
  init(2, 5, explicit)
  assert.deepEqual(calls, [
    [2, 5, fromEnv],
    [2, 5, explicit],
  ])
  assert.equal(process.env[environment], fromEnv)
  for (const invalid of ['', ' ', 'bad\0path', join(root, 'missing.dll')]) {
    assert.throws(() => init(2, 5, invalid))
  }
  process.env[environment] = ''
  assert.throws(init, /nonempty path/)
  assert.equal(calls.length, 2)
})

test('modified resources fail before initialization', (t) => {
  const { init, calls, registerConfig } = runtime(t)
  const { root, source, config } = fixture(t)
  registerConfig(source, config)
  writeFileSync(join(root, '_native', 'winappsdk', process.arch, dllName), 'changed')
  assert.throws(init, /digest mismatch/)
  assert.equal(calls.length, 0)
})

test('missing generated resources report reinstallation', (t) => {
  const { init, calls, registerConfig } = runtime(t)
  const { root, source, config } = fixture(t)
  registerConfig(source, config)
  rmSync(join(root, '_native', 'winappsdk', process.arch, dllName))
  assert.throws(init, /Reinstall the complete generated package/)
  assert.equal(calls.length, 0)
})

test('invalid schema fields and changed registration fail closed', (t) => {
  const { registerConfig } = runtime(t)
  const { source, config } = fixture(t)
  for (const invalid of [
    { ...config, schema_version: 2 },
    { ...config, major: -1 },
    { ...config, minor: 65536 },
    { ...config, minor: 1.5 },
    { ...config, extra: true },
    { ...config, dlls: {} },
    { ...config, dlls: { x86: '0'.repeat(64) } },
  ]) {
    assert.throws(() => registerConfig(source, invalid), /Invalid Windows App SDK configuration/)
  }
  registerConfig(source, config)
  assert.throws(() => registerConfig(source, { ...config, minor: 6 }), /configuration changed/)
})

test('native failures preserve the original exception and do not poison retries', (t) => {
  const { createInitializer, registerConfig } = runtime(t)
  const { source, config } = fixture(t)
  registerConfig(source, config)
  const error = new Error('native failure')
  let calls = 0
  const init = createInitializer(() => {
    if (++calls === 1) throw error
  })
  assert.throws(init, (caught) => caught === error)
  assert.equal(init(), undefined)
  assert.equal(calls, 2)
})

test('options object forwards full MddBootstrapInitialize2 parameters and rejects unknown keys', (t) => {
  const { init, calls, registerConfig, WinAppSdkInitializeOptions } = runtime(t)
  assert.equal(WinAppSdkInitializeOptions.None, 0x0000)
  assert.equal(WinAppSdkInitializeOptions.OnErrorDebugBreak, 0x0001)
  assert.equal(WinAppSdkInitializeOptions.OnErrorDebugBreakIfDebuggerAttached, 0x0002)
  assert.equal(WinAppSdkInitializeOptions.OnErrorFailFast, 0x0004)
  assert.equal(WinAppSdkInitializeOptions.OnNoMatchShowUi, 0x0008)
  assert.equal(WinAppSdkInitializeOptions.OnPackageIdentityNoop, 0x0010)

  const { root, source, config } = fixture(t)
  registerConfig(source, config)
  const explicit = join(root, 'explicit.dll')
  writeFileSync(explicit, '')

  init({
    major: 1,
    minor: 8,
    bootstrapDllPath: explicit,
    versionTag: 'preview1',
    minVersion: '5001.70.1338.0',
    options: WinAppSdkInitializeOptions.OnNoMatchShowUi | WinAppSdkInitializeOptions.OnPackageIdentityNoop,
  })
  init({
    options: WinAppSdkInitializeOptions.OnPackageIdentityNoop,
  })
  assert.deepEqual(calls, [
    [1, 8, explicit, 'preview1', '5001.70.1338.0', 0x0018],
    [2, 5, join(root, '_native', 'winappsdk', process.arch, dllName), undefined, undefined, 0x0010],
  ])

  assert.throws(() => init({ major: 1 }), /both major and minor/)
  assert.throws(() => init({ unknownOption: true }), /Unknown Windows App SDK bootstrap option/)
})
