// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

'use strict'

const assert = require('node:assert/strict')
const { spawnSync } = require('node:child_process')
const { createHash } = require('node:crypto')
const { copyFileSync, cpSync, existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } = require('node:fs')
const { tmpdir } = require('node:os')
const { join, resolve } = require('node:path')
const { test } = require('node:test')

const packageRoot = resolve(__dirname, '..')
const distDir = join(packageRoot, 'dist')
const asar = require('../runtime/asar.cjs')
const nativeLoader = require('../runtime/native-loader.cjs')

test('SEA loads only the matching addon in executable-first order, then checks the bundle', () => {
  const dir = join(tmpdir(), 'My App')
  const execPath = join(dir, 'MyApp.exe')
  const base = join(dir, 'scripts')
  for (const arch of ['x64', 'arm64', 'ia32']) {
    const file = `dynwinrt.win32-${arch}-msvc.node`
    const candidates = [
      join(dir, file),
      join(dir, 'dist', file),
      join(dir, 'node_modules', '@microsoft', 'dynwinrt', 'dist', file),
      join(dir, 'node_modules', '@microsoft', `dynwinrt-win32-${arch}-msvc`, file),
      join(base, file),
      join(base, 'node_modules', '@microsoft', 'dynwinrt', 'dist', file),
      join(base, 'node_modules', '@microsoft', `dynwinrt-win32-${arch}-msvc`, file),
    ]
    const options = { platform: 'win32', arch, execPath, load: (path) => path }
    for (const [index, expected] of candidates.entries()) {
      const checked = []
      const result = nativeLoader.resolveNativeBinding(base, {
        ...options,
        isSea: true,
        exists(path) {
          checked.push(path)
          return candidates.indexOf(path) >= index
        },
      })
      assert.equal(result, expected)
      assert.deepEqual(checked, candidates.slice(0, index + 1))
    }
    assert.equal(
      nativeLoader.resolveNativeBinding(base, { ...options, isSea: false, exists: () => true }),
      join(base, file),
    )
  }
})

test('non-SEA loading rejects a relative base instead of searching beside node.exe', () => {
  const execPath = join(tmpdir(), 'My App', 'node.exe')
  assert.throws(
    () => nativeLoader.resolveNativeBinding('virtual', { platform: 'win32', arch: 'x64', isSea: false, execPath }),
    { code: 'ERR_INVALID_ARG_VALUE' },
  )
})

test('SEA diagnostics include every tried path and retain native load errors without a real bundle directory', () => {
  const dir = join(tmpdir(), 'My App')
  const execPath = join(dir, 'MyApp.exe')
  const file = 'dynwinrt.win32-x64-msvc.node'
  const options = { platform: 'win32', arch: 'x64', execPath, isSea: true }
  for (const base of [undefined, '', 'virtual', dir]) {
    const checked = []
    assert.throws(
      () => nativeLoader.resolveNativeBinding(base, { ...options, exists: (path) => void checked.push(path) }),
      (error) => {
        assert.ok(error.message.includes(`Place ${file} beside the Node SEA executable ${execPath}`))
        assert.equal(checked.length, 4)
        for (const path of checked) assert.ok(error.message.includes(path))
        return true
      },
    )
  }
  const cause = new Error('dlopen failed')
  assert.throws(
    () =>
      nativeLoader.resolveNativeBinding(dir, {
        ...options,
        exists: (path) => path === join(dir, file),
        load() {
          throw cause
        },
      }),
    (error) => error.cause === cause && error.message.includes(join(dir, 'dist', file)),
  )
})

test('asar path helpers rewrite lexical .asar segments and distinguish real .asar files from physical directories', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'dynwinrt-asar-classify-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))

  assert.equal(
    asar.toAsarUnpackedPath('C:\\app\\resources\\app.asar\\dist\\foo.node'),
    'C:\\app\\resources\\app.asar.unpacked\\dist\\foo.node',
  )
  assert.equal(
    asar.toAsarUnpackedPath('/opt/app/resources/APP.ASAR/node_modules/@microsoft/dynwinrt/dist'),
    '/opt/app/resources/APP.ASAR.unpacked/node_modules/@microsoft/dynwinrt/dist',
  )
  assert.equal(asar.toAsarUnpackedPath('C:\\app\\resources\\app.asar.unpacked\\dist\\foo.node'), null)
  assert.equal(asar.toAsarUnpackedPath('C:\\app\\resources\\app.asar.backup\\dist\\foo.node'), null)
  assert.equal(asar.toAsarUnpackedPath('C:\\app\\node_modules\\@microsoft\\dynwinrt\\dist'), null)

  // Ordinary physical directory named `staging.asar` must NOT be treated as an Electron ASAR archive.
  const stagingDir = join(root, 'staging.asar')
  const stagingDll = join(stagingDir, '_native', 'winappsdk', process.arch, 'Microsoft.WindowsAppRuntime.Bootstrap.dll')
  mkdirSync(join(stagingDll, '..'), { recursive: true })
  writeFileSync(stagingDll, 'ordinary-directory-dll')
  assert.equal(asar.isInsideAsar(stagingDll), false)
  assert.equal(asar.findAsarUnpackedPath(stagingDll), null)
  assert.deepEqual(asar.resolveUnpackedFile(stagingDll, 'Bootstrap DLL'), {
    path: stagingDll,
    fromAsarUnpacked: false,
  })

  // Real `.asar` archive file on disk IS treated as an ASAR archive, even nested inside `staging.asar/`.
  const realArchive = join(stagingDir, 'resources', 'app.asar')
  mkdirSync(join(realArchive, '..'), { recursive: true })
  writeFileSync(realArchive, 'ASAR-ARCHIVE-FILE')
  const insideArchive = join(realArchive, 'dist', 'foo.node')
  const expectedUnpacked = join(stagingDir, 'resources', 'app.asar.unpacked', 'dist', 'foo.node')
  assert.equal(asar.isInsideAsar(insideArchive), true)
  assert.equal(asar.findAsarUnpackedPath(insideArchive), expectedUnpacked)
  assert.throws(() => asar.resolveUnpackedFile(insideArchive, 'Bootstrap DLL'), /asarUnpack/)
  mkdirSync(join(expectedUnpacked, '..'), { recursive: true })
  writeFileSync(expectedUnpacked, 'unpacked-dll')
  assert.deepEqual(asar.resolveUnpackedFile(insideArchive, 'Bootstrap DLL'), {
    path: expectedUnpacked,
    fromAsarUnpacked: true,
  })
})

test('resolveNativeBinding prefers app.asar.unpacked for real .asar archives and loads directly from physical *.asar dirs', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'dynwinrt-asar-loader-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))

  const resourcesDir = join(root, 'resources')
  mkdirSync(resourcesDir, { recursive: true })
  // Create a real file named `app.asar` on disk (matching Electron's real OS filesystem).
  writeFileSync(join(resourcesDir, 'app.asar'), 'ASAR')
  const fakeAsarDist = join(resourcesDir, 'app.asar', 'node_modules', '@microsoft', 'dynwinrt', 'dist')
  const unpackedDist = join(resourcesDir, 'app.asar.unpacked', 'node_modules', '@microsoft', 'dynwinrt', 'dist')
  mkdirSync(unpackedDist, { recursive: true })

  const addonFile = nativeLoader.ARCH_ADDON_FILES[process.arch]
  assert.ok(addonFile, `expected addon mapping for ${process.arch}`)
  const realAddon = join(distDir, addonFile)

  const attempted = []
  const fakeBinding = { ok: true }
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

  // When unpacked copy is missing for a real `.asar` archive, error includes actionable asarUnpack hint.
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

  // Ordinary physical directory named `staging.asar` loads directly without ASAR rewriting or false hints.
  const physicalStagingDist = join(root, 'staging.asar', 'dist')
  mkdirSync(physicalStagingDist, { recursive: true })
  writeFileSync(join(physicalStagingDist, addonFile), 'physical-dir-addon')
  const stagingAttempted = []
  const stagingLoaded = nativeLoader.resolveNativeBinding(physicalStagingDist, {
    platform: 'win32',
    arch: process.arch,
    load: (candidate) => {
      stagingAttempted.push(candidate)
      return { fromStaging: true }
    },
  })
  assert.deepEqual(stagingLoaded, { fromStaging: true })
  assert.deepEqual(stagingAttempted, [join(physicalStagingDist, addonFile)])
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

test('winappsdk runtime resolves unpacked Bootstrap DLLs from app.asar.unpacked, supports physical *.asar dirs, and gives bundler guidance', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'dynwinrt-winappsdk-asar-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))

  const prevEnv = process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH
  delete process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH
  t.after(() => {
    if (prevEnv === undefined) delete process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH
    else process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH = prevEnv
  })

  const loadWinappsdk = () => {
    const modulePath = require.resolve('../runtime/winappsdk.cjs')
    delete require.cache[modulePath]
    return require(modulePath)
  }

  const dllName = 'Microsoft.WindowsAppRuntime.Bootstrap.dll'
  const content = Buffer.from('unpacked-bootstrap-bytes')
  const digest = createHash('sha256').update(content).digest('hex')

  // 1. Real `.asar` archive file resolves to `.asar.unpacked`.
  const helpers = loadWinappsdk()
  const resourcesDir = join(root, 'resources')
  mkdirSync(resourcesDir, { recursive: true })
  writeFileSync(join(resourcesDir, 'app.asar'), 'ASAR')
  const asarPkg = join(resourcesDir, 'app.asar', 'node_modules', '@winapp', 'bindings')
  const unpackedDllDir = join(
    resourcesDir,
    'app.asar.unpacked',
    'node_modules',
    '@winapp',
    'bindings',
    '_native',
    'winappsdk',
    process.arch,
  )
  mkdirSync(unpackedDllDir, { recursive: true })
  const unpackedDll = join(unpackedDllDir, dllName)
  writeFileSync(unpackedDll, content)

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

  // 2. Ordinary physical directory named `staging.asar` loads directly without ASAR errors.
  const stagingHelpers = loadWinappsdk()
  const stagingPkg = join(root, 'staging.asar', 'bindings')
  const stagingDllDir = join(stagingPkg, '_native', 'winappsdk', process.arch)
  mkdirSync(stagingDllDir, { recursive: true })
  const stagingDll = join(stagingDllDir, dllName)
  writeFileSync(stagingDll, content)
  stagingHelpers.registerConfig(join(stagingPkg, '_winappsdk.cjs'), {
    schema_version: 1,
    major: 2,
    minor: 5,
    dlls: { [process.arch]: digest },
  })
  const stagingCalls = []
  stagingHelpers.createInitializer((...args) => stagingCalls.push(args))()
  assert.deepEqual(stagingCalls, [[2, 5, stagingDll]])

  // 3. Bundled consumer missing `_native/` next to bundle receives explicit CJS/ESM bundler guidance.
  rmSync(stagingDll)
  assert.throws(
    () => stagingHelpers.createInitializer(() => {})(),
    /externalize the generated package \(required when bundling CommonJS registrars into Node ESM\), or copy its _native\//,
  )
})

test('esbuild bundles pure-JS WinRT barrels cleanly and enforces explicit bundler contract for DLL-carrying packages', (t) => {
  const esbuild = require('esbuild')
  const root = mkdtempSync(join(tmpdir(), 'dynwinrt-esbuild-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))

  // 1. Pure-JS generated WinRT barrel (static `() => require('./...')` getters) bundles cleanly.
  const purePkg = join(root, 'pure-generated')
  mkdirSync(join(purePkg, 'windows', 'foundation'), { recursive: true })
  writeFileSync(
    join(purePkg, 'windows', 'foundation', 'Widget.js'),
    "const { WinGuid } = require('@microsoft/dynwinrt'); exports.Widget = class Widget { static id() { return WinGuid.parse('00000000-0000-0000-0000-000000000000'); } };\n",
  )
  writeFileSync(
    join(purePkg, 'index.js'),
    "const __exportLazy = (name, load) => { let mod; Object.defineProperty(exports, name, { enumerable: true, configurable: true, get() { return (mod ??= load())[name]; } }); };\n" +
      "__exportLazy('Widget', () => require('./windows/foundation/Widget.js'));\n",
  )
  const pureEntry = join(root, 'app-pure.js')
  const pureOut = join(root, 'out-pure', 'bundle.cjs')
  writeFileSync(pureEntry, "const { Widget } = require('./pure-generated'); module.exports = { Widget };\n")
  esbuild.buildSync({
    entryPoints: [pureEntry],
    bundle: true,
    platform: 'node',
    format: 'cjs',
    external: ['@microsoft/dynwinrt'],
    outfile: pureOut,
  })
  const pureRun = spawnSync(
    process.execPath,
    [
      '-e',
      `const assert = require('node:assert/strict');
       const Module = require('node:module');
       const orig = Module._load;
       Module._load = function(req) {
         if (req === '@microsoft/dynwinrt') return { WinGuid: { parse: (s) => 'guid:' + s } };
         return orig.apply(this, arguments);
       };
       const { Widget } = require(process.argv[1]);
       assert.equal(Widget.id(), 'guid:00000000-0000-0000-0000-000000000000');
       console.log('esbuild-pure-ok');`,
      pureOut,
    ],
    { encoding: 'utf8', windowsHide: true },
  )
  assert.equal(pureRun.status, 0, `${pureRun.stdout}\n${pureRun.stderr}`)
  assert.match(pureRun.stdout, /esbuild-pure-ok/)

  // 2. DLL-carrying generated package bundled with esbuild:
  //    - fails closed with bundler guidance when `_native/` is omitted next to the bundle
  //    - succeeds when `_native/` is copied alongside the emitted bundle
  const dllPkg = join(root, 'dll-generated')
  const dllDir = join(dllPkg, '_native', 'components', process.arch)
  mkdirSync(dllDir, { recursive: true })
  const dllBytes = Buffer.from('esbuild-component-dll')
  writeFileSync(join(dllDir, 'Contoso.Test.dll'), dllBytes)
  const dllHash = createHash('sha256').update(dllBytes).digest('hex')
  writeFileSync(
    join(dllPkg, '_native_dlls.json'),
    JSON.stringify({ schema_version: 1, dlls: { [process.arch]: { 'Contoso.Test.dll': dllHash } } }),
  )
  writeFileSync(
    join(dllPkg, '_native_dlls.cjs'),
    `'use strict';
const { createHash } = require('node:crypto');
const fs = require('node:fs');
const { join } = require('node:path');
const runtime = require('@microsoft/dynwinrt');
const config = require('./_native_dlls.json');
const baseDir = __dirname;
const dir = join(baseDir, '_native', 'components', process.arch);
const bytes = (() => {
  try { return fs.readFileSync(join(dir, 'Contoso.Test.dll')); }
  catch (error) {
    if (error && error.code === 'ENOENT') {
      throw new Error(\`Bundled native component DLL is missing: \${join(dir, 'Contoso.Test.dll')}. Reinstall the complete generated bindings package. If you bundled this generated package with a JS bundler (esbuild/Vite/Rollup/webpack), externalize the generated package (required for Node ESM bundles), or for Node CJS bundles copy its _native/ directory next to the emitted bundle (\${baseDir}).\`, { cause: error });
    }
    throw error;
  }
})();
if (createHash('sha256').update(bytes).digest('hex') !== config.dlls[process.arch]['Contoso.Test.dll']) {
  throw new Error('digest mismatch');
}
runtime.addComponentDllDirectory(dir);
module.exports = { dir };
`,
  )
  const dllEntry = join(root, 'app-dll.js')
  const dllOut = join(root, 'out-dll', 'bundle.cjs')
  writeFileSync(dllEntry, "module.exports = require('./dll-generated/_native_dlls.cjs');\n")
  esbuild.buildSync({
    entryPoints: [dllEntry],
    bundle: true,
    platform: 'node',
    format: 'cjs',
    external: ['@microsoft/dynwinrt'],
    outfile: dllOut,
  })
  const runBundledDll = () =>
    spawnSync(
      process.execPath,
      [
        '-e',
        `const Module = require('node:module');
         const registered = [];
         const orig = Module._load;
         Module._load = function(req) {
           if (req === '@microsoft/dynwinrt') return { addComponentDllDirectory(d) { registered.push(d); } };
           return orig.apply(this, arguments);
         };
         const out = require(process.argv[1]);
         console.log('REGISTERED=' + registered.join(','));`,
        dllOut,
      ],
      { encoding: 'utf8', windowsHide: true },
    )

  const missingNative = runBundledDll()
  assert.notEqual(missingNative.status, 0)
  assert.match(
    missingNative.stderr,
    /externalize the generated package \(required for Node ESM bundles\), or for Node CJS bundles copy its _native\//,
  )

  cpSync(join(dllPkg, '_native'), join(root, 'out-dll', '_native'), { recursive: true })
  const withNative = runBundledDll()
  assert.equal(withNative.status, 0, `${withNative.stdout}\n${withNative.stderr}`)
  assert.ok(withNative.stdout.includes(join(root, 'out-dll', '_native', 'components', process.arch)))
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
