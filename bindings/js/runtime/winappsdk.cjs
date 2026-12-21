// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

'use strict'

const { createHash } = require('node:crypto')
const { readFileSync, readdirSync, statSync } = require('node:fs')
const os = require('node:os')
const { basename, dirname, isAbsolute, join, resolve, sep } = require('node:path')
const { findAsarUnpackedPath, isExistingDirectory, isExistingFile, resolveUnpackedFile } = require('./asar.cjs')

const configurations = new Map()
const dllName = 'Microsoft.WindowsAppRuntime.Bootstrap.dll'

// NuGet uses <id>/<version>; winapp also restores <id>.<version>.
const sdkVersion =
  /^(?:microsoft\.windowsappsdk(?:\.[a-z][\w-]*)*\.)?(\d+)\.(\d+)\.(\d+)(?:\.(\d+))?(?:-([a-z0-9-]+(?:\.[a-z0-9-]+)*))?(?:\+[a-z0-9-]+(?:\.[a-z0-9-]+)*)?$/i

function compareVersions(a, b) {
  for (let i = 1; i <= 4; i++) {
    const diff = BigInt(a[i] ?? 0) - BigInt(b[i] ?? 0)
    if (diff) return diff > 0 ? 1 : -1
  }
  if (!a[5] || !b[5]) return Number(!a[5]) - Number(!b[5])
  const left = a[5].split('.')
  const right = b[5].split('.')
  for (let i = 0; i < Math.min(left.length, right.length); i++) {
    const x = left[i]
    const y = right[i]
    if (x === y) continue
    const numericX = /^\d+$/.test(x)
    const numericY = /^\d+$/.test(y)
    if (numericX !== numericY) return numericX ? -1 : 1
    if (!numericX) return x > y ? 1 : -1
    if (BigInt(x) !== BigInt(y)) return BigInt(x) > BigInt(y) ? 1 : -1
  }
  return left.length - right.length
}

function directories(root) {
  const dir = findAsarUnpackedPath(root) ?? root
  try {
    return readdirSync(dir, { withFileTypes: true })
      .filter((entry) => entry.isDirectory() || (entry.isSymbolicLink() && isExistingDirectory(join(dir, entry.name))))
      .map((entry) => entry.name)
      .sort()
  } catch (error) {
    if (['ENOENT', 'ENOTDIR', 'EACCES', 'EPERM', 'ELOOP'].includes(error.code)) return []
    throw error
  }
}

function findWinappsdkBootstrapDll(options = {}) {
  if (!options || typeof options !== 'object' || Array.isArray(options) ||
      Object.keys(options).some((key) => !['major', 'minor', 'arch', 'searchRoots'].includes(key))) {
    throw new TypeError('Expected Windows App SDK discovery options: major, minor, arch, searchRoots')
  }
  const { major, minor, arch = process.arch, searchRoots = [] } = options
  if (!['x64', 'arm64'].includes(arch)) throw new TypeError('arch must be x64 or arm64')
  for (const value of [major, minor]) {
    if (value !== undefined && (!Number.isInteger(value) || value < 0 || value > 65535)) {
      throw new TypeError('major and minor must be integers between 0 and 65535')
    }
  }
  if (!Array.isArray(searchRoots) || searchRoots.some((root) => typeof root !== 'string' || !root.trim() || root.includes('\0'))) {
    throw new TypeError('searchRoots must be an array of nonempty paths without NUL')
  }

  const native = join('runtimes', `win-${arch}`, 'native', dllName)
  function candidate(file) {
    const path = resolve(file)
    if (!isExistingFile(findAsarUnpackedPath(path) ?? path)) return null
    const parts = dirname(path).split(sep).reverse()
    const target = /^(?:win-)?(x64|arm64|x86|arm)$/i.exec(parts[0].toLowerCase() === 'native' ? parts[1] : parts[0])
    if (target && target[1].toLowerCase() !== arch) return null
    if (major !== undefined || minor !== undefined) {
      if (!path.toLowerCase().endsWith(sep + native.toLowerCase())) return null
      const packageDir = parts[3]
      if (!/^microsoft\.windowsappsdk/i.test(packageDir) && !/^microsoft\.windowsappsdk/i.test(parts[4])) return null
      const version = sdkVersion.exec(packageDir)
      if (!version || (major !== undefined && Number(version[1]) !== major) ||
          (minor !== undefined && Number(version[2]) !== minor)) return null
    }
    return resolveUnpackedFile(path, 'Windows App SDK bootstrap DLL').path
  }

  function packages(caches) {
    let best = null
    for (const cache of caches) {
      for (const id of directories(cache)) {
        if (!/^microsoft\.windowsappsdk/i.test(id)) continue
        const root = join(cache, id)
        const versions = sdkVersion.test(id) ? [root] : directories(root).map((name) => join(root, name))
        for (const dir of versions) {
          const version = sdkVersion.exec(basename(dir))
          if (!version || (best && compareVersions(version, best.version) <= 0)) continue
          const path = candidate(join(dir, native))
          if (path) best = { version, path }
        }
      }
    }
    return best?.path ?? null
  }

  const override = process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH
  const explicit = override && candidate(override)
  if (explicit) return explicit
  for (const root of searchRoots) {
    const path = (basename(root).toLowerCase() === dllName.toLowerCase() ? candidate(root) : null)
      ?? candidate(join(root, dllName)) ?? candidate(join(root, '.winapp', 'bin', arch, dllName))
      ?? packages([join(root, '.winapp', 'packages')]) ?? candidate(join(root, native))
      ?? packages([root])
    if (path) return path
  }
  const executable = dirname(process.execPath)
  const app = process.argv[1] ? dirname(resolve(process.argv[1])) : executable
  for (const root of new Set([process.cwd(), app, executable])) {
    const path = candidate(join(root, '.winapp', 'bin', arch, dllName)) ?? packages([join(root, '.winapp', 'packages')])
    if (path) return path
  }
  const adjacent = candidate(join(executable, dllName))
  if (adjacent) return adjacent
  let home
  try {
    home = os.homedir()
  } catch {
    // A profile is optional for service accounts with an explicit NuGet cache.
  }
  const caches = home ? [join(home, '.winapp', 'packages')] : []
  const nuget = process.env.NUGET_PACKAGES || (home && join(home, '.nuget', 'packages'))
  if (nuget) caches.push(nuget)
  return packages(caches)
}

function configuration(source, value) {
  const invalid = (reason) => new TypeError(`Invalid Windows App SDK configuration from ${source}: ${reason}`)
  if (typeof source !== 'string' || !isAbsolute(source)) {
    throw invalid('source must be the absolute generated configuration module path')
  }
  if (
    !value ||
    typeof value !== 'object' ||
    Array.isArray(value) ||
    Object.keys(value).sort().join(',') !== 'dlls,major,minor,schema_version'
  ) {
    throw invalid('unexpected configuration fields')
  }
  if (value.schema_version !== 1) throw invalid('unsupported schema_version')
  for (const name of ['major', 'minor']) {
    if (!Number.isInteger(value[name]) || value[name] < 0 || value[name] > 65535) {
      throw invalid(`${name} must be an integer between 0 and 65535`)
    }
  }
  if (
    !value.dlls ||
    typeof value.dlls !== 'object' ||
    !Object.keys(value.dlls).length ||
    Object.keys(value.dlls).some((arch) => !['x64', 'arm64'].includes(arch))
  ) {
    throw invalid('x64 and/or arm64 DLL digests are required')
  }
  const dlls = {}
  for (const arch of Object.keys(value.dlls).sort()) {
    if (typeof value.dlls[arch] !== 'string' || !/^[0-9a-f]{64}$/.test(value.dlls[arch])) {
      throw invalid(`invalid ${arch} SHA-256 digest`)
    }
    dlls[arch] = value.dlls[arch]
  }
  return Object.freeze({
    source: resolve(source),
    major: value.major,
    minor: value.minor,
    dlls: Object.freeze(dlls),
    identity: JSON.stringify([value.major, value.minor, dlls]),
  })
}

function registerConfig(source, value) {
  const config = configuration(source, value)
  const previous = configurations.get(config.source)
  if (previous && previous.identity !== config.identity) {
    throw new Error(`Windows App SDK configuration changed in ${config.source}; restart with one SDK bundle`)
  }
  configurations.set(config.source, config)
}

function discover() {
  const configs = [...configurations.values()].sort((a, b) => a.source.localeCompare(b.source))
  if (!configs.length) {
    throw new Error(
      'No generated Windows App SDK configuration has been imported. Import the generated bindings package ' +
        'before initWinappsdk(), or pass major, minor and bootstrapDllPath explicitly.',
    )
  }
  const first = configs[0]
  if (configs.some((item) => item.identity !== first.identity)) {
    throw new Error(
      'Conflicting generated Windows App SDK configurations: ' +
        configs.map((item) => `${item.source}: ${item.major}.${item.minor}`).join('; ') +
        '. Use one consistent SDK bundle or pass explicit initialization arguments.',
    )
  }
  return first
}

function explicitPath(value) {
  if (typeof value !== 'string' || !value.trim() || value.includes('\0')) {
    throw new TypeError('Windows App SDK bootstrapDllPath must be a nonempty path without NUL')
  }
  const path = resolve(value)
  if (!statSync(path).isFile()) {
    throw new Error(`Windows App SDK bootstrap DLL is not a file: ${path}`)
  }
  return path
}

function resourcePath(config) {
  if (process.platform !== 'win32' || !['x64', 'arm64'].includes(process.arch)) {
    throw new Error(`Unsupported Node platform ${process.platform}/${process.arch}; use Windows x64 or ARM64 Node.js`)
  }
  if (!config.dlls[process.arch]) {
    throw new Error(
      `Windows App SDK configuration from ${config.source} has no ${process.arch} DLL; install matching bindings`,
    )
  }
  const rawPath = join(dirname(config.source), '_native', 'winappsdk', process.arch, dllName)
  const { path } = resolveUnpackedFile(
    rawPath,
    'Generated Windows App SDK bootstrap DLL',
    '**/_native/winappsdk/**/*.dll',
  )
  let bytes
  try {
    bytes = readFileSync(path)
  } catch (error) {
    if (error.code !== 'ENOENT') throw error
    throw new Error(
      `Generated Windows App SDK bootstrap DLL is missing: ${path}. Reinstall the complete generated package. ` +
        `If you bundled the generated package with a JS bundler (esbuild/Vite/Rollup/webpack), externalize the ` +
        `generated package (required when bundling CommonJS registrars into Node ESM), or copy its _native/ directory ` +
        `next to the emitted bundle (${dirname(config.source)}) for CJS or native --module-format esm bundles.`,
      { cause: error },
    )
  }
  const digest = createHash('sha256').update(bytes).digest('hex')
  if (digest !== config.dlls[process.arch]) {
    throw new Error(`Windows App SDK bootstrap DLL digest mismatch: ${path}. Reinstall the complete generated package.`)
  }
  return path
}

const WinAppSdkInitializeOptions = Object.freeze({
  None: 0x0000,
  OnErrorDebugBreak: 0x0001,
  OnErrorDebugBreakIfDebuggerAttached: 0x0002,
  OnErrorFailFast: 0x0004,
  OnNoMatchShowUi: 0x0008,
  OnPackageIdentityNoop: 0x0010,
})

const validOptionKeys = new Set([
  'major',
  'minor',
  'versionTag',
  'minVersion',
  'options',
  'bootstrapDllPath',
])

function invokeWithExtra(initialize, major, minor, path, opts) {
  const hasExtra =
    opts.versionTag !== undefined || opts.minVersion !== undefined || opts.options !== undefined
  if (!hasExtra) {
    return path === undefined ? initialize(major, minor) : initialize(major, minor, path)
  }
  return initialize(major, minor, path, opts.versionTag, opts.minVersion, opts.options)
}

function createInitializer(initialize) {
  return function initWinappsdk(major, minor, bootstrapDllPath) {
    if (arguments.length === 1 && major !== null && typeof major === 'object' && !Array.isArray(major)) {
      const opts = major
      for (const key of Object.keys(opts)) {
        if (!validOptionKeys.has(key)) {
          throw new TypeError(`Unknown Windows App SDK bootstrap option: ${key}`)
        }
      }
      if (opts.major !== undefined || opts.minor !== undefined) {
        if (opts.major === undefined || opts.minor === undefined) {
          throw new TypeError('initWinappsdk() requires both major and minor, or neither')
        }
        const path =
          opts.bootstrapDllPath === undefined ? undefined : explicitPath(opts.bootstrapDllPath)
        return invokeWithExtra(initialize, opts.major, opts.minor, path, opts)
      }
      const config = discover()
      const override =
        opts.bootstrapDllPath !== undefined
          ? opts.bootstrapDllPath
          : process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH
      const path = override !== undefined ? explicitPath(override) : resourcePath(config)
      return invokeWithExtra(initialize, config.major, config.minor, path, opts)
    }
    if (arguments.length !== 0) {
      if (major === undefined || minor === undefined) {
        throw new TypeError('initWinappsdk() requires both major and minor, or neither')
      }
      if (bootstrapDllPath === undefined) return initialize(major, minor)
      return initialize(major, minor, explicitPath(bootstrapDllPath))
    }
    const config = discover()
    const override = process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH
    const path = override !== undefined ? explicitPath(override) : resourcePath(config)
    return initialize(config.major, config.minor, path)
  }
}

module.exports.registerConfig = registerConfig
module.exports.findWinappsdkBootstrapDll = findWinappsdkBootstrapDll
module.exports.createInitializer = createInitializer
module.exports.WinAppSdkInitializeOptions = WinAppSdkInitializeOptions
