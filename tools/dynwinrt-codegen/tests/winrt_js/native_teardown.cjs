// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

'use strict';
const assert = require('node:assert/strict');
const runtime = require('@microsoft/dynwinrt');
const { DynWinRtType: Type, enterRoApartment, sameWinrtObject } = runtime;

// N-API static methods are non-configurable. Shadow them only for this child,
// preserving the native prototype for instanceof and all N-API instance calls.
function instrument(native) {
  function Spy() {}
  Spy.prototype = native.prototype;
  return Object.setPrototypeOf(Spy, native);
}
const Value = instrument(runtime.DynWinRtValue);
const Struct = instrument(runtime.DynWinRtStruct);
const ArrayHandle = instrument(runtime.DynWinRtArray);
require.cache[require.resolve('@microsoft/dynwinrt')].exports = {
  ...runtime, DynWinRtValue: Value, DynWinRtStruct: Struct, DynWinRtArray: ArrayHandle,
};

// Keep native handles reachable until after the call so GC cannot mask missed releases.
function capture(target, method, before) {
  const original = target[method];
  const calls = [];
  function record(...args) {
    before?.(calls);
    const result = original.apply(this, args);
    calls.push({ args, result, receiver: this });
    return result;
  }
  Object.defineProperty(target, method, { value: record });
  return calls;
}
const factories = capture(Value, '_cachedActivationFactory');
const factoryWrappersPerCall = typeof runtime.DynWinRtMethodHandle.prototype.bindFactory === 'function' ? 0 : 1;
const boxes = capture(Value, 'boxReference');
const arrays = capture(ArrayHandle, 'fromObjectValues');
const arrayValues = capture(ArrayHandle.prototype, 'toValue');
const structs = capture(Struct, 'create');
const fieldStructs = capture(Struct, 'fromFields');
const structValues = capture(Struct.prototype, 'toValue');
let g, releaseProjected;

function released(value) {
  // Unlike isNull(), this distinguishes a released handle from a live WinRT null.
  assert.throws(() => sameWinrtObject(value, null), /released/i);
}

function checkTemps() {
  for (const { result } of factories.splice(0)) released(result);
  for (const { args, result } of boxes.splice(0)) {
    released(args[0]);
    released(result);
  }
  for (const { result } of structs.splice(0)) assert.ok(result.isReleased());
  for (const { result } of fieldStructs.splice(0)) assert.ok(result.isReleased());
  for (const { result } of structValues.splice(0)) released(result);
}

function projection(prefix) {
  const names = Object.keys(g).filter(name => name.startsWith(prefix));
  assert.equal(names.length, 1, `${prefix}: ${names}`);
  return g[names[0]];
}

function callerBox(type, number) {
  const payload = Value[type](number);
  try {
    return runtime.DynWinRtValue.boxReference(payload, Type[type]());
  } finally {
    payload.release();
  }
}

const handlers = overrides => new Proxy(overrides, {
  getOwnPropertyDescriptor(target, key) {
    return Object.getOwnPropertyDescriptor(target, key) ?? { configurable: true, value: assert.fail };
  },
});

const scenarios = {
  siblingShadowing() {
    const { DynWinRtInterfacePlan, DynWinRtImplementation, DynWinRtMethodSig, WinGuid } = runtime;
    const iface = id => Type.interface(WinGuid.parse(`2e14cba${id}-0002-0003-0405-060708090a0b`));
    const sig = () => new DynWinRtMethodSig();
    const plan = (name, id, methods) => DynWinRtInterfacePlan.create(`Tests.Callbacks.${name}`, iface(id),
      methods.map(([name, signature], i) => ({ name, signature, vtableIndex: i + 6 })));
    const childPlan = plan('IChild', 4, [['get_Code', sig().addOut(Type.i32())]]);
    for (const [Class, id] of [[g.Only, 5], [g.Both, 6]]) {
      const methods = [['get_Impl', sig().addOut(Type.runtimeClass('Tests.Callbacks.impl', iface(4)))]];
      if (id === 6) {
        const ref = Type.parameterized(WinGuid.parse('61c17706-2d65-11e0-9ae8-d48564015472'), [Type.u32()]);
        methods.push(['ReadOptional', sig().addIn(Type.u32()).addOut(ref)]);
        methods.push(['ReadChild', sig().addIn(ref).addOut(Type.runtimeClass('Tests.Callbacks.impl', iface(4)))]);
      }
      const child = DynWinRtImplementation.create([childPlan], () => [Value.i32(42)]);
      const raw = child.toValue();
      const outputs = [raw];
      const host = DynWinRtImplementation.create([plan(`I${Class.name}`, id, methods)], (_, slot, args) => {
        if (slot === 6) return [raw];
        if (slot === 8) {
          args[0].release();
          return [raw];
        }
        const box = callerBox('u32', args[0].toNumber() + 6);
        outputs.push(box);
        return [box];
      });
      const view = Class._fromNative(host.toValue());
      try {
        const result = view.impl;
        assert.ok(result instanceof g.impl);
        assert.equal(result.code, 42);
        releaseProjected(result);
        if (id === 6) {
          assert.equal(view.readOptional(7), 13);
          // Both the helper (input boxing) and sibling (result) occur in this method.
          const nested = view.readChild(7);
          assert.equal(nested.code, 42);
          releaseProjected(nested);
        }
      } finally {
        releaseProjected(view);
        host.release();
        outputs.forEach(output => output.release());
        child.release();
      }
      assert.ok(child.isClosed);
      assert.ok(host.isClosed);
    }
  },
  helperShadowing() {
    const owner = g.IRead.implement({
      readOptional: n => n + 6,
      measure: bytes => bytes.length,
      count: bytes => bytes.length,
    });
    try {
      assert.equal(owner.value.readOptional(7), 13);
      assert.equal(owner.value.measure(new Uint8Array([1, 2])), 2);
      assert.equal(owner.value.measure([1, 2, 3]), 3);
      assert.equal(owner.value.count([1]), 1);
    } finally {
      owner.dispose();
    }
  },
  managedFields() {
    const { DynWinRtInterfacePlan, DynWinRtImplementation, DynWinRtMethodSig: Sig, WinGuid } = runtime;
    const guid = text => WinGuid.parse(text);
    const ref = Type.parameterized(guid('61c17706-2d65-11e0-9ae8-d48564015472'), [Type.u32()]);
    const plan = DynWinRtInterfacePlan.create('Tests.IThrowingCount', Type.interface(ref.iid()), [
      { name: 'get_Value', vtableIndex: 6, signature: new Sig().addOut(Type.u32()) },
    ], [guid('4bd682dd-7554-40e9-9a9b-82654ede7e62')]);
    const property = g.IPropertyValue.implementation(handlers({}));
    const counter = DynWinRtImplementation.create([plan, property.plan], (index, slot) => {
      assert.equal(index, 0);
      assert.equal(slot, 6);
      throw Error('count failed');
    });
    const raw = counter.toValue();
    const broken = raw.cast(ref.iid());
    raw.release();
    const uri = g.Uri.createUri('https://example.com/');
    const good = { peer: uri._obj, count: 7, label: 'ok' };
    const bad = { ...good, count: broken };
    const leaf = { peer: uri._obj };
    const failing = g.IReference_UInt32.from(broken);
    let check = failing;
    const envelope = () => ({ value: leaf, check });
    const owner = g.IOutputs.implement(handlers({
      readCell: () => bad,
      readNested: () => ({ cell: good, count: broken }),
      readCells: () => [good, bad],
      readPair: () => ({ first: good, result: bad }),
      readBatch: () => ({ items: [good], result: bad }),
      readEnvelope: envelope,
      readOptionalPair: () => ({ first: leaf, result: check }),
      readOptionalBatch: () => ({ items: [leaf, null, leaf], result: check }),
      readLeaf: () => leaf,
      readLeaves: () => [leaf, null, leaf],
    }));
    let failSecondLeaf = false;
    const reads = capture(Struct.prototype, 'getObject', calls => {
      if (failSecondLeaf && calls.length === 1) throw Error('second leaf failed');
    });
    try {
      for (const [method, peers] of [
        ['readCell', 1], ['readNested', 1], ['readCells', 2], ['readPair', 2], ['readBatch', 2],
        ['readEnvelope', 2], ['readOptionalPair', 1], ['readOptionalBatch', 2],
      ]) {
        assert.throws(() => owner.value[method]());
        assert.match(counter.takeError(), /count failed/, method);
        const fields = reads.splice(0).filter(call => call.args[0] === 0);
        assert.equal(fields.length, peers, method);
        for (const field of fields) released(field.result);
      }
      const container = g.packEnvelope(envelope());
      const source = container.toValue();
      container.release();
      try {
        for (let i = 0; i < 2; ++i) {
          assert.throws(() => g.unpackEnvelope(source));
          assert.match(counter.takeError(), /count failed/);
          const fields = reads.splice(0).filter(call => call.args[0] === 0);
          assert.equal(fields.length, 2);
          for (const field of fields) released(field.result);
        }
      } finally {
        source.release();
      }
      check = 7;
      failSecondLeaf = true;
      assert.throws(() => owner.value.readLeaves(), /second leaf failed/);
      failSecondLeaf = false;
      released(reads.pop().result);
      const standalone = owner.value.readLeaf();
      const success = g.packEnvelope(envelope());
      const borrowed = success.toValue();
      success.release();
      const unpacked = g.unpackEnvelope(borrowed);
      borrowed.release();
      assert.equal(unpacked.check, 7);
      const result = owner.value.readEnvelope();
      const [single, pairCheck] = owner.value.readOptionalPair();
      const [batch, batchCheck] = owner.value.readOptionalBatch();
      const leaves = owner.value.readLeaves();
      assert.deepEqual([result.check, pairCheck, batchCheck], [7, 7, 7]);
      assert.equal(batch[1], null);
      assert.equal(leaves[1], null);
      for (const item of [standalone, unpacked.value, result.value, single, batch[0], batch[2], leaves[0], leaves[2]]) {
        assert.ok(sameWinrtObject(item.peer, uri));
        item.peer.release();
      }
      const packed = g.packCell(good);
      const input = packed.toValue();
      packed.release();
      const first = g.unpackCell(input);
      const second = g.unpackCell(input);
      input.release();
      first.peer.release();
      assert.ok(sameWinrtObject(second.peer, uri));
      second.peer.release();
      assert.equal(second.count, 7);
    } finally {
      owner.dispose();
      releaseProjected(failing);
      broken.release();
      counter.dispose();
      releaseProjected(uri);
    }
  },
  asyncField() {
    const { WinGuid, DynWinRtMethodSig: Sig } = runtime;
    const file = Type.runtimeClass('Windows.Storage.StorageFile',
      Type.interface(WinGuid.parse('fa3f6186-4214-428c-a64c-14c9ac7315ea')));
    const iid = WinGuid.parse('5984c710-daf2-43c8-8bb4-a4d3eacfd03f');
    const getFile = Type.registerInterface('IStorageFileStatics', iid)
      .addMethod('GetFileFromPathAsync', new Sig().addIn(Type.hstring()).addOut(Type.iAsyncOperation(file)))
      .method(6);
    const factory = Value.activationFactory('Windows.Storage.StorageFile');
    const statics = factory.cast(iid);
    const path = Value.hstring(process.execPath);
    const job = getFile.invoke(statics, [path]);
    const owner = g.IOutputs.implement(handlers({ readTicket: () => ({ job, stamp: 17 }) }));
    const reads = capture(Value.prototype, 'asStruct');
    try {
      const ticket = owner.value.readTicket();
      assert.equal(ticket.stamp, 17);
      assert.equal(reads.length, 1);
      released(reads[0].receiver);
      assert.ok(!ticket.job.isNull());
      ticket.job.release();
    } finally {
      owner.dispose();
      job.release();
      path.release();
      statics.release();
      factory.release();
    }
  },
  forwardOrder() {
    let inputs;
    let written;
    const bytes = Buffer.from('4142430000000000', 'hex');
    const { WinGuid, DynWinRtMethodSig, DynWinRtInterfacePlan, DynWinRtImplementation } = runtime;
    const address = Type.interface(WinGuid.parse('f5bbd279-3c86-4b57-a31a-b9462408fd01'));
    const device = Type.runtimeClass('Windows.Networking.XboxLive.XboxLiveDeviceAddress', address);
    const token = Type.structType('Windows.Foundation.EventRegistrationToken', [Type.i64()]);
    const event = Type.parameterized(WinGuid.parse('9de1c534-6ae1-11e0-84e1-18a905bcc53f'), [device, Type.object()]);
    const access = Type.enumType('Windows.Networking.XboxLive.XboxLiveNetworkAccessKind', ['Open', 'Moderate', 'Strict'], [0, 1, 2]);
    const sig = () => new DynWinRtMethodSig();
    const methods = [
      ['add_SnapshotChanged', sig().addIn(event).addOut(token)],
      ['remove_SnapshotChanged', sig().addIn(token)],
      ['GetSnapshotAsBase64', sig().addOut(Type.hstring())],
      ['GetSnapshotAsBuffer', sig().addOut(Type.interface(WinGuid.parse('905a0fe0-bc53-11df-8c49-001e4fc686da')))],
      ['GetSnapshotAsBytes', sig().addOutFill(Type.arrayType(Type.u8())).addOut(Type.u32())],
      ['Compare', sig().addIn(device).addOut(Type.i32())],
      ['get_IsValid', sig().addOut(Type.boolType())],
      ['get_IsLocal', sig().addOut(Type.boolType())],
      ['get_NetworkAccessKind', sig().addOut(access)],
    ].map(([name, signature], i) => ({ name, signature, vtableIndex: i + 6 }));
    const plan = DynWinRtInterfacePlan.create('Windows.Networking.XboxLive.IXboxLiveDeviceAddress', address, methods);
    const host = DynWinRtImplementation.create([plan], (_, slot, args) => {
      assert.equal(slot, 10);
      assert.equal(args[0].toNumber(), 8);
      return [ArrayHandle.fromUint8Array(bytes).toValue(), Value.u32(written)];
    });
    const sdk = g.XboxLiveDeviceAddress._fromNative(host.toValue());
    function stamped(capacity, seq) {
      assert.equal(capacity, 3);
      return { stamp: seq, items: [7, 8, 9] };
    }
    const owner = g.IOrder.implement({
      flagged: stamped,
      trailing: stamped,
      getSnapshotAsBytes(capacity) {
        assert.equal(capacity, 8);
        return { buffer: bytes, bytesWritten: written };
      },
      actual(capacity, seq) {
        assert.equal(capacity, 3);
        return { items: inputs, result: seq };
      },
      mixed(seq, values) {
        assert.deepEqual([seq, values], [-17, [3, 5]]);
        return { label: 'first', items: [5, 3], result: true };
      },
      fill(capacity, seq) {
        assert.deepEqual([capacity, seq], [3, 41]);
        return { stamp: 79, items: [41, 42, 99], result: 2 };
      },
    });
    const view = owner.value;
    const raw = view._obj;
    try {
      for (written of [3, 0]) {
        assert.deepEqual(sdk.getSnapshotAsBytes(Buffer.alloc(8)), [bytes.subarray(0, written), written]);
        assert.deepEqual(view.getSnapshotAsBytes(Buffer.alloc(8)), [bytes, written]);
      }
      assert.deepEqual(view.mixed(-17, [3, 5]), ['first', [5, 3], true]);
      assert.deepEqual(view.fill([0, 0, 0], 41), [79, [41, 42]]);
      for (const count of [0, 1]) {
        assert.deepEqual(view.flagged([0, 0, 0], count), [count, [7, 8, 9]]);
        assert.deepEqual(view.trailing([0, 0, 0], count), [[7, 8, 9], count]);
        const children = Array.from({ length: 3 }, () => g.IStringable.implement({ toString: () => 'item' }));
        inputs = children.map(child => child.toValue());
        try {
          const visible = view.actual([null, null, null], count);
          assert.equal(visible.length, count);
          visible.forEach((item, i) => {
            assert.ok(sameWinrtObject(item, inputs[i]));
            item.release();
          });
        } finally {
          inputs.forEach(value => value.release());
          children.forEach(child => child.release());
        }
        assert.deepEqual(children.map(child => child.isClosed), [true, true, true]);
      }
    } finally {
      releaseProjected(sdk);
      host.release();
      owner.dispose();
    }
    assert.ok(host.isClosed);
    released(raw);
  },
  reverseOutputs() {
    const box = callerBox('u32', 9);
    const uri = g.Uri.createUri('https://example.com/');
    let occurrences = 7;
    const recurrence = g.IAppointmentRecurrence.implement(handlers({ getOccurrences: () => occurrences }));
    const property = g.IPropertyValue.implement(handlers({ getInspectableArray: () => [uri] }));
    const batch = () => [box, 7, null];
    const holder = () => ({ number: 7 });
    const outputs = {
      batch, holder, fill: batch, receive: batch, pair: () => ({ number: 7, result: uri }),
      readCell: assert.fail, readNested: assert.fail, readCells: assert.fail,
      readTicket: assert.fail, readPair: assert.fail, readBatch: assert.fail,
      readEnvelope: assert.fail, readOptionalPair: assert.fail, readOptionalBatch: assert.fail,
      readLeaf: assert.fail, readLeaves: assert.fail,
      readMixed: assert.fail, readOptionalCell: assert.fail,
    };
    const owner = g.IOutputs.implement(outputs);
    try {
      assert.equal(recurrence.value.occurrences, 7);
      // Native ESM imports bypass the CommonJS static factory spies.
      if (process.argv[4] === 'cjs') assert.equal(boxes.length, 1);
      checkTemps();
      occurrences = null;
      assert.equal(recurrence.value.occurrences, null);
      occurrences = box;
      assert.equal(recurrence.value.occurrences, 9);
      const entries = property.value.getInspectableArray();
      assert.ok(sameWinrtObject(entries[0], uri));
      releaseProjected(...entries);
      assert.deepEqual(owner.value.batch(), [9, 7, null]);
      assert.deepEqual(owner.value.holder(), { number: 7 });
      assert.deepEqual(owner.value.receive(), [9, 7, null]);
      assert.deepEqual(owner.value.fill([null, null, null]), [9, 7, null]);
      assert.ok(arrayValues.length >= 4);
      checkTemps();
      for (const { result } of arrayValues.splice(0)) released(result);

      const descriptor = g.IOutputs.implementation(outputs);
      const [direct] = descriptor.dispatch(6, []);
      assert.ok(direct.isArray());
      direct.release();
      const [fresh, borrowed] = descriptor.dispatch(8, []);
      assert.ok(!fresh.isNull());
      assert.equal(borrowed, uri._obj);
      fresh.release();
      checkTemps();
      const invalid = g.IOutputs.implementation({
        ...outputs, pair: () => ({ number: 7 }), batch: () => [box, 7, 'invalid'],
      });
      assert.throws(() => invalid.dispatch(8, []), /missing data field/);
      assert.throws(() => invalid.dispatch(6, []), /invalid implementation result/);
      checkTemps();

      // Fail in Rust after cloning the first slot, including with a pending JS exception.
      let first;
      const native = runtime.DynWinRtImplementation.create([descriptor.plan], (_, slot, args) => {
        const values = descriptor.dispatch(slot, args);
        first = values[0];
        Object.defineProperty(values, 1, {
          get() {
            assert.ok(!first.isNull(), 'first output must stay live throughout capture');
            throw Error('second output failed');
          },
        });
        return values;
      });
      try {
        const probe = g.IOutputs.fromImplementation(native);
        try { assert.throws(() => probe.pair()); } finally { releaseProjected(probe); }
        assert.match(native.takeError(), /second output failed/);
        released(first);
        checkTemps();
      } finally { native.dispose(); }

      for (const [name, callback, expected] of [
        ['OptionalFactory', () => 7, 7],
        ['OptionalBatch', batch, [9, 7, null]],
        ['HolderFactory', holder, { number: 7 }],
      ]) {
        const raw = g[name + 'Create'](callback);
        const invoke = g[name + 'FromValue'](raw);
        try { assert.deepEqual(invoke(), expected); }
        finally { releaseProjected(invoke); raw.release(); }
        checkTemps();
      }
    } finally {
      owner.dispose();
      property.dispose();
      recurrence.dispose();
      assert.equal(uri.host, 'example.com');
      assert.ok(!box.isNull());
      releaseProjected(uri);
      box.release();
    }
  },
  decoderArray() {
    const decoder = new g.WwwFormUrlDecoder('a=one&b=two');
    const x = decoder.getAt(0), y = decoder.getAt(1);
    const entries = decoder.getMany(0, [x, y]);
    assert.deepEqual(entries.map(e => e.value), ['one', 'two']);
    releaseProjected(...entries);
    assert.deepEqual([x.value, y.value], ['one', 'two']);
    releaseProjected(x, y, decoder);
  },
  reverseArray() {
    const received = [];
    let retained, retainedView;
    const handlers = {
      takeArray(values) { received.push(values); },
      takeBytes(values) { received.push(values); },
      takeNumbers(vector) { retained = vector; },
      takeVectorArray([view, empty]) {
        assert.equal(empty, null);
        retainedView = view;
        throw new Error('handler failed after handoff');
      },
      getCollection: assert.fail, setCollection: assert.fail, setWriteOnlyCollection: assert.fail,
    };
    for (const name of ['Vector', 'View', 'Iterable', 'Observable', 'Map', 'Keys',
      'MapView', 'Nested', 'NestedValues', 'NestedKeys', 'Strings', 'Positions']) {
      handlers[`take${name}`] = assert.fail;
    }
    const bytes = ArrayHandle.fromU8Values([3, 9]);
    const input = bytes.toValue();
    bytes.release();
    try {
      const descriptor = g.IProbe.implementation(handlers);
      const throwing = g.IProbe.implementation({
        ...handlers, takeBytes() { throw new Error('borrowed handler failed'); },
      });
      descriptor.dispatch(20, [input]);
      assert.throws(() => throwing.dispatch(20, [input]), /borrowed handler failed/);
      descriptor.dispatch(20, [input]);
      assert.equal(input.isArray(), true);
      assert.deepEqual(received.splice(0), [[3, 9], [3, 9]]);

      const native = runtime.DynWinRtImplementation.create([descriptor.plan], (_, slot, args) => {
        const delivered = args[0];
        descriptor.dispatch(slot, [...args]);
        assert.equal(delivered.isArray(), true);
        args[0] = input;
        descriptor.dispatch(slot, args);
        assert.equal(input.isArray(), true);
        args[0] = delivered;
        const outputs = descriptor.dispatch(slot, args);
        released(delivered);
        return outputs;
      });
      try {
        const probe = g.IProbe.fromImplementation(native);
        try { probe.takeBytes([5]); } finally { releaseProjected(probe); }
        assert.deepEqual(received.splice(0), [[5], [3, 9], [5]]);
      } finally {
        native.dispose();
      }
    } finally {
      input.release();
    }
    const owner = g.IProbe.implement(handlers);
    try {
      owner.value.takeArray([]);
      owner.value.takeArray([null]);
      owner.value.takeArray([7, null]);
      owner.value.takeBytes([1, 2]);
      assert.deepEqual(received, [[], [null], [7, null], [1, 2]]);
      owner.value.takeNumbers([42]);
      const view = retained.getView();
      try {
        assert.throws(() => owner.value.takeVectorArray([view, null]), /handler failed after handoff/);
        const original = Value.prototype.arrayValues;
        let raw, elements, acquired;
        try {
          Value.prototype.arrayValues = function () {
            raw = this;
            elements = original.call(this);
            const cast = elements[0].cast;
            elements[0].cast = function (iid) { return acquired = cast.call(this, iid); };
            elements[1].cast = () => { throw new Error('second view failed'); };
            return elements;
          };
          assert.throws(() => owner.value.takeVectorArray([view, view, view]), /second view failed/);
        } finally {
          Value.prototype.arrayValues = original;
        }
        for (const handle of [raw, acquired, ...elements]) released(handle);
        assert.equal(view.getAt(0), 42);
      } finally {
        releaseProjected(view);
      }
    } finally {
      owner.dispose();
    }
    assert.equal(retained.getAt(0), 42);
    assert.equal(retainedView.getAt(0), 42);
    releaseProjected(retained, retainedView);
  },
  nullableArray() {
    const Vector = projection('IVector_WindowsFoundationIReference_UInt32_');
    const vector = Vector.create([7]);
    assert.deepEqual(vector.getMany(0, [null]), [7]);
    assert.deepEqual(vector.getMany(0, [null, null]), [7]);
    releaseProjected(vector);
  },
  inspectableArray() {
    const uri = g.Uri.createUri('https://example.com/');
    const boxed = g.PropertyValue.createInspectableArray([uri]);
    const property = g.IPropertyValue.from(boxed);
    const entries = property.getInspectableArray();
    releaseProjected(property, boxed);
    assert.equal(entries.length, 1);
    assert.ok(sameWinrtObject(entries[0], uri));
    releaseProjected(...entries);
    assert.equal(uri.host, 'example.com');
    releaseProjected(uri);
  },
  stringMap() {
    const map = new g.StringMap();
    map.insert('key', 'value');
    assert.equal(map.lookup('key'), 'value');
    assert.equal(factories.length, factoryWrappersPerCall);
    releaseProjected(map);
  },
  uri() {
    const uri = g.Uri.createUri('https://example.com/path');
    assert.equal(uri.host, 'example.com');
    assert.equal(factories.length, factoryWrappersPerCall);
    checkTemps();
    assert.equal(g.Uri.escapeComponent('a b'), 'a%20b');
    assert.equal(factories.length, factoryWrappersPerCall);
    releaseProjected(uri);
  },
  vector() {
    const Vector = projection('IVector_WindowsFoundationIReference_UInt32_');
    const raw = callerBox('u32', 23);
    const wrapped = g.IReference_UInt32.from(raw);
    try {
      const vector = Vector.create([7]);
      assert.equal(vector.indexOf(7), 0);
      vector.append(8);
      vector.setAt(0, 9);
      assert.equal(vector.getAt(0), 9);
      assert.equal(vector.getAt(1), 8);
      assert.equal(boxes.length, 4);
      checkTemps();

      vector.replaceAll([7, raw, wrapped, null]);
      assert.equal(vector.getAt(0), 7);
      assert.equal(vector.getAt(2), 23);
      assert.equal(arrays.length, 1);
      const { args: [items], result: array } = arrays[0];
      released(items[0]);
      released(items[3]);
      assert.equal(arrayValues.length, 1);
      assert.equal(arrayValues[0].receiver, array);
      released(arrayValues[0].result);
      assert.equal(array.len(), 0);
      checkTemps();
      assert.throws(() => vector.replaceAll([42, raw, wrapped, 'bad']));
      assert.equal(boxes.length, 1);
      checkTemps();
      assert.equal(sameWinrtObject(raw, wrapped), true);
      assert.equal(wrapped.value, 23);
      releaseProjected(vector);
    } finally {
      releaseProjected(wrapped);
      raw.release();
    }
  },
  maps() {
    const Keys = projection('IMap_WindowsFoundationIReference_UInt32_');
    const Values = projection('IMap_String_WindowsFoundationIReference_UInt32_');
    const raw = callerBox('u32', 23);
    const wrapped = g.IReference_UInt32.from(raw);
    try {
      const keys = Keys.create([17], [1]);
      keys.set(17, 2);
      assert.ok(keys.has(17));
      assert.equal(keys.get(17), 2);
      assert.ok(keys.delete(17));
      assert.equal(keys.get(17), undefined);
      assert.ok(boxes.length >= 6);
      checkTemps();
      releaseProjected(keys);

      const values = Values.create(['a', 'b'], [raw, wrapped]);
      values.set('c', 8);
      assert.equal(values.get('a'), 23);
      assert.equal(values.get('c'), 8);
      assert.ok(boxes.length > 0);
      releaseProjected(values);
      assert.equal(sameWinrtObject(raw, wrapped), true);
      assert.equal(wrapped.value, 23);
    } finally {
      releaseProjected(wrapped);
      raw.release();
    }
  },
  progress() {
    const raw = callerBox('u64', 23n);
    const wrapped = g.IReference_UInt64.from(raw);
    try {
      for (const [send, receive] of [[10n, 20n], [raw, wrapped]]) {
        const packed = g.packHttpProgress({
          stage: 0, bytesSent: 1n, totalBytesToSend: send,
          bytesReceived: 2n, totalBytesToReceive: receive, retries: 0,
        });
        try {
          assert.equal(boxes.length, send === raw ? 0 : 2);
          for (const { result } of boxes) released(result);
          const value = packed.toValue();
          try {
            const progress = g.unpackHttpProgress(value);
            assert.equal(progress.totalBytesToSend, send === raw ? 23n : 10n);
            assert.equal(progress.totalBytesToReceive, send === raw ? 23n : 20n);
          } finally {
            value.release();
          }
        } finally {
          packed.release();
        }
        checkTemps();
      }
      assert.equal(sameWinrtObject(raw, wrapped), true);
      assert.equal(wrapped.value, 23n);
    } finally {
      releaseProjected(wrapped);
      raw.release();
    }
  },
  geopath() {
    const positions = [
      { latitude: 10, longitude: 20, altitude: 30 },
      { latitude: 11, longitude: 21, altitude: 40 },
    ];
    const reads = capture(Value.prototype, 'toStructFields');
    const point = g.Geopoint.create(positions[0]);
    assert.deepEqual(point.position, positions[0]);
    assert.equal(reads.length, 1);
    assert.equal(structs.length + fieldStructs.length + structValues.length, 0);
    releaseProjected(point);
    checkTemps();
    const path = g.Geopath.create(positions);
    assert.equal(fieldStructs.length, 2);
    assert.equal(structValues.length, 2);
    checkTemps();
    const view = path.positions;
    assert.deepEqual(view.getAt(1), positions[1]);
    releaseProjected(view);
    releaseProjected(path);
  },
  appointment() {
    const appt = new g.Appointment();
    appt.reminder = { duration: 600000000n };
    assert.equal(boxes.length, 1);
    assert.equal(structValues.length, 1);
    checkTemps();
    assert.equal(appt.reminder.duration, 600000000n);
    releaseProjected(appt);
  },
};

async function main() {
  g = process.argv[4] === 'esm' ? await import('./generated-esm/index.js') : require('./generated/index.js');
  releaseProjected = g.releaseProjected;
  const scenario = process.argv[2];
  for (const mode of scenario === 'uri' ? [1, 0, 1] : [Number(process.argv[3] ?? 1)]) {
    const apt = enterRoApartment(mode);
    try {
      const scope = g.createProjectedLifetimeScope();
      try {
        scope.run(scenarios[scenario]);
        checkTemps();
      } finally {
        scope.dispose();
      }
    } finally {
      apt.dispose();
    }
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
