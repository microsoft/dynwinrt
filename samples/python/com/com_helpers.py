# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Small ABI adapters for calls without a complete safe projection."""

from dynwinrt.com.abi import DynComInterface, DynComMethodSig, DynComType, DynComValue
from dynwinrt.com.unsafe import DynComRaw, DynComRawMemory, adopt_owned_com_pointer


def interface_output(method, iid):
    """Use only for a single, caller-owned +1 interface output."""
    size = DynComRaw.pointer_size()
    with DynComRawMemory.allocate(size, size) as slot:
        method(slot)
        return adopt_owned_com_pointer(slot.read_pointer(0).address, iid)


def connect_local(locator, services_type, security_type):
    # IWbemLocator::ConnectServer slot 3. The generated signature requires
    # strings, but local authentication requires NULL, not empty credentials.
    optional = DynComType.bstr(nullable=True)
    signature = (
        DynComMethodSig()
        .add_in(DynComType.bstr())
        .add_in(optional)
        .add_in(optional)
        .add_in(optional)
        .add_in(DynComType.i32())
        .add_in(optional)
        .add_nullable_in(DynComType.data_pointer())
        .add_out(DynComType.interface_type(services_type.IID))
    )
    interface = DynComInterface.register_iunknown("IWbemLocator", locator.IID)
    interface.add_method_at(3, "ConnectServer", signature)
    with (
        DynComValue.from_bstr(r"ROOT\CIMV2") as namespace,
        DynComValue.from_bstr(None) as empty,
        DynComValue.from_i32(0) as flags,
        DynComValue.from_data_pointer(None) as context,
        interface.method(3).invoke(
            locator.native_value, [namespace, empty, empty, empty, flags, empty, context]
        ) as value,
    ):
        # SetBlanket needs the exact services proxy (not its IUnknown) and
        # a NULL server principal for local WinNT authentication.
        blanket = DynComInterface.register_iunknown("IClientSecurity", security_type.IID)
        u32 = DynComType.u32()
        signature = (
            DynComMethodSig()
            .add_in(DynComType.interface_type(services_type.IID))
            .add_in(u32).add_in(u32).add_nullable_in(DynComType.data_pointer())
            .add_in(u32).add_in(u32).add_nullable_in(DynComType.data_pointer()).add_in(u32)
        )
        blanket.add_method_at(4, "SetBlanket", signature)
        with (
            security_type.from_value(value) as security,
            DynComValue.from_u32(10) as winnt,
            DynComValue.from_u32(0) as zero,
            DynComValue.from_u32(3) as call,
            DynComValue.from_u32(3) as impersonate,
        ):
            blanket.method(4).invoke(
                security.raw_value, [value, winnt, zero, context, call, impersonate, context, zero]
            )
        return services_type.from_value(value)


def first_row(rows, row_type):
    # Next writes up to uCount owned pointers and a separate ULONG count.
    with (
        DynComRawMemory.allocate(4, 4) as count,
        interface_output(lambda slot: rows.next(5000, 1, slot, count), row_type.IID) as row,
    ):
        if count.read_u32(0) != 1 or row.is_null():
            raise RuntimeError("WMI did not return one row within five seconds")
        # IWbemClassObject::GetObjectText (slot 13) returns a BSTR.
        # Let the ABI layer copy and free it rather than reading raw bytes.
        interface = DynComInterface.register_iunknown("IWbemClassObject", row_type.IID)
        signature = DynComMethodSig().add_in(DynComType.i32()).add_out(DynComType.bstr())
        interface.add_method_at(13, "GetObjectText", signature)
        with DynComValue.from_i32(0) as flags, interface.method(13).invoke(row, [flags]) as text:
            return text.to_bstr()
