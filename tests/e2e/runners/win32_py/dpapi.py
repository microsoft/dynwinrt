# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

from _helpers import setup_generated_imports

setup_generated_imports()

from dynwinrt.win32 import DpapiScope, protect_data, unprotect_data

assert unprotect_data(protect_data(b"")) == (b"", None)
data = b"\0\xff*"
entropy = b"\x01\x02\x03"
description = "文 🔒"
blob = protect_data(data, entropy=entropy, description=description, scope=DpapiScope.LOCAL_MACHINE)
assert unprotect_data(blob, entropy=entropy) == (data, description)
for invalid, salt in [(blob, None), (bytes([blob[0] ^ 1]) + blob[1:], entropy)]:
    try:
        unprotect_data(invalid, entropy=salt)
    except OSError as error:
        assert error.winerror
    else:
        raise AssertionError("DPAPI accepted missing entropy or a corrupt header")
