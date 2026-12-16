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

async function main() {
  const path = `./${directory}/index.js`;
  const g = directory.startsWith('esm') ? await import(path) : require(path);
  const apt = rt.enterRoApartment(Number(mode));
  const uri = () => new g.Uri('https://example.com/');
  const checks = [];
  switch (scenario) {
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
      assert.equal(apt.disposed, false);
      retained.push(outer._obj, other._obj, buf, m._obj);
      break;
    }
    case 'mixed': {
      const { enterComApartment } = require('@microsoft/dynwinrt/com');
      const { DynCom } = require('@microsoft/dynwinrt/com/abi');
      const com = enterComApartment(Number(mode));
      const allocator = DynCom.coGetMalloc();
      const unknown = rt.WinGuid.parse('00000000-0000-0000-c000-000000000046');
      const alias = allocator.cast(unknown);
      const scalar = DynCom.i32(42);
      retained.push(uri()._obj);
      checks.push(() => {
        assert.equal(com.disposed, false);
        assert.equal(scalar.toNumber(), 42);
        alias.cast(unknown).release();
        allocator.release();
        alias.release();
        scalar.release();
        com.dispose();
      });
      break;
    }
    case 'gc': {
      const weak = new WeakRef(uri()._obj);
      for (let i = 0; i < 10; ++i) {
        for (let j = 0; j < 512; ++j) uri();
        await turn();
        global.gc();
      }
      assert.equal(weak.deref(), undefined);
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
    assert.equal(fresh.host, 'example.com');
    rt.roUninitialize();
    assert.equal(fresh._obj.isNull(), true);
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
