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
