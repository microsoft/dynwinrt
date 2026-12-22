// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/**
 * Generated-code JavaScript benchmark harness for dynwinrt.
 *
 * Generates real WinRT bindings (Uri, PropertyValue, Geopoint, Buffer) into an
 * auto-cleaned temporary directory, verifies exact WinRT return values before
 * every timing loop, and emits both a human-readable table and structured JSON.
 *
 * Usage:
 *   node benchmarks/js/bench_generated.mjs [options]
 *
 * Options:
 *   --iterations <N>           Timed iterations per round (default: 10000)
 *   --rounds <N>               Timed rounds per benchmark (default: 5)
 *   --warmup <N>               Warmup iterations per benchmark (default: 500)
 *   --startup-runs <N>         Cold-startup subprocess runs (default: 3, 0 to skip)
 *   --module-format <cjs|esm>  Generated JS module format (default: cjs)
 *   --codegen <path>           Path to dynwinrt-codegen executable (or DYNWINRT_CODEGEN)
 *   --winmd <path>             Path to Windows.winmd (or DYNWINRT_WINDOWS_WINMD)
 *   --runtime <path>           Path to @microsoft/dynwinrt winrt.js entrypoint
 *   --json <path>              Write structured JSON report to <path>
 *   --json-only                Print only JSON to stdout (suppress table)
 *   --keep-generated           Keep temporary generated directory after exit
 */

import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import { createRequire } from 'node:module'
import os from 'node:os'
import path from 'node:path'
import process from 'node:process'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { parseArgs } from 'node:util'

const __filename = fileURLToPath(import.meta.url)
const __dirname = path.dirname(__filename)
const REPO_ROOT = path.resolve(__dirname, '..', '..')

const TEST_URL = 'https://example.com:8080/path?q=1#frag'
const OTHER_URL = 'https://other.example.com/'

function parseCliArgs() {
  const { values } = parseArgs({
    options: {
      iterations: { type: 'string', default: '10000' },
      rounds: { type: 'string', default: '5' },
      warmup: { type: 'string', default: '500' },
      'startup-runs': { type: 'string', default: '3' },
      'module-format': { type: 'string', default: 'cjs' },
      codegen: { type: 'string' },
      winmd: { type: 'string' },
      runtime: { type: 'string' },
      json: { type: 'string' },
      'json-only': { type: 'boolean', default: false },
      'keep-generated': { type: 'boolean', default: false },
      help: { type: 'boolean', short: 'h', default: false },
    },
    strict: true,
  })

  if (values.help) {
    console.log(
      [
        'Usage: node benchmarks/js/bench_generated.mjs [options]',
        '',
        'Options:',
        '  --iterations <N>           Timed iterations per round (default: 10000)',
        '  --rounds <N>               Timed rounds per benchmark (default: 5)',
        '  --warmup <N>               Warmup iterations per benchmark (default: 500)',
        '  --startup-runs <N>         Cold-startup subprocess runs (default: 3, 0 to skip)',
        '  --module-format <cjs|esm>  Generated JS module format (default: cjs)',
        '  --codegen <path>           Path to dynwinrt-codegen executable (or DYNWINRT_CODEGEN)',
        '  --winmd <path>             Path to Windows.winmd (or DYNWINRT_WINDOWS_WINMD)',
        '  --runtime <path>           Path to bindings/js/dist/winrt.js',
        '  --json <path>              Write JSON report to file',
        '  --json-only                Emit only JSON on stdout',
        '  --keep-generated           Do not delete temporary generated directory',
      ].join('\n'),
    )
    process.exit(0)
  }

  const iterations = Number.parseInt(values.iterations, 10)
  const rounds = Number(values.rounds)
  const warmup = Number.parseInt(values.warmup, 10)
  const startupRuns = Number.parseInt(values['startup-runs'], 10)
  const moduleFormat = values['module-format']

  if (!Number.isInteger(iterations) || iterations < 1) {
    throw new Error(`--iterations must be a positive integer, got: ${values.iterations}`)
  }
  if (!Number.isSafeInteger(rounds) || rounds < 1 || !/^\d+$/.test(values.rounds)) {
    throw new Error(`--rounds must be a positive integer, got: ${values.rounds}`)
  }
  if (!Number.isInteger(warmup) || warmup < 0) {
    throw new Error(`--warmup must be a non-negative integer, got: ${values.warmup}`)
  }
  if (!Number.isInteger(startupRuns) || startupRuns < 0) {
    throw new Error(`--startup-runs must be a non-negative integer, got: ${values['startup-runs']}`)
  }
  if (moduleFormat !== 'cjs' && moduleFormat !== 'esm') {
    throw new Error(`--module-format must be "cjs" or "esm", got: ${moduleFormat}`)
  }

  const hasEnvCodegen = Object.prototype.hasOwnProperty.call(process.env, 'DYNWINRT_CODEGEN')
  const hasEnvWinmd = Object.prototype.hasOwnProperty.call(process.env, 'DYNWINRT_WINDOWS_WINMD')

  return {
    iterations,
    rounds,
    warmup,
    startupRuns,
    moduleFormat,
    codegen: values.codegen !== undefined ? values.codegen : hasEnvCodegen ? process.env.DYNWINRT_CODEGEN : null,
    codegenSource: values.codegen !== undefined ? '--codegen' : 'DYNWINRT_CODEGEN',
    windowsWinmd:
      values.winmd !== undefined ? values.winmd : hasEnvWinmd ? process.env.DYNWINRT_WINDOWS_WINMD : null,
    windowsWinmdSource: values.winmd !== undefined ? '--winmd' : 'DYNWINRT_WINDOWS_WINMD',
    runtime: values.runtime ?? null,
    jsonPath: values.json ?? null,
    jsonOnly: values['json-only'],
    keepGenerated: values['keep-generated'],
  }
}

function resolveWindowsWinmd(explicitPath, sourceLabel) {
  if (explicitPath === null) {
    return null
  }
  if (typeof explicitPath !== 'string' || explicitPath.trim() === '') {
    throw new Error(`Configured ${sourceLabel} is empty.`)
  }
  const resolved = path.resolve(explicitPath)
  if (!fs.existsSync(resolved) || !fs.statSync(resolved).isFile()) {
    throw new Error(`Configured ${sourceLabel} does not exist or is not a file: ${resolved}`)
  }
  return resolved
}

function resolveCargoTargetRoot() {
  const configured = process.env.CARGO_TARGET_DIR
  if (configured && configured.trim() !== '') {
    return path.isAbsolute(configured) ? configured : path.resolve(REPO_ROOT, configured)
  }
  return path.join(REPO_ROOT, 'target')
}

function resolveCodegenInvocation(explicitPath, sourceLabel) {
  if (explicitPath !== null) {
    if (typeof explicitPath !== 'string' || explicitPath.trim() === '') {
      throw new Error(`Configured ${sourceLabel} is empty.`)
    }
    const resolved = path.resolve(explicitPath)
    if (!fs.existsSync(resolved) || !fs.statSync(resolved).isFile()) {
      throw new Error(`Configured ${sourceLabel} executable not found: ${resolved}`)
    }
    return { command: resolved, prefixArgs: [], label: resolved }
  }

  const targetRoot = resolveCargoTargetRoot()
  const candidates = [
    path.join(targetRoot, 'release', 'dynwinrt-codegen.exe'),
    path.join(targetRoot, 'debug', 'dynwinrt-codegen.exe'),
  ]
  for (const candidate of candidates) {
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

function resolveRuntimePath(explicitRuntime) {
  const runtimePath = explicitRuntime
    ? path.resolve(explicitRuntime)
    : path.join(REPO_ROOT, 'bindings', 'js', 'dist', 'winrt.js')
  if (!fs.existsSync(runtimePath)) {
    throw new Error(
      `JS binding runtime not found at ${runtimePath}. Build it first with: cd bindings/js && npm install && npm run build`,
    )
  }
  return runtimePath
}

function installLocalRuntimePackage(tempRoot, runtimePath) {
  const scopeDir = path.join(tempRoot, 'node_modules', '@microsoft')
  fs.mkdirSync(scopeDir, { recursive: true })
  const pkgDir = path.join(scopeDir, 'dynwinrt')
  const defaultBindingsDir = path.join(REPO_ROOT, 'bindings', 'js')
  const defaultEntry = path.join(defaultBindingsDir, 'dist', 'winrt.js')

  if (path.resolve(runtimePath).toLowerCase() === path.resolve(defaultEntry).toLowerCase()) {
    fs.symlinkSync(defaultBindingsDir, pkgDir, 'junction')
    return { cleanup: () => fs.unlinkSync(pkgDir) }
  }

  fs.mkdirSync(pkgDir, { recursive: true })
  const normalized = runtimePath.replace(/\\/g, '/')
  fs.writeFileSync(
    path.join(pkgDir, 'package.json'),
    JSON.stringify({ name: '@microsoft/dynwinrt', version: '0.1.0', main: './index.js' }, null, 2),
  )
  fs.writeFileSync(path.join(pkgDir, 'index.js'), `module.exports = require(${JSON.stringify(normalized)});\n`)
  return { cleanup: () => {} }
}

function runCodegen(codegen, generatedDir, moduleFormat, windowsWinmd) {
  const specPath = path.join(path.dirname(generatedDir), 'bench_spec.json')
  const spec = {
    version: 1,
    namespaces: [],
    classes: [
      'Windows.Foundation.Uri',
      'Windows.Foundation.PropertyValue',
      'Windows.Devices.Geolocation.Geopoint',
      'Windows.Storage.Streams.Buffer',
    ],
  }
  fs.writeFileSync(specPath, JSON.stringify(spec, null, 2))

  const args = [
    ...codegen.prefixArgs,
    'generate',
    ...(windowsWinmd ? ['--winmd', windowsWinmd] : []),
    '--spec',
    specPath,
    '--lang',
    'js',
    '--module-format',
    moduleFormat,
    '--output',
    generatedDir,
  ]

  const t0 = process.hrtime.bigint()
  const proc = spawnSync(codegen.command, args, {
    cwd: REPO_ROOT,
    encoding: 'utf8',
    windowsHide: true,
  })
  const elapsedMs = Number(process.hrtime.bigint() - t0) / 1e6

  if (proc.error) {
    throw new Error(`Failed to spawn dynwinrt-codegen: ${proc.error.message}`)
  }
  if (proc.status !== 0) {
    throw new Error(
      `dynwinrt-codegen exited with code ${proc.status}:\n${proc.stderr || proc.stdout}`,
    )
  }
  return elapsedMs
}

function timeTight(iterations, warmup, fn) {
  let sink
  for (let i = 0; i < warmup; i++) {
    sink = fn()
  }
  const t0 = process.hrtime.bigint()
  for (let i = 0; i < iterations; i++) {
    sink = fn()
  }
  const elapsedNs = Number(process.hrtime.bigint() - t0)
  if (sink === Symbol.for('unreachable')) {
    throw new Error('unreachable')
  }
  return elapsedNs
}

function timeChunked(iterations, warmup, fn, cleanupBatch, batchSize = 500) {
  let warmRemaining = warmup
  while (warmRemaining > 0) {
    const count = Math.min(warmRemaining, batchSize)
    const warm = new Array(count)
    for (let i = 0; i < count; i++) {
      warm[i] = fn()
    }
    cleanupBatch(warm)
    warmRemaining -= count
  }

  let totalNs = 0n
  let remaining = iterations
  while (remaining > 0) {
    const count = Math.min(remaining, batchSize)
    const batch = new Array(count)
    const t0 = process.hrtime.bigint()
    for (let i = 0; i < count; i++) {
      batch[i] = fn()
    }
    totalNs += process.hrtime.bigint() - t0
    cleanupBatch(batch)
    remaining -= count
  }

  return Number(totalNs)
}

function timeScopedChunked(
  iterations,
  warmup,
  createScope,
  fn,
  batchSize = 500,
) {
  let warmRemaining = warmup
  while (warmRemaining > 0) {
    const count = Math.min(warmRemaining, batchSize)
    const scope = createScope()
    try {
      for (let i = 0; i < count; i++) {
        fn()
      }
    } finally {
      scope.dispose()
    }
    warmRemaining -= count
  }

  let totalNs = 0n
  let remaining = iterations
  while (remaining > 0) {
    const count = Math.min(remaining, batchSize)
    const scope = createScope()
    try {
      const t0 = process.hrtime.bigint()
      for (let i = 0; i < count; i++) {
        fn()
      }
      totalNs += process.hrtime.bigint() - t0
    } finally {
      scope.dispose()
    }
    remaining -= count
  }

  return Number(totalNs)
}

function benchmark(timer, rounds) {
  return (name, category, iterations, warmup, ...args) => {
    const samples = []
    for (let i = 0; i < rounds; i++) {
      samples.push(timer(iterations, i === 0 ? warmup : 0, ...args))
    }
    return makeResult(name, category, iterations, samples)
  }
}

function makeResult(name, category, iterations, samples) {
  const { median: totalNs, min, max } = summarize(samples)
  const nsPerOp = totalNs / iterations
  const usPerOp = nsPerOp / 1000
  const opsPerSec = nsPerOp > 0 ? 1e9 / nsPerOp : 0
  return {
    name,
    category,
    iterations,
    rounds: samples.length,
    median_ns_per_op: Number(nsPerOp.toFixed(2)),
    min_ns_per_op: Number((min / iterations).toFixed(2)),
    max_ns_per_op: Number((max / iterations).toFixed(2)),
    ns_per_op: Number(nsPerOp.toFixed(2)),
    us_per_op: Number(usPerOp.toFixed(3)),
    ops_per_sec: Math.round(opsPerSec),
    total_ms: Number((totalNs / 1e6).toFixed(3)),
  }
}

function summarize(values) {
  const sorted = [...values].sort((a, b) => a - b)
  const mid = Math.floor(sorted.length / 2)
  const median = sorted.length % 2 === 0 ? (sorted[mid - 1] + sorted[mid]) / 2 : sorted[mid]
  return { median, min: sorted[0], max: sorted.at(-1) }
}

function measureColdStartup(name, runs, script) {
  const samplesMs = []
  for (let i = 0; i < runs; i++) {
    const proc = spawnSync(process.execPath, ['--input-type=module', '-e', script], {
      cwd: REPO_ROOT,
      encoding: 'utf8',
      windowsHide: true,
    })
    if (proc.error || proc.status !== 0) {
      throw new Error(
        `Cold startup probe "${name}" failed (exit ${proc.status}): ${proc.stderr || proc.error?.message}`,
      )
    }
    const ns = Number(proc.stdout.trim())
    if (!Number.isFinite(ns)) {
      throw new Error(`Invalid startup timing from "${name}": ${proc.stdout}`)
    }
    samplesMs.push(Number((ns / 1e6).toFixed(3)))
  }
  const { median, min, max } = summarize(samplesMs)
  return {
    name,
    runs,
    median_ms: Number(median.toFixed(3)),
    min_ms: min,
    max_ms: max,
    samples_ms: samplesMs,
  }
}

function formatDuration(ns) {
  if (ns >= 1e6) return `${(ns / 1e6).toFixed(2)} ms`
  if (ns >= 1000) return `${(ns / 1000).toFixed(2)} us`
  return `${ns.toFixed(1)} ns`
}

function printTable(report) {
  console.log(
    `\ndynwinrt JS Generated Benchmark (${report.config.module_format.toUpperCase()}, Node ${report.host.node_version}, median of ${report.config.rounds} rounds × ${report.config.iterations} iters, codegen ${report.codegen_ms.toFixed(1)} ms)\n`,
  )
  const nameWidth = Math.max(
    'Benchmark'.length,
    ...report.benchmarks.map((b) => b.name.length),
  )
  const catWidth = Math.max(
    'Category'.length,
    ...report.benchmarks.map((b) => b.category.length),
  )

  const header = [
    'Benchmark'.padEnd(nameWidth),
    'Category'.padEnd(catWidth),
    'Time/op'.padStart(11),
    'ns/op'.padStart(11),
    'ops/sec'.padStart(12),
  ].join(' | ')
  console.log(header)
  console.log('-'.repeat(header.length))

  for (const row of report.benchmarks) {
    console.log(
      [
        row.name.padEnd(nameWidth),
        row.category.padEnd(catWidth),
        formatDuration(row.ns_per_op).padStart(11),
        row.ns_per_op.toFixed(1).padStart(11),
        row.ops_per_sec.toLocaleString('en-US').padStart(12),
      ].join(' | '),
    )
  }

  if (report.startup.length > 0) {
    console.log('\nCold Startup (fresh Node subprocesses):')
    for (const s of report.startup) {
      console.log(
        `  ${s.name.padEnd(28)} median ${s.median_ms.toFixed(2)} ms  (min ${s.min_ms.toFixed(2)} ms, max ${s.max_ms.toFixed(2)} ms, n=${s.runs})`,
      )
    }
  }
}

async function main() {
  const opts = parseCliArgs()
  const windowsWinmd = resolveWindowsWinmd(opts.windowsWinmd, opts.windowsWinmdSource)
  const codegen = resolveCodegenInvocation(opts.codegen, opts.codegenSource)
  const runtimePath = resolveRuntimePath(opts.runtime)

  const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'dynwinrt-bench-js-'))
  const generatedDir = path.join(tempRoot, 'generated')
  let runtimeLink = { cleanup: () => {} }

  try {
    runtimeLink = installLocalRuntimePackage(tempRoot, runtimePath)
    const codegenMs = runCodegen(codegen, generatedDir, opts.moduleFormat, windowsWinmd)

    const requireFromTemp = createRequire(path.join(generatedDir, 'package.json'))
    const runtime = requireFromTemp(runtimePath)
    runtime.roInitialize(1)
    const { unboxObject } = runtime

    let Uri, PropertyValue, Geopoint, BufferClass
    let createProjectedLifetimeScope, withProjectedLifetimeScope, releaseProjected
    let uriModulePath

    if (opts.moduleFormat === 'esm') {
      uriModulePath = path.join(generatedDir, 'windows', 'foundation', 'Uri.js')
      const uriMod = await import(pathToFileURL(uriModulePath).href)
      const pvMod = await import(
        pathToFileURL(path.join(generatedDir, 'windows', 'foundation', 'PropertyValue.js')).href
      )
      const geoMod = await import(
        pathToFileURL(path.join(generatedDir, 'windows', 'devices', 'geolocation', 'Geopoint.js'))
          .href
      )
      const bufMod = await import(
        pathToFileURL(path.join(generatedDir, 'windows', 'storage', 'streams', 'Buffer.js')).href
      )
      const lifeMod = await import(pathToFileURL(path.join(generatedDir, 'lifetime.js')).href)
      Uri = uriMod.Uri
      PropertyValue = pvMod.PropertyValue
      Geopoint = geoMod.Geopoint
      BufferClass = bufMod.Buffer
      createProjectedLifetimeScope = lifeMod.createProjectedLifetimeScope
      withProjectedLifetimeScope = lifeMod.withProjectedLifetimeScope
      releaseProjected = lifeMod.releaseProjected
    } else {
      uriModulePath = path.join(generatedDir, 'windows', 'foundation', 'Uri.js')
      ;({ Uri } = requireFromTemp(uriModulePath))
      ;({ PropertyValue } = requireFromTemp(
        path.join(generatedDir, 'windows', 'foundation', 'PropertyValue.js'),
      ))
      ;({ Geopoint } = requireFromTemp(
        path.join(generatedDir, 'windows', 'devices', 'geolocation', 'Geopoint.js'),
      ))
      ;({ Buffer: BufferClass } = requireFromTemp(
        path.join(generatedDir, 'windows', 'storage', 'streams', 'Buffer.js'),
      ))
      ;({
        createProjectedLifetimeScope,
        withProjectedLifetimeScope,
        releaseProjected,
      } = requireFromTemp(path.join(generatedDir, 'lifetime.js')))
    }

    const releaseBatch = (items) => {
      for (let i = 0; i < items.length; i++) {
        releaseProjected(items[i])
      }
    }

    // Create reusable test instances and verify exact WinRT results before timing.
    const uri = Uri.createUri(TEST_URL)
    const uri2 = Uri.createUri(TEST_URL)
    const uriOther = Uri.createUri(OTHER_URL)

    try {
      assert.equal(uri.port, 8080)
      assert.equal(uri.host, 'example.com')
      assert.equal(uri.suspicious, false)
      assert.equal(uri.absoluteCanonicalUri, TEST_URL)
      assert.equal(uri.equals(uri2), true)
      assert.equal(uri.equals(uriOther), false)

      const qpCheck = uri.queryParsed
      try {
        assert.notEqual(qpCheck, null)
        assert.equal(qpCheck.getFirstValueByName('q'), '1')
      } finally {
        releaseProjected(qpCheck)
      }

      const combinedCheck = uri.combineUri('/sub')
      try {
        assert.notEqual(combinedCheck, null)
        assert.equal(combinedCheck.absoluteUri, 'https://example.com:8080/sub')
      } finally {
        releaseProjected(combinedCheck)
      }

      const pvI32Check = PropertyValue.createInt32(42)
      try {
        assert.equal(unboxObject(pvI32Check), 42)
      } finally {
        releaseProjected(pvI32Check)
      }

      const pvF64Check = PropertyValue.createDouble(3.14)
      try {
        assert.equal(unboxObject(pvF64Check), 3.14)
      } finally {
        releaseProjected(pvF64Check)
      }

      const pvStrCheck = PropertyValue.createString('hello world')
      try {
        assert.equal(unboxObject(pvStrCheck), 'hello world')
      } finally {
        releaseProjected(pvStrCheck)
      }

      const geoPos = { latitude: 47.643, longitude: -122.131, altitude: 100.0 }
      const gpCheck = Geopoint.create(geoPos)
      try {
        const pos = gpCheck.position
        assert.equal(pos.latitude, 47.643)
        assert.equal(pos.longitude, -122.131)
        assert.equal(pos.altitude, 100.0)
      } finally {
        releaseProjected(gpCheck)
      }

      const bufCheck = BufferClass.create(64)
      try {
        assert.equal(bufCheck.capacity, 64)
        assert.equal(bufCheck.length, 0)
        bufCheck.length = 16
        assert.equal(bufCheck.length, 16)
      } finally {
        releaseProjected(bufCheck)
      }

      // Verify active ProjectedLifetimeScope tracks and releases created objects.
      const scopedHost = withProjectedLifetimeScope(() => {
        const scopedUri = Uri.createUri(TEST_URL)
        assert.equal(scopedUri.port, 8080)
        return scopedUri.host
      })
      assert.equal(scopedHost, 'example.com')

      const N = opts.iterations
      const W = opts.warmup
      const benchTight = benchmark(timeTight, opts.rounds)
      const benchChunked = benchmark(timeChunked, opts.rounds)
      const benchScopedChunked = benchmark(timeScopedChunked, opts.rounds)
      const benchmarks = []

      // --- Property getters & methods (no active scope) ---
      benchmarks.push(benchTight('uri.port', 'getter', N, W, () => uri.port))
      benchmarks.push(benchTight('uri.host', 'getter', N, W, () => uri.host))
      benchmarks.push(benchTight('uri.suspicious', 'getter', N, W, () => uri.suspicious))
      benchmarks.push(
        benchChunked('uri.queryParsed (no scope)', 'getter_object', N, W, () => uri.queryParsed, releaseBatch),
      )
      benchmarks.push(
        benchTight('uri.absoluteCanonicalUri', 'getter_non_default', N, W, () => uri.absoluteCanonicalUri),
      )
      benchmarks.push(benchTight('uri.equals(uri2)', 'method', N, W, () => uri.equals(uri2)))
      benchmarks.push(
        benchChunked('uri.combineUri("/sub")', 'method_object', N, W, () => uri.combineUri('/sub'), releaseBatch),
      )

      // --- Factories & statics (no active scope) ---
      benchmarks.push(
        benchChunked('Uri.createUri (no scope)', 'factory', N, W, () => Uri.createUri(TEST_URL), releaseBatch),
      )
      benchmarks.push(
        benchChunked(
          'PropertyValue.createInt32',
          'static',
          N,
          W,
          () => PropertyValue.createInt32(42),
          releaseBatch,
        ),
      )
      benchmarks.push(
        benchChunked(
          'PropertyValue.createDouble',
          'static',
          N,
          W,
          () => PropertyValue.createDouble(3.14),
          releaseBatch,
        ),
      )
      benchmarks.push(
        benchChunked(
          'PropertyValue.createString',
          'static',
          N,
          W,
          () => PropertyValue.createString('hello world'),
          releaseBatch,
        ),
      )
      benchmarks.push(
        benchChunked(
          'Geopoint.create',
          'factory_struct',
          N,
          W,
          () => Geopoint.create(geoPos),
          releaseBatch,
        ),
      )
      benchmarks.push(
        benchChunked(
          'Buffer.create(64) + length',
          'factory_prop',
          N,
          W,
          () => {
            const b = BufferClass.create(64)
            b.length = 16
            return b
          },
          releaseBatch,
        ),
      )

      // --- Active ProjectedLifetimeScope comparisons ---
      benchmarks.push(
        benchScopedChunked(
          'uri.port (active scope)',
          'scope_active',
          N,
          W,
          createProjectedLifetimeScope,
          () => uri.port,
        ),
      )
      benchmarks.push(
        benchScopedChunked(
          'uri.queryParsed (active scope)',
          'scope_active',
          N,
          W,
          createProjectedLifetimeScope,
          () => uri.queryParsed,
        ),
      )
      benchmarks.push(
        benchScopedChunked(
          'Uri.createUri (active scope)',
          'scope_active',
          N,
          W,
          createProjectedLifetimeScope,
          () => Uri.createUri(TEST_URL),
        ),
      )
      benchmarks.push(
        benchTight('withProjectedLifetimeScope(Uri.createUri)', 'scope_roundtrip', N, W, () =>
          withProjectedLifetimeScope(() => Uri.createUri(TEST_URL)),
        ),
      )

      // --- Cold startup subprocesses ---
      const startup = []
      if (opts.startupRuns > 0) {
        startup.push(
          measureColdStartup(
            'cold_require_runtime',
            opts.startupRuns,
            `import { createRequire } from 'node:module'; const req = createRequire(import.meta.url); const t0 = process.hrtime.bigint(); req(${JSON.stringify(runtimePath)}); console.log((process.hrtime.bigint() - t0).toString());`,
          ),
        )
        const uriScript =
          opts.moduleFormat === 'esm'
            ? `const t0 = process.hrtime.bigint(); await import(${JSON.stringify(pathToFileURL(uriModulePath).href)}); console.log((process.hrtime.bigint() - t0).toString());`
            : `import { createRequire } from 'node:module'; const req = createRequire(import.meta.url); const t0 = process.hrtime.bigint(); req(${JSON.stringify(uriModulePath)}); console.log((process.hrtime.bigint() - t0).toString());`
        startup.push(measureColdStartup(`cold_load_uri_${opts.moduleFormat}`, opts.startupRuns, uriScript))
      }

      const cpus = os.cpus()
      const report = {
        schema_version: 1,
        harness: 'js_generated',
        timestamp: new Date().toISOString(),
        host: {
          node_version: process.version,
          platform: process.platform,
          arch: process.arch,
          cpu: cpus[0]?.model ?? 'unknown',
          logical_cores: cpus.length,
        },
        config: {
          iterations: N,
          rounds: opts.rounds,
          warmup: W,
          startup_runs: opts.startupRuns,
          module_format: opts.moduleFormat,
          codegen: codegen.label,
          windows_winmd: windowsWinmd,
          runtime: runtimePath,
        },
        codegen_ms: Number(codegenMs.toFixed(2)),
        benchmarks,
        startup,
      }

      if (opts.jsonPath) {
        const outPath = path.resolve(opts.jsonPath)
        fs.mkdirSync(path.dirname(outPath), { recursive: true })
        fs.writeFileSync(outPath, `${JSON.stringify(report, null, 2)}\n`, 'utf8')
      }

      if (opts.jsonOnly) {
        console.log(JSON.stringify(report, null, 2))
      } else {
        printTable(report)
        console.log('\nJSON:')
        console.log(JSON.stringify(report, null, 2))
      }
    } finally {
      releaseProjected(uri, uri2, uriOther)
    }
  } finally {
    if (!opts.keepGenerated) {
      try {
        runtimeLink.cleanup()
      } catch {
        // Ignore link cleanup errors if setup failed early.
      }
      fs.rmSync(tempRoot, { recursive: true, force: true })
    } else {
      console.error(`Kept generated directory: ${tempRoot}`)
    }
  }
}

main().catch((error) => {
  console.error(error instanceof Error ? error.stack || error.message : String(error))
  process.exit(1)
})
