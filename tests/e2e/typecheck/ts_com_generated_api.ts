// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { DynComPropVariant, DynComSafeArray, projectAs } from "../../../bindings/js/dist/com.js";
import type { DynWinRtValue } from "../../../bindings/js/dist/winrt.js";
import {
  IRegisteredTask, IUIAutomation, IUIAutomationAndCondition, IUIAutomationCondition, IUIAutomationElement,
  IUIAutomationOrCondition, RECT, SYSTEMTIME,
} from "../e2e_generated/com/automation/com/index.js";
import { IShellItem2, PROPERTYKEY } from "../e2e_generated/com/shell/com/index.js";

function checkAutomation(automation: IUIAutomation, input: DynComSafeArray, handler: DynWinRtValue) {
  const root: IUIAutomationElement = projectAs(automation.getRootElement(), IUIAutomationElement);
  const condition: DynWinRtValue = automation.createTrueCondition();
  automation.addFocusChangedEventHandler(null, handler);
  // @ts-expect-error A nullable event cache does not make a build-cache request optional.
  automation.getRootElementBuildCache(null);
  const combined = automation.createAndCondition(condition, condition);
  const filter = projectAs(combined, IUIAutomationAndCondition);
  const children: IUIAutomationCondition[] = filter.getChildrenAsNativeArray();
  const ids: number[] = automation.intSafeArrayToNativeArray(input);
  const bounds: RECT[] = automation.safeArrayToRectNativeArray(input);
  // @ts-expect-error Native output counts are not caller arguments.
  filter.getChildrenAsNativeArray(2);
  // @ts-expect-error A native array is not a SAFEARRAY.
  automation.intSafeArrayToNativeArray([1, 2]);
  // @ts-expect-error Rectangle results are wrappers, not packed bytes.
  const packed: Uint8Array = automation.safeArrayToRectNativeArray(input);
  return { root, children, ids, bounds };
}

function checkCounts(task: IRegisteredTask, start: SYSTEMTIME, end: SYSTEMTIME, condition: IUIAutomationOrCondition) {
  const runs: [number, SYSTEMTIME[]] = task.getRunTimes(start, end, 2);
  // @ts-expect-error The requested count is an input, not a hidden Out parameter.
  task.getRunTimes(start, end);
  const children: IUIAutomationCondition[] = condition.getChildrenAsNativeArray();
  return { runs, children };
}

function checkShellItem(raw: DynWinRtValue, key: PROPERTYKEY) {
  const item = projectAs(raw, IShellItem2);
  const name: string = item.getString(key);
  const size: bigint = item.getUInt64(key);
  const value: DynComPropVariant = item.getProperty(key);
  // @ts-expect-error A property name is not a PROPERTYKEY.
  item.getString("System.FileName");
  // @ts-expect-error UInt64 must not be narrowed to number.
  const lossy: number = item.getUInt64(key);
  return { name, size, value };
}
