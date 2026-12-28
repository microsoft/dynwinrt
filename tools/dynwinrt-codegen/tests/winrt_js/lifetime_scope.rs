// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::support;

const WINDOWS_WINMD: &str =
    r"C:\Program Files (x86)\Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd";
const VS_NODE: &str = r"C:\Program Files\Microsoft Visual Studio\2022\Enterprise\MSBuild\Microsoft\VisualStudio\NodeJs\node.exe";

#[test]
fn projected_lifetime_scope_is_inactive_until_created() {
    if !Path::new(WINDOWS_WINMD).exists() {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    }
    let node = if Path::new(VS_NODE).exists() {
        PathBuf::from(VS_NODE)
    } else {
        PathBuf::from("node")
    };
    let output =
        std::env::temp_dir().join(format!("dynwinrt-codegen-lifetime-{}", std::process::id()));
    let _ = fs::remove_dir_all(&output);
    let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--namespace",
            "Windows.Foundation",
            "--class-name",
            "Uri",
            // The VM fallback cases run without require or an installed addon.
            "--import-name",
            "./runtime.js",
            "--output",
        ])
        .arg(&output)
        .status()
        .expect("spawn dynwinrt-codegen");
    assert!(status.success());

    let script = r#"
global.WeakRef = class {
  constructor() { throw new Error('Projection scopes must retain strong references.'); }
};
const lifetimePath = process.argv[2];
const lifetime = require(lifetimePath);
const unscoped = { release() { throw new Error('unscoped release'); } };
lifetime.trackProjectedValue(unscoped, 'Unscoped');

const raw = { released: 0, release() { this.released += 1; } };
const projectedRaw = { released: 0, release() { this.released += 1; } };
const RuntimeClass = {
  _fromNativeBorrowed(value) {
    if (value !== raw) throw new Error('projectAs passed the wrong raw value');
    return { _obj: projectedRaw };
  },
};
const projected = lifetime.projectAs(raw, RuntimeClass);
if (raw.released !== 0) throw new Error('projectAs consumed the raw value');
lifetime.releaseProjected(projected);
lifetime.releaseProjected(projected);
if (projectedRaw.released !== 2) throw new Error('releaseProjected was not repeatable');

const transferredRaw = { released: 0, release() { this.released += 1; } };
const transferred = lifetime.projectAs(transferredRaw, {
  _fromNativeBorrowed(value) { return { _obj: value }; },
});
if (transferredRaw.released !== 0) throw new Error('projectAs released a transferred raw value');
lifetime.releaseProjected(transferred);
if (transferredRaw.released !== 1) throw new Error('releaseProjected did not release a transferred value');

const existingRaw = { released: 0, release() { this.released += 1; } };
const existing = { _obj: existingRaw };
const reprojected = lifetime.projectAs(existing, {
  _fromNativeBorrowed(value) { return { _obj: value }; },
});
if (reprojected._obj !== existingRaw || existingRaw.released !== 0) {
  throw new Error('projectAs consumed an existing wrapper');
}

const failedRaw = { released: 0, release() { this.released += 1; } };
let projectionRejected = false;
try {
  lifetime.projectAs(failedRaw, {
    _fromNativeBorrowed() { throw new Error('projection failed'); },
  });
} catch (error) {
  projectionRejected = error.message === 'projection failed';
}
if (!projectionRejected || failedRaw.released !== 0) {
  throw new Error('projectAs consumed a failed raw projection');
}

const invalidTargetRaw = { released: 0, release() { this.released += 1; } };
let invalidTargetRejected = false;
try { lifetime.projectAs(invalidTargetRaw, {}); }
catch (error) { invalidTargetRejected = error instanceof TypeError; }
if (!invalidTargetRejected || invalidTargetRaw.released !== 0) {
  throw new Error('projectAs consumed an invalid target value');
}

let invalidReleaseRejected = false;
try { lifetime.releaseProjected({}); }
catch (error) { invalidReleaseRejected = error instanceof TypeError; }
if (!invalidReleaseRejected) throw new Error('releaseProjected accepted an invalid wrapper');

const outer = lifetime.createProjectedLifetimeScope();
const castSource = {
  released: 0,
  release() { this.released += 1; },
  cast(iid) {
    if (iid !== 'iid') throw new Error('wrong iid');
    return castResult;
  },
};
const castResult = { released: 0, release() { this.released += 1; } };
const castValue = lifetime.castProjectedValue(castSource, 'iid', 'Cast');
if (castValue !== castResult || castSource.released !== 1) {
  throw new Error('castProjectedValue did not consume the source value');
}
const borrowedCastSource = {
  released: 0,
  release() { this.released += 1; },
  cast() { return castResult; },
};
if (lifetime.castProjectedValueBorrowed(borrowedCastSource, 'iid', 'BorrowedCast') !== castResult) {
  throw new Error('castProjectedValueBorrowed returned the wrong value');
}
if (borrowedCastSource.released !== 0) {
  throw new Error('castProjectedValueBorrowed consumed the source value');
}
const first = { released: 0, release() { this.released += 1; } };
lifetime.trackProjectedValue(first, 'First');
const firstWrapper = { _obj: first };
lifetime.releaseProjected(firstWrapper);

const inner = lifetime.createProjectedLifetimeScope();
const second = { released: 0, release() { this.released += 1; } };
lifetime.trackProjectedValue(second, 'Second');
let lifoRejected = false;
try { outer.dispose(); } catch { lifoRejected = true; }
if (!lifoRejected) throw new Error('out-of-order scope disposal was accepted');
inner.dispose();
outer.dispose();
if (first.released !== 1 || second.released !== 1 || castResult.released !== 1) {
  throw new Error('values were not released once');
}
if (!outer.disposed || !inner.disposed) throw new Error('scopes were not marked disposed');

const retryScope = lifetime.createProjectedLifetimeScope();
const stable = { released: 0, release() { this.released += 1; } };
const flaky = {
  attempts: 0,
  release() {
    this.attempts += 1;
    if (this.attempts === 1) throw new Error('retry release');
  },
};
lifetime.trackProjectedValue(flaky, 'Flaky');
lifetime.trackProjectedValue(stable, 'Stable');
let releaseRejected = false;
try { retryScope.dispose(); } catch { releaseRejected = true; }
if (!releaseRejected) throw new Error('failed release was accepted');
if (retryScope.disposed) throw new Error('failed scope was marked disposed');
if (stable.released !== 1 || flaky.attempts !== 1) throw new Error('first release pass was incorrect');
retryScope.dispose();
if (!retryScope.disposed) throw new Error('retried scope was not disposed');
if (stable.released !== 1 || flaky.attempts !== 2) throw new Error('retry did not retain only failed values');

if (typeof Symbol.dispose === 'symbol') {
  const disposableValue = { released: 0, release() { this.released += 1; } };
  const disposableScope = lifetime.createProjectedLifetimeScope();
  if (typeof disposableScope[Symbol.dispose] !== 'function') {
    throw new Error('ProjectedLifetimeScope is missing [Symbol.dispose]()');
  }
  lifetime.trackProjectedValue(disposableValue, 'Disposable');
  disposableScope[Symbol.dispose]();
  disposableScope[Symbol.dispose]();
  if (!disposableScope.disposed || disposableValue.released !== 1) {
    throw new Error('[Symbol.dispose]() did not dispose idempotently');
  }

  class ClosableSample {
    constructor() { this.closed = 0; }
    close() { this.closed += 1; }
  }
  lifetime.defineSymbolDispose(ClosableSample);
  const sample = new ClosableSample();
  if (typeof sample[Symbol.dispose] !== 'function') {
    throw new Error('defineSymbolDispose did not attach [Symbol.dispose]');
  }
  if (Object.getOwnPropertyDescriptor(ClosableSample.prototype, Symbol.dispose).enumerable) {
    throw new Error('[Symbol.dispose] should be non-enumerable');
  }
  sample[Symbol.dispose]();
  if (sample.closed !== 1) throw new Error('[Symbol.dispose]() did not invoke close()');
}

// Simulated Node 18 realm where Symbol.dispose is undefined must not define prototype["undefined"].
const vm = require('node:vm');
const fs = require('node:fs');
const node18Lifetime = {};
const FakeSymbol = Object.assign(() => Symbol(), { iterator: Symbol.iterator, for: Symbol.for, toStringTag: Symbol.toStringTag });
vm.runInNewContext(fs.readFileSync(lifetimePath, 'utf8'), {
  exports: node18Lifetime,
  Promise,
  AbortSignal,
  Symbol: FakeSymbol,
});
class Node18Closable { close() {} }
node18Lifetime.defineSymbolDispose(Node18Closable);
if (Object.prototype.hasOwnProperty.call(Node18Closable.prototype, 'undefined')) {
  throw new Error('defineSymbolDispose polluted prototype["undefined"] when Symbol.dispose is absent');
}

// assertSyncCallback rejects async/generator callbacks and non-functions.
for (const bad of [async () => {}, function* () {}, async function* () {}, 42, null]) {
  let threw = false;
  try { lifetime.assertSyncCallback(bad, 'TestEvent'); } catch (e) { threw = e instanceof TypeError; }
  if (!threw) throw new Error('assertSyncCallback failed to reject invalid callback');
}

// ProjectedLifetimeScope.dispose() fails closed while a cancelled async op is unsettled,
// and disposeAsync() drains then disposes cleanly.
const __watchdog = setTimeout(() => {
  console.error('LIFETIME_TEST_TIMEOUT');
  process.exit(2);
}, 15000);
(async () => {
  const drainScope = lifetime.createProjectedLifetimeScope();
  const tracked = { released: 0, release() { this.released += 1; } };
  lifetime.trackProjectedValue(tracked, 'TrackedDuringCancel');

  let resolveTerminal;
  const terminalPromise = new Promise((r) => { resolveTerminal = r; });
  let opReleased = 0;
  const op = lifetime.createProgressAsync(
    undefined,
    () => ({
      toPromise() { return new Promise(() => {}); },
      onProgress() {},
      cancel() {},
      waitTerminal(ms) {
        if (ms !== undefined && ms <= 30) return new Promise((r) => setTimeout(() => r(false), ms));
        return terminalPromise;
      },
      release() { opReleased += 1; },
    }),
  );
  op.cancel({ force: true });
  try { await op; } catch (error) {
    if (error.code !== 'ERR_WINRT_CANCELED') throw new Error('unexpected force-cancel error');
  }
  if (opReleased !== 1) throw new Error('force-canceled op was not released after capturing waitTerminal');

  let blocked = false;
  try { drainScope.dispose(); } catch (error) { blocked = /cancelled WinRT async operation/.test(error.message); }
  if (!blocked || drainScope.disposed || tracked.released !== 0) {
    throw new Error('scope.dispose() did not fail closed for unsettled cancelled op');
  }

  let timedOut = false;
  try { await drainScope.disposeAsync(20); } catch (error) { timedOut = /Timed out/.test(error.message); }
  if (!timedOut || drainScope.disposed || tracked.released !== 0) {
    throw new Error('scope.disposeAsync(timeout) did not time out cleanly');
  }

  setTimeout(() => resolveTerminal(true), 20);
  if (typeof Symbol.asyncDispose === 'symbol') {
    await drainScope[Symbol.asyncDispose]();
  } else {
    await drainScope.disposeAsync();
  }
  if (!drainScope.disposed || tracked.released !== 1) {
    throw new Error('scope.disposeAsync() did not drain and dispose cleanly');
  }

  // Finding #2: force-cancel outside any scope must NOT invoke waitTerminal() or leak unhandled rejections.
  let waitTerminalCalls = 0;
  const unscopedOp = lifetime.createProgressAsync(
    undefined,
    () => ({
      toPromise() { return new Promise(() => {}); },
      onProgress() {},
      cancel() {},
      waitTerminal() { waitTerminalCalls += 1; return Promise.reject(new Error('should not be called')); },
      release() {},
    }),
  );
  unscopedOp.cancel({ force: true });
  try { await unscopedOp; } catch {}
  if (waitTerminalCalls !== 0) {
    throw new Error('force-cancel without active scope must not start waitTerminal()');
  }

  // Finding #2: failing terminal observer inside scope must fail closed (never delete entry or dispose).
  const failObserverScope = lifetime.createProjectedLifetimeScope();
  const failTracked = { released: 0, release() { this.released += 1; } };
  lifetime.trackProjectedValue(failTracked, 'FailObserverTracked');
  let allowSucceed = false;
  const failObsOp = lifetime.createProgressAsync(
    undefined,
    () => ({
      toPromise() { return new Promise(() => {}); },
      onProgress() {},
      cancel() {},
      isTerminal() { return allowSucceed; },
      waitTerminal() {
        return allowSucceed
          ? Promise.resolve(true)
          : Promise.reject(new Error('observer error'));
      },
      release() {},
    }),
  );
  failObsOp.cancel({ force: true });
  try { await failObsOp; } catch {}
  let observerThrew = false;
  try { await failObserverScope.disposeAsync(500); } catch (e) { observerThrew = /observer error/.test(e.message); }
  if (!observerThrew || failObserverScope.disposed || failTracked.released !== 0) {
    throw new Error('disposeAsync() must fail closed when terminal observer rejects');
  }
  allowSucceed = true;
  failObserverScope.dispose();
  if (!failObserverScope.disposed || failTracked.released !== 1) {
    throw new Error('scope.dispose() should succeed once isTerminal() confirms settled');
  }

  // Finding #6: failed op.onProgress() must roll back so subsequent .progress() retries cleanly.
  let progressAttempts = 0;
  let capturedProgressCb = null;
  let retryResolve;
  const retryPromise = new Promise((r) => { retryResolve = r; });
  const retryOp = lifetime.createProgressAsync(
    undefined,
    () => ({
      toPromise() { return retryPromise; },
      onProgress(cb) {
        progressAttempts += 1;
        if (progressAttempts === 1) throw new Error('transient SetProgress error');
        capturedProgressCb = cb;
      },
      cancel() {},
      release() {},
    }),
  );
  const failedCalls = [];
  const retriedCalls = [];
  let threwFirst = false;
  try { retryOp.progress((v) => failedCalls.push(v)); } catch (e) { threwFirst = /transient/.test(e.message); }
  if (!threwFirst) throw new Error('expected first .progress() to propagate error');
  retryOp.progress((v) => retriedCalls.push(v));
  if (progressAttempts !== 2 || !capturedProgressCb) {
    throw new Error('second .progress() must retry op.onProgress() after earlier failure');
  }
  capturedProgressCb(99);
  if (failedCalls.length !== 0 || retriedCalls.length !== 1 || retriedCalls[0] !== 99) {
    throw new Error('failed listener was retained or retried listener did not receive progress');
  }
  retryResolve(undefined);
  await retryOp;

  // Finding #7b: distinct AsyncLocalStorage contexts per .progress() listener.
  const { AsyncLocalStorage } = require('node:async_hooks');
  const als = new AsyncLocalStorage();
  let alsProgressCb = null;
  let alsResolve;
  const alsPromise = new Promise((r) => { alsResolve = r; });
  const alsOp = lifetime.createProgressAsync(
    undefined,
    () => ({
      toPromise() { return alsPromise; },
      onProgress(cb) { alsProgressCb = cb; },
      cancel() {},
      release() {},
    }),
  );
  const seenAls = [];
  als.run('ctx-A', () => alsOp.progress(() => seenAls.push(als.getStore())));
  als.run('ctx-B', () => alsOp.progress(() => seenAls.push(als.getStore())));
  alsProgressCb(1);
  alsResolve(undefined);
  await alsOp;
  if (seenAls.length !== 2 || seenAls[0] !== 'ctx-A' || seenAls[1] !== 'ctx-B') {
    throw new Error(`per-listener ALS mismatch: ${JSON.stringify(seenAls)}`);
  }

  // Finding #8: large valid timeout (>= 2**31 ms) must not clamp to 1ms and prematurely time out.
  const bigTimeoutScope = lifetime.createProjectedLifetimeScope();
  let resolveBig;
  const bigPromise = new Promise((r) => { resolveBig = r; });
  const bigOp = lifetime.createProgressAsync(
    undefined,
    () => ({
      toPromise() { return bigPromise; },
      onProgress() {},
      cancel() {},
      release() {},
    }),
  );
  bigOp.cancel();
  setTimeout(() => resolveBig(undefined), 25);
  await bigTimeoutScope.disposeAsync(2 ** 31);
  if (!bigTimeoutScope.disposed) {
    throw new Error('disposeAsync(2**31) failed to wait for 25ms completion');
  }

  // Re-review Finding #1: unobservable cooperative cancel in BOTH awaitAbortableAsync and
  // createProgressAsync must keep the pending ticket and block scope.dispose() (fail closed)
  // when op.isTerminal() is still false after toPromise() rejects.
  {
    const unobsScope = lifetime.createProjectedLifetimeScope();
    let parentReleased = false;
    let opReleased = false;
    unobsScope._track({ release() { parentReleased = true; } }, 'Parent');
    const ac = new AbortController();
    let opTerminal = false;
    const p = lifetime.awaitAbortableAsync(
      ac.signal,
      () => ({
        cancel() { throw new Error('attach failed'); },
        isTerminal() { return opTerminal; },
        waitTerminal() { return Promise.resolve(opTerminal); },
        toPromise() { return Promise.reject(new Error('put_Completed failed')); },
        release() { opReleased = true; },
      }),
    );
    ac.abort(new Error('abort-unobs'));
    await p.catch(() => {});
    let blocked = false;
    try { unobsScope.dispose(); } catch (e) { blocked = /still winding down/.test(e.message); }
    if (!blocked || parentReleased || opReleased) {
      throw new Error('awaitAbortableAsync failed open on unobservable cooperative cancel');
    }
    opTerminal = true;
    unobsScope.dispose();
    if (!parentReleased || !opReleased) {
      throw new Error(`awaitAbortableAsync recovery failed: parentReleased=${parentReleased} opReleased=${opReleased}`);
    }
  }
  {
    const unobsScope2 = lifetime.createProjectedLifetimeScope();
    let parentReleased2 = false;
    let opReleased2 = false;
    unobsScope2._track({ release() { parentReleased2 = true; } }, 'Parent');
    let opTerminal2 = false;
    const progOp = lifetime.createProgressAsync(
      undefined,
      () => ({
        cancel() { throw new Error('attach failed'); },
        isTerminal() { return opTerminal2; },
        waitTerminal() { return Promise.resolve(opTerminal2); },
        onProgress() {},
        toPromise() { return Promise.reject(new Error('put_Completed failed')); },
        release() { opReleased2 = true; },
      }),
    );
    progOp.cancel();
    await progOp.catch(() => {});
    let blocked2 = false;
    try { unobsScope2.dispose(); } catch (e) { blocked2 = /still winding down/.test(e.message); }
    if (!blocked2 || parentReleased2 || opReleased2) {
      throw new Error('createProgressAsync failed open on unobservable cooperative cancel');
    }
    opTerminal2 = true;
    unobsScope2.dispose();
    if (!parentReleased2 || !opReleased2) {
      throw new Error(`createProgressAsync recovery failed: parentReleased=${parentReleased2} opReleased=${opReleased2}`);
    }
  }

  // Re-review Finding #5: disposeAsync rejects timeoutMs > Number.MAX_SAFE_INTEGER.
  {
    const rangeScope = lifetime.createProjectedLifetimeScope();
    let rejectedRange = false;
    try { await rangeScope.disposeAsync(1e20); } catch (e) { rejectedRange = e instanceof RangeError; }
    if (!rejectedRange) throw new Error('disposeAsync(1e20) must reject with RangeError');
    rangeScope.dispose();
  }

  // Review #2 Medium #1: non-zero / untimed waitTerminal() before same-turn .progress(cb)
  // must defer until microtask so onProgress runs before waitTerminal/toPromise;
  // waitTerminal(0) stays synchronous.
  for (const timeoutArg of [undefined, 500]) {
    const order = [];
    let resolveOp;
    const rawP = new Promise((r) => { resolveOp = r; });
    const progOp = lifetime.createProgressAsync(
      undefined,
      () => ({
        onProgress() { order.push('onProgress'); },
        toPromise() { order.push('toPromise'); return rawP; },
        waitTerminal(ms) { order.push(`waitTerminal(${ms})`); return Promise.resolve(true); },
        cancel() {},
        release() {},
      }),
    );
    const syncZero = progOp.waitTerminal(0);
    order.push('after-zero');
    const drain = timeoutArg === undefined ? progOp.waitTerminal() : progOp.waitTerminal(timeoutArg);
    progOp.progress(() => {});
    order.push('after-progress');
    await syncZero;
    await drain;
    resolveOp(undefined);
    await progOp;
    const idxZero = order.indexOf('waitTerminal(0)');
    const idxAfterZero = order.indexOf('after-zero');
    const idxProgress = order.indexOf('onProgress');
    const idxWait = order.indexOf(`waitTerminal(${timeoutArg})`);
    const idxToPromise = order.indexOf('toPromise');
    if (!(idxZero >= 0 && idxZero < idxAfterZero)) {
      throw new Error(`waitTerminal(0) must run synchronously: ${JSON.stringify(order)}`);
    }
    if (!(idxProgress >= 0 && idxProgress < idxWait && idxProgress < idxToPromise)) {
      throw new Error(`onProgress must run before waitTerminal(${timeoutArg}) and toPromise: ${JSON.stringify(order)}`);
    }
  }

  // Review #2 Medium #3: cross-realm rejected Promise from a progress callback must be
  // observed before throwing TypeError (zero unhandledRejection events).
  {
    const vm = require('node:vm');
    let unhandled = 0;
    const onUnhandled = () => { unhandled += 1; };
    process.on('unhandledRejection', onUnhandled);
    try {
      let cbRef = null;
      let resolveVm;
      const vmP = new Promise((r) => { resolveVm = r; });
      const vmOp = lifetime.createProgressAsync(
        undefined,
        () => ({
          onProgress(cb) { cbRef = cb; },
          toPromise() { return vmP; },
          cancel() {},
          release() {},
        }),
      );
      vmOp.progress(() => vm.runInNewContext('Promise.reject(new Error("cross-realm"))'));
      let threwTypeError = false;
      try { cbRef(1); } catch (e) { threwTypeError = e instanceof TypeError; }
      if (!threwTypeError) throw new Error('expected TypeError for cross-realm Promise');
      resolveVm(undefined);
      await vmOp;
      await new Promise((r) => setTimeout(r, 20));
      if (unhandled !== 0) {
        throw new Error(`cross-realm rejected Promise caused ${unhandled} unhandledRejection(s)`);
      }
    } finally {
      process.off('unhandledRejection', onUnhandled);
    }
  }

  // Review #2 Low #5: opening an inner scope while disposeAsync() is awaiting must fail
  // with LIFO error BEFORE deleting pendingCancelled or releasing op.
  {
    const outer = lifetime.createProjectedLifetimeScope();
    let resolveWait;
    let opReleased = false;
    let isTerminalFlag = false;
    const op = lifetime.createProgressAsync(
      undefined,
      () => ({
        onProgress() {},
        toPromise() { return new Promise(() => {}); },
        cancel() {},
        isTerminal() { return isTerminalFlag; },
        waitTerminal() { return new Promise((r) => { resolveWait = r; }); },
        release() { opReleased = true; },
      }),
    );
    op.cancel();
    const disposing = outer.disposeAsync();
    // Wait one tick so disposeAsync enters await entry.wait()
    await Promise.resolve();
    const inner = lifetime.createProjectedLifetimeScope();
    resolveWait(true);
    let lifoRejected = false;
    try { await disposing; } catch (e) { lifoRejected = /LIFO order/.test(e.message); }
    if (!lifoRejected || opReleased) {
      throw new Error(`expected LIFO error without releasing op: lifoRejected=${lifoRejected} opReleased=${opReleased}`);
    }
    inner.dispose();
    isTerminalFlag = true;
    outer.dispose();
    if (!opReleased) throw new Error('outer.dispose() must release op once inner is disposed');
  }

  // External review Medium #2: createOnceEvent must reject async/generator/non-function callbacks
  // synchronously BEFORE invoking subscribeFn.
  {
    let subscribeCalls = 0;
    const subscribe = () => { subscribeCalls += 1; return () => {}; };
    for (const bad of [async () => {}, function* () {}, 42]) {
      let threwTypeError = false;
      try { lifetime.createOnceEvent(subscribe, bad, {}, 'Changed'); }
      catch (e) { threwTypeError = e instanceof TypeError; }
      if (!threwTypeError) {
        throw new Error(`createOnceEvent must throw TypeError for ${String(bad)}`);
      }
    }
    if (subscribeCalls !== 0) {
      throw new Error(`createOnceEvent subscribed ${subscribeCalls} time(s) for invalid callback`);
    }
  }

  // W5-3 H9: Concurrent overlapping async scopes via withProjectedLifetimeScope must not
  // clobber each other, must not release foreign handles prematurely, and must allow
  // out-of-order completion without LIFO errors.
  {
    const a1 = { released: 0, release() { this.released += 1; } };
    const a2 = { released: 0, release() { this.released += 1; } };
    const b1 = { released: 0, release() { this.released += 1; } };
    const b2 = { released: 0, release() { this.released += 1; } };

    const taskA = lifetime.withProjectedLifetimeScope(async () => {
      lifetime.trackProjectedValue(a1, 'A1');
      await new Promise((r) => setTimeout(r, 35));
      if (a1.released !== 0) throw new Error('Task A handle was prematurely released by Task B');
      lifetime.trackProjectedValue(a2, 'A2');
      return 'doneA';
    });
    const taskB = lifetime.withProjectedLifetimeScope(async () => {
      lifetime.trackProjectedValue(b1, 'B1');
      await new Promise((r) => setTimeout(r, 10));
      lifetime.trackProjectedValue(b2, 'B2');
      return 'doneB';
    });

    const [resA, resB] = await Promise.all([taskA, taskB]);
    if (resA !== 'doneA' || resB !== 'doneB') throw new Error('withProjectedLifetimeScope lost return values');
    if (a1.released !== 1 || a2.released !== 1 || b1.released !== 1 || b2.released !== 1) {
      throw new Error(`concurrent scope release mismatch: a=${a1.released},${a2.released} b=${b1.released},${b2.released}`);
    }
  }

  // W5-3 H9: Independent async continuations using createProjectedLifetimeScope() stay isolated via AsyncLocalStorage.
  {
    const x = { released: 0, release() { this.released += 1; } };
    const y = { released: 0, release() { this.released += 1; } };
    const runIsolated = (delayMs, val) => new Promise((resolve, reject) => {
      setTimeout(async () => {
        try {
          const s = lifetime.createProjectedLifetimeScope();
          try {
            lifetime.trackProjectedValue(val, 'Iso');
            await new Promise((r) => setTimeout(r, delayMs));
            if (val.released !== 0) throw new Error('isolated handle released early');
          } finally {
            await s.disposeAsync();
          }
          resolve();
        } catch (err) {
          reject(err);
        }
      }, 0);
    });
    await Promise.all([runIsolated(30, x), runIsolated(10, y)]);
    if (x.released !== 1 || y.released !== 1) {
      throw new Error(`isolated createProjectedLifetimeScope release mismatch: x=${x.released} y=${y.released}`);
    }
  }

  // W5-3 H9: awaitAbortableAsync & createProgressAsync track converted results in ownerScope
  // even when a different scope is active at settlement time.
  {
    let resolveAb;
    const abVal = { released: 0, release() { this.released += 1; } };
    let abPromise;
    await lifetime.withProjectedLifetimeScope(async (ownerScope) => {
      abPromise = lifetime.awaitAbortableAsync(
        undefined,
        () => ({ toPromise: () => new Promise((r) => { resolveAb = r; }), cancel() {}, release() {} }),
        () => { lifetime.trackProjectedValue(abVal, 'AbResult'); return abVal; },
      );
      await lifetime.withProjectedLifetimeScope(async () => {
        resolveAb({});
        await abPromise;
        // ownerScope is still active; inner scope must NOT have captured abVal.
      });
      if (abVal.released !== 0) throw new Error('awaitAbortableAsync result tracked into foreign inner scope');
      if (ownerScope.disposed) throw new Error('ownerScope disposed prematurely');
    });
    if (abVal.released !== 1) throw new Error('awaitAbortableAsync result was not released by ownerScope');
  }

  // W5-3 H9: Throwing release() inside dispose() must restore activeScope immediately
  // so subsequent scopes do not wedge or fail LIFO, while remaining retryable on the failed scope.
  {
    const broken = lifetime.createProjectedLifetimeScope();
    let failOnce = true;
    const badVal = {
      releases: 0,
      release() {
        this.releases += 1;
        if (failOnce) {
          failOnce = false;
          throw new Error('broken release');
        }
      },
    };
    lifetime.trackProjectedValue(badVal, 'Bad');
    let threw = false;
    try { broken.dispose(); } catch (e) { threw = e.message === 'broken release'; }
    if (!threw) throw new Error('expected throwing release() to propagate');
    if (broken.disposed) throw new Error('broken scope must not be marked disposed before retry succeeds');

    // Subsequent scope creation & disposal must succeed cleanly (activeScope was restored).
    const freshVal = { released: 0, release() { this.released += 1; } };
    const nextScope = lifetime.createProjectedLifetimeScope();
    lifetime.trackProjectedValue(freshVal, 'Fresh');
    nextScope.dispose();
    if (!nextScope.disposed || freshVal.released !== 1) {
      throw new Error('subsequent scope failed after throwing dispose()');
    }

    // Retrying broken.dispose() releases the remaining failed item without LIFO error.
    broken.dispose();
    if (!broken.disposed || badVal.releases !== 2) {
      throw new Error('retried dispose() on broken scope did not finish cleanly');
    }
  }

  // W5-3 M12: createProgressAsync releases rawProgress deterministically for converted/dropped/throwing
  // payloads while preserving pass-through and wrapper-owned handles.
  {
    // 1. Struct/primitive conversion releases rawProgress; settled drops release rawProgress.
    let cb;
    let resolveP;
    const p1Promise = new Promise((r) => { resolveP = r; });
    const raw1 = { released: 0, release() { this.released += 1; } };
    const rawPostSettle = { released: 0, release() { this.released += 1; } };
    const rawThrow = { released: 0, release() { this.released += 1; } };
    const seen = [];
    const p1 = lifetime.createProgressAsync(
      undefined,
      () => ({
        onProgress(fn) { cb = fn; },
        toPromise() { return p1Promise; },
        cancel() {},
        release() {},
      }),
      undefined,
      (raw) => {
        if (raw === rawThrow) throw new Error('bad progress');
        return { unpacked: true };
      },
    );
    p1.progress((v) => seen.push(v));
    cb(raw1);
    if (raw1.released !== 1 || seen.length !== 1) {
      throw new Error(`converted rawProgress was not released once: released=${raw1.released}`);
    }
    let convertThrew = false;
    try { cb(rawThrow); } catch (e) { convertThrew = e.message === 'bad progress'; }
    if (!convertThrew || rawThrow.released !== 1) {
      throw new Error(`throwing convertProgress leaked rawProgress: released=${rawThrow.released}`);
    }
    resolveP(undefined);
    await p1;
    cb(rawPostSettle);
    if (rawPostSettle.released !== 1) {
      throw new Error(`post-settlement rawProgress was not released: released=${rawPostSettle.released}`);
    }

    // 2. Pass-through (value === rawProgress) and wrapper-owned (value._obj === rawProgress) must NOT release rawProgress.
    let cbPass;
    let resolvePass;
    const pPassPromise = new Promise((r) => { resolvePass = r; });
    const rawPass = { released: 0, release() { this.released += 1; } };
    const pPass = lifetime.createProgressAsync(
      undefined,
      () => ({
        onProgress(fn) { cbPass = fn; },
        toPromise() { return pPassPromise; },
        cancel() {},
        release() {},
      }),
    );
    let receivedPass = null;
    pPass.progress((v) => { receivedPass = v; });
    cbPass(rawPass);
    if (receivedPass !== rawPass || rawPass.released !== 0) {
      throw new Error('pass-through rawProgress was prematurely released');
    }
    resolvePass(undefined);
    await pPass;

    let cbWrap;
    let resolveWrap;
    const pWrapPromise = new Promise((r) => { resolveWrap = r; });
    const rawWrap = { released: 0, release() { this.released += 1; } };
    const pWrap = lifetime.createProgressAsync(
      undefined,
      () => ({
        onProgress(fn) { cbWrap = fn; },
        toPromise() { return pWrapPromise; },
        cancel() {},
        release() {},
      }),
      undefined,
      (raw) => ({ _obj: raw }),
    );
    let receivedWrap = null;
    pWrap.progress((v) => { receivedWrap = v; });
    cbWrap(rawWrap);
    if (receivedWrap?._obj !== rawWrap || rawWrap.released !== 0) {
      throw new Error('wrapper-owned rawProgress was prematurely released');
    }
    resolveWrap(undefined);
    await pWrap;
  }

  // Review Finding #1 (High): await child.disposeAsync() must not leave caller ALS
  // pointing at the disposed child; subsequent projections must track in parent and
  // parent.dispose() must pass LIFO checks.
  {
    const parent = lifetime.createProjectedLifetimeScope();
    const p1 = { released: 0, release() { this.released += 1; } };
    lifetime.trackProjectedValue(p1, 'ParentBeforeChild');

    const child = lifetime.createProjectedLifetimeScope();
    const c1 = { released: 0, release() { this.released += 1; } };
    lifetime.trackProjectedValue(c1, 'ChildVal');

    let resolveChildTerm;
    const childTermPromise = new Promise((r) => { resolveChildTerm = r; });
    const childOp = lifetime.createProgressAsync(
      undefined,
      () => ({
        toPromise() { return new Promise(() => {}); },
        onProgress() {},
        cancel() {},
        isTerminal() { return false; },
        waitTerminal() { return childTermPromise; },
        release() {},
      }),
    );
    childOp.cancel({ force: true });
    await childOp.catch(() => {});

    setTimeout(() => resolveChildTerm(true), 15);
    await child.disposeAsync();
    if (!child.disposed || c1.released !== 1) {
      throw new Error(`child.disposeAsync() failed: disposed=${child.disposed} c1=${c1.released}`);
    }

    // Subsequent allocation in caller after await child.disposeAsync() must track in parent!
    const p2 = { released: 0, release() { this.released += 1; } };
    lifetime.trackProjectedValue(p2, 'ParentAfterChild');
    if (p1.released !== 0 || p2.released !== 0) {
      throw new Error('parent values released prematurely');
    }
    parent.dispose();
    if (!parent.disposed || p1.released !== 1 || p2.released !== 1) {
      throw new Error(`parent.dispose() failed after child.disposeAsync(): disposed=${parent.disposed} p1=${p1.released} p2=${p2.released}`);
    }
  }

  // Review Finding #2 (Medium): reading status/errorCode mid-flight must not freeze stale
  // Started/0 across failure or cancel({ force: true }).
  {
    // 1. Mid-flight read followed by failure
    let rejectFail;
    const failPromise = new Promise((_, rej) => { rejectFail = rej; });
    let failStatus = 0;
    let failHr = 0;
    const failOp = lifetime.createProgressAsync(
      undefined,
      () => ({
        asyncId() { return 501; },
        asyncStatus() { return failStatus; },
        asyncErrorCode() { return failHr; },
        toPromise() { return failPromise; },
        onProgress() {},
        cancel() {},
        release() {},
      }),
    );
    if (failOp.id !== 501 || failOp.status !== 0 || failOp.errorCode !== 0) {
      throw new Error(`unexpected mid-flight state: id=${failOp.id} status=${failOp.status} hr=${failOp.errorCode}`);
    }
    failStatus = 3;
    failHr = -2147024891;
    rejectFail(Object.assign(new Error('access denied'), { hresult: -2147024891 }));
    await failOp.catch(() => {});
    if (failOp.status !== 3 || failOp.errorCode !== -2147024891) {
      throw new Error(`stale status/errorCode after failure: status=${failOp.status} hr=${failOp.errorCode}`);
    }

    // 2. Mid-flight read followed by force-cancel while native is still Started (0)
    const forceOp = lifetime.createProgressAsync(
      undefined,
      () => ({
        asyncId() { return 502; },
        asyncStatus() { return 0; },
        asyncErrorCode() { return 0; },
        toPromise() { return new Promise(() => {}); },
        onProgress() {},
        cancel() {},
        release() {},
      }),
    );
    if (forceOp.status !== 0 || forceOp.errorCode !== 0) {
      throw new Error('forceOp should start Started/0');
    }
    forceOp.cancel({ force: true });
    await forceOp.catch(() => {});
    if (forceOp.status !== 2 || forceOp.errorCode !== -2147467260) {
      throw new Error(`force-cancel froze stale status/errorCode: status=${forceOp.status} hr=${forceOp.errorCode}`);
    }

    // 3. Mid-flight read followed by force-cancel when native already reached Error (3)
    let nativeErrStatus = 0;
    let nativeErrCode = 0;
    const forceTerminalOp = lifetime.createProgressAsync(
      undefined,
      () => ({
        asyncId() { return 503; },
        asyncStatus() { return nativeErrStatus; },
        asyncErrorCode() { return nativeErrCode; },
        toPromise() { return new Promise(() => {}); },
        onProgress() {},
        cancel() { nativeErrStatus = 3; nativeErrCode = -2147024891; },
        release() {},
      }),
    );
    if (forceTerminalOp.status !== 0) throw new Error('expected Started before force cancel');
    forceTerminalOp.cancel({ force: true });
    await forceTerminalOp.catch(() => {});
    if (forceTerminalOp.status !== 3 || forceTerminalOp.errorCode !== -2147024891) {
      throw new Error(`force-cancel lost terminal native error: status=${forceTerminalOp.status} hr=${forceTerminalOp.errorCode}`);
    }
  }

  // Review Finding #3 (Medium): withProjectedLifetimeScope must dispose on throwing .then getter,
  // read .then at most once, and assimilate custom thenables inside the scope.
  {
    const leakCheck = { released: 0, release() { this.released += 1; } };
    let getterThrew = false;
    try {
      lifetime.withProjectedLifetimeScope(() => {
        lifetime.trackProjectedValue(leakCheck, 'BeforeThrowingThen');
        return { get then() { throw new Error('then-getter-boom'); } };
      });
    } catch (e) {
      getterThrew = e.message === 'then-getter-boom';
    }
    if (!getterThrew || leakCheck.released !== 1) {
      throw new Error(`throwing .then getter leaked scope: threw=${getterThrew} released=${leakCheck.released}`);
    }

    const syncH = { released: 0, release() { this.released += 1; } };
    const thenSyncH = { released: 0, release() { this.released += 1; } };
    const thenAsyncH = { released: 0, release() { this.released += 1; } };
    let thenReads = 0;
    const customResult = await lifetime.withProjectedLifetimeScope(() => {
      lifetime.trackProjectedValue(syncH, 'SyncH');
      return {
        get then() {
          thenReads += 1;
          return (resolve) => {
            lifetime.trackProjectedValue(thenSyncH, 'ThenSyncH');
            setTimeout(() => {
              lifetime.trackProjectedValue(thenAsyncH, 'ThenAsyncH');
              resolve('thenable-ok');
            }, 10);
          };
        },
      };
    });
    if (customResult !== 'thenable-ok' || thenReads !== 1 || syncH.released !== 1 || thenSyncH.released !== 1 || thenAsyncH.released !== 1) {
      throw new Error(`custom thenable assimilation failed: result=${customResult} reads=${thenReads} released=${syncH.released},${thenSyncH.released},${thenAsyncH.released}`);
    }
  }

  // Review Finding #4 (Low): vm fallback without node:async_hooks must support sync
  // withProjectedLifetimeScope and fail closed on async/thenable returns after releasing sync handles.
  {
    const vm = require('node:vm');
    const fs = require('node:fs');
    const vmLifetime = {};
    let unhandled = 0;
    const onUnhandled = () => { unhandled += 1; };
    process.on('unhandledRejection', onUnhandled);
    try {
      vm.runInNewContext(fs.readFileSync(lifetimePath, 'utf8'), {
        exports: vmLifetime,
        Promise,
        AbortSignal,
        Symbol,
      });
      const vmSync = { released: 0, release() { this.released += 1; } };
      const syncRes = vmLifetime.withProjectedLifetimeScope(() => {
        vmLifetime.trackProjectedValue(vmSync, 'VmSync');
        return 123;
      });
      if (syncRes !== 123 || vmSync.released !== 1) {
        throw new Error(`vm sync withProjectedLifetimeScope failed: res=${syncRes} released=${vmSync.released}`);
      }

      const vmPromiseSync = { released: 0, release() { this.released += 1; } };
      let rejectedNative = false;
      try {
        vmLifetime.withProjectedLifetimeScope(() => {
          vmLifetime.trackProjectedValue(vmPromiseSync, 'VmPromiseSync');
          return Promise.reject(new Error('ignored-without-als'));
        });
      } catch (e) {
        rejectedNative = e?.name === 'TypeError' && /AsyncLocalStorage/.test(e.message);
      }
      if (!rejectedNative || vmPromiseSync.released !== 1) {
        throw new Error(`vm async Promise did not fail closed cleanly: rejected=${rejectedNative} released=${vmPromiseSync.released}`);
      }

      const vmThenableSync = { released: 0, release() { this.released += 1; } };
      let rejectedThenable = false;
      try {
        vmLifetime.withProjectedLifetimeScope(() => {
          vmLifetime.trackProjectedValue(vmThenableSync, 'VmThenableSync');
          return { then(r) { r(1); } };
        });
      } catch (e) {
        rejectedThenable = e?.name === 'TypeError' && /AsyncLocalStorage/.test(e.message);
      }
      if (!rejectedThenable || vmThenableSync.released !== 1) {
        throw new Error(`vm custom thenable did not fail closed cleanly: rejected=${rejectedThenable} released=${vmThenableSync.released}`);
      }
      await new Promise((r) => setTimeout(r, 20));
      if (unhandled !== 0) {
        throw new Error(`vm rejected Promise caused ${unhandled} unhandledRejection(s)`);
      }

      // vm fallback also supports tree child scopes and synchronous scope.run(),
      // and rejects async/thenable callbacks in scope.run() with TypeError.
      const vmRoot = vmLifetime.createProjectedLifetimeScope();
      const vmChild = vmRoot.createChildScope();
      const vmChildVal = { released: 0, release() { this.released += 1; } };
      const vmRunRes = vmChild.run((s) => {
        if (s !== vmChild) throw new Error('vm child.run did not pass child scope');
        vmLifetime.trackProjectedValue(vmChildVal, 'VmChild');
        return 'vm-child-ok';
      });
      if (vmRunRes !== 'vm-child-ok' || vmChild.disposed || vmChildVal.released !== 0) {
        throw new Error('vm child.run disposed child prematurely');
      }
      let vmRunPromiseRejected = false;
      try {
        vmChild.run(() => Promise.reject(new Error('vm-run-async')));
      } catch (e) {
        vmRunPromiseRejected = e?.name === 'TypeError' && /AsyncLocalStorage/.test(e.message);
      }
      if (!vmRunPromiseRejected) {
        throw new Error('vm child.run(Promise) must fail closed with TypeError');
      }
      let vmRunThenableRejected = false;
      try {
        vmChild.run(() => ({ then(r) { r(1); } }));
      } catch (e) {
        vmRunThenableRejected = e?.name === 'TypeError' && /AsyncLocalStorage/.test(e.message);
      }
      if (!vmRunThenableRejected) {
        throw new Error('vm child.run(thenable) must fail closed with TypeError');
      }
      await new Promise((r) => setTimeout(r, 20));
      if (unhandled !== 0) {
        throw new Error(`vm child.run rejected Promise caused ${unhandled} unhandledRejection(s)`);
      }
      vmRoot.dispose();
      if (!vmChild.disposed || !vmRoot.disposed || vmChildVal.released !== 1) {
        throw new Error('vm root.dispose did not recursively dispose child');
      }
    } finally {
      process.off('unhandledRejection', onUnhandled);
    }
  }

  // JS-DX PR 1: ProjectedLifetimeErrorCode frozen object + stable error codes on all error paths.
  {
    const EC = lifetime.ProjectedLifetimeErrorCode;
    if (
      !Object.isFrozen(EC) ||
      EC.SCOPE_DISPOSED !== 'DYNWINRT_SCOPE_DISPOSED' ||
      EC.SCOPE_LIFO_VIOLATION !== 'DYNWINRT_SCOPE_LIFO_VIOLATION' ||
      EC.SCOPE_PENDING_ASYNC !== 'DYNWINRT_SCOPE_PENDING_ASYNC' ||
      EC.SCOPE_ASYNC_TIMEOUT !== 'DYNWINRT_SCOPE_ASYNC_TIMEOUT'
    ) {
      throw new Error(`ProjectedLifetimeErrorCode mismatch: ${JSON.stringify(EC)}`);
    }

    // LIFO violation code
    const lifoOuter = lifetime.createProjectedLifetimeScope();
    const lifoInner = lifetime.createProjectedLifetimeScope();
    let lifoCode = null;
    try { lifoOuter.dispose(); } catch (e) { lifoCode = e.code; }
    if (lifoCode !== EC.SCOPE_LIFO_VIOLATION) {
      throw new Error(`expected SCOPE_LIFO_VIOLATION, got ${lifoCode}`);
    }
    lifoInner.dispose();
    lifoOuter.dispose();

    // Disposed scope errors: track, createChildScope, run
    let trackCode = null;
    try { lifoOuter._track({ release() {} }, 'AfterDispose'); } catch (e) { trackCode = e.code; }
    if (trackCode !== EC.SCOPE_DISPOSED) {
      throw new Error(`expected SCOPE_DISPOSED on track, got ${trackCode}`);
    }
    let childCode = null;
    try { lifoOuter.createChildScope(); } catch (e) { childCode = e.code; }
    if (childCode !== EC.SCOPE_DISPOSED) {
      throw new Error(`expected SCOPE_DISPOSED on createChildScope, got ${childCode}`);
    }
    let runCode = null;
    try { lifoOuter.run(() => {}); } catch (e) { runCode = e.code; }
    if (runCode !== EC.SCOPE_DISPOSED) {
      throw new Error(`expected SCOPE_DISPOSED on run, got ${runCode}`);
    }
  }

  // JS-DX PR 1: Tree-scoped child scopes — out-of-order sibling disposal, reverse-creation
  // recursive parent disposal, nested run() tracking, and async ALS propagation without auto-dispose.
  {
    const order = [];
    const mkVal = (name) => ({
      released: 0,
      release() {
        this.released += 1;
        order.push(name);
      },
    });

    const root = lifetime.createProjectedLifetimeScope();
    const rootVal = mkVal('root');
    lifetime.trackProjectedValue(rootVal, 'Root');

    const childA = root.createChildScope();
    const childB = root.createChildScope();
    const childC = root.createChildScope();
    const grandC = childC.createChildScope();

    const valA = mkVal('A');
    const valB = mkVal('B');
    const valC = mkVal('C');
    const valGrandC = mkVal('GrandC');
    const valRootAfter = mkVal('rootAfter');

    // Nested parent.run -> child.run routes tracked values cleanly without disposing either scope.
    const nestedResult = root.run((r) => {
      if (r !== root) throw new Error('root.run passed wrong scope');
      const innerRes = childA.run((a) => {
        if (a !== childA) throw new Error('childA.run passed wrong scope');
        lifetime.trackProjectedValue(valA, 'A');
        return 10;
      });
      childB.run(() => lifetime.trackProjectedValue(valB, 'B'));
      childC.run(() => {
        lifetime.trackProjectedValue(valC, 'C');
        grandC.run(() => lifetime.trackProjectedValue(valGrandC, 'GrandC'));
      });
      // Back in root ambient scope after nested child.run() calls.
      lifetime.trackProjectedValue(valRootAfter, 'RootAfter');
      return innerRes + 5;
    });
    if (nestedResult !== 15 || root.disposed || childA.disposed || childB.disposed || childC.disposed) {
      throw new Error('scope.run() unexpectedly disposed scope or lost return value');
    }

    // Out-of-order sibling disposal: dispose middle sibling B while A and C stay alive.
    childB.dispose();
    if (!childB.disposed || valB.released !== 1 || childA.disposed || childC.disposed || valA.released !== 0 || valC.released !== 0) {
      throw new Error('disposing middle sibling B affected A or C');
    }

    // Async callback in child.run() propagates child ambient scope across awaits without auto-disposing.
    const asyncChildVal = mkVal('A-async');
    const asyncRet = await childA.run(async (s) => {
      await new Promise((r) => setTimeout(r, 10));
      lifetime.trackProjectedValue(asyncChildVal, 'AAsync');
      return s === childA ? 'async-ok' : 'wrong-scope';
    });
    if (asyncRet !== 'async-ok' || childA.disposed || asyncChildVal.released !== 0) {
      throw new Error('async child.run() did not preserve scope without auto-disposing');
    }

    // Disposing root recursively disposes remaining live children in reverse creation order
    // (childC -> grandC before childC values, then childA -> asyncChildVal then valA, then root values).
    root.dispose();
    if (!root.disposed || !childA.disposed || !childC.disposed || !grandC.disposed) {
      throw new Error('root.dispose() did not dispose all live descendants');
    }
    const expectedOrder = ['B', 'GrandC', 'C', 'A-async', 'A', 'rootAfter', 'root'];
    if (JSON.stringify(order) !== JSON.stringify(expectedOrder)) {
      throw new Error(`unexpected recursive disposal order: got ${JSON.stringify(order)}, expected ${JSON.stringify(expectedOrder)}`);
    }

    // Non-function callback to run() throws TypeError
    const tmpScope = lifetime.createProjectedLifetimeScope();
    let runTypeErr = false;
    try { tmpScope.run(123); } catch (e) { runTypeErr = e instanceof TypeError; }
    if (!runTypeErr) throw new Error('scope.run(nonFunction) must throw TypeError');
    tmpScope.dispose();
  }

  // JS-DX PR 1: pendingAsyncCount / hasPendingAsync (including descendants), fail-closed
  // parent.dispose() with SCOPE_PENDING_ASYNC, and parent.disposeAsync(timeout) with SCOPE_ASYNC_TIMEOUT.
  {
    const EC = lifetime.ProjectedLifetimeErrorCode;
    const parent = lifetime.createProjectedLifetimeScope();
    const siblingClean = parent.createChildScope();
    const siblingAsync = parent.createChildScope();
    const cleanVal = { released: 0, release() { this.released += 1; } };
    const asyncSiblingVal = { released: 0, release() { this.released += 1; } };
    const parentVal = { released: 0, release() { this.released += 1; } };

    lifetime.trackProjectedValue(parentVal, 'ParentVal');
    siblingClean.run(() => lifetime.trackProjectedValue(cleanVal, 'CleanVal'));

    if (parent.pendingAsyncCount !== 0 || parent.hasPendingAsync !== false) {
      throw new Error('fresh scope should have pendingAsyncCount === 0');
    }

    let isOpTerminal = false;
    let resolveOpWait;
    const opWaitPromise = new Promise((r) => { resolveOpWait = r; });
    siblingAsync.run(() => {
      lifetime.trackProjectedValue(asyncSiblingVal, 'AsyncSiblingVal');
      const op = lifetime.createProgressAsync(
        undefined,
        () => ({
          toPromise() { return new Promise(() => {}); },
          onProgress() {},
          cancel() {},
          isTerminal() { return isOpTerminal; },
          waitTerminal(ms) {
            if (ms !== undefined && ms <= 30) {
              return new Promise((r) => setTimeout(() => r(isOpTerminal), ms));
            }
            return opWaitPromise;
          },
          release() {},
        }),
      );
      op.cancel({ force: true });
      op.catch(() => {});
    });

    if (
      siblingAsync.pendingAsyncCount !== 1 ||
      siblingAsync.hasPendingAsync !== true ||
      siblingClean.pendingAsyncCount !== 0 ||
      siblingClean.hasPendingAsync !== false ||
      parent.pendingAsyncCount !== 1 ||
      parent.hasPendingAsync !== true
    ) {
      throw new Error(
        `unexpected pendingAsyncCount: parent=${parent.pendingAsyncCount} async=${siblingAsync.pendingAsyncCount} clean=${siblingClean.pendingAsyncCount}`,
      );
    }

    // parent.dispose() must fail closed with SCOPE_PENDING_ASYNC without touching siblingClean.
    let pendingErrCode = null;
    try { parent.dispose(); } catch (e) { pendingErrCode = e.code; }
    if (
      pendingErrCode !== EC.SCOPE_PENDING_ASYNC ||
      parent.disposed ||
      siblingClean.disposed ||
      cleanVal.released !== 0 ||
      parentVal.released !== 0
    ) {
      throw new Error(`parent.dispose() failed to fail closed cleanly: code=${pendingErrCode}`);
    }

    // parent.disposeAsync(20) must time out with SCOPE_ASYNC_TIMEOUT without touching siblingClean.
    let timeoutErrCode = null;
    try { await parent.disposeAsync(20); } catch (e) { timeoutErrCode = e.code; }
    if (
      timeoutErrCode !== EC.SCOPE_ASYNC_TIMEOUT ||
      parent.disposed ||
      siblingClean.disposed ||
      cleanVal.released !== 0
    ) {
      throw new Error(`parent.disposeAsync(20) did not time out cleanly: code=${timeoutErrCode}`);
    }

    // Once op settles, parent.disposeAsync() drains and disposes the entire tree cleanly.
    setTimeout(() => {
      isOpTerminal = true;
      resolveOpWait(true);
    }, 20);
    await parent.disposeAsync(1000);
    if (
      !parent.disposed ||
      !siblingClean.disposed ||
      !siblingAsync.disposed ||
      parent.pendingAsyncCount !== 0 ||
      parent.hasPendingAsync !== false ||
      cleanVal.released !== 1 ||
      asyncSiblingVal.released !== 1 ||
      parentVal.released !== 1
    ) {
      throw new Error('parent.disposeAsync() did not drain and dispose full tree');
    }
  }

  // Round 1 review: orphan LIFO scope inside child.run() rejects with SCOPE_LIFO_VIOLATION,
  // unwinds cleanly, and enforces active LIFO child checks across tree scopes.
  {
    const EC = lifetime.ProjectedLifetimeErrorCode;
    const root = lifetime.createProjectedLifetimeScope();
    const child = root.createChildScope();

    // Returning an undisposed LIFO scope from child.run() rejects with SCOPE_LIFO_VIOLATION
    const leakedVal = { released: 0, release() { this.released += 1; } };
    let orphanCode = null;
    try {
      child.run(() => {
        const lifo = lifetime.createProjectedLifetimeScope();
        lifetime.trackProjectedValue(leakedVal, 'LeakedVal');
        return lifo;
      });
    } catch (e) {
      orphanCode = e.code;
    }
    if (orphanCode !== EC.SCOPE_LIFO_VIOLATION) {
      throw new Error(`expected SCOPE_LIFO_VIOLATION for orphan LIFO in run(), got ${orphanCode}`);
    }
    if (leakedVal.released !== 1) {
      throw new Error(`unwound orphan LIFO scope did not release tracked value: released=${leakedVal.released}`);
    }

    // Throwing after opening a LIFO scope inside child.run() preserves original error and unwinds link
    let thrownMsg = null;
    try {
      child.run(() => {
        lifetime.createProjectedLifetimeScope();
        throw new Error('sync-boom');
      });
    } catch (e) {
      thrownMsg = e.message;
    }
    if (thrownMsg !== 'sync-boom') {
      throw new Error(`expected original error sync-boom, got ${thrownMsg}`);
    }

    // Active LIFO scope inside child.run() blocks child.dispose() and root.dispose() with SCOPE_LIFO_VIOLATION
    let childLifoBlocked = null;
    let rootLifoBlocked = null;
    child.run(() => {
      const innerLifo = lifetime.createProjectedLifetimeScope();
      try {
        try { child.dispose(); } catch (e) { childLifoBlocked = e.code; }
        try { root.dispose(); } catch (e) { rootLifoBlocked = e.code; }
      } finally {
        innerLifo.dispose();
      }
    });
    if (childLifoBlocked !== EC.SCOPE_LIFO_VIOLATION || rootLifoBlocked !== EC.SCOPE_LIFO_VIOLATION) {
      throw new Error(`active LIFO inside child.run must block child/root dispose: child=${childLifoBlocked} root=${rootLifoBlocked}`);
    }

    // Active run blocks sync disposal of child/root with SCOPE_PENDING_ASYNC;
    // tree child _parent still walks up to live ancestor root when a captured ALS snapshot
    // fires after child.dispose().
    let syncSelfDisposeCode = null;
    let capturedSnap;
    child.run(() => {
      try { child.dispose(); } catch (e) { syncSelfDisposeCode = e.code; }
      capturedSnap = AsyncLocalStorage.snapshot();
    });
    if (syncSelfDisposeCode !== EC.SCOPE_PENDING_ASYNC || child.disposed) {
      throw new Error(`child.dispose() inside child.run() must fail closed with SCOPE_PENDING_ASYNC, got ${syncSelfDisposeCode}`);
    }
    child.dispose();
    const fallbackToRoot = { released: 0, release() { this.released += 1; } };
    capturedSnap(() => lifetime.trackProjectedValue(fallbackToRoot, 'FallbackToRoot'));
    if (!child.disposed || fallbackToRoot.released !== 0) {
      throw new Error('value tracked in closed child ALS snapshot should live in parent root');
    }
    root.dispose();
    if (!root.disposed || fallbackToRoot.released !== 1) {
      throw new Error('root.dispose() did not release value inherited via tree child _parent');
    }
  }

  // Round 2 review #1 & #2:
  // (a) sync prefix of child.run(async () => { root.run(() => root.dispose()); await ...; })
  //     fails closed with SCOPE_PENDING_ASYNC instead of disposing root/child;
  // (b) async child.run() returning an undisposed LIFO scope rejects with SCOPE_LIFO_VIOLATION,
  //     unwinds/releases cleanly, and does not wedge root.dispose();
  // (c) concurrent overlapping child.run(async ...) unwinds only its own leaked LIFO scope.
  {
    const EC = lifetime.ProjectedLifetimeErrorCode;
    const root = lifetime.createProjectedLifetimeScope();
    const child = root.createChildScope();

    // (a) sync prefix disposal blocked
    let prefixErrCode = null;
    try {
      await child.run(async () => {
        root.run(() => root.dispose());
        await Promise.resolve();
      });
    } catch (e) {
      prefixErrCode = e.code;
    }
    if (prefixErrCode !== EC.SCOPE_PENDING_ASYNC || root.disposed || child.disposed || root.pendingAsyncCount !== 0) {
      throw new Error(`sync prefix disposal must fail closed with SCOPE_PENDING_ASYNC: code=${prefixErrCode} rootDisposed=${root.disposed} pending=${root.pendingAsyncCount}`);
    }

    // (b) async leaked LIFO on fulfillment
    const asyncLeakedVal = { released: 0, release() { this.released += 1; } };
    let asyncLeakCode = null;
    try {
      await child.run(async () => {
        await Promise.resolve();
        const lifo = lifetime.createProjectedLifetimeScope();
        lifetime.trackProjectedValue(asyncLeakedVal, 'AsyncLeakedVal');
        return lifo;
      });
    } catch (e) {
      asyncLeakCode = e.code;
    }
    if (asyncLeakCode !== EC.SCOPE_LIFO_VIOLATION || asyncLeakedVal.released !== 1 || root.pendingAsyncCount !== 0) {
      throw new Error(`async leaked LIFO failed: code=${asyncLeakCode} released=${asyncLeakedVal.released} pending=${root.pendingAsyncCount}`);
    }

    // (b2) async leaked LIFO on rejection preserves original error and unwinds leaked LIFO
    const asyncRejectLeakedVal = { released: 0, release() { this.released += 1; } };
    let asyncRejectMsg = null;
    try {
      await child.run(async () => {
        await Promise.resolve();
        lifetime.createProjectedLifetimeScope();
        lifetime.trackProjectedValue(asyncRejectLeakedVal, 'AsyncRejectLeakedVal');
        throw new Error('async-original-error');
      });
    } catch (e) {
      asyncRejectMsg = e.message;
    }
    if (asyncRejectMsg !== 'async-original-error' || asyncRejectLeakedVal.released !== 1) {
      throw new Error(`async reject leaked LIFO mismatch: msg=${asyncRejectMsg} released=${asyncRejectLeakedVal.released}`);
    }

    // (c) concurrent overlapping child.run(async ...): one leaks, one disposes cleanly
    const cleanConcurrentVal = { released: 0, release() { this.released += 1; } };
    const leakConcurrentVal = { released: 0, release() { this.released += 1; } };
    let releaseCleanRun;
    const cleanGate = new Promise((r) => { releaseCleanRun = r; });
    const cleanTask = child.run(async () => {
      const own = lifetime.createProjectedLifetimeScope();
      try {
        lifetime.trackProjectedValue(cleanConcurrentVal, 'CleanConcurrent');
        await cleanGate;
        if (cleanConcurrentVal.released !== 0) {
          throw new Error('sibling run unwound another run\'s LIFO scope');
        }
      } finally {
        own.dispose();
      }
      return 'clean-ok';
    });
    const leakTask = child.run(async () => {
      await Promise.resolve();
      const leaked = lifetime.createProjectedLifetimeScope();
      lifetime.trackProjectedValue(leakConcurrentVal, 'LeakConcurrent');
      return leaked;
    });
    let leakTaskCode = null;
    try { await leakTask; } catch (e) { leakTaskCode = e.code; }
    if (leakTaskCode !== EC.SCOPE_LIFO_VIOLATION || leakConcurrentVal.released !== 1 || cleanConcurrentVal.released !== 0) {
      throw new Error(`concurrent leak isolation failed: code=${leakTaskCode} leakRel=${leakConcurrentVal.released} cleanRel=${cleanConcurrentVal.released}`);
    }
    releaseCleanRun();
    const cleanRes = await cleanTask;
    if (cleanRes !== 'clean-ok' || cleanConcurrentVal.released !== 1) {
      throw new Error(`concurrent clean run failed: res=${cleanRes} rel=${cleanConcurrentVal.released}`);
    }

    root.dispose();
    if (!root.disposed || !child.disposed) {
      throw new Error('root.dispose() wedged after async leaked LIFO cleanup');
    }
  }

  // Round 2 review #3: leaked LIFO scope with an active nested async run OR throwing .release()
  // stays owned by parent so parent reports pendingAsyncCount > 0 and drains/retries cleanup.
  {
    const EC = lifetime.ProjectedLifetimeErrorCode;

    // (a) Leaked LIFO scope with an active nested async run
    const parent1 = lifetime.createProjectedLifetimeScope();
    const child1 = parent1.createChildScope();
    const earlyVal = { released: 0, release() { this.released += 1; } };
    const lateVal = { released: 0, release() { this.released += 1; } };
    let releaseNested;
    const nestedGate = new Promise((r) => { releaseNested = r; });

    let leakWithRunCode = null;
    try {
      child1.run(() => {
        const leaked = lifetime.createProjectedLifetimeScope();
        lifetime.trackProjectedValue(earlyVal, 'EarlyOnLeaked');
        leaked.run(async () => {
          await nestedGate;
          lifetime.trackProjectedValue(lateVal, 'LateOnLeaked');
        });
        return leaked;
      });
    } catch (e) {
      leakWithRunCode = e.code;
    }
    if (leakWithRunCode !== EC.SCOPE_LIFO_VIOLATION) {
      throw new Error(`expected SCOPE_LIFO_VIOLATION, got ${leakWithRunCode}`);
    }
    if (parent1.pendingAsyncCount !== 1 || !parent1.hasPendingAsync || earlyVal.released !== 0) {
      throw new Error(`parent lost ownership of leaked LIFO scope with active run: pending=${parent1.pendingAsyncCount} earlyRel=${earlyVal.released}`);
    }
    let syncBlockedCode = null;
    try { parent1.dispose(); } catch (e) { syncBlockedCode = e.code; }
    if (syncBlockedCode !== EC.SCOPE_PENDING_ASYNC || parent1.disposed) {
      throw new Error(`parent.dispose() must block with SCOPE_PENDING_ASYNC, got ${syncBlockedCode}`);
    }
    setTimeout(() => releaseNested(), 20);
    await parent1.disposeAsync(1000);
    if (!parent1.disposed || !child1.disposed || earlyVal.released !== 1 || lateVal.released !== 1) {
      throw new Error(`parent.disposeAsync() did not drain leaked LIFO scope: early=${earlyVal.released} late=${lateVal.released}`);
    }

    // (b) Leaked LIFO scope with throwing .release() stays owned by parent for retry
    const parent2 = lifetime.createProjectedLifetimeScope();
    const child2 = parent2.createChildScope();
    let releaseAttempts = 0;
    const flakyLeakedVal = {
      release() {
        releaseAttempts += 1;
        if (releaseAttempts === 1) throw new Error('flaky-leaked-release');
      },
    };
    let leakFlakyCode = null;
    try {
      child2.run(() => {
        const leaked = lifetime.createProjectedLifetimeScope();
        lifetime.trackProjectedValue(flakyLeakedVal, 'FlakyLeaked');
        return leaked;
      });
    } catch (e) {
      leakFlakyCode = e.code;
    }
    if (leakFlakyCode !== EC.SCOPE_LIFO_VIOLATION || releaseAttempts !== 1) {
      throw new Error(`expected first release attempt during unwind: code=${leakFlakyCode} attempts=${releaseAttempts}`);
    }
    parent2.dispose();
    if (!parent2.disposed || !child2.disposed || releaseAttempts !== 2) {
      throw new Error(`parent.dispose() did not retain and retry leaked LIFO scope: disposed=${parent2.disposed} attempts=${releaseAttempts}`);
    }
  }

  // Round 3 review #1: failed explicit LIFO dispose() inside child.run() stays owned by parent
  // so root.dispose() retries and releases the failed handle instead of abandoning it.
  {
    const root = lifetime.createProjectedLifetimeScope();
    const child = root.createChildScope();
    let lifo = null;
    let attempts = 0;
    const flakyVal = {
      release() {
        attempts += 1;
        if (attempts === 1) throw new Error('explicit-lifo-fail-once');
      },
    };
    let caughtExplicit = null;
    child.run(() => {
      lifo = lifetime.createProjectedLifetimeScope();
      lifetime.trackProjectedValue(flakyVal, 'ExplicitFlaky');
      try {
        lifo.dispose();
      } catch (e) {
        caughtExplicit = e.message;
      }
    });
    if (caughtExplicit !== 'explicit-lifo-fail-once' || !lifo || lifo.disposed || attempts !== 1) {
      throw new Error(`explicit LIFO dispose setup failed: caught=${caughtExplicit} disposed=${lifo?.disposed} attempts=${attempts}`);
    }
    root.dispose();
    if (!root.disposed || !child.disposed || !lifo.disposed || attempts !== 2) {
      throw new Error(`root.dispose() did not retry failed explicit LIFO scope: root=${root.disposed} lifo=${lifo.disposed} attempts=${attempts}`);
    }
  }

  // Round 4 review #1: parent.dispose() called re-entrantly while a child/LIFO scope is mid-dispose()
  // must defer parent finalization until the child finishes:
  // (a) if the child's release hook throws once, parent stays undisposed and retrying parent.dispose() retries the child;
  // (b) if the child's release hook succeeds, child finalization cascades and marks both child and parent disposed.
  {
    // (a) child hook calls parent.dispose() re-entrantly and then throws once
    const parent1 = lifetime.createProjectedLifetimeScope();
    const parentVal1 = { released: 0, release() { this.released += 1; } };
    lifetime.trackProjectedValue(parentVal1, 'ParentVal1');
    const lifo1 = lifetime.createProjectedLifetimeScope();
    let lifo1Attempts = 0;
    const flakyReentrant = {
      release() {
        lifo1Attempts += 1;
        if (lifo1Attempts === 1) {
          parent1.dispose();
          throw new Error('reentrant-child-fail-once');
        }
      },
    };
    lifetime.trackProjectedValue(flakyReentrant, 'FlakyReentrant');
    let caughtErr = null;
    try {
      lifo1.dispose();
    } catch (e) {
      caughtErr = e.message;
    }
    if (
      caughtErr !== 'reentrant-child-fail-once' ||
      parent1.disposed ||
      lifo1.disposed ||
      parentVal1.released !== 1 ||
      lifo1Attempts !== 1
    ) {
      throw new Error(
        `re-entrant throwing child must keep parent undisposed: caught=${caughtErr} parent=${parent1.disposed} lifo=${lifo1.disposed} parentRel=${parentVal1.released} attempts=${lifo1Attempts}`,
      );
    }
    parent1.dispose();
    if (!parent1.disposed || !lifo1.disposed || parentVal1.released !== 1 || lifo1Attempts !== 2) {
      throw new Error(
        `retrying parent.dispose() did not retry failed mid-dispose child: parent=${parent1.disposed} lifo=${lifo1.disposed} parentRel=${parentVal1.released} attempts=${lifo1Attempts}`,
      );
    }

    // (b) child hook calls parent.dispose() re-entrantly and succeeds -> both finalize automatically
    const parent2 = lifetime.createProjectedLifetimeScope();
    const parentVal2 = { released: 0, release() { this.released += 1; } };
    lifetime.trackProjectedValue(parentVal2, 'ParentVal2');
    const lifo2 = lifetime.createProjectedLifetimeScope();
    const okReentrant = {
      released: 0,
      release() {
        this.released += 1;
        parent2.dispose();
      },
    };
    lifetime.trackProjectedValue(okReentrant, 'OkReentrant');
    lifo2.dispose();
    if (!parent2.disposed || !lifo2.disposed || parentVal2.released !== 1 || okReentrant.released !== 1) {
      throw new Error(
        `re-entrant succeeding child did not finalize both scopes: parent=${parent2.disposed} lifo=${lifo2.disposed} parentRel=${parentVal2.released} childRel=${okReentrant.released}`,
      );
    }
  }

  // Round 2 #4 + Round 3 #2: Promise subclass with abrupt [Symbol.species] getter:
  // extensible resolved/rejected subclasses observe cleanly with zero unhandledRejection and
  // pendingAsyncCount === 0; frozen/non-extensible subclasses still clear pendingAsyncCount cleanly
  // (in ECMA-262/V8 an unobservable frozen rejected Promise subclass cannot suppress native unhandledRejection).
  {
    class AbruptSpeciesPromise extends Promise {
      static get [Symbol.species]() {
        throw new Error('species-boom');
      }
    }
    class ValidSpeciesPromise extends Promise {
      static get [Symbol.species]() {
        return Promise;
      }
    }
    let unhandled = 0;
    const onUnhandled = () => { unhandled += 1; };
    process.on('unhandledRejection', onUnhandled);
    try {
      const root = lifetime.createProjectedLifetimeScope();
      const child = root.createChildScope();

      const abruptResolved = await child.run(() => AbruptSpeciesPromise.resolve(42));
      if (abruptResolved !== 42 || child.pendingAsyncCount !== 0 || root.pendingAsyncCount !== 0) {
        throw new Error(`AbruptSpeciesPromise resolve failed: val=${abruptResolved} pending=${root.pendingAsyncCount}`);
      }

      const abruptRejInstance = AbruptSpeciesPromise.reject(new Error('abrupt-sub-reject'));
      let abruptRejErr = null;
      try {
        await child.run(() => abruptRejInstance);
      } catch (e) {
        abruptRejErr = e.message;
      }
      if (
        abruptRejErr !== 'abrupt-sub-reject' ||
        Object.prototype.hasOwnProperty.call(abruptRejInstance, 'constructor') ||
        child.pendingAsyncCount !== 0 ||
        root.pendingAsyncCount !== 0
      ) {
        throw new Error(`AbruptSpeciesPromise reject mismatch: err=${abruptRejErr} hasOwnCtor=${Object.prototype.hasOwnProperty.call(abruptRejInstance, 'constructor')} pending=${root.pendingAsyncCount}`);
      }

      let frozenErr = null;
      try {
        await child.run(() => Object.freeze(AbruptSpeciesPromise.resolve(99)));
      } catch (e) {
        frozenErr = e.message;
      }
      if (frozenErr !== 'species-boom' || child.pendingAsyncCount !== 0 || root.pendingAsyncCount !== 0) {
        throw new Error(`frozen AbruptSpeciesPromise leaked pendingAsyncCount: err=${frozenErr} pending=${root.pendingAsyncCount}`);
      }

      const validRes = await child.run(() => ValidSpeciesPromise.resolve(42));
      if (validRes !== 42 || child.pendingAsyncCount !== 0 || root.pendingAsyncCount !== 0) {
        throw new Error(`ValidSpeciesPromise resolve failed: val=${validRes} pending=${root.pendingAsyncCount}`);
      }

      let validRej = null;
      try {
        await child.run(() => ValidSpeciesPromise.reject(new Error('species-reject')));
      } catch (e) {
        validRej = e.message;
      }
      if (validRej !== 'species-reject' || child.pendingAsyncCount !== 0 || root.pendingAsyncCount !== 0) {
        throw new Error(`ValidSpeciesPromise reject leaked pendingAsyncCount: msg=${validRej} pending=${root.pendingAsyncCount}`);
      }

      await new Promise((r) => setTimeout(r, 20));
      if (unhandled !== 0) {
        throw new Error(`AbruptSpeciesPromise triggered ${unhandled} unhandledRejection(s)`);
      }

      root.dispose();
      if (!root.disposed || !child.disposed) {
        throw new Error('root.dispose() failed after Promise subclass runs');
      }
    } finally {
      process.off('unhandledRejection', onUnhandled);
    }
  }

  // External review #1 (Medium): self-deadlock prevention on scope.run(async () => await scope.disposeAsync())
  // and child.run(async () => await parent.disposeAsync()), plus nested descendant runs.
  {
    const EC = lifetime.ProjectedLifetimeErrorCode;
    const parent = lifetime.createProjectedLifetimeScope();
    const child = parent.createChildScope();
    const grand = child.createChildScope();
    const sibling = parent.createChildScope();
    const trackedVal = { released: 0, release() { this.released += 1; } };
    const siblingVal = { released: 0, release() { this.released += 1; } };
    child.run(() => lifetime.trackProjectedValue(trackedVal, 'ChildSelfDeadlock'));
    sibling.run(() => lifetime.trackProjectedValue(siblingVal, 'SiblingVal'));

    // 1. Direct self-call: scope.run(async () => await scope.disposeAsync())
    let selfCode = null;
    const t0 = Date.now();
    try {
      await child.run(async () => {
        await Promise.resolve();
        await child.disposeAsync(5000);
      });
    } catch (e) {
      selfCode = e.code;
    }
    if (selfCode !== EC.SCOPE_PENDING_ASYNC || Date.now() - t0 >= 1000 || child.disposed) {
      throw new Error(`self disposeAsync inside run() did not fail closed immediately: code=${selfCode} disposed=${child.disposed}`);
    }

    // 2. Parent from child: child.run(async () => await parent.disposeAsync())
    let parentFromChildCode = null;
    const t1 = Date.now();
    try {
      await child.run(async () => {
        await parent.disposeAsync(5000);
      });
    } catch (e) {
      parentFromChildCode = e.code;
    }
    if (parentFromChildCode !== EC.SCOPE_PENDING_ASYNC || Date.now() - t1 >= 1000 || parent.disposed || child.disposed) {
      throw new Error(`parent.disposeAsync inside child.run() did not fail closed immediately: code=${parentFromChildCode} parentDisposed=${parent.disposed}`);
    }

    // 3. Managed ancestor & grandchild chain: grand.run(async () => await child.disposeAsync()) and root via sibling nesting
    let nestedChainCode = null;
    try {
      await grand.run(async () => {
        await sibling.run(async () => {
          await parent.disposeAsync();
        });
      });
    } catch (e) {
      nestedChainCode = e.code;
    }
    if (nestedChainCode !== EC.SCOPE_PENDING_ASYNC || parent.disposed || child.disposed || grand.disposed) {
      throw new Error(`nested chain parent.disposeAsync did not fail closed with SCOPE_PENDING_ASYNC: code=${nestedChainCode}`);
    }

    // 4. Unrelated sibling disposal from inside child.run() must still succeed cleanly
    await child.run(async () => {
      await sibling.disposeAsync();
    });
    if (!sibling.disposed || siblingVal.released !== 1 || child.disposed || parent.disposed) {
      throw new Error('disposing unrelated sibling from inside child.run() failed');
    }

    // 5. Outer parent.disposeAsync() succeeds cleanly after inner runs settle
    await parent.disposeAsync();
    if (!parent.disposed || !child.disposed || !grand.disposed || trackedVal.released !== 1) {
      throw new Error('outer parent.disposeAsync() failed after rejected self-deadlock calls');
    }
  }

  // External review #2 (Low): sync dispose() distinguishes active scope.run() message vs pending cancelled WinRT async.
  {
    const EC = lifetime.ProjectedLifetimeErrorCode;
    const parent = lifetime.createProjectedLifetimeScope();
    const child = parent.createChildScope();
    let releaseRun;
    const gate = new Promise((r) => { releaseRun = r; });

    const runPromise = child.run(async () => {
      await gate;
    });

    // Only activeRuns present (zero pendingCancelled) -> mentions active scope.run()
    let runOnlyErr = null;
    try { parent.dispose(); } catch (e) { runOnlyErr = e; }
    if (
      !runOnlyErr ||
      runOnlyErr.code !== EC.SCOPE_PENDING_ASYNC ||
      !/scope\.run\(\)/.test(runOnlyErr.message) ||
      /cancelled WinRT async operation/.test(runOnlyErr.message)
    ) {
      throw new Error(`expected active scope.run() message when only activeRuns exist, got: ${runOnlyErr?.code} ${runOnlyErr?.message}`);
    }

    // Add a pending cancelled WinRT async op -> preserves existing cancelled WinRT async message
    let isOpTerminal = false;
    let resolveOpWait;
    const opWaitPromise = new Promise((r) => { resolveOpWait = r; });
    const op = lifetime.createProgressAsync(
      undefined,
      () => ({
        toPromise() { return new Promise(() => {}); },
        onProgress() {},
        cancel() {},
        isTerminal() { return isOpTerminal; },
        waitTerminal() { return opWaitPromise; },
        release() {},
      }),
    );
    op.cancel({ force: true });
    op.catch(() => {});

    let bothErr = null;
    try { parent.dispose(); } catch (e) { bothErr = e; }
    if (
      !bothErr ||
      bothErr.code !== EC.SCOPE_PENDING_ASYNC ||
      !/while a cancelled WinRT async operation is still winding down/.test(bothErr.message)
    ) {
      throw new Error(`expected existing cancelled WinRT async message when pendingCancelled exists, got: ${bothErr?.code} ${bothErr?.message}`);
    }

    releaseRun();
    await runPromise;
    isOpTerminal = true;
    resolveOpWait(true);
    await parent.disposeAsync(1000);
    if (!parent.disposed || !child.disposed) {
      throw new Error('parent.disposeAsync() did not clean up after message check');
    }
  }

  // Round 1 review: in-flight async child.run() blocks sync parent.dispose() with SCOPE_PENDING_ASYNC,
  // times out parent.disposeAsync(shortMs) with SCOPE_ASYNC_TIMEOUT, and await parent.disposeAsync()
  // waits for completion and releases late-created values.
  {
    const EC = lifetime.ProjectedLifetimeErrorCode;
    const parent = lifetime.createProjectedLifetimeScope();
    const child = parent.createChildScope();
    const lateVal = { released: 0, release() { this.released += 1; } };
    let releaseRun;
    const gate = new Promise((r) => { releaseRun = r; });

    const runPromise = child.run(async () => {
      await gate;
      lifetime.trackProjectedValue(lateVal, 'LateAsyncRunVal');
      return 'async-run-done';
    });

    if (parent.pendingAsyncCount !== 1 || !parent.hasPendingAsync || child.pendingAsyncCount !== 1) {
      throw new Error(`expected pendingAsyncCount=1 during in-flight async run: parent=${parent.pendingAsyncCount} child=${child.pendingAsyncCount}`);
    }

    let syncDisposeCode = null;
    try { parent.dispose(); } catch (e) { syncDisposeCode = e.code; }
    if (syncDisposeCode !== EC.SCOPE_PENDING_ASYNC || parent.disposed || child.disposed) {
      throw new Error(`expected SCOPE_PENDING_ASYNC from sync parent.dispose(), got ${syncDisposeCode}`);
    }

    let timeoutCode = null;
    try { await parent.disposeAsync(20); } catch (e) { timeoutCode = e.code; }
    if (timeoutCode !== EC.SCOPE_ASYNC_TIMEOUT || parent.disposed || child.disposed) {
      throw new Error(`expected SCOPE_ASYNC_TIMEOUT from parent.disposeAsync(20), got ${timeoutCode}`);
    }

    setTimeout(() => releaseRun(), 20);
    await parent.disposeAsync(1000);
    const runOut = await runPromise;
    if (
      runOut !== 'async-run-done' ||
      !parent.disposed ||
      !child.disposed ||
      parent.pendingAsyncCount !== 0 ||
      lateVal.released !== 1
    ) {
      throw new Error(`parent.disposeAsync() did not drain async run and release late value: released=${lateVal.released}`);
    }
  }

  // Round 1 review: re-entrant parent.dispose() / child.dispose() from a child's .release() hook
  // must not double-release or overflow the stack.
  {
    const parent = lifetime.createProjectedLifetimeScope();
    const child = parent.createChildScope();
    const parentVal = { released: 0, release() { this.released += 1; } };
    lifetime.trackProjectedValue(parentVal, 'ParentVal');
    const reentrantChildVal = {
      released: 0,
      release() {
        this.released += 1;
        parent.dispose();
        child.dispose();
      },
    };
    child.run(() => lifetime.trackProjectedValue(reentrantChildVal, 'ReentrantChildVal'));
    parent.dispose();
    if (!parent.disposed || !child.disposed || reentrantChildVal.released !== 1 || parentVal.released !== 1) {
      throw new Error(
        `re-entrant dispose mismatch: parent=${parent.disposed} child=${child.disposed} childRel=${reentrantChildVal.released} parentRel=${parentVal.released}`,
      );
    }
  }

  // Round 1 review: `throw undefined` from a tracked .release() hook must propagate undefined,
  // leave scope undisposed, and succeed cleanly on retry.
  {
    const scope = lifetime.createProjectedLifetimeScope();
    let attempts = 0;
    const undefThrower = {
      release() {
        attempts += 1;
        if (attempts === 1) throw undefined;
      },
    };
    lifetime.trackProjectedValue(undefThrower, 'UndefThrower');
    let caught = false;
    let caughtValue = 'sentinel';
    try {
      scope.dispose();
    } catch (e) {
      caught = true;
      caughtValue = e;
    }
    if (!caught || caughtValue !== undefined || scope.disposed) {
      throw new Error(`throw undefined was lost or falsely disposed scope: caught=${caught} val=${String(caughtValue)} disposed=${scope.disposed}`);
    }
    scope.dispose();
    if (!scope.disposed || attempts !== 2) {
      throw new Error(`retry after throw undefined failed: disposed=${scope.disposed} attempts=${attempts}`);
    }
  }
  console.log('__LIFETIME_SUITE_DONE__');
})()
  .catch((error) => {
    console.error(error);
    process.exitCode = 1;
  })
  .finally(() => {
    clearTimeout(__watchdog);
  });
"#;
    let script_path = output.join("_lifetime_test.cjs");
    fs::write(&script_path, script).expect("write lifetime test script");
    let result = Command::new(node)
        .arg(&script_path)
        .arg(output.join("lifetime.js"))
        .output()
        .expect("run lifetime scope test");
    let _ = fs::remove_file(&script_path);
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        result.status.success() && stdout.contains("__LIFETIME_SUITE_DONE__"),
        "lifetime scope script failed or exited before completion:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    if let Some(tsc) = support::resolve_tsc() {
        support::write_winrt_runtime_stub(&output);
        fs::write(
            output.join("runtime.d.ts"),
            "export * from '@microsoft/dynwinrt';\n",
        )
        .unwrap();
        fs::write(
            output.join("consumer_lifetime.ts"),
            r#"import {
    createProjectedLifetimeScope,
    withProjectedLifetimeScope,
} from './index.js';
import {
    ProjectedLifetimeErrorCode,
    type ProjectedLifetimeScope,
} from './lifetime.js';
import * as runtimeSubpath from './_runtime.js';

const syncVal: number = withProjectedLifetimeScope((scope: ProjectedLifetimeScope) => {
    const _d: boolean = scope.disposed;
    const _count: number = scope.pendingAsyncCount;
    const _hasPending: boolean = scope.hasPendingAsync;
    const child: ProjectedLifetimeScope = scope.createChildScope();
    const childSync: number = child.run((s: ProjectedLifetimeScope) => {
        void s.pendingAsyncCount;
        return 7;
    });
    const childAsync: Promise<string> = child.run(async () => 'ok');
    child.dispose();
    void [_d, _count, _hasPending, childSync, childAsync];
    return 42;
});
const asyncVal: Promise<string> = withProjectedLifetimeScope(async (scope) => {
    await scope.disposeAsync();
    return 'ok';
});
const thenableVal: Promise<number> = withProjectedLifetimeScope(
    (): PromiseLike<number> => ({
        then(onfulfilled) {
            return Promise.resolve(onfulfilled ? onfulfilled(7) : (undefined as never));
        },
    }),
);
const manualScope: ProjectedLifetimeScope = createProjectedLifetimeScope();
const errCode: ProjectedLifetimeErrorCode = ProjectedLifetimeErrorCode.SCOPE_DISPOSED;
const errCode2: ProjectedLifetimeErrorCode = 'DYNWINRT_SCOPE_PENDING_ASYNC';
const _rtValue: typeof runtimeSubpath.DynWinRtValue = runtimeSubpath.DynWinRtValue;
const _same: boolean = runtimeSubpath.sameWinrtObject(null, undefined);
const _aptFn: typeof runtimeSubpath.enterRoApartment = runtimeSubpath.enterRoApartment;

// @ts-expect-error Sync callback returns number, not string.
const badSync: string = withProjectedLifetimeScope(() => 123);
// @ts-expect-error Async callback returns Promise<string>, not string.
const badAsync: string = withProjectedLifetimeScope(async () => 'ok');
// @ts-expect-error child.run returns number, not string.
const badRun: string = manualScope.run(() => 123);
// @ts-expect-error Invalid ProjectedLifetimeErrorCode literal.
const badCode: ProjectedLifetimeErrorCode = 'NOT_A_CODE';
// @ts-expect-error pendingAsyncCount is readonly.
manualScope.pendingAsyncCount = 1;
// @ts-expect-error hasPendingAsync is readonly.
manualScope.hasPendingAsync = true;
// @ts-expect-error sameWinrtObject rejects string primitive via ./runtime subpath.
runtimeSubpath.sameWinrtObject('bad', null);

void [syncVal, asyncVal, thenableVal, manualScope, errCode, errCode2, _rtValue, _same, _aptFn, badSync, badAsync, badRun, badCode];
"#,
        )
        .unwrap();
        support::run_strict_tsc(&tsc, &output);
    }
    let _ = fs::remove_dir_all(&output);
}

#[test]
fn incremental_runtime_import_must_match_before_publishing() {
    let Some(sdk) = support::resolve_windows_winmd() else {
        return;
    };
    fn snapshot(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut files = std::collections::BTreeMap::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.extend(snapshot(&path));
            } else {
                files.insert(path.clone(), fs::read(path).unwrap());
            }
        }
        files
    }
    for runtime in ["@microsoft/dynwinrt", "./runtime.js", "@my/pkg"] {
        let tmp = support::TempDir::new("runtime-import");
        let out = tmp.path().join("generated");
        let generate = |class: &str, import: &str| {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"));
            cmd.args(["generate", "--winmd"])
                .arg(&sdk)
                .args(["--class-name", class, "--output"])
                .arg(&out);
            if import != "@microsoft/dynwinrt" {
                cmd.args(["--import-name", import]);
            }
            cmd.output().unwrap()
        };
        let first = generate("Windows.Foundation.DeferralCompletedHandler", runtime);
        assert!(first.status.success(), "{first:?}");
        let stamp = out.join(".dynwinrt-js-types");
        let mut inventory: serde_json::Value =
            serde_json::from_slice(&fs::read(&stamp).unwrap()).unwrap();
        assert_eq!(inventory["runtime_import"], runtime);
        let other = if runtime == "@microsoft/dynwinrt" {
            "./runtime.js"
        } else {
            "@microsoft/dynwinrt"
        };
        let reject = |import| {
            let before = snapshot(&out);
            let mismatch = generate("Windows.Foundation.Uri", import);
            assert!(!mismatch.status.success());
            assert!(String::from_utf8_lossy(&mismatch.stderr).contains("--import-name"));
            assert_eq!(before, snapshot(&out));
        };
        reject(other);
        inventory.as_object_mut().unwrap().remove("runtime_import");
        fs::write(&stamp, inventory.to_string()).unwrap();
        let reexport = out.join("_runtime.d.ts");
        let lifetime = out.join("lifetime.d.ts");
        let crlf = |path: &Path| {
            fs::read_to_string(path)
                .unwrap()
                .replace("\r\n", "\n")
                .replace('\n', "\r\n")
        };
        let original = crlf(&lifetime);
        fs::write(&reexport, crlf(&reexport)).unwrap();
        fs::write(&lifetime, original.replace(runtime, other)).unwrap();
        reject(runtime);
        reject(other);
        fs::write(&lifetime, &original).unwrap();
        let regenerated = generate("Windows.Foundation.DeferralCompletedHandler", runtime);
        assert!(regenerated.status.success(), "{regenerated:?}");

        // preview.25 had an inventory and lifetime declarations but no _runtime.*.
        fs::write(&stamp, inventory.to_string()).unwrap();
        for file in [
            "_runtime.js",
            "_runtime.mjs",
            "_runtime.d.ts",
            "lifetime.d.ts",
        ] {
            fs::remove_file(out.join(file)).unwrap();
        }
        reject(runtime);
        fs::write(&lifetime, original).unwrap();
        reject(other);
        let matched = generate("Windows.Foundation.Uri", runtime);
        assert!(matched.status.success(), "{matched:?}");
        if runtime == "@microsoft/dynwinrt" {
            let js = fs::read_to_string(out.join("lifetime.js")).unwrap();
            assert!(
                js.contains(r#"["arrays","delegates","implementations"]"#),
                "{js}"
            );
        }
    }
}

#[test]
fn custom_imports_keep_struct_conversion_without_native_capability_negotiation() {
    let Some(sdk) = support::resolve_windows_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("custom-struct");
    let result = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(sdk)
        .args([
            "--class-name",
            "Windows.Devices.Geolocation.Geopoint",
            "--import-name",
            "custom-runtime",
            "--output",
        ])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let js =
        fs::read_to_string(tmp.path().join("windows/devices/geolocation/Geopoint.js")).unwrap();
    assert!(js.contains("packBasicGeoposition(position)"), "{js}");
    assert!(js.contains("v.asStruct()"), "{js}");
    assert!(!js.contains(".fromFields(") && !js.contains(".toStructFields("));
}

#[test]
fn standard_shims_isolate_packages_and_check_native_capabilities() {
    let Some(sdk) = support::resolve_windows_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("support-shims");
    let root = tmp.path();
    for (dir, format, classes) in [
        ("a", "cjs", "Windows.Foundation.Uri"),
        ("b", "esm", "Windows.Foundation.Uri"),
        ("rect", "cjs", "Windows.Foundation.Rect"),
        ("point", "cjs", "Windows.Foundation.Point"),
        ("rect-esm", "esm", "Windows.Foundation.Rect"),
        ("property", "cjs", "Windows.Foundation.IPropertyValue"),
        ("property-esm", "esm", "Windows.Foundation.IPropertyValue"),
        ("async", "cjs", "Windows.Storage.StorageFile"),
    ] {
        let out = root.join(dir);
        let result = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&sdk)
            .args([
                "--module-format",
                format,
                "--class-name",
                classes,
                "--output",
            ])
            .arg(&out)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        let js = fs::read_to_string(out.join("lifetime.js")).unwrap();
        assert!(js.len() < 4096 && !js.contains("WINRT_SUPPORT_VERSION"));
        assert_eq!(js.matches("createWinrtSupport(runtime, 1, ").count(), 1);
        let expected = match dir {
            "rect" | "point" | "rect-esm" => r#"["struct-fields","structs"]"#,
            "async" => {
                r#"["arrays","async","delegates","implementations","progress","struct-fields","structs"]"#
            }
            "property" | "property-esm" => {
                r#"["arrays","implementations","struct-fields","structs"]"#
            }
            _ => r#"["arrays","implementations"]"#,
        };
        assert!(
            js.contains(&format!("createWinrtSupport(runtime, 1, {expected});")),
            "{js}"
        );
        assert_eq!(
            fs::read_to_string(out.join("lifetime.d.ts")).unwrap(),
            dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_DTS
        );
    }
    let runtime = support::repo_root().join("bindings/js");
    if !runtime.join("dist/winrt.js").is_file() {
        assert_ne!(
            std::env::var("DYNWINRT_REQUIRE_JS_RUNTIME").as_deref(),
            Ok("1")
        );
        return;
    }
    let script = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const pkg = 'node_modules/@microsoft/dynwinrt';
const src = process.argv[2];
fs.mkdirSync(pkg, {recursive:true});
fs.copyFileSync(src + '/package.json', pkg + '/package.json');
// SEA packaging omits all ESM facades.
fs.cpSync(src + '/dist', pkg + '/dist', {recursive:true, filter: path => !path.endsWith('.mjs')});
const runtime = require('@microsoft/dynwinrt');
const entry = require.cache[require.resolve('@microsoft/dynwinrt')];
class LegacyStruct extends runtime.DynWinRtStruct {}
Object.defineProperty(LegacyStruct, 'fromFields', {value: undefined});
entry.exports = {...runtime, DynWinRtStruct: LegacyStruct};
const rect = require('./rect/index.js');
assert.throws(() => rect.packRect, /DynWinRtStruct\.fromFields/);
assert.throws(() => rect.unpackRect, /DynWinRtStruct\.fromFields/);
entry.exports = runtime;
const apt = runtime.enterRoApartment(1);
try {
  const expected = {x: 1, y: 2, width: 3, height: 4};
  const point = require('./point/index.js').packPoint({x: 1, y: 2});
  const buffer = runtime.DynWinRtValue.fromBuffer(Buffer.from([7]));
  const T = runtime.DynWinRtType;
  const holder = runtime.DynWinRtStruct.fromFields(T.structType('Tests.Holder', [T.object()]), [buffer]);
  buffer.release();
  for (const s of [point, holder, rect.packRect(expected)]) {
    const v = s.toValue();
    s.release();
    try {
      if (s === point || s === holder) assert.throws(() => rect.unpackRect(v), /Expected struct/);
      else assert.deepEqual(rect.unpackRect(v), expected);
    } finally { v.release(); }
  }
} finally { apt.dispose(); }
for (const [pkg, name, method, instance] of [
  ['a', 'DynWinRtType', 'arrayType', false],
  ['a', 'DynWinRtMethodSig', 'addOutFill', true],
  ['property', 'DynWinRtStruct', 'release', true],
  ['property', 'DynWinRtStruct', 'fromFields', false],
  ['property', 'DynWinRtValue', 'toStructFields', true],
  ['property', 'DynWinRtValue', 'asStruct', true],
  ['property', 'DynWinRtInterfacePlan', 'create', false],
  ['property', 'DynWinRtImplementation', 'create', false],
  ['async', 'DynWinRtValue', 'onProgress', true],
]) {
  class Incomplete extends runtime[name] {}
  Object.defineProperty(instance ? Incomplete.prototype : Incomplete, method, {value: undefined});
  entry.exports = {...runtime, [name]: Incomplete};
  assert.throws(() => require(`./${pkg}/lifetime.js`), e => e.message.includes(`${name}.${instance ? 'prototype.' : ''}${method}`));
}
entry.exports = runtime;
const a = require('./a/lifetime.js');
assert.equal(Object.keys(a).length, 44);
assert.equal(require('./a/lifetime.js'), a);
require('./property/lifetime.js');
require('./async/lifetime.js');
fs.copyFileSync(src + '/dist/winrt-support-v1.mjs', pkg + '/dist/winrt-support-v1.mjs');
assert.match(fs.readFileSync('./rect-esm/windows/foundation/Rect.js', 'utf8'), /from '\.\.\/\.\.\/lifetime\.js'/);
import('./b/lifetime.js').then(b => {
  assert.deepEqual(Object.keys(b).sort(), Object.keys(a).sort());
  let released = 0;
  const scope = a.createProjectedLifetimeScope();
  b.trackProjectedValue({release(){ released++; }}, 'escaped');
  a.trackProjectedValue({release(){ released += 2; }}, 'local');
  scope.dispose();
  assert.equal(released, 2);
}).catch(error => { console.error(error); process.exitCode = 1; });
"#;
    fs::write(root.join("check.cjs"), script).unwrap();
    let result = Command::new("node")
        .current_dir(root)
        .arg("check.cjs")
        .arg(runtime)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn winrt_support_v1_matches_embedded_lifetime() {
    use dynwinrt_codegen::codegen::winrt::javascript::lifetime::{
        LIFETIME_MODULE_DTS, LIFETIME_MODULE_ESM_JS, LIFETIME_MODULE_JS,
    };
    let output = std::env::temp_dir().join(format!("dynwinrt-support-v1-{}", std::process::id()));
    fs::create_dir_all(&output).unwrap();
    let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bindings/js/runtime");
    fs::write(output.join("embedded.cjs"), LIFETIME_MODULE_JS).unwrap();
    fs::write(output.join("embedded.mjs"), LIFETIME_MODULE_ESM_JS).unwrap();
    // Run without a built addon, including in the standalone codegen CI job.
    let factory = fs::read_to_string(runtime.join("winrt-support-v1.js")).unwrap();
    let script = format!(
        r#"
import assert from 'node:assert/strict';
import {{ AsyncLocalStorage, AsyncResource }} from 'node:async_hooks';
import {{ types as utilTypes }} from 'node:util';
import cjs from './embedded.cjs';
import * as esm from './embedded.mjs';
{factory}
// This test only compares the helper exports. Actual native capabilities
// and individual missing members are exercised by the JS package tests.
const methods = {{ get: () => assert.fail }};
function Native() {{ assert.fail('unexpected native construction'); }}
Native.prototype = new Proxy({{}}, methods);
const ctor = new Proxy(Native, {{ get: (target, key) => key === 'prototype' ? target.prototype : assert.fail }});
const support = createWinrtSupport(new Proxy({{}}, {{ get: () => ctor }}), 1);
assert.equal(Object.keys(support).length, 44);
for (const original of [cjs, esm]) {{
  for (const key of [null, 'ev', 'impl', 'ProjectedLifetimeErrorCode']) {{
    const actual = key ? support[key] : support;
    const expected = key ? original[key] : original;
    assert.deepEqual(Object.keys(actual).sort(), Object.keys(expected).sort());
    for (const name of Object.keys(expected)) {{
      assert.equal(typeof actual[name], typeof expected[name], name);
      if (typeof expected[name] === 'function') assert.equal(actual[name].length, expected[name].length, name);
    }}
  }}
}}
"#
    );
    let script = script
        + r#"
for (const {impl, withOwnedInputs} of [support, cjs, esm]) {
  const log = [];
  class Value {
    constructor(name) { this.name = name; }
    release() { log.push(this.name); }
    isNull() { return this.name === 'released' || this.name === 'null'; }
    cast(iid) { return new Value(iid); }
    static nullValue() { return new Value('null'); }
    static boxReference(payload, type) {
      assert.equal(payload.name, 'payload');
      if (type === 'fail') throw Error('boxing failed');
      return new Value('boxed');
    }
  }
  const never = () => assert.fail('unexpected eager evaluation');
  const raw = new Value('caller');
  const released = new Value('released');
  const carrier = {toValue: () => new Value('payload'), release: () => log.push('carrier')};
  withOwnedInputs(own => {
    for (const value of [raw, released, Value.nullValue()]) {
      assert.equal(impl.wrapRef(Value, value, never, never, own), value);
      assert.equal(impl.wrapRef(Value, {_obj: value}, never, never, own), value);
      if (value.isNull()) assert.equal(impl.cast(Value, value, never, own), value);
    }
    assert.equal(impl.wrapRef(Value, null, never, never, own).isNull(), true);
    assert.equal(impl.cast(Value, raw, () => 'view', own).name, 'view');
    impl.wrapRef(Value, 1, () => impl.pack(carrier), () => 'ok', own);
    assert.deepEqual(log.splice(0), ['carrier', 'payload']);
  });
  assert.deepEqual(log.splice(0), ['boxed', 'view', 'null']);
  for (const type of [() => 'fail', () => { throw Error('type failed'); }]) {
    assert.throws(() => impl.wrapRef(Value, 1, () => impl.pack(carrier), type, never), /failed/);
    assert.deepEqual(log.splice(0), ['carrier', 'payload']);
  }
  for (const convert of [impl.pack, impl.tempValue]) {
    assert.throws(() => convert({...carrier, toValue() { throw Error('conversion'); }}), /conversion/);
    assert.deepEqual(log.splice(0), ['carrier']);
  }
  assert.equal(impl.tempValue({toValue: () => raw}), raw);
  assert.equal(impl.unbox(Value.nullValue(), never), null);
  assert.equal(impl.unbox(raw, () => ({_obj: new Value('ref'), value: 42})), 42);
  assert.deepEqual(log.splice(0), ['ref']);
  assert.throws(() => impl.fields(own => {
    const project = () => ({_obj: new Value('wrapper'), _readValue: parent => parent(new Value('leaf'))});
    impl.unbox(raw, project, ref => ref._readValue(own));
    assert.deepEqual(log, ['wrapper']);
    throw Error('later field');
  }), /later field/);
  assert.deepEqual(log, ['wrapper', 'leaf']);
}
"#;
    fs::write(output.join("check.mjs"), script).unwrap();
    assert!(
        Command::new("node")
            .arg("check.mjs")
            .current_dir(&output)
            .status()
            .unwrap()
            .success()
    );

    if let Some(tsc) = support::resolve_tsc() {
        support::write_winrt_runtime_stub(&output);
        fs::write(output.join("embedded.d.ts"), LIFETIME_MODULE_DTS).unwrap();
        let name = "winrt-support-v1.d.ts";
        fs::copy(runtime.join(name), output.join(name)).unwrap();
        fs::write(
            output.join("check.ts"),
            r#"
import type * as Old from './embedded.js';
import type * as New from './winrt-support-v1.js';
import type { WinRtObject } from '@microsoft/dynwinrt';
type Same<A, B> = [A, B] extends [B, A] ? true : false;
const keys: Same<keyof typeof Old, keyof New.WinrtSupport> = true;
const exportsMatch: Same<typeof Old, New.WinrtSupport> = true;
const scope: Same<Old.ProjectedLifetimeScope, New.ProjectedLifetimeScope> = true;
const errors: Same<Old.ProjectedLifetimeErrorCode, New.ProjectedLifetimeErrorCode> = true;
const owner: Same<Old.ProjectedCompositionOwner, New.ProjectedCompositionOwner> = true;
const type: Same<Old.ProjectedType<WinRtObject>, New.ProjectedType<WinRtObject>> = true;
declare const support: New.WinrtSupport;
// @ts-expect-error Generated JS helpers are not part of the public lifetime declarations.
support.impl;
"#,
        )
        .unwrap();
        support::run_strict_tsc(&tsc, &output);
    }
    fs::remove_dir_all(output).unwrap();
}

#[test]
fn lifetime_dts_const_matches_default_runtime_import() {
    assert_eq!(
        dynwinrt_codegen::codegen::winrt::javascript::lifetime::lifetime_module_dts(
            "@microsoft/dynwinrt"
        ),
        dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_DTS
    );
}

#[test]
fn active_scope_count_skips_als_when_inactive_and_recovers_after_all_scope_paths() {
    let node = if Path::new(VS_NODE).exists() {
        PathBuf::from(VS_NODE)
    } else {
        PathBuf::from("node")
    };
    let output = std::env::temp_dir().join(format!(
        "dynwinrt-codegen-lifetime-fastcheck-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&output);
    fs::create_dir_all(&output).unwrap();
    let lifetime_path = output.join("lifetime.js");
    fs::write(
        &lifetime_path,
        dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_JS,
    )
    .unwrap();

    let script = r#"
const assert = require('node:assert/strict');
const { AsyncLocalStorage } = require('node:async_hooks');

let getStoreCalls = 0;
const origGetStore = AsyncLocalStorage.prototype.getStore;
AsyncLocalStorage.prototype.getStore = function () {
  getStoreCalls += 1;
  return origGetStore.call(this);
};

const lifetime = require(process.argv[2]);

(async () => {
  const val = () => ({ released: 0, release() { this.released += 1; } });

  // 1. Before any scope exists: trackProjectedValue makes ZERO ALS getStore() calls.
  getStoreCalls = 0;
  for (let i = 0; i < 10; i++) lifetime.trackProjectedValue(val(), 'Before');
  assert.equal(getStoreCalls, 0, 'inactive trackProjectedValue must not call ALS getStore()');

  // 2. Active scope + nested child + withoutProjectedLifetimeScope + double-dispose.
  const outer = lifetime.createProjectedLifetimeScope();
  assert.equal(typeof outer.track, 'undefined');
  assert.equal(typeof outer.untrack, 'undefined');
  const child = outer.createChildScope();
  const vOuter = val();
  const vWithout = val();
  const vChild = val();
  lifetime.trackProjectedValue(vOuter, 'Outer');
  lifetime.withoutProjectedLifetimeScope(() => lifetime.trackProjectedValue(vWithout, 'Without'));
  child.run(() => lifetime.trackProjectedValue(vChild, 'Child'));
  child.dispose();
  child.dispose(); // idempotent double-dispose must not double-decrement
  outer.dispose();
  outer.dispose();
  assert.equal(vOuter.released, 1);
  assert.equal(vChild.released, 1);
  assert.equal(vWithout.released, 0);

  getStoreCalls = 0;
  for (let i = 0; i < 10; i++) lifetime.trackProjectedValue(val(), 'AfterNested');
  assert.equal(getStoreCalls, 0, 'activeScopeCount must return to 0 after nested + double dispose');

  // 3. withProjectedLifetimeScope (sync ok, sync throw, async ok, async reject).
  lifetime.withProjectedLifetimeScope(() => lifetime.trackProjectedValue(val(), 'SyncOk'));
  assert.throws(() => lifetime.withProjectedLifetimeScope(() => { throw new Error('boom'); }), /boom/);
  await lifetime.withProjectedLifetimeScope(async () => {
    await Promise.resolve();
    lifetime.trackProjectedValue(val(), 'AsyncOk');
  });
  await assert.rejects(
    lifetime.withProjectedLifetimeScope(async () => {
      await Promise.resolve();
      throw new Error('async-boom');
    }),
    /async-boom/,
  );
  getStoreCalls = 0;
  lifetime.trackProjectedValue(val(), 'AfterWith');
  assert.equal(getStoreCalls, 0, 'activeScopeCount must return to 0 after withProjectedLifetimeScope');

  // 4. Failed release retry + leaked LIFO unwind inside child.run().
  const retry = lifetime.createProjectedLifetimeScope();
  let attempts = 0;
  lifetime.trackProjectedValue({ release() { attempts += 1; if (attempts === 1) throw new Error('retry-once'); } }, 'Retry');
  assert.throws(() => retry.dispose(), /retry-once/);
  retry.dispose();
  assert.equal(attempts, 2);

  const root = lifetime.createProjectedLifetimeScope();
  const c = root.createChildScope();
  assert.throws(
    () => c.run(() => { lifetime.createProjectedLifetimeScope(); }),
    { code: lifetime.ProjectedLifetimeErrorCode.SCOPE_LIFO_VIOLATION },
  );
  root.dispose();

  getStoreCalls = 0;
  for (let i = 0; i < 10; i++) lifetime.trackProjectedValue(val(), 'AfterRetryAndUnwind');
  assert.equal(getStoreCalls, 0, 'activeScopeCount must return to 0 after retry and leaked-LIFO unwind');

  // 5. Creating a new scope after count returned to 0 still tracks normally.
  const fresh = lifetime.createProjectedLifetimeScope();
  const vFresh = val();
  lifetime.trackProjectedValue(vFresh, 'Fresh');
  fresh.dispose();
  assert.equal(vFresh.released, 1);

  getStoreCalls = 0;
  lifetime.trackProjectedValue(val(), 'FinalInactive');
  assert.equal(getStoreCalls, 0);
  console.log('__FASTCHECK_OK__');
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

    let script_path = output.join("_fastcheck.cjs");
    fs::write(&script_path, script).unwrap();
    let result = Command::new(node)
        .arg(&script_path)
        .arg(&lifetime_path)
        .output()
        .expect("run fastcheck node test");
    let _ = fs::remove_dir_all(&output);
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        result.status.success() && stdout.contains("__FASTCHECK_OK__"),
        "activeScopeCount fast-check test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn bind_method_handle_invoke2_hstring_fallback_releases_first_arg_when_second_throws() {
    let node = if Path::new(VS_NODE).exists() {
        PathBuf::from(VS_NODE)
    } else {
        PathBuf::from("node")
    };
    let output = std::env::temp_dir().join(format!(
        "dynwinrt-codegen-lifetime-bindhandle-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&output);
    fs::create_dir_all(&output).unwrap();
    let lifetime_path = output.join("lifetime.js");
    fs::write(
        &lifetime_path,
        dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_JS,
    )
    .unwrap();

    let script = r#"
const assert = require('node:assert/strict');
const lifetime = require(process.argv[2]);

let dispatches = 0;
let releaseOrder = [];
let firstReleases = 0;
const preP2Method = {
  invoke(_obj, args) {
    dispatches += 1;
    return { values: args.map((v) => v.text) };
  },
};
const FakeValue = {
  hstring(value) {
    if (typeof value !== 'string') throw new TypeError('expected string');
    return {
      text: value,
      release() {
        releaseOrder.push(value);
        if (value === 'first') firstReleases += 1;
      },
    };
  },
};

const bound = lifetime.bindMethodHandle(preP2Method, FakeValue);

// 1. Second hstring conversion throws -> first HSTRING must be released once and invoke must not run.
assert.throws(() => bound.invoke2Hstring({}, 'first', 123), TypeError);
assert.equal(firstReleases, 1, 'first boxed HSTRING must be released when second boxing throws');
assert.equal(dispatches, 0, 'method.invoke must not be called when argument boxing fails');
assert.deepEqual(releaseOrder, ['first']);

// 2. Happy path -> invoke runs once and both temporaries are released in reverse order (b then a).
releaseOrder = [];
const result = bound.invoke2Hstring({}, 'a', 'b');
assert.equal(dispatches, 1);
assert.deepEqual(result.values, ['a', 'b']);
assert.deepEqual(releaseOrder, ['b', 'a']);
console.log('__BIND_HANDLE_OK__');
"#;

    let script_path = output.join("_bindhandle.cjs");
    fs::write(&script_path, script).unwrap();
    let result = Command::new(node)
        .arg(&script_path)
        .arg(&lifetime_path)
        .output()
        .expect("run bindMethodHandle fallback test");
    let _ = fs::remove_dir_all(&output);
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        result.status.success() && stdout.contains("__BIND_HANDLE_OK__"),
        "bindMethodHandle fallback test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn generated_runtime_subpath_emits_cjs_esm_dts_and_exports_entry() {
    if !Path::new(WINDOWS_WINMD).exists() {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    }
    let node = if Path::new(VS_NODE).exists() {
        PathBuf::from(VS_NODE)
    } else {
        PathBuf::from("node")
    };
    let output = std::env::temp_dir().join(format!(
        "dynwinrt-codegen-runtime-subpath-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&output);

    let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--namespace",
            "Windows.Foundation",
            "--class-name",
            "Uri",
            "--import-name",
            "./mock-runtime.js",
            "--output",
        ])
        .arg(&output)
        .status()
        .expect("spawn dynwinrt-codegen");
    assert!(status.success());

    let pkg: serde_json::Value =
        serde_json::from_slice(&fs::read(output.join("package.json")).unwrap()).unwrap();
    assert_eq!(
        pkg["exports"]["./runtime"],
        serde_json::json!({
            "types": "./_runtime.d.ts",
            "import": "./_runtime.mjs",
            "require": "./_runtime.js"
        })
    );
    assert!(output.join("_runtime.js").is_file());
    assert!(output.join("_runtime.mjs").is_file());
    assert!(output.join("_runtime.d.ts").is_file());

    let index_dts = fs::read_to_string(output.join("index.d.ts")).unwrap();
    assert!(
        !index_dts.contains("_runtime.js"),
        "root barrel must remain unchanged and not re-export ./runtime:\n{index_dts}"
    );

    // Verify both CJS require and ESM import of ./runtime resolve the configured runtime_import.
    fs::write(
        output.join("mock-runtime.js"),
        "'use strict';\nmodule.exports.sameWinrtObject = () => true;\nmodule.exports.enterRoApartment = () => ({ dispose() {} });\n",
    )
    .unwrap();
    let check_cjs = Command::new(&node)
        .args([
            "-e",
            "const rt = require(process.argv[1]); if (typeof rt.sameWinrtObject !== 'function' || typeof rt.enterRoApartment !== 'function') process.exit(1);",
        ])
        .arg(output.join("_runtime.js"))
        .output()
        .expect("run CJS _runtime check");
    assert!(
        check_cjs.status.success(),
        "CJS _runtime.js failed: {}",
        String::from_utf8_lossy(&check_cjs.stderr)
    );

    let check_esm = Command::new(&node)
        .args([
            "--input-type=module",
            "-e",
            "import { pathToFileURL } from 'node:url'; const rt = await import(pathToFileURL(process.argv[1]).href); if (typeof rt.sameWinrtObject !== 'function' || typeof rt.enterRoApartment !== 'function') process.exit(1);",
        ])
        .arg(output.join("_runtime.mjs"))
        .output()
        .expect("run ESM _runtime check");
    assert!(
        check_esm.status.success(),
        "ESM _runtime.mjs failed: {}",
        String::from_utf8_lossy(&check_esm.stderr)
    );

    let _ = fs::remove_dir_all(&output);
}

#[test]
fn cli_rejects_self_reexporting_runtime_import_and_preserves_user_runtime_file() {
    if !Path::new(WINDOWS_WINMD).exists() {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    }
    let exe = env!("CARGO_BIN_EXE_dynwinrt-codegen");

    // 1. `--import-name ./_runtime.js` fails closed before publishing any files.
    let self_out = std::env::temp_dir().join(format!(
        "dynwinrt-codegen-self-runtime-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&self_out);
    let self_res = Command::new(exe)
        .args([
            "generate",
            "--namespace",
            "Windows.Foundation",
            "--class-name",
            "Uri",
            "--import-name",
            "./_runtime.js",
            "--output",
        ])
        .arg(&self_out)
        .output()
        .expect("spawn dynwinrt-codegen self-reexport");
    assert!(
        !self_res.status.success(),
        "self-reexporting --import-name ./_runtime.js must fail closed"
    );
    let self_stderr = String::from_utf8_lossy(&self_res.stderr);
    assert!(
        self_stderr.contains("self-reexports"),
        "unexpected stderr: {self_stderr}"
    );
    assert!(
        !self_out.join("_runtime.js").exists() && !self_out.join("package.json").exists(),
        "failed self-reexport must not write partial output"
    );
    let _ = fs::remove_dir_all(&self_out);

    // 2. Pre-existing user-authored _runtime.js is never overwritten.
    let user_out = std::env::temp_dir().join(format!(
        "dynwinrt-codegen-user-runtime-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&user_out);
    fs::create_dir_all(&user_out).unwrap();
    let user_js = "// user runtime helper\nmodule.exports = { keep: true };\n";
    fs::write(user_out.join("_runtime.js"), user_js).unwrap();
    let user_res = Command::new(exe)
        .args([
            "generate",
            "--namespace",
            "Windows.Foundation",
            "--class-name",
            "Uri",
            "--output",
        ])
        .arg(&user_out)
        .output()
        .expect("spawn dynwinrt-codegen user _runtime.js");
    assert!(
        !user_res.status.success(),
        "codegen must refuse to overwrite user-authored _runtime.js"
    );
    assert_eq!(
        fs::read_to_string(user_out.join("_runtime.js")).unwrap(),
        user_js
    );
    assert!(!user_out.join("_runtime.mjs").exists());
    let _ = fs::remove_dir_all(&user_out);

    // 3. Existing `--import-name ./runtime.js` workflow remains 100% supported and leaves user runtime.js intact.
    let legacy_out = std::env::temp_dir().join(format!(
        "dynwinrt-codegen-legacy-runtime-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&legacy_out);
    fs::create_dir_all(&legacy_out).unwrap();
    fs::write(legacy_out.join("runtime.js"), user_js).unwrap();
    let legacy_res = Command::new(exe)
        .args([
            "generate",
            "--namespace",
            "Windows.Foundation",
            "--class-name",
            "Uri",
            "--import-name",
            "./runtime.js",
            "--output",
        ])
        .arg(&legacy_out)
        .output()
        .expect("spawn dynwinrt-codegen legacy --import-name ./runtime.js");
    assert!(
        legacy_res.status.success(),
        "legacy --import-name ./runtime.js must continue to succeed: {}",
        String::from_utf8_lossy(&legacy_res.stderr)
    );
    assert_eq!(
        fs::read_to_string(legacy_out.join("runtime.js")).unwrap(),
        user_js
    );
    assert!(legacy_out.join("_runtime.js").is_file());
    assert_eq!(
        fs::read_to_string(legacy_out.join("lifetime.js")).unwrap(),
        dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_JS
    );
    let _ = fs::remove_dir_all(&legacy_out);
}

#[test]
fn live_winrt_runtime_subpath_tree_scopes_same_object_and_view_management_events() {
    if !Path::new(WINDOWS_WINMD).exists() {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    }
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let js_pkg = workspace_root.join("bindings").join("js");
    let require_runtime = std::env::var("DYNWINRT_REQUIRE_JS_RUNTIME")
        .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE"))
        .unwrap_or(false);
    if !js_pkg.join("dist").join("winrt.js").is_file() {
        assert!(
            !require_runtime,
            "DYNWINRT_REQUIRE_JS_RUNTIME=1 but bindings/js/dist/winrt.js is missing"
        );
        eprintln!("Skipping live Node test: bindings/js/dist/winrt.js not built");
        return;
    }

    let node = if Path::new(VS_NODE).exists() {
        PathBuf::from(VS_NODE)
    } else {
        PathBuf::from("node")
    };
    let root = std::env::temp_dir().join(format!(
        "dynwinrt-codegen-js-dx-live-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let bindings_dir = root.join("bindings");

    for (ns, cls) in [
        ("Windows.Foundation", "Uri"),
        ("Windows.UI.ViewManagement", "AccessibilitySettings"),
        ("Windows.UI.ViewManagement", "UISettings"),
    ] {
        let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args([
                "generate",
                "--namespace",
                ns,
                "--class-name",
                cls,
                "--output",
            ])
            .arg(&bindings_dir)
            .status()
            .expect("spawn dynwinrt-codegen");
        assert!(status.success(), "codegen failed for {ns}.{cls}");
    }

    // Wire node_modules/@microsoft/dynwinrt -> built bindings/js and node_modules/@winapp/bindings -> generated bindings
    let scope_dir = root.join("node_modules/@microsoft");
    fs::create_dir_all(&scope_dir).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&js_pkg, scope_dir.join("dynwinrt")).unwrap();

    let winapp_scope = root.join("node_modules/@winapp");
    fs::create_dir_all(&winapp_scope).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&bindings_dir, winapp_scope.join("bindings")).unwrap();

    fs::write(
        root.join("package.json"),
        r##"{
  "name": "js-dx-live-consumer",
  "private": true,
  "imports": {
    "#winapp/bindings": "@winapp/bindings",
    "#winapp/bindings/runtime": "@winapp/bindings/runtime"
  }
}
"##,
    )
    .unwrap();

    let script = r##"
'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const { Worker, isMainThread, workerData } = require('node:worker_threads');

const ERROR_NOT_FOUND_HR = 0x80070490 | 0;

async function exerciseWinRt(label, bindingsDir) {
  const bindings = require(path.join(bindingsDir, 'index.js'));
  const rtCjs = require('@winapp/bindings/runtime');
  const rtEsm = await import('@winapp/bindings/runtime');
  const rtDirectEsm = await import(pathToFileURL(path.join(bindingsDir, '_runtime.mjs')).href);

  assert.equal(typeof rtCjs.sameWinrtObject, 'function');
  assert.equal(typeof rtCjs.enterRoApartment, 'function');
  assert.equal(typeof rtEsm.sameWinrtObject, 'function');
  assert.equal(typeof rtEsm.enterRoApartment, 'function');
  assert.equal(rtEsm.sameWinrtObject, rtCjs.sameWinrtObject);
  assert.equal(rtDirectEsm.sameWinrtObject, rtCjs.sameWinrtObject);

  const {
    Uri,
    IStringable,
    IUriRuntimeClassWithAbsoluteCanonicalUri,
    AccessibilitySettings,
    UISettings,
    createProjectedLifetimeScope,
    projectAs,
    releaseProjected,
  } = bindings;

  // 1. Tree-scoped child scopes + sameWinrtObject across real generated projections
  const root = createProjectedLifetimeScope();
  try {
    const childA = root.createChildScope();
    const childB = root.createChildScope();

    const { uri1, uri1Stringable, uri1Canon } = childA.run(() => {
      const uri1 = new Uri('https://example.com/path');
      const uri1Stringable = projectAs(uri1, IStringable);
      const uri1Canon = projectAs(uri1, IUriRuntimeClassWithAbsoluteCanonicalUri);
      return { uri1, uri1Stringable, uri1Canon };
    });
    const uri2 = childB.run(() => new Uri('https://example.com/path'));

    assert.equal(rtCjs.sameWinrtObject(uri1, uri1Stringable), true);
    assert.equal(rtCjs.sameWinrtObject(uri1Stringable, uri1Canon), true);
    assert.equal(rtCjs.sameWinrtObject(uri1, uri2), false);
    assert.equal(rtCjs.sameWinrtObject(uri1, null), false);
    assert.equal(rtCjs.sameWinrtObject(null, undefined), true);

    // Disposing childA releases uri1 views while childB's uri2 remains live
    childA.dispose();
    assert.throws(() => rtCjs.sameWinrtObject(uri1, uri2), /released/i);
    assert.equal(uri2.host, 'example.com');
    assert.equal(rtCjs.sameWinrtObject(uri2, uri2), true);

    // 2. AccessibilitySettings & UISettings TypedEventHandler<Class, Object> verification
    const a11y = new AccessibilitySettings();
    assert.equal(typeof a11y.highContrast, 'boolean');
    assert.equal(typeof a11y.highContrastScheme, 'string');
    let a11yErr = null;
    try {
      a11y.onHighContrastChanged(() => {});
    } catch (err) {
      a11yErr = err;
    }
    assert.ok(a11yErr, `[${label}] expected AccessibilitySettings.onHighContrastChanged to fail without CoreWindow`);
    assert.equal(a11yErr.hresult, ERROR_NOT_FOUND_HR);

    // UISettings.onColorValuesChanged shares the exact TypedEventHandler<Class, Object> ABI
    const ui = new UISettings();
    assert.equal(typeof ui.animationsEnabled, 'boolean');
    const unsub1 = ui.onColorValuesChanged(() => {});
    unsub1();
    unsub1();
    const unsub2 = ui.onColorValuesChanged(() => {});
    ui.offColorValuesChanged(unsub2);
    const unsubOnce = ui.onceColorValuesChanged(() => {});
    unsubOnce();

    // Explicit releaseProjected works cleanly alongside childB still owned by root
    const extra = new Uri('https://example.org');
    releaseProjected(extra);
    assert.throws(() => rtCjs.sameWinrtObject(extra, null), /released/i);
  } finally {
    root.dispose();
  }
}

if (isMainThread) {
  const bindingsDir = process.argv[2];
  (async () => {
    // Verify consumer subpath import "#winapp/bindings/runtime" resolves via package.json exports["./runtime"]
    const viaImportCjs = require('#winapp/bindings/runtime');
    const viaImportEsm = await import('#winapp/bindings/runtime');
    assert.equal(typeof viaImportCjs.sameWinrtObject, 'function');
    assert.equal(viaImportEsm.sameWinrtObject, viaImportCjs.sameWinrtObject);

    await exerciseWinRt('main-default', bindingsDir);

    // Run full exercise inside an explicit STA worker (enterRoApartment(0))
    await new Promise((resolve, reject) => {
      const worker = new Worker(__filename, { workerData: { bindingsDir } });
      worker.on('error', reject);
      worker.on('exit', (code) => {
        if (code === 0) resolve();
        else reject(new Error(`STA worker exited with code ${code}`));
      });
    });
  })().catch((err) => {
    console.error(err);
    process.exit(1);
  });
} else {
  const { bindingsDir } = workerData;
  const rt = require('@winapp/bindings/runtime');
  (async () => {
    const apt = rt.enterRoApartment(0);
    try {
      await exerciseWinRt('sta-worker', bindingsDir);
    } finally {
      apt.dispose();
    }
  })().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
"##;

    let script_path = root.join("live_test.cjs");
    fs::write(&script_path, script).unwrap();
    let result = Command::new(&node)
        .current_dir(&root)
        .arg(&script_path)
        .arg(&bindings_dir)
        .output()
        .expect("run live js-dx test");
    let _ = fs::remove_dir_all(&root);
    assert!(
        result.status.success(),
        "live js-dx test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}
