// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Raw COM values use release(), while generated wrappers support using.
export function own(scope, value) {
  return scope.adopt(value, native => native.release());
}
