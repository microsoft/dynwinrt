// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

'use strict';
const assert = require('node:assert/strict');
const { isMainThread, Worker } = require('node:worker_threads');
const [, , directory, mode, scenario] = process.argv;
if (scenario === 'nested' && isMainThread) {
  const worker = new Worker(__filename, { argv: process.argv.slice(2) });
  worker.on('exit', code => assert.equal(code, 0));
  return;
}
const rt = require('@microsoft/dynwinrt');

function released(value) {
  assert.ok(value.isNull(), `${scenario}: still live`);
  assert.throws(() => rt.sameWinrtObject(value, null), /released/i);
}

const cases = {
  async nested(g) {
    const box = g.PropertyValue.createString('source');
    const cell = { peer: box, count: 7, label: 'ok' };
    const owner = g.IOutputs.implement(new Proxy({
      readCell: () => cell,
      readMixed: () => ({ first: box, result: cell }),
      readCells: () => [cell, cell],
      readOptionalCell: () => cell,
      readBatch: () => ({ items: [cell], result: cell }),
    }, {
      getOwnPropertyDescriptor(target, key) {
        return Object.getOwnPropertyDescriptor(target, key) ?? { configurable: true, value: assert.fail };
      },
    }));
    try {
      const handles = [];
      g.withProjectedLifetimeScope(() => {
        const api = owner.value;
        const [raw, mixed] = api.readMixed();
        const [items, result] = api.readBatch();
        handles.push(raw, mixed.peer, api.readCell().peer, api.readOptionalCell().peer,
          ...api.readCells().map(c => c.peer), items[0].peer, result.peer);
        for (const handle of handles) assert.equal(handle.unbox(), 'source');
      });
      handles.forEach(released);
      assert.equal(box.unbox(), 'source');
    } finally { owner.dispose(); g.releaseProjected(box); }

    const uri = g.Uri.createUri('https://example.com/');
    const array = g.PropertyValue.createInspectableArray([uri]);
    const nested = g.PropertyValue.createInspectableArray([array]);
    const property = g.IPropertyValue.from(nested);
    const map = new g.PropertySet();
    const view = rt.objectValueView(map);
    const tagged = rt.objectValueView(map, { preserveType: true });
    try {
      map.set('array', nested);
      map.set('scalar', 'ok');
      map.set('uri', uri);
      if (directory.endsWith('-embedded')) {
        const other = await import(`./${directory.replace('-embedded', '-packaged')}/lifetime.js`);
        let outside;
        other.withProjectedLifetimeScope(() => { outside = view.get('array')[0][0]; });
        assert.ok(rt.sameWinrtObject(outside, uri));
        g.releaseProjected(outside);
      }
      const children = [];
      g.withProjectedLifetimeScope(() => {
        children.push(property.unbox()[0][0], property.unbox({ preserveType: true }).value[0].value[0],
          view.get('array')[0][0], tagged.lookup('array').value[0].value[0]);
        for (const child of children) assert.ok(rt.sameWinrtObject(child, uri));
        const pass = view.get('uri');
        assert.ok(rt.sameWinrtObject(pass, uri));
        children.push(pass._obj ?? pass);
      });
      children.forEach(released);
      assert.ok(!property._obj.isNull());
      assert.ok(!uri._obj.isNull());
      let deep = nested;
      for (let i = 0; i < 65; i++) {
        const next = g.PropertyValue.createInspectableArray([deep]);
        if (deep !== nested) g.releaseProjected(deep);
        deep = next;
      }
      map.set('deep', deep);
      g.releaseProjected(deep);
      const drained = [];
      g.withProjectedLifetimeScope(scope => {
        for (let i = 0; i < 100; i++) assert.equal(view.get('scalar'), 'ok');
        assert.throws(() => view.get('deep'), /nest more than 64 levels/);
        const untrack = scope._untrack;
        scope._untrack = value => { drained.push(value); untrack(value); };
      });
      assert.equal(drained.length, 0);
    } finally { g.releaseProjected(map, property, nested, array, uri); }
  },
  async object(g) {
    const { castProjectedValueOwned } = await import(`./${directory}/lifetime.js`);
    for (const valid of [true, false]) {
      const iid = rt.WinGuid.parse(valid
        ? '4bd682dd-7554-40e9-9a9b-82654ede7e62' // IPropertyValue
        : '30d5a829-7fa4-4026-83bb-d75bae4ea99e'); // IClosable
      const drained = [];
      let replacement;
      g.withProjectedLifetimeScope(scope => {
        const source = g.PropertyValue.createString('cast');
        const cast = () => castProjectedValueOwned(source, iid, 'IPropertyValue');
        if (valid) replacement = cast();
        else assert.throws(cast);
        released(source);
        // Scope has no public trackedCount. Observe exactly which entries remain for disposal.
        const untrack = scope._untrack;
        scope._untrack = value => { drained.push(value); untrack(value); };
      });
      assert.equal(drained.length, valid ? 1 : 0);
      if (valid) assert.equal(drained[0], replacement);
    }
    const borrowed = g.PropertyValue.createString('borrowed');
    const registry = directory.includes('raw') ? null : await import(`./${directory}/_runtime_classes.js`);
    let box, item, element;
    g.withProjectedLifetimeScope(() => {
      if (registry) assert.equal(registry.projectBorrowedObject(borrowed), borrowed);
      box = g.PropertyValue.createString('ok');
      const map = new g.PropertySet();
      map.set('k', 'ok');
      item = map.get('k');
      const array = g.PropertyValue.createInspectableArray([box]);
      [element] = g.IPropertyValue.from(array).getInspectableArray();
      for (const value of [box, item, element]) {
        assert.equal(value.unbox(), 'ok');
        assert.equal(value.unbox(), 'ok');
      }
    });
    assert.equal(borrowed.unbox(), 'borrowed');
    g.releaseProjected(borrowed);
    released(box);
    released(item);
    released(element);
  },
  close(g) {
    const writer = new g.DataWriter();
    writer.writeByte(1);
    // Exercise using on Node versions that support the syntax.
    if (Number(process.versions.node.split('.')[0]) >= 24) {
      Function('writer', 'using resource = writer;')(writer);
    } else {
      writer[Symbol.dispose]();
    }
    released(writer._obj);
    writer[Symbol.dispose]();
    const reader = g.DataReader.fromBuffer(Uint8Array.of(1));
    reader.close();
    assert.ok(!reader._obj.isNull());
    g.releaseProjected(reader);
    reader[Symbol.dispose]();
    g.withProjectedLifetimeScope(() => {
      const scoped = g.DataReader.fromBuffer(Uint8Array.of(1));
      scoped[Symbol.dispose]();
      released(scoped._obj);
    });
    const failure = new Error('close failed');
    const broken = new g.DataWriter();
    broken.close = () => { throw failure; };
    assert.throws(() => broken[Symbol.dispose](), error => error === failure);
    released(broken._obj);
    const buffer = new g.MemoryBuffer(4);
    const ref = buffer.createReference();
    ref.withByteView(view => {
      for (const resource of [ref, buffer]) {
        assert.throws(() => resource[Symbol.dispose](), /active|in use|memory buffer/i);
        assert.ok(!resource._obj.isNull());
      }
      view[0] = 42;
      assert.equal(view[0], 42);
    });
    for (const resource of [ref, buffer]) {
      resource[Symbol.dispose]();
      released(resource._obj);
    }
  },
  iterator(g) {
    const vector = g.IVector_String.create(['A', 'B']);
    const source = g.IIterable_String.from(vector);
    const acquire = source.first.bind(source);
    let native;
    source.first = () => (native = acquire());
    const early = source[Symbol.iterator]();
    assert.deepEqual(early.return(42), { value: 42, done: true });
    released(native._obj);
    const aborted = source[Symbol.iterator]();
    assert.throws(() => aborted.throw(Error('abort')), /abort/);
    released(native._obj);
    const broken = source[Symbol.iterator]();
    native.next = () => { throw Error('read failed'); };
    assert.throws(() => broken.next(), /read failed/);
    released(native._obj);
    assert.ok(broken.next().done);
    const iter = source[Symbol.iterator]();
    vector.setAt(0, 'C');
    g.releaseProjected(source, vector);
    g.withProjectedLifetimeScope(() => assert.equal(iter.next().value, 'A'));
    assert.equal(iter.next().value, 'B');
    assert.ok(iter.next().done);
    released(native._obj);
    const calendar = new g.Calendar();
    const languages = calendar.languages;
    const iterable = g.IIterable_String.from(languages);
    const first = iterable.first.bind(iterable);
    let it;
    iterable.first = () => (it = first());
    try {
      assert.ok([...iterable].length);
      released(it._obj);
      g.withProjectedLifetimeScope(() => {
        for (const language of iterable) { assert.ok(language); break; }
        released(it._obj);
      });
      const manual = iterable.first();
      assert.ok([...manual].length);
      assert.ok(!manual._obj.isNull());
      g.releaseProjected(manual);
    } finally {
      g.releaseProjected(iterable, languages, calendar);
    }
  },
  event(g) {
    // TypedEventHandler wraps the same native sender and projects a null Object.
    const buffer = new g.MemoryBuffer(4);
    const ref = buffer.createReference();
    let closedSender;
    g.withProjectedLifetimeScope(() => {
      const off = ref.onClosed((sender, args) => {
        assert.equal(args, null);
        closedSender = sender._obj;
      });
      try { ref.close(); } finally { off(); }
    });
    released(closedSender);
    g.releaseProjected(ref);
    buffer[Symbol.dispose]();
    for (const MapType of [g.StringMap, g.PropertySet, g.ValueSet]) {
      const map = new MapType();
      function fire(method, manual = false) {
        let captured;
        const off = map[method]((sender, args) => {
          captured = [sender, args];
          if (manual) g.releaseProjected(sender, args);
        });
        try { map.set('k', 'v'); } finally { off(); }
        assert.ok(captured);
        return captured.map(value => value._obj ?? value);
      }
      try {
        const retained = fire('onMapChanged');
        for (const arg of retained) assert.ok(!arg.isNull());
        g.releaseProjected(...retained);
        for (const method of ['onMapChanged', 'onceMapChanged']) {
          let args;
          g.withProjectedLifetimeScope(() => {
            args = fire(method);
            for (const arg of args) assert.ok(!arg.isNull());
            fire(method, true).forEach(released);
          });
          args.forEach(released);
        }
      } finally { g.releaseProjected(map); }
    }
  },
};

async function main() {
  const path = `./${directory}/index.js`;
  const g = directory.startsWith('esm') ? await import(path) : require(path);
  const apt = rt.enterRoApartment(Number(mode));
  try { await cases[scenario](g); } finally { apt.dispose(); }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
