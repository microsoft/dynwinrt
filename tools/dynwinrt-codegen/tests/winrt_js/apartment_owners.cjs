// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

'use strict';
const assert = require('node:assert/strict');
const { Worker, isMainThread } = require('node:worker_threads');
const [, , directory, mode, scenario, host] = process.argv;
setTimeout(() => assert.fail(`Apartment teardown stalled: ${scenario}`), 30000).unref();
if (host === 'worker' && isMainThread) {
  const worker = new Worker(__filename, { argv: process.argv.slice(2) });
  worker.on('exit', code => assert.equal(code, 0));
  return;
}
const rt = require('@microsoft/dynwinrt');
const { DynWinRtType: T, DynWinRtValue: V } = rt;
const retained = globalThis.retained = [];
const turn = () => new Promise(resolve => setImmediate(resolve));

function classicOwners(com, leave) {
  const { DynCom, DynComMethodSig } = require('@microsoft/dynwinrt/com/abi');
  const { DynComRawOwnedComPointer } = require('@microsoft/dynwinrt/com/unsafe');
  const unknown = rt.WinGuid.parse('00000000-0000-0000-c000-000000000046');
  const allocator = DynCom.coGetMalloc();
  const raw = DynComRawOwnedComPointer.addRef(allocator);
  const alias = raw.pointer();
  const dictionary = DynCom.coCreateInstance('ee09b103-97e0-11cf-978f-00a02463e06f',
    rt.WinGuid.parse('00020400-0000-0000-c000-000000000046'));
  const disp = new com.DynComDispatch(dictionary);
  const iface = DynCom.registerIUnknownInterface('Tests.ITeardownSink',
    rt.WinGuid.parse('46bbbc3e-572f-4bda-bcce-ecae1800cc41'))
    .addMethodAt(3, 'Invoke', new DynComMethodSig().addIn(DynCom.i32Type()));
  let blocked;
  const sink = DynCom.createIUnknownSink(iface, () => {
    try { leave(); } catch (e) { blocked = e; }
    return dictionary.isNull() ? -1 : 0;
  });
  const callback = () => dictionary.isNull() ? -1 : 0;
  let validated = false;
  Object.defineProperty(callback, 'constructor', { get() {
    assert.throws(leave, /active native call/);
    validated = true;
    return Function;
  } });
  const handle = DynCom.createComObjectHandle([iface], callback);
  assert.equal(validated, true);
  const view = handle.toValue();
  let reads = 0;
  const args = [];
  Object.defineProperty(args, 0, { get() {
    assert.throws(leave, /active native call/);
    ++reads;
    return DynCom.i32(42);
  } });
  iface.method(3).invoke(sink, args);
  iface.method(3).invokeAll(sink, args);
  assert.equal(reads, 2);
  assert.match(blocked?.message, /synchronous native callback/);
  // The dictionary holds the sink and its callback captures the dictionary.
  disp.putRef('Item', sink, 'cycle');
  const object = com.DynComVariant.unknown(allocator);
  const text = com.DynComVariant.bstr('text');
  const prop = com.DynComPropVariant.string('property');
  const array = com.DynComSafeArray.variant([object, text]);
  const params = new com.DynComDispatchParams([object]);
  const medium = com.DynComStgMedium.hglobal(Buffer.of(42));
  const values = [allocator, dictionary, sink, view, DynCom.variant(object), DynCom.variantArray([object])];
  if (require('node:fs').existsSync('./factories')) {
    const { createBindCtx } = require('./factories/win32/windows/win32/system/com/Apis.js');
    const { status, bindCtx } = createBindCtx();
    assert.equal(status, 0);
    values.push(bindCtx);
  }
  for (const v of values) assert.equal(v.isNull(), false);
  assert.equal(handle.isClosed, false);
  assert.equal(raw.released, false);
  leave();
  assert.equal(handle.isClosed, true);
  assert.throws(() => handle.toValue(), /released/);
  assert.equal(raw.released, true);
  assert.throws(() => raw.pointer(), /released/);
  assert.throws(() => alias.address, /released/);
  assert.throws(() => disp.get('Count'), /released/i);
  disp.dispose();
  disp.dispose();
  for (const v of values) {
    assert.equal(v.isNull(), true);
    assert.throws(() => v.cast(unknown), /released/i);
  }
  for (const v of [object, text, prop]) assert.throws(() => v.kind, /released/);
  assert.throws(() => array.length, /released/);
  assert.throws(() => params.argumentCount, /released/);
  assert.throws(() => medium.tymed, /released/);
  for (const v of [...values, handle, raw, object, text, prop, array, params, medium]) {
    v.release();
    v.release();
    retained.push(v);
  }
}

async function main() {
  const path = `./${directory}/index.js`;
  const g = directory.startsWith('esm') ? await import(path) : require(path);
  if (scenario === 'struct') {
    const holderType = T.structType('Tests.PreLeaseHolder', [T.object()]);
    const holder = rt.DynWinRtStruct.create(holderType);
    const untouched = rt.DynWinRtStruct.create(holderType);
    const outer = rt.DynWinRtStruct.create(T.structType('Tests.Outer', [holderType]));
    const iid = rt.WinGuid.parse('96369f54-8eb6-48f0-abce-c1b211e627c3');
    const saved = rt.DynWinRtStruct.create(T.structType('Tests.Saved', [T.interface(iid), T.i32()]));
    saved.setI32(1, 27);
    const apt = rt.enterRoApartment(Number(mode));
    const buf = V.fromBuffer(Buffer.of(1));
    assert.throws(() => saved.setObject(0, buf), /80004002/i);
    buf.release();
    const value = V.activationFactory('Windows.Foundation.Uri');
    holder.setObject(0, value);
    outer.setStruct(0, holder);
    value.release();
    globalThis.holders = [holder, outer, untouched];
    apt.dispose();
    assert.equal(holder.isReleased(), true);
    assert.equal(outer.isReleased(), true);
    assert.equal(untouched.isReleased(), false);
    assert.equal(saved.isReleased(), false);
    assert.equal(saved.getI32(1), 27);
    const retry = rt.enterRoApartment(Number(mode));
    saved.setObject(0, new g.Uri('https://example.com/')._obj);
    retry.dispose();
    assert.equal(saved.isReleased(), true);
    return;
  }
  const com = require('@microsoft/dynwinrt/com');
  const uri = () => new g.Uri('https://example.com/');
  if (scenario === 'com-cache') {
    const apt = com.enterComApartment(Number(mode));
    assert.equal(g.Uri.escapeComponent('a b'), 'a%20b');
    apt.dispose();
    return;
  }
  if (scenario === 'com-manual') {
    com.initializeCom(Number(mode));
    assert.equal(g.Uri.escapeComponent('a b'), 'a%20b');
    const live = uri();
    retained.push(live._obj);
    assert.throws(() => rt.roUninitialize(), /matching successful roInitialize/);
    assert.equal(live.host, 'example.com');
    classicOwners(com, () => com.coUninitialize());
    assert.equal(live._obj.isNull(), true);
    return;
  }
  const comOuter = scenario.startsWith('com-');
  const apt = comOuter ? com.enterComApartment(Number(mode)) : rt.enterRoApartment(Number(mode));
  const checks = [];
  switch (scenario) {
    case 'com-owners':
      classicOwners(com, () => apt.dispose());
      return;
    case 'array-getters': {
      const v = uri()._obj;
      const iid = rt.WinGuid.parse('173490ba-b3cc-42f4-8441-66fcdbcef1d3');
      const signature = new rt.DynWinRtMethodSig().addIn(T.object()).addIn(T.object());
      const type = T.registerInterface('Tests.IPair', iid).addMethod('Pair', signature);
      const plan = rt.DynWinRtInterfacePlan.create('Tests.IPair', type,
        [{ name: 'Pair', vtableIndex: 6, signature }]);
      const owner = rt.DynWinRtImplementation.create([plan], () => []);
      const target = owner.toValue().cast(iid);
      const method = type.method(6);
      const delegateIid = rt.WinGuid.parse('a0b5fe55-fa57-40e4-b15c-5a23791ad381');
      const delegate = rt.DynWinRtDelegate.createWithSignature(delegateIid, signature, () => []);
      const handler = delegate.toValue();
      const caller = rt.DynWinRtDelegateMethod.create(delegateIid, signature);
      const keys = [V.hstring('a'), V.hstring('b')];

      // A getter in the first argument can resize the second before it is read.
      const required = [rt.WinGuid.parse('96369f54-8eb6-48f0-abce-c1b211e627c3')];
      const dependent = rt.DynWinRtInterfacePlan.create('Tests.IPair', type, [{
        name: 'Pair', vtableIndex: 6, get signature() {
          required.unshift(rt.WinGuid.parse('00000000-0000-0000-c000-000000000046'));
          return signature;
        },
      }], required);
      assert.throws(() => rt.DynWinRtImplementation.create([dependent], () => []), /requires.*separate/i);

      const values = [v];
      const mapKeys = [keys[0]];
      Object.defineProperty(mapKeys, 0, { get() { values.unshift(target); return keys[0]; } });
      assert.throws(() => V.createMap(mapKeys, values, T.hstring(), T.object()), /same length/);

      const numbers = [1];
      const names = ['One'];
      Object.defineProperty(names, 0, { get() { numbers.push(2); return 'One'; } });
      assert.throws(() => T.enumType('Tests.Resized', names, numbers), /equally sized/);

      const overrides = [];
      const args = [v];
      Object.defineProperty(args, 0, { get() {
        overrides.push({ plan, overriddenSlots: [6] });
        return v;
      } });
      assert.throws(() => method.invokeComposed(target, args, 0, 0, 1, false, overrides, null),
        /requires a synchronous override callback/);

      for (const [sample, convert, validationError] of [
        [v, items => rt.DynWinRtArray.fromObjectValues(items, T.object())],
        ['text', items => rt.DynWinRtArray.fromStringValues(items)],
        [1, items => rt.DynWinRtArray.fromI32Values(items)],
        [v, items => V.createVector(items, T.object())],
        [v, items => V.createMap(keys, items, T.hstring(), T.object())],
        [keys[1], items => V.createMap(items, [v, v], T.hstring(), T.object())],
        [v, items => method.invoke(target, items)],
        [v, items => method.invokeAll(target, items)],
        [v, items => method.invokeScheduled(target, items)],
        [v, items => method.invokeComposed(target, items, -1, 0, 1), /outerIndex/],
        [{ plan, overriddenSlots: [6] }, items =>
          method.invokeComposed(target, [], -1, 0, 1, false, items), /outerIndex/],
        [v, items => handler.invokeDelegate(delegateIid, signature, items)],
        [v, items => caller.invoke(handler, items)],
      ]) {
        for (const fail of [false, true]) {
          let reads = 0;
          const items = [sample === keys[1] ? keys[0] : sample, sample];
          Object.defineProperty(items, 1, { get() {
            ++reads;
            rt.enterRoApartment(Number(mode)).dispose();
            assert.throws(() => apt.dispose(), /active native call/);
            if (fail) throw new Error('outer getter failed');
            return sample;
          }});
          if (fail || validationError) assert.throws(() => convert(items), fail ? /outer getter failed/ : validationError);
          else await convert(items);
          assert.equal(reads, 1);
          assert.equal(apt.disposed, false);
          assert.equal(owner.isClosed, false);
          assert.equal(v.isNull(), false);
        }
      }
      assert.throws(() => V.createVector([T.object()], T.object()));
      assert.throws(() => method.invoke(target, { length: 0 }));
      apt.dispose();
      assert.equal(owner.isClosed, true);
      return;
    }
    case 'com-async':
    case 'async': {
      const fixture = () => require('./owner-async.cjs')(rt, { kind: 'operationString' });
      const waiter = fixture();
      const terminal = waiter.operation.waitTerminal();
      assert.throws(() => apt.dispose(), /async delivery/);
      waiter.finish();
      assert.equal(await terminal, true);
      apt.dispose();

      const second = rt.enterRoApartment(Number(mode));
      const both = fixture();
      const result = both.operation.toPromise();
      const done = both.operation.waitTerminal();
      both.finish();
      assert.equal(await done, true);
      if (both.resultCalls === 0) assert.throws(() => second.dispose(), /async delivery/);
      assert.equal((await result).toString(), 'owner-result');
      assert.equal(both.resultCalls, 1);
      second.dispose();

      const last = rt.enterRoApartment(Number(mode));
      const single = fixture();
      const delivered = single.operation.toPromise().then(value => {
        assert.equal(value.toString(), 'owner-result');
        last.dispose();
      });
      assert.throws(() => last.dispose(), /async delivery/);
      single.finish();
      await delivered;
      assert.equal(last.disposed, true);

      const failed = rt.enterRoApartment(Number(mode));
      const failing = require('./owner-async.cjs')(rt, { kind: 'operationString', fail: true });
      const rejection = failing.operation.toPromise().catch(error => {
        assert.match(error.message, /0x80004005/i);
        failed.dispose();
      });
      failing.finish();
      await rejection;
      assert.equal(failed.disposed, true);
      return;
    }
    case 'scheduled': {
      const iid = rt.WinGuid.parse('96369f54-8eb6-48f0-abce-c1b211e627c3');
      const signature = new rt.DynWinRtMethodSig().addOut(T.hstring());
      const type = T.registerInterface('Windows.Foundation.IStringable', iid).addMethod('ToString', signature);
      const method = type.method(6);
      const plan = rt.DynWinRtInterfacePlan.create('Windows.Foundation.IStringable', type,
        [{ name: 'ToString', vtableIndex: 6, signature }]);
      const owner = rt.DynWinRtImplementation.create([plan], () => [V.hstring('scheduled')]);
      const identity = owner.toValue();
      const view = identity.cast(iid);
      const pending = method.invokeScheduled(view, []);
      owner.release();
      g.releaseProjected(identity, view);
      assert.throws(() => apt.dispose(), /invokeScheduled/);
      assert.equal(owner.isClosed, false);
      await pending;
      assert.equal(owner.isClosed, true);
      const u = uri();
      const target = u._obj.cast(iid);
      await method.invokeScheduled(target, []);
      g.releaseProjected(target, u);
      apt.dispose();
      return;
    }
    case 'getters': {
      const v = V.activationFactory('Windows.Foundation.Uri');
      for (const convert of [
        rhs => rt.sameWinrtObject(v, rhs),
        rhs => rt.toWinrtObject([v, rhs], rt.PropertyType.InspectableArray),
      ]) {
        for (const fail of [false, true]) {
          let blocked = false;
          const rhs = { get _obj() {
            rt.enterRoApartment(Number(mode)).dispose();
            assert.throws(() => apt.dispose(), /active native call/);
            blocked = true;
            if (fail) throw new Error('getter failure');
            return v;
          }};
          if (fail) assert.throws(() => convert(rhs), /getter failure/);
          else {
            const result = convert(rhs);
            if (typeof result === 'boolean') assert.equal(result, true);
            else result.release();
          }
          assert.equal(blocked, true);
          assert.equal(apt.disposed, false);
          assert.equal(v.isNull(), false);
        }
      }
      apt.dispose();
      return;
    }
    case 'com-values':
    case 'values':
      retained.push(uri()._obj, g.PropertyValue.createString('ok'), new g.StringMap()._obj);
      break;
    case 'events': {
      const m = new g.StringMap();
      for (const method of ['onMapChanged', 'onceMapChanged']) {
        const off = m[method]((sender, args) => { retained.push(sender._obj ?? sender, args._obj ?? args); });
        const fire = () => m.set('k', 'v');
        if (method === 'onMapChanged') fire();
        else g.withProjectedLifetimeScope(fire);
        off();
      }
      g.releaseProjected(m);
      assert.equal(retained.length, 4);
      break;
    }
    case 'unbox': {
      const u = uri();
      const box = g.PropertyValue.createInspectableArray([u]);
      retained.push(rt.unboxObject(box)[0], box.unbox()[0]);
      g.releaseProjected(box, u);
      break;
    }
    case 'containers': {
      const u = uri();
      const array = rt.DynWinRtArray.fromObjectValues([u._obj], T.object());
      const struct = rt.DynWinRtStruct.create(T.structType('Tests.Holder', [T.object()]));
      struct.setObject(0, u._obj);
      const delegate = rt.DynWinRtDelegate.create(rt.WinGuid.parse('a4ed5c81-76c9-40bd-8be6-b1d90fb20ae7'), [], () => {});
      const iid = rt.WinGuid.parse('96369f54-8eb6-48f0-abce-c1b211e627c3');
      const factory = rt.DynWinRtElementFactory.create(iid, args => args, () => {});
      const plan = rt.DynWinRtInterfacePlan.create('Windows.Foundation.IStringable', T.interface(iid),
        [{ name: 'ToString', vtableIndex: 6, signature: new rt.DynWinRtMethodSig().addOut(T.hstring()) }]);
      const owner = rt.DynWinRtImplementation.create([plan], () => [V.hstring('ok')]);
      g.releaseProjected(u);
      globalThis.containers = [array, struct, delegate, owner];
      checks.push(() => {
        assert.equal(array.len(), 0);
        assert.throws(() => array.toValue(), /released/i);
        assert.equal(struct.isReleased(), true);
        assert.throws(() => delegate.toValue(), /released/i);
        assert.throws(() => factory.toValue(), /released/i);
        assert.equal(owner.isClosed, true);
      });
      break;
    }
    case 'com-guards':
    case 'guards': {
      const outer = uri();
      const inner = rt.enterRoApartment(Number(mode));
      const other = uri();
      inner.dispose();
      assert.equal(outer.host, other.host);
      const buf = V.fromBuffer(Buffer.from([42]));
      rt.withByteView(buf, bytes => {
        assert.throws(() => apt.dispose(), /byte view/i);
        assert.equal(bytes[0], 42);
        assert.equal(outer.host, 'example.com');
      });
      assert.equal(buf.toBuffer()[0], 42);
      const m = new g.StringMap();
      let failure;
      const off = m.onMapChanged(() => {
        try { apt.dispose(); } catch (e) { failure = e; }
      });
      m.set('k', 'v');
      off();
      assert.match(failure?.message, /synchronous native callback/i);
      if (comOuter) {
        const { DynCom, DynComMethodSig } = require('@microsoft/dynwinrt/com/abi');
        const iid = rt.WinGuid.parse('b44465ae-e55a-46ee-9c75-49a55fe72664');
        const iface = DynCom.registerIUnknownInterface('Tests.ISink', iid)
          .addMethodAt(3, 'Invoke', new DynComMethodSig());
        let sinkFailure;
        const sink = DynCom.createIUnknownSink(iface, () => {
          try { apt.dispose(); } catch (e) { sinkFailure = e; }
          return 0;
        });
        iface.method(3).invoke(sink, []);
        sink.release();
        assert.match(sinkFailure?.message, /synchronous native callback/i);
        assert.equal(outer.host, 'example.com');
      }
      assert.equal(apt.disposed, false);
      retained.push(outer._obj, other._obj, buf, m._obj);
      break;
    }
    case 'com-mixed':
    case 'mixed': {
      const { DynCom } = require('@microsoft/dynwinrt/com/abi');
      const before = uri();
      const inner = comOuter ? rt.enterRoApartment(Number(mode)) : com.enterComApartment(Number(mode));
      const allocator = DynCom.coGetMalloc();
      const unknown = rt.WinGuid.parse('00000000-0000-0000-c000-000000000046');
      const alias = allocator.cast(unknown);
      const scalar = DynCom.i32(42);
      const during = uri();
      inner.dispose();
      inner.dispose();
      assert.equal(apt.disposed, false);
      assert.equal(before.host, 'example.com');
      assert.equal(during.host, 'example.com');
      assert.equal(g.Uri.escapeComponent('a b'), 'a%20b');
      alias.cast(unknown).release();
      retained.push(allocator, alias);
      checks.push(() => {
        assert.equal(scalar.toNumber(), 42);
        scalar.release();
      });
      retained.push(before._obj, during._obj, uri()._obj);
      break;
    }
    case 'gc': {
      const { DynCom } = require('@microsoft/dynwinrt/com/abi');
      const weakCom = new WeakRef(DynCom.coGetMalloc());
      const weak = new WeakRef(uri()._obj);
      for (let i = 0; i < 10; ++i) {
        for (let j = 0; j < 512; ++j) uri();
        await turn();
        global.gc();
      }
      assert.equal(weak.deref(), undefined);
      assert.equal(weakCom.deref(), undefined);
      break;
    }
    default: assert.fail(scenario);
  }
  apt.dispose();
  await turn();
  global.gc?.();
  for (const value of retained) {
    assert.equal(value.isNull(), true);
    assert.throws(() => rt.sameWinrtObject(value, null), /released/i);
  }
  for (const check of checks) check();
  if (scenario === 'guards') {
    rt.roInitialize(Number(mode));
    const fresh = uri();
    assert.throws(() => com.coUninitialize(), /matching successful initialize_apartment/);
    assert.equal(fresh.host, 'example.com');
    rt.roUninitialize();
    assert.equal(fresh._obj.isNull(), true);
  }
}
// A stranded Promise by itself does not keep Node alive.
process.exitCode = 1;
main().then(() => { process.exitCode = 0; }, error => { console.error(error); });
