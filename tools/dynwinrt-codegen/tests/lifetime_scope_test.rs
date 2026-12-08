// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod support;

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
    unobsScope.track({ release() { parentReleased = true; } }, 'Parent');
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
    unobsScope2.track({ release() { parentReleased2 = true; } }, 'Parent');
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
    } finally {
      process.off('unhandledRejection', onUnhandled);
    }
  }
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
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
    assert!(
        result.status.success(),
        "lifetime scope script failed:\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );

    if let Some(tsc) = support::resolve_tsc() {
        support::write_winrt_runtime_stub(&output);
        fs::write(
            output.join("consumer_lifetime.ts"),
            r#"import {
    createProjectedLifetimeScope,
    withProjectedLifetimeScope,
} from './index.js';
import type { ProjectedLifetimeScope } from './lifetime.js';

const syncVal: number = withProjectedLifetimeScope((scope: ProjectedLifetimeScope) => {
    const _d: boolean = scope.disposed;
    void _d;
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

// @ts-expect-error Sync callback returns number, not string.
const badSync: string = withProjectedLifetimeScope(() => 123);
// @ts-expect-error Async callback returns Promise<string>, not string.
const badAsync: string = withProjectedLifetimeScope(async () => 'ok');

void [syncVal, asyncVal, thenableVal, manualScope, badSync, badAsync];
"#,
        )
        .unwrap();
        support::run_strict_tsc(&tsc, &output);
    }
    let _ = fs::remove_dir_all(&output);
}
