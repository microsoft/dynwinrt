// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

export function resolveCodegenInvocation(cliPath) {
  const explicitPath = cliPath ?? process.env.DYNWINRT_CODEGEN
  if (explicitPath !== undefined) {
    const sourceLabel = cliPath !== undefined ? '--codegen' : 'DYNWINRT_CODEGEN'
    if (typeof explicitPath !== 'string' || explicitPath.trim() === '') {
      throw new Error(`Configured ${sourceLabel} is empty.`)
    }
    const resolved = path.resolve(explicitPath)
    if (!fs.existsSync(resolved) || !fs.statSync(resolved).isFile()) {
      throw new Error(`Configured ${sourceLabel} executable not found: ${resolved}`)
    }
    return { command: resolved, prefixArgs: [], label: resolved }
  }

  const configured = process.env.CARGO_TARGET_DIR
  const root = fileURLToPath(new URL('../../', import.meta.url))
  const targetRoot = path.resolve(root, configured?.trim() ? configured : 'target')
  for (const profile of ['release', 'debug']) {
    const candidate = path.join(targetRoot, profile, 'dynwinrt-codegen.exe')
    if (fs.existsSync(candidate) && fs.statSync(candidate).isFile()) {
      return { command: candidate, prefixArgs: [], label: candidate }
    }
  }

  return {
    command: 'cargo',
    prefixArgs: ['run', '-p', 'dynwinrt-codegen', '--release', '--quiet', '--'],
    label: 'cargo run -p dynwinrt-codegen --release',
  }
}
