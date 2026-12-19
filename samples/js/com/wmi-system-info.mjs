// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { enterComApartment } from '@microsoft/dynwinrt/com';
import * as runtime from '@microsoft/dynwinrt/com/unsafe';
import { CLSID_WbemContext, IWbemContext, IWbemServices, WbemLocator, WBEM_GENERIC_FLAG_TYPE as Flags } from './generated/com/index.mjs';
import { IClientSecurityUnsafe, IEnumWbemClassObjectUnsafe, IWbemClassObjectUnsafe } from './generated/com/unsafe/index.mjs';
import { connectLocal, firstRow, own } from './com-helpers.mjs';

using apartment = enterComApartment(1);
using locator = new WbemLocator();
using services = connectLocal(runtime, locator, IWbemServices, IClientSecurityUnsafe);
using resources = new DisposableStack();
const context = own(resources, runtime.DynCom.coCreateInstance(CLSID_WbemContext, IWbemContext.IID));
const flags = Flags.WBEM_FLAG_FORWARD_ONLY | Flags.WBEM_FLAG_RETURN_IMMEDIATELY;
for (const query of [
  'SELECT Caption, BuildNumber FROM Win32_OperatingSystem',
  'SELECT Name, NumberOfCores FROM Win32_Processor',
]) {
  using scope = new DisposableStack();
  const result = own(scope, services.execQuery('WQL', query, flags, context));
  using rows = IEnumWbemClassObjectUnsafe.from(result);
  console.log(firstRow(runtime, rows, IWbemClassObjectUnsafe));
}
