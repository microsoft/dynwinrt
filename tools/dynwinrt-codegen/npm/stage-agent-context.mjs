// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { accessSync, copyFileSync, cpSync, existsSync, rmSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('.', import.meta.url))
const skill = join('skills', 'dynwinrt')
// The standalone release artifact has already been staged in CI.
if (existsSync(join(root, '..', 'Cargo.toml'))) {
  const context = join(root, '..', '..', '..', 'docs', 'agent-context')
  copyFileSync(join(context, 'llms.txt'), join(root, 'llms.txt'))
  rmSync(join(root, skill), { recursive: true, force: true })
  cpSync(join(context, skill), join(root, skill), { recursive: true })
}
accessSync(join(root, 'llms.txt'))
accessSync(join(root, skill, 'SKILL.md'))
for (const name of ['winrt', 'com', 'win32', 'errors', 'desktop-agent']) {
  accessSync(join(root, skill, 'references', `${name}.md`))
}
