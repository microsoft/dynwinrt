// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { DpapiScope, protectData, unprotectData } from "../../../../bindings/js/dist/win32.js";

assert.deepEqual(unprotectData(protectData(Buffer.alloc(0))), { data: Buffer.alloc(0), description: null });
const data = Buffer.from([0, 255, 42]);
const entropy = Uint8Array.of(1, 2, 3);
const description = "文 🔒";
const blob = protectData(data, { entropy, description, scope: DpapiScope.LocalMachine });
assert.deepEqual(unprotectData(blob, { entropy }), { data, description });
assert.throws(() => unprotectData(blob));
blob[0] ^= 1;
assert.throws(() => unprotectData(blob, { entropy }));
