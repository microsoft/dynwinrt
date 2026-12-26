// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { strict as assert } from "node:assert";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { instantiateClass } from "./ts_runner.ts";
import { watchDiagnostics } from "./runtime_diagnostics.cjs";

test("a child leak fails the spec and the parent still writes results on teardown failure", (t) => {
  const root = mkdtempSync(join(tmpdir(), "dynwinrt-runner-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const runtime = join(root, "node_modules", "@microsoft", "dynwinrt");
  mkdirSync(runtime, { recursive: true });
  writeFileSync(join(runtime, "index.js"), `
    let scopes = 0;
    exports.getRuntimeDiagnostics = () => ({
      thread: { activeProjectedScopes: scopes },
      winrt: { memoryBufferPins: 0, asyncPendingWaits: 0, delegates: 0 }
    });
    exports.enterRoApartment = () => ({ dispose() { if (process.env.LEAK_ON_DISPOSE) scopes = 1; } });
    exports.retainScope = () => { scopes = 1; };
  `);
  writeFileSync(join(root, "index.js"), `
    exports.DeviceInformation = { async findAllAsync() {
      require("@microsoft/dynwinrt").retainScope();
      return { size: 1 };
    } };
  `);
  const specs = join(root, "specs.json");
  writeFileSync(specs, JSON.stringify({ specs: [{
    namespace: "Example", class: "DeviceInformation", instantiate: { kind: "none" },
    checks: [{ kind: "device_information_async_collection" }],
  }] }));
  for (const parentLeak of [false, true]) {
    const output = join(root, `results-${parentLeak}.json`);
    const result = spawnSync(process.execPath, [
      ...process.execArgv, fileURLToPath(new URL("./ts_runner.ts", import.meta.url)),
      "--generated", root, "--runtime", join(runtime, "index.js"), "--specs", specs, "--output", output,
    ], {
      encoding: "utf8", timeout: 40_000,
      env: { ...process.env, LEAK_ON_DISPOSE: parentLeak ? "1" : "" },
    });
    assert.equal(result.status, parentLeak ? 2 : 1, result.stderr);
    if (parentLeak) assert.match(result.stderr, /thread\.activeProjectedScopes: 0 -> 1/);
    assert.match(result.stdout, /FAIL Example\.DeviceInformation/);
    const report = JSON.parse(readFileSync(output, "utf8"));
    assert.equal(report.failed, 1);
    assert.match(report.results[0].checks[0].error, /child exited with 1: [\s\S]*thread\.activeProjectedScopes: 0 -> 1/);
  }
});

test("teardown reports all changed counters relative to the baseline", () => {
  let win32 = { resources: 2, pendingIo: 1 };
  assert.throws(() => {
    const runtime = { getRuntimeDiagnostics: () => ({ win32 }) };
    using diagnostics = watchDiagnostics("win32", { runtime });
    win32 = { resources: 4, pendingIo: 0 };
  }, /win32\.resources: 2 -> 4 \(delta \+2\); win32\.pendingIo: 1 -> 0 \(delta -1\)/);
});

test("WinRT teardown ignores GC-owned values and runs after disposal", () => {
  const thread = { activeProjectedScopes: 0 };
  let winrt = { memoryBufferPins: 0, asyncPendingWaits: 0, delegates: 0, values: 0 };
  const runtime = { getRuntimeDiagnostics: () => ({ thread, winrt }) };
  using diagnostics = watchDiagnostics("winrt", { runtime });
  using owner = { [Symbol.dispose]() { winrt = { ...winrt, delegates: 0 }; } };
  winrt = { ...winrt, delegates: 1, values: 5 };
});

test("COM always checks owners but only checks explicitly managed values on request", () => {
  function run(includeComValues: boolean, references: number) {
    let com = { values: 0, references: 0 };
    const runtime = { getRuntimeDiagnostics: () => ({ com }) };
    using diagnostics = watchDiagnostics("com", { runtime, includeComValues });
    com = { values: 1, references };
  }
  run(false, 0);
  assert.throws(() => run(false, 1), /com\.references: 0 -> 1/);
  assert.throws(() => run(true, 0), /com\.values: 0 -> 1/);
});

test("instantiateClass invokes constructors", () => {
  class Example {
    constructor(readonly value: string) {}
  }

  const result = instantiateClass(
    "Example",
    { kind: "constructor", args: ["value"] },
    Example,
  );

  assert.ok(result instanceof Example);
  assert.equal(result.value, "value");
});

test("instantiateClass rejects unknown kinds", () => {
  const invalidInstantiate = JSON.parse('{"kind":"unsupported"}');

  assert.throws(
    () => instantiateClass("Example", invalidInstantiate, class Example {}),
    /Unknown instantiate kind: unsupported/,
  );
});
