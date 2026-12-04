// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { createRequire } from "node:module";
import path from "node:path";
import { pathToFileURL } from "node:url";

const require = createRequire(import.meta.url);
const [runtimePath, generatedPath, moduleKind, expectedFailure] =
  process.argv.slice(2);
const runtime = require(runtimePath);
runtime.roInitialize(1);

const generated =
  moduleKind === "esm"
    ? await import(pathToFileURL(path.join(generatedPath, "index.mjs")).href)
    : require(generatedPath);
const scope = generated.createProjectedLifetimeScope();
let callbacks = 0;
let callbackError;
let failure;
const timeout = setTimeout(() => {
  console.error("Timed out waiting for the generated ThreadPool callback");
  process.exit(2);
}, 10_000);

try {
  await generated.ThreadPool.runAsync((operation) => {
    try {
      assert.ok(operation instanceof runtime.DynWinRtValue);
      assert.equal(operation.isNull(), false);
      callbacks += 1;
    } catch (error) {
      callbackError = error;
    } finally {
      operation.release();
    }
  });
  assert.ifError(callbackError);
  assert.equal(callbacks, 1);
  const map = new generated.StringMap();
  let observed;
  const off = map.onMapChanged((sender, event) => { observed = [sender, event]; });
  try { map.insert("raw", "value"); } finally { off(); }
  for (const raw of observed) {
    assert.ok(raw instanceof runtime.DynWinRtValue);
    raw.cast(runtime.WinGuid.parse("00000000-0000-0000-c000-000000000046")).release();
    raw.release();
  }
  const keys = [];
  const projected = generated.MapChangedEventHandler_String_StringCreate((_, event) => { keys.push(event.key); });
  const offProjected = map.onMapChanged(projected);
  projected.release();
  try { map.insert("projected", "value"); } finally { offProjected(); }
  map.insert("unsubscribed", "value");
  assert.deepEqual(keys, ["projected"]);
  generated.releaseProjected(map);
  const work = generated.WorkItemHandlerCreate(() => {});
  try {
    const item = new generated.PreallocatedWorkItem(work);
    generated.releaseProjected(item);
  } finally {
    work.release();
  }
  let completionCalls = 0;
  const completion = generated.AsyncActionCompletedHandlerCreate(() => { completionCalls++; });
  let setterCalls = 0;
  let lastSet = null;
  const action = generated.IAsyncAction.implement({
    setCompleted(value) { lastSet = value; setterCalls++; },
    getCompleted() { return completion; },
    getResults() {},
  }, generated.IAsyncInfo.implementation({
    getId() { return 1; }, getStatus() { return 0; }, getErrorCode() { return 0; }, cancel() {}, close() {},
  }));
  try {
    action.value.completed = null;
    assert.equal(setterCalls, 1);
    assert.equal(lastSet, null);
    const completed = action.value.completed;
    assert.equal(typeof completed, "function");
    assert.equal(completed._obj.asRaw(), completion.asRaw());
    completed(action.value, 1);
    assert.equal(completionCalls, 1);
    action.value.completed = completed;
    assert.equal(setterCalls, 2);
    assert.equal(lastSet._obj.asRaw(), completion.asRaw());
    generated.releaseProjected(completed);
    assert.ok(completed._obj.isNull());
  } finally {
    if (lastSet) generated.releaseProjected(lastSet);
    action.dispose();
    completion.release();
  }
} catch (error) {
  failure = error;
} finally {
  clearTimeout(timeout);
  scope.dispose();
}

// Generated callback wrappers are GC-owned; release them before the child exits.
await new Promise((resolve) => setImmediate(resolve));
global.gc();
await new Promise((resolve) => setImmediate(resolve));

if (expectedFailure === "expect-selection-failure") {
  assert.equal(callbacks, 0);
  assert.match(String(failure), /Failed to recover `?WinGUID`?/);
} else {
  assert.ifError(failure);
}
console.log(
  JSON.stringify({
    language: "js",
    arch: process.arch,
    module: moduleKind,
    callbacks,
    error: failure ? String(failure) : null,
  }),
);
