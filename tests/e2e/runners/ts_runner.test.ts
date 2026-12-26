// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { strict as assert } from "node:assert";
import { test } from "node:test";

import { instantiateClass } from "./ts_runner.ts";
import { watchDiagnostics } from "./runtime_diagnostics.cjs";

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
