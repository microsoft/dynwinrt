'use strict';
const runtime = require('@microsoft/dynwinrt');
const { createWinrtSupport } = require('@microsoft/dynwinrt/winrt-support/v1');
const support = createWinrtSupport(runtime, 1, ["arrays","implementations"]);
function bindFactoryMethodHandle(methodAt, name, iid, withFactory) {
  const slots = [];
  return slot => {
    if (slots[slot]) return slots[slot];
    const method = methodAt(slot);
    return slots[slot] = typeof method.bindFactory === 'function'
      ? method.bindFactory(name, iid)
      : new Proxy({}, { get: (_, key) => (...args) => withFactory(factory => method[key](factory, ...args)) });
  };
}
exports.bindFactoryMethodHandle = support.bindFactoryMethodHandle ?? bindFactoryMethodHandle;
exports.assertSyncCallback = support.assertSyncCallback;
exports.defineSymbolDispose = support.defineSymbolDispose;
exports.trackProjectedValue = support.trackProjectedValue;
exports.withoutProjectedLifetimeScope = support.withoutProjectedLifetimeScope;
exports.castProjectedValue = support.castProjectedValue;
exports.castProjectedValueOwned = support.castProjectedValueOwned;
exports.castProjectedValueBorrowed = support.castProjectedValueBorrowed;
exports.withTemporaryCast = support.withTemporaryCast;
exports.installInterfaceMixin = support.installInterfaceMixin;
exports.bindMethodHandle = support.bindMethodHandle;
exports.withOwnedInputs = support.withOwnedInputs;
exports.withActivationFactory = support.withActivationFactory;
exports.boxOwnedObject = support.boxOwnedObject;
exports.awaitAbortableAsync = support.awaitAbortableAsync;
exports.createProgressAsync = support.createProgressAsync;
exports.createEventUnsubscribe = support.createEventUnsubscribe;
exports.createOnceEvent = support.createOnceEvent;
exports.removeEventToken = support.removeEventToken;
exports.ev = support.ev;
exports.createWinRtMapIterMeta = support.createWinRtMapIterMeta;
exports.iterateWinRtMap = support.iterateWinRtMap;
exports.projectOwnedDelegate = support.projectOwnedDelegate;
exports.projectOwnedDelegateArray = support.projectOwnedDelegateArray;
exports.projectOwnedArrayValue = support.projectOwnedArrayValue;
exports.consumeOwnedArrayValue = support.consumeOwnedArrayValue;
exports.projectOwnedOutputs = support.projectOwnedOutputs;
exports.projectAs = support.projectAs;
exports.releaseProjected = support.releaseProjected;
exports.ProjectedLifetimeErrorCode = support.ProjectedLifetimeErrorCode;
exports.createProjectedLifetimeScope = support.createProjectedLifetimeScope;
exports.withProjectedLifetimeScope = support.withProjectedLifetimeScope;
exports.isTypedArray = support.isTypedArray;
exports.getCompositionOwner = support.getCompositionOwner;
exports.disposeComposition = support.disposeComposition;
exports.disposeCompositionOwner = support.disposeCompositionOwner;
exports.disposeComposedInstance = support.disposeComposedInstance;
exports.disposeClosableComposedInstance = support.disposeClosableComposedInstance;
exports.withBaseCast = support.withBaseCast;
exports.assertNoNativeOverrides = support.assertNoNativeOverrides;
exports.composeWinRtSubclass = support.composeWinRtSubclass;
exports.ovrOwnedArray = support.ovrOwnedArray;
exports.ovrSync = support.ovrSync;
exports.impl = support.impl;
