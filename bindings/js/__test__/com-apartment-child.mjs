// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const require = createRequire(import.meta.url)
const distDir = join(dirname(fileURLToPath(import.meta.url)), '..', 'dist')
const rt = require(join(distDir, 'winrt.js'))
const com = require(join(distDir, 'com.js'))
const abi = require(join(distDir, 'com-abi.js'))
const unsafe = require(join(distDir, 'com-unsafe.js'))

for (const facade of [com, abi, unsafe]) {
  assert.equal(facade.COM_APARTMENT_STA, 0)
  assert.equal(facade.COM_APARTMENT_MTA, 1)
}

const RPC_E_CHANGED_MODE = 0x80010106 | 0

// A failed Symbol.dispose lookup inside a native call cannot use guarded final
// teardown to roll back an unpublished lease.
for (const enter of [com.enterComApartment, rt.enterRoApartment]) {
  for (const mode of [0, 1]) {
    const saved = Object.getOwnPropertyDescriptor(globalThis, 'Symbol')
    rt.unwrapNativeValue({
      get _obj() {
        Object.defineProperty(globalThis, 'Symbol', {
          configurable: true,
          get() {
            throw new Error('attach failed')
          },
        })
        try {
          assert.throws(() => enter(mode), /attach failed/)
        } finally {
          Object.defineProperty(globalThis, 'Symbol', saved)
        }
        return rt.DynWinRtValue.i32(1)
      },
    }).release()
    com.initializeCom(1 - mode)
    const value = rt.DynWinRtValue.activationFactory('Windows.Foundation.Uri')
    com.coUninitialize()
    assert.equal(value.isNull(), true)
  }
}

// Strict numeric validation on initializeCom and enterComApartment.
for (const invalid of [Number.NaN, Number.POSITIVE_INFINITY, 0.5, -1, 2, 2 ** 32]) {
  assert.throws(() => com.initializeCom(invalid), /apartmentType|i32/)
  assert.throws(() => com.enterComApartment(invalid), /apartmentType|i32/)
}

// Unmatched coUninitialize() must fail before any initializeCom() call.
assert.throws(() => com.coUninitialize(), /requires a matching successful/)

// STA -> same-mode re-entry succeeds; incompatible MTA fails with RPC_E_CHANGED_MODE and .hresult.
com.initializeCom(com.COM_APARTMENT_STA)
abi.DynCom.initialize(abi.COM_APARTMENT_STA)
assert.throws(
  () => com.initializeCom(1),
  (error) => {
    assert.equal(error.hresult, RPC_E_CHANGED_MODE)
    assert.equal(error.code, 'GenericFailure')
    return true
  },
)

// Failed initializeCom() must not alter the manual init count.
com.coUninitialize()
com.coUninitialize()
assert.throws(() => com.coUninitialize(), /requires a matching successful/)

// enterComApartment() returns an explicitly disposable lease supporting [Symbol.dispose]().
const mta = com.enterComApartment(com.COM_APARTMENT_MTA)
assert.equal(mta.apartmentType, 1)
assert.equal(mta.disposed, false)
assert.throws(
  () => com.enterComApartment(0),
  (error) => error.hresult === RPC_E_CHANGED_MODE && error.code === 'GenericFailure',
)
assert.throws(() => com.coUninitialize(), /requires a matching successful/)

if (typeof Symbol.dispose === 'symbol') {
  assert.equal(typeof mta[Symbol.dispose], 'function')
  mta[Symbol.dispose]()
} else {
  mta.dispose()
}
assert.equal(mta.disposed, true)
// Idempotent repeat dispose.
mta.dispose()

// After leaving MTA, entering STA via enterComApartment() succeeds cleanly.
const sta = com.enterComApartment(com.COM_APARTMENT_STA)
assert.equal(sta.apartmentType, 0)
assert.equal(sta.disposed, false)
sta.dispose()
assert.equal(sta.disposed, true)

// Default argument enters MTA (1).
const defaultMta = com.enterComApartment()
assert.equal(defaultMta.apartmentType, 1)
defaultMta.dispose()

console.log('com-apartment-ok')
