// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

'use strict'

const fs = require('node:fs')
const { createRequire } = require('node:module')

// Match an Electron `.asar` archive path segment (never `.asar.unpacked`).
const ASAR_SEGMENT = /(^|[\\/])([^\\/]+\.asar)(?=[\\/]|$)/i
const ASAR_SEGMENT_GLOBAL = /(^|[\\/])([^\\/]+\.asar)(?=[\\/]|$)/gi

let cachedRealFs = null

function getRealFs() {
  if (cachedRealFs) return cachedRealFs
  if (process.versions && process.versions.electron && typeof __filename === 'string') {
    try {
      cachedRealFs = createRequire(__filename)('original-fs')
      return cachedRealFs
    } catch {}
  }
  cachedRealFs = fs
  return cachedRealFs
}

/**
 * Pure lexical rewrite of an `.asar` path segment to `.asar.unpacked`.
 * Use `findAsarUnpackedPath()` when inspecting filesystem paths so ordinary
 * directories named `*.asar` are not mistaken for Electron ASAR archives.
 */
function toAsarUnpackedPath(targetPath) {
  if (typeof targetPath !== 'string' || !ASAR_SEGMENT.test(targetPath)) {
    return null
  }
  return targetPath.replace(ASAR_SEGMENT, '$1$2.unpacked')
}

/**
 * Return the corresponding `.asar.unpacked` path only when `targetPath`
 * traverses an actual `.asar` archive file on the real filesystem (not an
 * ordinary physical directory whose name happens to end in `.asar`).
 */
function findAsarUnpackedPath(targetPath, statFn) {
  if (typeof targetPath !== 'string') return null
  const stat = statFn || getRealFs().statSync
  ASAR_SEGMENT_GLOBAL.lastIndex = 0
  let match
  while ((match = ASAR_SEGMENT_GLOBAL.exec(targetPath)) !== null) {
    const end = match.index + match[1].length + match[2].length
    const archivePath = targetPath.slice(0, end)
    try {
      if (stat(archivePath).isFile()) {
        return archivePath + '.unpacked' + targetPath.slice(end)
      }
    } catch {}
  }
  return null
}

function isInsideAsar(targetPath, statFn) {
  return findAsarUnpackedPath(targetPath, statFn) !== null
}

function isExistingFile(targetPath) {
  try {
    return fs.statSync(targetPath).isFile()
  } catch {
    return false
  }
}

function isExistingDirectory(targetPath) {
  try {
    return fs.statSync(targetPath).isDirectory()
  } catch {
    return false
  }
}

/**
 * Resolve a native DLL/resource path so Electron apps load the real filesystem
 * file unpacked into `<archive>.asar.unpacked` rather than passing a virtual
 * `.asar` path to Win32 `LoadLibrary` / `AddDllDirectory`. Ordinary physical
 * directories whose names end in `.asar` are left unchanged.
 */
function resolveUnpackedFile(targetPath, label, unpackPattern = '**/_native/**/*.dll', statFn) {
  const unpacked = findAsarUnpackedPath(targetPath, statFn)
  if (!unpacked) {
    return { path: targetPath, fromAsarUnpacked: false }
  }
  if (isExistingFile(unpacked)) {
    return { path: unpacked, fromAsarUnpacked: true }
  }
  throw new Error(
    `${label} cannot be loaded from inside an Electron ASAR archive (${targetPath}). ` +
      `Configure your packager's asarUnpack (for example "${unpackPattern}") so the unpacked ` +
      `file exists at ${unpacked}.`,
  )
}

module.exports = {
  isInsideAsar,
  toAsarUnpackedPath,
  findAsarUnpackedPath,
  isExistingFile,
  isExistingDirectory,
  resolveUnpackedFile,
}
