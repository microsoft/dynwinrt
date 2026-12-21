// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

'use strict'

const { createRequire } = require('node:module')
const { dirname, isAbsolute, join } = require('node:path')
const { findAsarUnpackedPath, isExistingFile } = require('./asar.cjs')

const ARCH_ADDON_FILES = Object.freeze({
  x64: 'dynwinrt.win32-x64-msvc.node',
  arm64: 'dynwinrt.win32-arm64-msvc.node',
  ia32: 'dynwinrt.win32-ia32-msvc.node',
})

const ARCH_PACKAGES = Object.freeze({
  x64: '@microsoft/dynwinrt-win32-x64-msvc',
  arm64: '@microsoft/dynwinrt-win32-arm64-msvc',
  ia32: '@microsoft/dynwinrt-win32-ia32-msvc',
})

function detectNodeSea() {
  try {
    return require('node:sea').isSea() === true
  } catch {
    return false
  }
}

/**
 * Load the platform-specific `@microsoft/dynwinrt` native `.node` addon in a
 * way that is safe for Electron `app.asar` (`app.asar.unpacked` preference)
 * and JavaScript bundlers (no bare dynamic `require(expr)` or non-Windows
 * optional package requires).
 */
function resolveNativeBinding(baseDir, options = {}) {
  const platform = options.platform ?? process.platform
  const arch = options.arch ?? process.arch
  const fileExists = options.exists ?? isExistingFile

  if (platform !== 'win32') {
    throw new Error(
      `@microsoft/dynwinrt only supports Windows (win32); current platform is ${platform}/${arch}`,
    )
  }

  const addonFile = ARCH_ADDON_FILES[arch]
  if (!Object.hasOwn(ARCH_ADDON_FILES, arch)) {
    throw new Error(
      `@microsoft/dynwinrt does not support Windows architecture ${arch}; supported architectures: x64, arm64, ia32`,
    )
  }

  const isSea = options.isSea ?? detectNodeSea()
  const execPath = options.execPath ?? process.execPath
  const hasBase = typeof baseDir === 'string' && isAbsolute(baseDir)
  const loadModule = options.load ?? createRequire(isSea || !hasBase ? execPath : join(baseDir, 'index.js'))
  const errors = []
  const tried = []
  const statFn = options.stat

  const tryLoad = (candidate) => {
    tried.push(candidate)
    try {
      return loadModule(candidate)
    } catch (error) {
      errors.push({ candidate, error })
      return null
    }
  }

  // SEA bundles can have a virtual __dirname. Only load exact files, never
  // a package entry point or a module found through NODE_PATH.
  if (isSea) {
    const execDir = dirname(execPath)
    const packageFiles = (dir) => [
      join(dir, 'node_modules', '@microsoft', 'dynwinrt', 'dist', addonFile),
      join(dir, 'node_modules', ARCH_PACKAGES[arch], addonFile),
    ]
    const candidates = new Set([
      join(execDir, addonFile),
      join(execDir, 'dist', addonFile),
      ...packageFiles(execDir),
      ...(hasBase ? [join(baseDir, addonFile), ...packageFiles(baseDir)] : []),
    ])
    for (const candidate of candidates) {
      if (fileExists(candidate)) {
        const binding = tryLoad(candidate)
        if (binding) return binding
      } else {
        tried.push(`${candidate} (not found)`)
      }
    }
    const last = errors.at(-1)
    throw new Error(
      `Failed to load @microsoft/dynwinrt native binding for ${platform}/${arch}. ` +
        `Place ${addonFile} beside the Node SEA executable ${execPath}. Tried: ${tried.join(', ')}.` +
        (last ? ` ${last.candidate}: ${last.error?.message ?? last.error}` : ''),
      last ? { cause: last.error } : undefined,
    )
  }

  if (!hasBase) baseDir = dirname(execPath)

  // 1. Inside an actual Electron ASAR archive file, prefer the real unpacked
  //    `.node` file directly so loading never depends on Electron extracting
  //    the addon to %TEMP%. Ordinary directories named `*.asar` are untouched.
  const unpackedDir = findAsarUnpackedPath(baseDir, statFn)
  const insideAsar = unpackedDir !== null
  if (unpackedDir) {
    const unpackedCandidate = join(unpackedDir, addonFile)
    if (fileExists(unpackedCandidate)) {
      const binding = tryLoad(unpackedCandidate)
      if (binding) return binding
    } else {
      tried.push(`${unpackedCandidate} (not found)`)
    }
  }

  // 2. Direct sibling next to dist/index.js (normal Node / unpacked Electron).
  const localCandidate = join(baseDir, addonFile)
  if (fileExists(localCandidate)) {
    const binding = tryLoad(localCandidate)
    if (binding) return binding
  } else {
    tried.push(`${localCandidate} (not found)`)
  }

  // 3. Bundled consumer fallback: when a bundler inlines dist/index.js outside
  //    node_modules/@microsoft/dynwinrt/dist, resolve the installed package.
  if (typeof loadModule.resolve === 'function') {
    try {
      const pkgJson = loadModule.resolve('@microsoft/dynwinrt/package.json')
      const pkgDistDir = join(dirname(pkgJson), 'dist')
      if (pkgDistDir !== baseDir) {
        const pkgUnpackedDir = findAsarUnpackedPath(pkgDistDir, statFn)
        if (pkgUnpackedDir) {
          const pkgUnpackedCandidate = join(pkgUnpackedDir, addonFile)
          if (fileExists(pkgUnpackedCandidate)) {
            const binding = tryLoad(pkgUnpackedCandidate)
            if (binding) return binding
          }
        }
        const pkgCandidate = join(pkgDistDir, addonFile)
        if (fileExists(pkgCandidate)) {
          const binding = tryLoad(pkgCandidate)
          if (binding) return binding
        }
      }
    } catch {
      // Running directly from a workspace/artifact directory without node_modules.
    }
  }

  // 4. Optional standalone platform package fallback.
  const optionalPkg = ARCH_PACKAGES[arch]
  if (optionalPkg) {
    try {
      const binding = loadModule(optionalPkg)
      if (binding) return binding
    } catch (error) {
      if (error?.code !== 'MODULE_NOT_FOUND') {
        errors.push({ candidate: optionalPkg, error })
      }
    }
  }

  const last = errors[errors.length - 1]
  const asarHint = insideAsar
    ? ` When packaging with Electron ASAR, unpack native addons via asarUnpack (for example "**/node_modules/@microsoft/dynwinrt/**/*.node" or "**/*.node") so ${join(unpackedDir, addonFile)} exists on disk.`
    : ''
  const detail = last
    ? `${last.candidate}: ${last.error?.message ?? last.error}`
    : `checked ${tried.join(', ')}`
  throw new Error(
    `Failed to load @microsoft/dynwinrt native binding (${addonFile}) for ${platform}/${arch}: ${detail}.${asarHint}`,
    last ? { cause: last.error } : undefined,
  )
}

module.exports = {
  ARCH_ADDON_FILES,
  ARCH_PACKAGES,
  resolveNativeBinding,
}
