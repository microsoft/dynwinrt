// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Raw COM values use release(), while generated wrappers support using.
export function own(scope, value) {
  return scope.adopt(value, native => native.release());
}

// Use only for a single, caller-owned +1 interface output.
export function interfaceOutput({ DynComRaw, DynComRawMemory, DynComUnsafe }, method, iid) {
  const size = DynComRaw.pointerSize();
  using slot = DynComRawMemory.allocate(size, size);
  method(slot);
  return DynComUnsafe.adoptOwnedComPointer(slot.readPointer(0).address, iid);
}

export function connectLocal({ DynCom, DynComMethodSig }, locator, Services, Security) {
  // IWbemLocator::ConnectServer slot 3. The generated signature requires
  // strings, but local authentication requires NULL, not empty credentials.
  const optional = DynCom.nullableBstrType();
  const connect = DynCom.registerIUnknownInterface('IWbemLocator', locator.constructor.IID)
    .addMethodAt(3, 'ConnectServer', new DynComMethodSig()
      .addIn(DynCom.bstrType()).addIn(optional).addIn(optional).addIn(optional)
      .addIn(DynCom.i32Type()).addIn(optional).addNullableIn(DynCom.pointerType())
      .addOut(DynCom.interfaceType(Services.IID)))
    .method(3);
  const empty = DynCom.nullBstr();
  const context = DynCom.exactNullPointer(null);
  using scope = new DisposableStack();
  const value = own(scope, connect.invoke(locator.nativeValue, [
    DynCom.bstr('ROOT\\CIMV2'), empty, empty, empty, DynCom.i32(0), empty, context,
  ]));

  // SetBlanket needs the exact services proxy (not its IUnknown) and
  // a NULL server principal for local WinNT authentication.
  using security = Security.from(value);
  const u32 = DynCom.u32Type();
  const blanket = DynCom.registerIUnknownInterface('IClientSecurity', Security.iid)
    .addMethodAt(4, 'SetBlanket', new DynComMethodSig()
      .addIn(DynCom.interfaceType(Services.IID))
      .addIn(u32).addIn(u32).addNullableIn(DynCom.pointerType())
      .addIn(u32).addIn(u32).addNullableIn(DynCom.pointerType()).addIn(u32))
    .method(4);
  const winnt = DynCom.u32(10);
  const call = DynCom.u32(3);
  const impersonate = DynCom.u32(3);
  const zero = DynCom.u32(0);
  blanket.invoke(security.nativeValue, [value, winnt, zero, context, call, impersonate, context, zero]);
  return new Services(value);
}

export function firstRow(runtime, rows, Row) {
  const { DynCom, DynComMethodSig, DynComRawMemory } = runtime;
  // Next writes up to uCount owned pointers and a separate ULONG count.
  using count = DynComRawMemory.allocate(4, 4);
  using scope = new DisposableStack();
  const row = own(scope, interfaceOutput(runtime, slot => rows.next(5000, 1, slot, count), Row.iid));
  if (count.readU32(0) !== 1 || row.isNull()) {
    throw new Error('WMI did not return one row within five seconds');
  }
  // IWbemClassObject::GetObjectText (slot 13) returns a BSTR. Let the ABI
  // layer copy and free it rather than reading raw bytes.
  const getText = DynCom.registerIUnknownInterface('IWbemClassObject', Row.iid)
    .addMethodAt(13, 'GetObjectText', new DynComMethodSig()
      .addIn(DynCom.i32Type()).addOut(DynCom.bstrType()))
    .method(13);
  return DynCom.takeBstr(getText.invoke(row, [DynCom.i32(0)]));
}
