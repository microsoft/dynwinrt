// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { after, before, test } from 'node:test'
import { mkdtempSync, mkdirSync, rmSync, statSync, symlinkSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { basename, dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { runCodegen } from '../scripts/run-codegen.mjs'
import { checkNullableCollectionInputs } from './fixtures/nullable-collection-inputs.mjs'
import { checkCollectionContracts } from './fixtures/collection-contracts.mjs'

const require = createRequire(import.meta.url)
const packageRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const runtimeRoot = resolve(process.env.DYNWINRT_JS_PACKAGE ?? packageRoot)
const winmd =
  process.env.DYNWINRT_WINDOWS_WINMD ??
  String.raw`C:\Program Files (x86)\Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd`
const nullableFixture = resolve(
  packageRoot,
  '..',
  '..',
  'tools',
  'dynwinrt-codegen',
  'tests',
  'fixtures',
  'nullable_collection_inputs.winmd',
)
let output
let generated

before(() => {
  assert.ok(statSync(winmd).isFile(), 'Windows SDK metadata is required')
  assert.ok(statSync(nullableFixture).isFile(), 'Nullable collection metadata fixture is required')
  require(runtimeRoot).roInitialize(1)
  output = mkdtempSync(join(tmpdir(), 'dynwinrt-collection-factories-'))
  const generation = runCodegen(
    [
      'generate',
      '--winmd',
      `${winmd};${nullableFixture}`,
      '--class-name',
      'Windows.Storage.StorageFile,Windows.UI.Notifications.NotificationData,Windows.ApplicationModel.Contacts.ContactPicker,Windows.UI.Xaml.Data.ICollectionView,Windows.Foundation.Collections.PropertySet,Windows.ApplicationModel.Appointments.Appointment,Tests.IProbe',
      '--output',
      output,
    ],
    { cwd: resolve(packageRoot, '..', '..'), encoding: 'utf8', windowsHide: true, timeout: 120_000 },
  )
  assert.equal(generation.status, 0, `${generation.error ?? ''}\n${generation.stderr}`)
  const scope = join(output, 'node_modules', '@microsoft')
  mkdirSync(scope, { recursive: true })
  symlinkSync(runtimeRoot, join(scope, 'dynwinrt'), 'junction')
  generated = require(output)
})

after(() => {
  if (output) {
    rmSync(output, { recursive: true, force: true })
    for (const suffix of ['dynwinrt-generation.lock', 'dynwinrt-lock']) {
      rmSync(join(dirname(output), `.${basename(output)}.${suffix}`), { force: true })
    }
  }
})

function own(t) {
  const values = new Set()
  const release = (value) => {
    if ('_obj' in value) generated.releaseProjected(value)
    else value.release()
    values.delete(value)
  }
  t.after(() => {
    for (const value of [...values].reverse()) release(value)
  })
  const keep = (value) => {
    if (value !== null) values.add(value)
    return value
  }
  keep.release = release
  return keep
}

function collection(prefix) {
  const names = Object.keys(generated).filter((name) => name.startsWith(prefix))
  assert.equal(names.length, 1, `Expected one metadata projection for ${prefix}: ${names}`)
  assert.equal(typeof generated[names[0]].create, 'function')
  return generated[names[0]]
}

test('expired Uri cannot overwrite a PropertySet entry with null', (t) => {
  const keep = own(t)
  const runtime = require(runtimeRoot)
  const map = keep(new generated.PropertySet())
  const values = runtime.objectValueView(map)
  map.set('k', 'keep')
  const scope = generated.createProjectedLifetimeScope()
  const uri = scope.run(() => new generated.Uri('https://example.com/'))
  scope.dispose()
  assert.throws(() => map.set('k', uri), /released/)
  assert.equal(values.get('k'), 'keep')
  map.set('k', null)
  assert.equal(values.get('k'), null)
})

test('released TimeSpan reference cannot clear an Appointment reminder', (t) => {
  const keep = own(t)
  const runtime = require(runtimeRoot)
  const appointment = keep(new generated.Appointment())
  const names = Object.keys(generated).filter((name) => name.startsWith('IReference_WindowsFoundationTimeSpan_'))
  assert.equal(names.length, 1)
  const span = keep(runtime.toWinrtObject({ duration: 600000000n }, runtime.PropertyType.TimeSpan))
  const ref = generated[names[0]].from(span)
  appointment.reminder = ref
  const before = appointment.reminder
  assert.notEqual(before, null)
  generated.releaseProjected(ref)
  for (const input of [ref, ref._obj]) {
    assert.throws(() => {
      appointment.reminder = input
    }, /released/)
    assert.deepEqual(appointment.reminder, before)
  }
  appointment.reminder = null
  assert.equal(appointment.reminder, null)
})

test('released UInt32 reference cannot read or delete a real null map key', (t) => {
  const keep = own(t)
  const runtime = require(runtimeRoot)
  const MapType = collection('IMap_WindowsFoundationIReference_UInt32_UInt32_')
  const map = keep(MapType.create([null, 7], [99, 77]))
  const boxed = keep(runtime.toWinrtObject(7, runtime.PropertyType.UInt32))
  const ref = generated.IReference_UInt32.from(boxed)
  assert.equal(map.get(ref), 77)
  generated.releaseProjected(ref)
  generated.releaseProjected(ref)
  assert.throws(() => map.get(ref), /released/)
  assert.throws(() => map.delete(ref), /released/)
  assert.equal(map.get(null), 99)
  assert.equal(map.get(keep(runtime.DynWinRtValue.nullValue())), 99)
  assert.equal(map.get(7), 77)
})

test('generated string vector factory accepts nonempty Unicode strings', (t) => {
  const keep = own(t)
  const items = ['alpha', '\u03bb', '\ud83d\ude00', '', 'embedded\0nul']
  const vector = keep(generated.IVector_String.create(items))
  assert.deepEqual(vector.toArray(), items)
  assert.equal(vector.indexOf('\u03bb'), 1)
  const view = keep(vector.getView())
  keep.release(vector)
  assert.deepEqual(view.toArray(), items)
})

test('generated nullable collection inputs reach the native slots without optional arguments', (t) => {
  t.diagnostic(JSON.stringify(checkNullableCollectionInputs(generated, require(runtimeRoot))))
})

test('generated collection input and output contracts agree with native roundtrips', (t) => {
  t.diagnostic(JSON.stringify(checkCollectionContracts(generated, require(runtimeRoot))))
})

test('generated SDK flags preserve unsigned values through native calls and callbacks', () => {
  const unused = () => {
    throw new Error('Unused complete SDK interface slot')
  }
  let attributes = -1
  const received = []
  const owner = generated.IStorageItem.implement({
    renameAsyncOverloadDefaultOptions: unused,
    renameAsync: unused,
    deleteAsyncOverloadDefaultOptions: unused,
    deleteAsync: unused,
    getBasicPropertiesAsync: unused,
    getName: unused,
    getPath: unused,
    getAttributes: () => attributes,
    getDateCreated: unused,
    isOfType: (value) => {
      received.push(value)
      return true
    },
  })
  try {
    assert.equal(owner.value.attributes, 0xffffffff)
    for (const [input, expected] of [
      [-0x80000000, 0x80000000],
      [-1, 0xffffffff],
      [0x80000000, 0x80000000],
      [0xffffffff, 0xffffffff],
    ]) {
      assert.equal(owner.value.isOfType(input), true)
      assert.equal(received.at(-1), expected)
    }
    const before = received.length
    for (const invalid of [-0x80000001, 0x100000000, 1.5, NaN, Infinity]) {
      assert.throws(() => owner.value.isOfType(invalid))
    }
    assert.equal(received.length, before)
    attributes = -0x80000001
    assert.throws(() => owner.value.attributes)
  } finally {
    owner.dispose()
  }
})

test('generated string map factory converts both keys and values', (t) => {
  const keep = own(t)
  const keys = ['first', '\u03bb', '\ud83d\ude00']
  const values = ['alpha', '\ud83d\ude00', '\u03bb']
  const map = keep(generated.IMap_String_String.create(keys, values))
  assert.equal(map.size, keys.length)
  keys.forEach((key, index) => assert.equal(map.lookup(key), values[index]))
  assert.throws(() => generated.IMap_String_String.create(['mismatch'], []), /same length/)
})

test('generated map factory keeps the last duplicate value and first key order', (t) => {
  const keep = own(t)
  const duplicate = keep(generated.IMap_String_String.create(['same', 'same'], ['first', 'second']))
  assert.equal(duplicate.size, 1)
  assert.equal(duplicate.lookup('same'), 'second')
  duplicate.remove('same')
  assert.equal(duplicate.size, 0)
  assert.equal(duplicate.hasKey('same'), false)

  const map = keep(generated.IMap_String_String.create(['A', 'B', 'A'], ['first', 'middle', 'last']))
  const control = keep(generated.IMap_String_String.create([], []))
  assert.equal(control.insert('A', 'first'), false)
  assert.equal(control.insert('B', 'middle'), false)
  assert.equal(control.insert('A', 'last'), true)
  const view = keep(map.getView())
  const iterableNames = Object.keys(generated).filter((name) =>
    name.startsWith('IIterable_WindowsFoundationCollectionsIKeyValuePair_String_String_'),
  )
  assert.equal(iterableNames.length, 1)
  assert.equal(map.size, 2)
  for (const source of [map, control, view]) {
    assert.equal(source.lookup('A'), 'last')
    assert.equal(source.lookup('B'), 'middle')
    const iterable = keep(new generated[iterableNames[0]](source._obj))
    const iterator = keep(iterable.first())
    const entries = []
    while (iterator.hasCurrent) {
      const pair = keep(iterator.current)
      entries.push([pair.key, pair.value])
      iterator.moveNext()
    }
    assert.deepEqual(entries, [
      ['A', 'last'],
      ['B', 'middle'],
    ])
  }
  map.clear()
  assert.equal(view.size, 2)
  assert.equal(view.lookup('A'), 'last')
})

test('typed empty factories still support append and insert', (t) => {
  const keep = own(t)
  const vector = keep(generated.IVector_String.create([]))
  const map = keep(generated.IMap_String_String.create([], []))
  assert.equal(vector.size, 0)
  assert.equal(map.size, 0)
  vector.append('alpha')
  vector.append('\u03bb')
  map.insert('first', 'alpha')
  map.insert('second', '\u03bb')
  assert.deepEqual(vector.toArray(), ['alpha', '\u03bb'])
  assert.equal(map.lookup('first'), 'alpha')
  assert.equal(map.lookup('second'), '\u03bb')
})

test('generated enum vector factory uses the declared scalar projection', (t) => {
  const keep = own(t)
  const Vector = collection('IVector_WindowsApplicationModelContactsContactFieldType_')
  const items = [generated.ContactFieldType.Email, generated.ContactFieldType.PhoneNumber]
  const vector = keep(Vector.create(items))
  assert.deepEqual(vector.toArray(), items)
})

test('mixed map and observable vector factories preserve wrappers and null references', (t) => {
  const keep = own(t)
  const uri = keep(generated.Uri.createUri('https://example.invalid/collection'))
  const map = keep(generated.IMap_String_Object.create(['uri', 'null'], [uri, null]))
  const vector = keep(generated.IObservableVector_Object.create([uri, null]))
  const fromMap = keep(map.lookup('uri'))
  const fromVector = keep(vector.getAt(0))
  assert.equal(keep(generated.projectAs(fromMap, generated.Uri)).host, 'example.invalid')
  assert.equal(keep(generated.projectAs(fromVector, generated.Uri)).host, 'example.invalid')
  assert.equal(map.lookup('null'), null)
  assert.equal(vector.getAt(1), null)
  assert.equal(vector.size, 2)
})

test('runtime-class vector factories retain projected and managed inputs', (t) => {
  const keep = own(t)
  const Vector = collection('IVector_WindowsApplicationModelContactsContactDate_')
  const date = keep(generated.ContactDate.create())
  date.month = 3
  const vector = keep(Vector.create([date, date._obj]))
  keep.release(date)
  assert.equal(keep(vector.getAt(0)).month, 3)
  assert.equal(keep(vector.getAt(1)).month, 3)
})

test('runtime-class vector factory preserves a managed null carrier', (t) => {
  const keep = own(t)
  const Vector = collection('IVector_WindowsApplicationModelContactsContactDate_')
  const value = keep(require(runtimeRoot).DynWinRtValue.nullValue())
  const vector = keep(Vector.create([value]))
  assert.equal(vector.size, 1)
  assert.equal(vector.getAt(0), null)
  assert.equal(value.isNull(), true)
})

test('runtime-class conversion preserves nulls and still rejects invalid non-null inputs', (t) => {
  const keep = own(t)
  const Vector = collection('IVector_WindowsApplicationModelContactsContactDate_')
  const { DynWinRtValue } = require(runtimeRoot)
  const nil = keep(DynWinRtValue.nullValue())
  const uri = keep(generated.Uri.createUri('https://example.invalid/wrong-interface'))
  const scalar = keep(DynWinRtValue.i32(7))
  for (const invalid of [uri, uri._obj, scalar, {}, { isNull: () => true }]) {
    assert.throws(() => Vector.create([invalid]), /QueryInterface|cast/)
  }
  let reads = 0
  const wrappedNull = {
    get _obj() {
      reads++
      return nil
    },
  }
  const date = keep(generated.ContactDate.create())
  date.month = 4
  const vector = keep(Vector.create([nil, wrappedNull, null, undefined, date, date._obj]))
  assert.equal(reads, 1)
  keep.release(date)
  assert.equal(vector.size, 6)
  for (let index = 0; index < 4; index++) assert.equal(vector.getAt(index), null)
  assert.equal(keep(vector.getAt(4)).month, 4)
  assert.equal(keep(vector.getAt(5)).month, 4)
  vector.append(nil)
  assert.equal(vector.size, 7)
  assert.equal(vector.getAt(6), null)
  assert.throws(() => vector.append(uri), /QueryInterface/)
  vector.append(nil)
  assert.equal(vector.size, 8)
  assert.equal(vector.getAt(7), null)
  const retained = keep(vector.getAt(4))
  vector.replaceAll([nil, retained])
  assert.equal(vector.size, 2)
  assert.equal(vector.getAt(0), null)
  assert.equal(keep(vector.getAt(1)).month, 4)
})

test('collection-valued map inputs preserve plain and managed nulls without weakening QI', (t) => {
  const keep = own(t)
  const Map = collection('IMap_String_WindowsFoundationCollectionsIVectorView_WindowsDataTextTextSegment_')
  const nil = keep(require(runtimeRoot).DynWinRtValue.nullValue())
  const uri = keep(generated.Uri.createUri('https://example.invalid/wrong-collection'))
  for (const invalid of [uri, uri._obj, {}, { _obj: null }, { isNull: () => true }, undefined]) {
    assert.throws(() => Map.create(['invalid'], [invalid]), /QueryInterface|cast/)
    assert.throws(() => Map.create(['duplicate', 'duplicate'], [nil, invalid]), /QueryInterface|cast/)
  }
  let reads = 0
  const wrappedNull = {
    get _obj() {
      reads++
      return nil
    },
  }
  const map = keep(Map.create(['managed', 'wrapped', 'plain'], [nil, wrappedNull, null]))
  assert.equal(reads, 1)
  assert.equal(map.size, 3)
  assert.equal(map.lookup('managed'), null)
  assert.equal(map.lookup('wrapped'), null)
  assert.equal(map.lookup('plain'), null)
  assert.throws(() => map.insert('wrong', uri), /QueryInterface/)
  assert.throws(() => map.insert('undefined', undefined), /cast/)
  assert.equal(map.hasKey('wrong'), false)
  assert.equal(map.hasKey('undefined'), false)
  map.insert('later', nil)
  assert.equal(map.size, 4)
  assert.equal(map.lookup('later'), null)
  map.insert('native-null', null)
  map.set('alias-null', null)
  assert.equal(map.size, 6)
  assert.equal(map.lookup('native-null'), null)
  assert.equal(map.lookup('alias-null'), null)
  map.insert('empty', [])
  const empty = keep(map.lookup('empty'))
  assert.notEqual(empty, null)
  assert.equal(empty.size, 0)
})

test('nested collection arguments pack structs across all architectures', (t) => {
  const keep = own(t)
  const Map = collection('IMap_String_WindowsFoundationCollectionsIVectorView_WindowsDataTextTextSegment_')
  const segments = [
    { startPosition: 1, length: 2 },
    { startPosition: 5, length: 3 },
  ]
  const map = keep(Map.create(['ranges'], [segments]))
  const view = keep(map.lookup('ranges'))
  assert.deepEqual(view.toArray(), segments)
  const copied = keep(Map.create(['ranges'], [view]))
  assert.deepEqual(keep(copied.lookup('ranges')).toArray(), segments)
})

test('generated factories support owned non-POD structs with HSTRING content equality', (t) => {
  const keep = own(t)
  const Vector = collection('IVector_WindowsStorageSearchSortEntry_')
  const empty = keep(Vector.create([]))
  assert.equal(empty.size, 0)
  const first = { propertyName: 'System.ItemNameDisplay', ascendingOrder: true }
  const second = { propertyName: 'System.Size', ascendingOrder: false }
  const vector = keep(Vector.create([first]))
  const snapshot = keep(vector.getView())
  assert.equal(vector.size, 1)
  assert.deepEqual(vector.getAt(0), first)
  assert.equal(vector.indexOf({ propertyName: 'System.ItemNameDisplay', ascendingOrder: true }), 0)
  assert.equal(vector.indexOf({ propertyName: 'System.ItemNameDisplay', ascendingOrder: false }), -1)
  vector.append(second)
  assert.deepEqual(vector.toArray(), [first, second])
  assert.deepEqual(snapshot.toArray(), [first])
  vector.setAt(0, second)
  assert.deepEqual(vector.getAt(0), second)
  vector.clear()
  assert.equal(vector.size, 0)
  assert.deepEqual(snapshot.toArray(), [first])
})

test('generated IVector_String preserves lone UTF-16 surrogates across getAt, getMany, and replaceAll', (t) => {
  const keep = own(t)
  const high = '🚀'.slice(0, 1)
  const low = '\udc00'
  const items = [high, low, `a\0${high}b${low}`, '', '🚀']
  const vector = keep(generated.IVector_String.create(items))
  for (let i = 0; i < items.length; i++) {
    assert.equal(vector.getAt(i), items[i])
  }
  assert.deepEqual(vector.getMany(0, items.length), items)
  assert.deepEqual(vector.toArray(), items)

  const replacement = [low, high, `${low}\0${high}`]
  vector.replaceAll(replacement)
  assert.equal(vector.size, replacement.length)
  assert.deepEqual(vector.getMany(0, replacement.length), replacement)
  assert.deepEqual(vector.toArray(), replacement)
})

test('generated collection .at() matches ECMA-262 Array.prototype.at() semantics', (t) => {
  const keep = own(t)
  const items = ['alpha', 'beta', 'gamma']
  const vector = keep(generated.IVector_String.create(items))
  const view = keep(vector.getView())
  for (const col of [vector, view]) {
    assert.equal(col.at(0), 'alpha')
    assert.equal(col.at(-1), 'gamma')
    assert.equal(col.at(1.9), 'beta')
    assert.equal(col.at(-0.5), 'alpha')
    assert.equal(col.at(-1.9), 'gamma')
    assert.equal(col.at(Number.NaN), 'alpha')
    assert.equal(col.at(undefined), 'alpha')
    assert.equal(col.at(Number.POSITIVE_INFINITY), undefined)
    assert.equal(col.at(Number.NEGATIVE_INFINITY), undefined)
    assert.equal(col.at(99), undefined)
    assert.equal(col.at(-99), undefined)
    assert.throws(() => col.at(0n), TypeError)
  }

  const empty = keep(generated.IVector_String.create([]))
  const emptyView = keep(empty.getView())
  for (const col of [empty, emptyView]) {
    assert.equal(col.at(0), undefined)
    assert.equal(col.at(Number.NaN), undefined)
    assert.equal(col.at(-0.5), undefined)
    assert.equal(col.at(-1), undefined)
  }
})
