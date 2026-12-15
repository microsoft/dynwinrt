// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import path from 'node:path';
import { runInNewContext } from 'node:vm';

const require = createRequire(import.meta.url);
const runtime = require(path.join(process.argv[2], 'dist', 'winrt.js'));
const generated = require(process.argv[3]);
let callbacks = 0;

function valueHandler(first, second, third) {
    callbacks++;
    return { text: `${first}/${second}/${third}`, result: first + second + third };
}

function arrayHandler(values, filledCapacity) {
    callbacks++;
    assert.deepEqual(values, [2, 4]);
    assert.equal(filledCapacity, 3);
    return { filled: [6, 7, 8], received: [9, 10], result: true };
}

const stored = generated.ValueHandlerCreate(valueHandler);
const stringType = runtime.DynWinRtType.hstring();
const noticeIid = runtime.DynWinRtType.parameterized(runtime.WinGuid.parse('5d5168f9-0002-0003-0405-060708090a0b'), [stringType]).iid();
const noticeOwner = runtime.DynWinRtDelegate.create(noticeIid, [stringType], () => {});
const notice = noticeOwner.toValue();
noticeOwner.release();
let hostValue = stored;
const owner = generated.IHost.implement({
    useValue(handler) {
        const result = handler(1, 2, 3);
        assert.deepEqual(result, { text: '1/2/3', result: 6 });
        return result.result;
    },
    getValue() { return hostValue; },
    useArrays(handler) {
        const result = handler([2, 4], 3);
        assert.deepEqual(result, { filled: [6, 7, 8], received: [9, 10], result: true });
        return result.result;
    },
    useBytes(handler) { handler(Uint8Array.from([1, 255])); },
    useNested(handler) { handler(stored); },
    useBatch(handler) { handler([notice, null]); },
    getBatch() { return [stored, null]; },
});
let returned;
try {
    assert.equal(owner.value.useValue(valueHandler), 6);
    // Forward method returns a projected callable directly, retaining _obj identity.
    returned = owner.value.getValue();
    assert.equal(typeof returned, 'function');
    assert.equal(returned._obj.asRaw(), stored.asRaw());
    assert.deepEqual(returned(4, 5, 6), { text: '4/5/6', result: 15 });
    assert.equal(owner.value.useValue(returned), 6);
    generated.releaseProjected(returned);
    assert.ok(returned._obj.isNull());
    returned = undefined;

    // Null forward delegate return projects to null cleanly.
    hostValue = null;
    assert.equal(owner.value.getValue(), null);
    hostValue = stored;

    // Forward array of delegates returns projected callables tracked by active scope,
    // extracting elements via arrayValues() and deterministically releasing the outer array DynWinRtValue.
    const batchScope = generated.createProjectedLifetimeScope();
    let batchArrayValuesCalls = 0;
    let batchAsArrayCalls = 0;
    const origArrayValues = runtime.DynWinRtValue.prototype.arrayValues;
    const origAsArray = runtime.DynWinRtValue.prototype.asArray;
    const origRelease = runtime.DynWinRtValue.prototype.release;
    const releasedArrays = [];
    runtime.DynWinRtValue.prototype.arrayValues = function () {
        batchArrayValuesCalls++;
        releasedArrays.push(this);
        return origArrayValues.call(this);
    };
    runtime.DynWinRtValue.prototype.asArray = function () {
        batchAsArrayCalls++;
        return origAsArray.call(this);
    };
    let batchResult;
    try {
        batchResult = owner.value.getBatch();
    } finally {
        runtime.DynWinRtValue.prototype.arrayValues = origArrayValues;
        runtime.DynWinRtValue.prototype.asArray = origAsArray;
        runtime.DynWinRtValue.prototype.release = origRelease;
    }
    const [batchFirst, batchEmpty] = batchResult;
    assert.equal(batchArrayValuesCalls, 1);
    assert.equal(batchAsArrayCalls, 0);
    assert.equal(releasedArrays.length, 1);
    assert.ok(releasedArrays[0].isNull(), 'outer array DynWinRtValue must be deterministically released');
    assert.equal(typeof batchFirst, 'function');
    assert.equal(batchEmpty, null);
    assert.deepEqual(batchFirst(4, 5, 6), { text: '4/5/6', result: 15 });
    batchScope.dispose();
    assert.ok(batchFirst._obj.isNull());
    assert.ok(!stored.isNull());

    // Array rollback via projectOwnedDelegateArray releases the outer array container,
    // remaining raw elements, and prior projected handles.
    const lifetime = require(path.join(process.argv[3], 'lifetime.js'));
    const rollbackScope = generated.createProjectedLifetimeScope();
    let releasedCount = 0;
    let outerReleased = 0;
    let firstProjectedNative;
    const makeFake = (shouldFail, trackCast = false) => ({
        isNull() { return false; },
        cast(iid) {
            if (shouldFail) throw new Error('element 1 failed');
            const cast = stored.cast(iid);
            if (trackCast) firstProjectedNative = cast;
            return cast;
        },
        release() { releasedCount++; },
    });
    const fakes = [makeFake(false, true), makeFake(true), makeFake(false)];
    const fakeArray = {
        arrayValues() { return fakes; },
        release() { outerReleased++; },
    };
    assert.throws(
        () => lifetime.projectOwnedDelegateArray(fakeArray, generated.ValueHandlerFromValue),
        /element 1 failed/,
    );
    assert.equal(outerReleased, 1);
    assert.equal(releasedCount, 3);
    assert.ok(firstProjectedNative.isNull(), 'already-projected element 0 must be released on rollback');

    // Fallback asArray().toValues() path and extraction-failure path also deterministically release outer array.
    let fallbackOuterReleased = 0;
    let fallbackElemReleased = 0;
    const fallbackArray = {
        asArray() {
            return {
                toValues() {
                    return [{
                        isNull() { return false; },
                        cast(iid) { return stored.cast(iid); },
                        release() { fallbackElemReleased++; },
                    }];
                },
            };
        },
        release() { fallbackOuterReleased++; },
    };
    const [fallbackItem] = lifetime.projectOwnedDelegateArray(fallbackArray, generated.ValueHandlerFromValue);
    assert.equal(fallbackOuterReleased, 1);
    assert.equal(fallbackElemReleased, 1);
    assert.equal(typeof fallbackItem, 'function');
    generated.releaseProjected(fallbackItem);

    let extractFailOuterReleased = 0;
    assert.throws(
        () => lifetime.projectOwnedDelegateArray(
            {
                arrayValues() { throw new Error('extract failed'); },
                release() { extractFailOuterReleased++; },
            },
            generated.ValueHandlerFromValue,
        ),
        /extract failed/,
    );
    assert.equal(extractFailOuterReleased, 1);
    rollbackScope.dispose();

    // Void notification delegate with struct-containing-delegate-field delivers callable field (Item 6).
    const holderSeen = [];
    const voidHolder = generated.VoidDelegateHolderCreate(({ handler }) => {
        try {
            holderSeen.push(handler ? handler(1, 2, 3).result : null);
        } finally {
            if (handler) generated.releaseProjected(handler);
        }
    });
    const callVoidHolder = generated.VoidDelegateHolderFromValue(voidHolder);
    try {
        callVoidHolder({ handler: stored });
        callVoidHolder({ handler: null });
    } finally {
        generated.releaseProjected(callVoidHolder);
        voidHolder.release();
    }
    assert.deepEqual(holderSeen, [6, null]);

    assert.equal(owner.value.useArrays(arrayHandler), true);
    assert.equal(callbacks, 6);

    const scope = generated.createProjectedLifetimeScope();
    const scoped = generated.ValueHandlerFromValue(stored);
    const scopedForward = owner.value.getValue();
    scope.dispose();
    assert.ok(scoped._obj.isNull());
    assert.ok(scopedForward._obj.isNull());
    assert.ok(!stored.isNull());
    assert.equal(owner.value.useValue(stored), 6);

    const bytes = [];
    const onBytes = data => { assert.ok(Buffer.isBuffer(data)); bytes.push(data.readUInt8(1)); };
    owner.value.useBytes(onBytes);
    const notification = generated.VoidBytesCreate(onBytes);
    try { owner.value.useBytes(notification); } finally { notification.release(); }
    assert.deepEqual(bytes, [255, 255]);

    let batches = 0;
    const onBatch = ([first, empty]) => {
        assert.ok(first instanceof runtime.DynWinRtValue);
        assert.equal(first.asRaw(), notice.asRaw());
        assert.equal(empty, null);
        batches++;
    };
    owner.value.useBatch(onBatch);
    const explicit = generated.VoidBatchCreate(onBatch);
    try { owner.value.useBatch(explicit); } finally { explicit.release(); }
    assert.equal(batches, 2);

    const batch = generated.ReadBatchCreate(() => ({data: Uint8Array.of(1, 2), source: owner.value._obj, result: [stored, null]}));
    const read = generated.ReadBatchFromValue(batch);
    try {
        const resultScope = generated.createProjectedLifetimeScope();
        const { data, source, result: [first, empty] } = read();
        assert.deepEqual(data, [1, 2]);
        assert.ok(source instanceof generated.IHost);
        assert.equal(first(2, 3, 4).result, 9);
        assert.equal(empty, null);
        generated.releaseProjected(source);
        resultScope.dispose();
        assert.ok(first._obj.isNull());
    } finally { generated.releaseProjected(read); batch.release(); }

    let captured;
    const thenOutput = generated.ThenOutputCreate(input => {
        captured = input;
        return { then__: input, then_: 5, result: true };
    });
    const resultScope = generated.createProjectedLifetimeScope();
    const getOutput = generated.ThenOutputFromValue(thenOutput);
    const named = getOutput(stored);
    thenOutput.release();
    assert.equal(named.then, undefined);
    assert.equal(named.then_, 5);
    assert.equal(named.then__(1, 2, 3).result, 6);
    resultScope.dispose();
    assert.ok(getOutput._obj.isNull() && named.then__._obj.isNull());
    assert.equal(captured(2, 3, 4).result, 9); // Callback input was not a scoped return.
    generated.releaseProjected(captured);

    // Both layers reject without awaiting. A real rejection must not escape on a later tick.
    const iid = runtime.WinGuid.parse('2d8be91c-ac87-4a47-8376-17b9cc588fc9');
    const signature = new runtime.DynWinRtMethodSig().addOut(runtime.DynWinRtType.i32());
    const reject = () => runInNewContext("Promise.reject(new Error('unsupported async result'))");
    const asyncRaw = runtime.DynWinRtDelegate.createWithSignature(iid, signature, reject);
    const rawValue = asyncRaw.toValue();
    try { assert.throws(() => rawValue.invokeDelegate(iid, signature, []), /synchronous.*Promise/); }
    finally { rawValue.release(); asyncRaw.release(); }
    const asyncValue = generated.ValueHandlerCreate(reject);
    const asyncView = generated.ValueHandlerFromValue(asyncValue);
    try { assert.throws(() => asyncView(1, 2, 3), /synchronously.*Promise/); }
    finally { asyncView._obj.release(); asyncValue.release(); }
    await new Promise(resolve => setImmediate(resolve));

    const nullValue = runtime.DynWinRtValue.nullValue();
    const copy = generated.ValueHandlerCreate(nullValue);
    assert.notEqual(copy, nullValue);
    copy.release();
    assert.equal(generated.ValueHandlerFromValue(nullValue), null);
    nullValue.release();
    assert.throws(() => generated.ValueHandlerCreate(nullValue), /released/);
    assert.throws(() => generated.ValueHandlerFromValue(nullValue), /released/);
    assert.throws(() => generated.ValueHandlerCreate(asyncView), /released/);

    const invalid = generated.ArrayHandlerCreate(() => ({ filled: [], received: [], result: true }));
    const invokeInvalid = generated.ArrayHandlerFromValue(invalid);
    invalid.release();
    try {
        assert.throws(() => invokeInvalid([2, 4], 3));
    } finally {
        invokeInvalid._obj.release();
    }
} finally {
    returned?._obj.release();
    owner.dispose();
    stored.release();
    notice.release();
}
global.gc?.();
console.log(JSON.stringify({ language: 'js', callbacks }));
