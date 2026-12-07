// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

'use strict'

const { statSync } = require('node:fs')

// Match an Electron `.asar` archive path segment (never `.asar.unpacked`).
const ASAR_SEGMENT = /(^|[\\/])([^\\/]+\.asar)([\\/]|$)/i

function isInsideAsar(targetPath) {
  return typeof targetPath === 'string' && ASAR_SEGMENT.test(targetPath)
}

function toAsarUnpackedPath(targetPath) {
  if (typeof targetPath !== 'string' || !ASAR_SEGMENT.test(targetPath)) {
    return null
  }
  return targetPath.replace(ASAR_SEGMENT, '$1$2.unpacked$3')
}

function isExistingFile(targetPath) {
  try {
    return statSync(targetPath).isFile()
  } catch {
    return false
  }
}

function isExistingDirectory(targetPath) {
  try {
    return statSync(targetPath).isDirectory()
  } catch {
    return false
  }
}

/**
 * Resolve a native DLL/resource path so Electron apps load the real filesystem
 * file unpacked into `<archive>.asar.unpacked` rather than passing a virtual
 * `.asar` path to Win32 `LoadLibrary` / `AddDllDirectory`.
 */
function resolveUnpackedFile(targetPath, label, unpackPattern = '**/_native/**/*.dll') {
  if (!isInsideAsar(targetPath)) {
    return { path: targetPath, fromAsarUnpacked: false }
  }
  const unpacked = toAsarUnpackedPath(targetPath)
  if (unpacked && isExistingFile(unpacked)) {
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
  isExistingFile,
  isExistingDirectory,
  resolveUnpackedFile,
}
