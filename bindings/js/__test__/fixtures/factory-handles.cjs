// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

const assert = require('node:assert/strict')
const { Worker, isMainThread } = require('node:worker_threads')
const {
  DynWinRtMethodSig: Sig,
  DynWinRtType: T,
  DynWinRtFactoryMethodHandle,
  DynWinRtValue,
  WinGuid,
  enterRoApartment,
  shutdownWinappsdk,
  unboxObject,
} = require('../../dist/winrt.js')
const { enterComApartment } = require('../../dist/com.js')

const uriName = 'Windows.Foundation.Uri'
const iid = WinGuid.parse('44a9796f-723e-4fdf-a218-033e75b0c084')
const text = new Sig().addIn(T.hstring()).addOut(T.object())
const method = T.registerInterface('IUriRuntimeClassFactory', iid).addMethod('CreateUri', text).method(6)
const create = method.bindFactory(uriName, iid)
assert.ok(create instanceof DynWinRtFactoryMethodHandle)
const escapeIid = WinGuid.parse('c1d432ba-c824-4452-a7fd-512bc3bbe9a1')
assert.throws(() => method.bindFactory(uriName, escapeIid), /iid does not match/)
assert.throws(() => text.bindSlot(6).bindFactory(uriName, iid), /iid does not match/)
const stringSig = new Sig().addIn(T.hstring()).addOut(T.hstring())
const escape = T.registerInterface('IUriEscapeStatics', escapeIid)
  .addMethod('UnescapeComponent', stringSig)
  .addMethod('EscapeComponent', stringSig)
  .method(7)
  .bindFactory(uriName, escapeIid)

for (const enter of [enterRoApartment, enterComApartment]) {
  for (const mode of [0, 1]) {
    const apartment = enter(mode)
    try {
      const url = 'https://example.org/'
      create.invokeHstring(url).release()
      let cleared = false
      const args = [url]
      Object.defineProperty(args, 0, {
        get() {
          assert.throws(() => apartment.dispose(), /active native call/)
          shutdownWinappsdk()
          cleared = true
          return url
        },
      })
      const uri = create.invoke(args)
      assert.ok(cleared)
      assert.equal(uri.getRuntimeClassName(), uriName)
      uri.release()
      create.invokeHstring(url).release()
      assert.equal(escape.invokeHstringToString('a b'), 'a%20b')
    } finally {
      apartment.dispose()
    }
  }
}

if (isMainThread) {
  const apartment = enterRoApartment(1)
  try {
    const base = DynWinRtValue.activationFactory(uriName)
    const factory = base.cast(iid)
    const invalid = 'not a uri'
    assert.throws(
      () => method.invokeHstring(factory, invalid),
      (expected) => {
        assert.equal(expected.hresult, 0x80070057 | 0)
        assert.throws(() => create.invokeHstring(invalid), {
          name: expected.name,
          code: expected.code,
          surface: 'winrt',
          hresult: expected.hresult,
          message: expected.message,
        })
        return true
      },
    )
    factory.release()
    base.release()
    const pv = WinGuid.parse('629bdbc8-d932-4ff4-96b9-8d96c5c1e858')
    let statics = T.registerInterface('IPropertyValueStatics', pv)
    const inputs = [
      null,
      T.u8(),
      T.i16(),
      T.u16(),
      T.i32(),
      T.u32(),
      T.i64(),
      T.u64(),
      T.f32(),
      T.f64(),
      T.u16(),
      T.boolType(),
      T.hstring(),
    ]
    for (const [index, type] of inputs.entries()) {
      const sig = type ? new Sig().addIn(type) : new Sig()
      statics = statics.addMethod(`Create${index}`, sig.addOut(T.object()))
    }
    const at = (slot) => statics.method(slot).bindFactory('Windows.Foundation.PropertyValue', pv)
    for (const [value, expected] of [
      [at(10).invokeI32(-5), -5],
      [at(15).invokeF64(1.25), 1.25],
      [at(18).invokeHstring('hello'), 'hello'],
    ]) {
      assert.equal(unboxObject(value), expected)
      value.release()
    }
    assert.throws(() => at(10).invokeI32(1.5))
    const bufferIid = WinGuid.parse('71af914d-c10f-484b-bc50-14bc623b3a27')
    const buffer = T.registerInterface('IBufferFactory', bufferIid)
      .addMethod('Create', new Sig().addIn(T.u32()).addOut(T.object()))
      .method(6)
      .bindFactory('Windows.Storage.Streams.Buffer', bufferIid)
      .invokeU32(64)
    assert.equal(new Sig().addOut(T.u32()).bindSlot(6).getU32(buffer), 64)
    buffer.release()
    const jsonIid = WinGuid.parse('2289f159-54de-45d8-abcc-22603fa066a0')
    const parse = T.registerInterface('IJsonObjectStatics', jsonIid)
      .addMethod('Parse', text)
      .addMethod('TryParse', text.addOut(T.boolType()))
      .method(7)
      .bindFactory('Windows.Data.Json.JsonObject', jsonIid)
    const [object, success] = parse.invokeAll(['{}'])
    assert.equal(success.toBool(), true)
    assert.equal(object.getRuntimeClassName(), 'Windows.Data.Json.JsonObject')
    object.release()
    success.release()
  } finally {
    apartment.dispose()
  }
  console.log('main completed')
  new Worker(__filename).on('exit', (code) => assert.equal(code, 0))
} else {
  console.log('worker completed')
}
