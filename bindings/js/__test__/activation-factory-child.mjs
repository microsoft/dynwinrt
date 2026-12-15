// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { once } from 'node:events'
import { createRequire } from 'node:module'
import { isMainThread, Worker } from 'node:worker_threads'

const require = createRequire(import.meta.url)
const { DynWinRtMethodSig, DynWinRtType, DynWinRtValue, WinGuid, enterRoApartment } = require('../dist/winrt.js')
const uri = 'Windows.Foundation.Uri'
const factoryIid = WinGuid.parse('44a9796f-723e-4fdf-a218-033e75b0c084')
const staticsIid = WinGuid.parse('c1d432ba-c824-4452-a7fd-512bc3bbe9a1')
const activate = new DynWinRtMethodSig().addOut(DynWinRtType.object()).bindSlot(6)
const create = new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.object()).bindSlot(6)
const escape = new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.hstring()).bindSlot(7)

function exerciseFactories() {
  const map = 'Windows.Foundation.Collections.StringMap'
  DynWinRtValue._cachedActivationFactory(map).release()
  const base = DynWinRtValue._cachedActivationFactory(map, null)
  activate.invoke(base, []).release()
  base.release()

  const first = DynWinRtValue._cachedActivationFactory(uri, factoryIid)
  const second = DynWinRtValue._cachedActivationFactory(uri, WinGuid.parse(factoryIid.toString()))
  assert.notEqual(first, second)
  first.release()
  const url = DynWinRtValue.hstring('https://example.com/')
  create.invoke(second, [url]).release()
  url.release()
  second.release()

  for (let i = 0; i < 2; i++) {
    const statics = DynWinRtValue._cachedActivationFactory(uri, staticsIid)
    assert.equal(escape.invokeHstringToString(statics, 'a b'), 'a%20b')
    statics.release()
  }
  assert.throws(() => DynWinRtValue._cachedActivationFactory(map, factoryIid), { hresult: 0x80004002 | 0 })
  assert.throws(() => DynWinRtValue._cachedActivationFactory('DynWinRT.Tests.NonExistentClass'), {
    hresult: 0x80040154 | 0,
  })
}

if (!isMainThread) {
  // Leave a populated implicit-MTA cache for the environment cleanup hook.
  exerciseFactories()
} else {
  if (process.argv[2] === 'managed') {
    for (const mode of [1, 0, 1]) {
      const apartment = enterRoApartment(mode)
      exerciseFactories()
      apartment.dispose()
    }
  } else {
    exerciseFactories()
    const worker = new Worker(new URL(import.meta.url))
    assert.deepEqual(await once(worker, 'exit'), [0])
    exerciseFactories()
  }
  console.log('activation-factory-ok')
}
