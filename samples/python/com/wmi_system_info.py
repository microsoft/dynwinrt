# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Read the operating system and first processor from the local WMI service."""

from dynwinrt.com import COINIT_MULTITHREADED, ComApartment, project_as, set_proxy_impersonation
from generated.com import IEnumWbemClassObject, IWbemServices, WbemContext, WbemLocator, WBEM_GENERIC_FLAG_TYPE as Flags

flags = Flags.WBEM_FLAG_FORWARD_ONLY | Flags.WBEM_FLAG_RETURN_IMMEDIATELY
with (
    ComApartment(COINIT_MULTITHREADED),
    WbemLocator() as locator,
    locator.connect_server(r"ROOT\CIMV2", None, None, None, 0, None, None) as connection,
    project_as(connection, IWbemServices) as services,
    WbemContext() as context,
):
    set_proxy_impersonation(connection)
    for query, prop in (
        ("SELECT Caption, Version FROM Win32_OperatingSystem", "Caption"),
        ("SELECT Name, NumberOfCores FROM Win32_Processor", "Name"),
    ):
        with (
            services.exec_query("WQL", query, flags, context) as result,
            project_as(result, IEnumWbemClassObject) as rows,
        ):
            status, items = rows.next(5000, 1)
            if not items:
                raise RuntimeError(f"WMI returned no row (HRESULT {status})")
            with items[0] as row, row.get(prop, 0)[0] as title:
                print(title.to_py())
                row.begin_enumeration(0)
                try:
                    while True:
                        item = row.next(0)
                        if item[0] == 0x40005:  # WBEM_S_NO_MORE_DATA
                            break
                        with item[2] as value:
                            if item[1] in ("Version", "NumberOfCores"):
                                print(item[1], value.to_py())
                finally:
                    row.end_enumeration()
