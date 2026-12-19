# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Read the operating system and first processor from the local WMI service."""

from dynwinrt.com import COINIT_MULTITHREADED, ComApartment
from generated.com import IWbemServices, WbemContext, WbemLocator, WBEM_GENERIC_FLAG_TYPE as Flags
from generated.com.unsafe import IClientSecurityUnsafe, IEnumWbemClassObjectUnsafe, IWbemClassObjectUnsafe
from com_helpers import connect_local, first_row

flags = Flags.WBEM_FLAG_FORWARD_ONLY | Flags.WBEM_FLAG_RETURN_IMMEDIATELY
with (
    ComApartment(COINIT_MULTITHREADED),
    WbemLocator() as locator,
    connect_local(locator, IWbemServices, IClientSecurityUnsafe) as services,
    WbemContext() as context,
):
    for query in (
        "SELECT Caption, BuildNumber FROM Win32_OperatingSystem",
        "SELECT Name, NumberOfCores FROM Win32_Processor",
    ):
        with (
            services.exec_query("WQL", query, flags, context) as result,
            IEnumWbemClassObjectUnsafe.from_value(result) as rows,
        ):
            print(first_row(rows, IWbemClassObjectUnsafe))
