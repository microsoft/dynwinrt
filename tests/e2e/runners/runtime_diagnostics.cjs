// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

const assert = require("node:assert/strict");

// Declare this guard before the apartment so `using` drains owners first.
function watchDiagnostics(domain, {
  runtime = require("../../../bindings/js/dist/winrt.js"),
  includeComValues = false,
} = {}) {
  const before = runtime.getRuntimeDiagnostics();
  const sections = domain === "winrt" ? {
    thread: ["activeProjectedScopes"],
    winrt: ["memoryBufferPins", "asyncPendingWaits", "delegates"],
  } : { [domain]: Object.keys(before[domain]) };
  // Inline COM scalar arguments and void results are not apartment owners.
  if (domain === "com" && !includeComValues) {
    sections.com = sections.com.filter(field => field !== "values");
  }
  return {
    [Symbol.dispose]() {
      const after = runtime.getRuntimeDiagnostics();
      const changes = [];
      for (const [section, fields] of Object.entries(sections)) {
        for (const field of fields) {
          const start = before[section][field];
          const end = after[section][field];
          if (start !== end) {
            changes.push(`${section}.${field}: ${start} -> ${end} (delta ${end > start ? "+" : ""}${end - start})`);
          }
        }
      }
      if (changes.length) assert.fail(`Runtime teardown mismatch: ${changes.join("; ")}`);
    },
  };
}

// WinRT children run directly on Node 18+, without native `using` support.
async function runWinrt(runtime, run) {
  const diagnostics = watchDiagnostics("winrt", { runtime });
  const owners = [];
  const errors = [];
  function own(owner) {
    owners.push(owner);
    return owner;
  }
  try {
    own(runtime.enterRoApartment(1));
    await run(own);
  } catch (error) {
    errors.push(error);
  } finally {
    for (const owner of owners.reverse()) {
      try { owner.dispose(); } catch (error) { errors.push(error); }
    }
    try { diagnostics[Symbol.dispose](); } catch (error) { errors.push(error); }
  }
  if (errors.length === 1) throw errors[0];
  if (errors.length) {
    // The implementation runner serializes only the stack to its parent.
    throw new AggregateError(errors, errors.map(e => e?.stack ?? String(e)).join("\n"));
  }
}

module.exports = { watchDiagnostics, runWinrt };
