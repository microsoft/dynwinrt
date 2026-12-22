// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const repo = fileURLToPath(new URL('../../../', import.meta.url))
const skill = 'skills/dynwinrt/SKILL.md'
const references = ['winrt', 'com', 'win32', 'errors', 'desktop-agent'].map(
  (name) => `skills/dynwinrt/references/${name}.md`,
)

for (const [name, directory, prefix] of [
  ['@microsoft/dynwinrt', 'bindings/js', 'dist/'],
  ['@microsoft/dynwinrt-codegen', 'tools/dynwinrt-codegen/npm', ''],
]) {
  test(`${name} resolves and packs the canonical agent context`, () => {
    const cwd = join(repo, directory)
    const require = createRequire(join(cwd, 'package.json'))
    const [pack] = JSON.parse(
      execFileSync(process.execPath, [process.env.npm_execpath, 'pack', '--dry-run', '--json', '--silent'], {
        cwd,
        encoding: 'utf8',
      }),
    )
    assert.equal(require.resolve(`${name}/llms.txt`), join(cwd, prefix, 'llms.txt'))
    assert.equal(require.resolve(`${name}/skill`), join(cwd, prefix, skill))
    const paths = new Set(pack.files.map((file) => file.path))
    for (const path of ['llms.txt', skill, ...references]) {
      assert.ok(paths.has(prefix + path), `Missing ${prefix + path} in ${name}`)
      assert.deepEqual(
        readFileSync(join(cwd, prefix, path)),
        readFileSync(join(repo, 'docs/agent-context', path)),
        path,
      )
    }
  })
}
