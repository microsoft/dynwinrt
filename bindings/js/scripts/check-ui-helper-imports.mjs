// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { readFileSync } from 'node:fs'
import { extname } from 'node:path'
import {
  assertNoDispatcherQueueImports,
  assertNoDpapiImports,
  assertNoEagerWin32Imports,
  assertNoUiHelperImports,
  readPeImports,
} from './pe-imports.mjs'

const files = process.argv.slice(2)
if (!files.length) throw new Error('Usage: node check-ui-helper-imports.mjs <production.node|production.pyd> [...]')
for (const file of files) {
  if (!['.node', '.pyd'].includes(extname(file).toLowerCase())) {
    throw new Error(`Expected a production .node or .pyd binary: ${file}`)
  }
  const bytes = readFileSync(file)
  const ordinary = readPeImports(bytes)
  const combined = readPeImports(bytes, { includeDelayImports: true })
  assertNoUiHelperImports(combined)
  assertNoDispatcherQueueImports(combined)
  assertNoDpapiImports(combined)
  // Other optional subsystems permit delay imports.
  assertNoEagerWin32Imports(ordinary)
  console.log(`Verified production native import policies: ${file}`)
}
