# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Small ABI adapters for calls without a complete safe projection."""

from dynwinrt.com.unsafe import DynComRaw, DynComRawMemory, adopt_owned_com_pointer


def interface_output(method, iid):
    """Use only for a single, caller-owned +1 interface output."""
    size = DynComRaw.pointer_size()
    with DynComRawMemory.allocate(size, size) as slot:
        method(slot)
        return adopt_owned_com_pointer(slot.read_pointer(0).address, iid)
