// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { enterComApartment, projectAs, setProxyImpersonation } from '@microsoft/dynwinrt/com';
import { IEnumWbemClassObject, IWbemServices, WbemContext, WbemLocator, WBEM_GENERIC_FLAG_TYPE as Flags } from './generated/com/index.mjs';
import { own } from './com-helpers.mjs';

using apartment = enterComApartment(1);
using locator = new WbemLocator();
using resources = new DisposableStack();
const connection = own(resources, locator.connectServer('ROOT\\CIMV2', null, null, null, 0, null, null));
setProxyImpersonation(connection);
using services = projectAs(connection, IWbemServices);
using context = new WbemContext();
const queryContext = own(resources, context.clone());
const flags = Flags.WBEM_FLAG_FORWARD_ONLY | Flags.WBEM_FLAG_RETURN_IMMEDIATELY;
for (const [query, property] of [
  ['SELECT Caption, Version FROM Win32_OperatingSystem', 'Caption'],
  ['SELECT Name, NumberOfCores FROM Win32_Processor', 'Name'],
]) {
  using scope = new DisposableStack();
  const result = own(scope, services.execQuery('WQL', query, flags, queryContext));
  using rows = projectAs(result, IEnumWbemClassObject);
  const [status, items] = rows.next(5000, 1);
  using row = items[0];
  if (!row) throw new Error(`WMI returned no row (HRESULT ${status})`);
  using title = row.get(property, 0)[0];
  console.log(title.toStringValue());
  row.beginEnumeration(0);
  try {
    for (;;) {
      const item = row.next(0);
      if (item[0] === 0x40005) break; // WBEM_S_NO_MORE_DATA
      using value = item[2];
      if (item[1] === 'Version') console.log('Version:', value.toStringValue());
      if (item[1] === 'NumberOfCores') console.log('Cores:', value.toNumber());
    }
  } finally {
    row.endEnumeration();
  }
}
