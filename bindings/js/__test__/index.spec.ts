// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import test from 'ava'
import { spawn, spawnSync } from 'node:child_process'
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import {
  DynWinRtArray,
  DynWinRtDelegate,
  DynWinRtMethodSig,
  DynWinRtStruct,
  DynWinRtType,
  DynWinRtValue,
  WinGuid,
  addComponentDllDirectory,
  componentDllDirectories,
  getComputerName,
  getWindowsDirectory,
  hasPackageIdentity,
  rawGetI32,
  rawGetString,
  roInitialize,
  unboxObject,
} from '../dist/winrt.js'
import * as winrtRuntime from '../dist/winrt.js'
import {
  DynComAudioFormat,
  DynComDispatchInvokeResult,
  DynComFormatEtc,
  DynComSink,
  DynComStgMedium,
  getErrorInfo,
} from '../dist/com.js'
import * as comRuntime from '../dist/com.js'
import * as comAbiRuntime from '../dist/com-abi.js'
import {
  DynCom,
  DynComDispatchParams,
  DynComMethodSig,
  DynComPropVariant,
  DynComSafeArray,
  DynComUnsafe,
  DynComVariant,
} from '../dist/com-unsafe.js'
import {
  DynComRaw,
  DynComRawCleanup,
  DynComRawMemory,
  DynComRawOwnedComPointer,
  DynComRawPointer,
  DynComRawStructLayout,
  DynComRawUnionLayout,
} from '../dist/com-unsafe-raw.js'
import { DynWin32, DynWin32Function, DynWin32Unsafe } from '../dist/win32-unsafe.js'
import * as win32AbiRuntime from '../dist/win32-abi.js'
import * as win32Runtime from '../dist/win32.js'

const requireFromTest = createRequire(import.meta.url)
const nativeRuntime = requireFromTest('../dist/index.js') as Record<string, unknown>
const winrtCjsRuntime = requireFromTest('../dist/winrt.js') as Record<string, unknown>
const comCjsRuntime = requireFromTest('../dist/com.js') as Record<string, unknown>
const comAbiCjsRuntime = requireFromTest('../dist/com-abi.js') as Record<string, unknown>
const unsafeComRuntime = requireFromTest('../dist/com-unsafe.js') as Record<string, unknown>
const rawComRuntime = requireFromTest('../dist/com-unsafe-raw.js') as Record<string, unknown>
const win32CjsRuntime = requireFromTest('../dist/win32.js') as Record<string, unknown>
const win32AbiCjsRuntime = requireFromTest('../dist/win32-abi.js') as Record<string, unknown>
const unsafeWin32Runtime = requireFromTest('../dist/win32-unsafe.js') as Record<string, unknown>

const moduleKeys = (value: object) =>
  Object.keys(value)
    .filter((key) => key !== 'default' && key !== 'module.exports')
    .sort()

test('Classic COM is isolated from the WinRT root entrypoint', (t) => {
  t.false(Object.prototype.hasOwnProperty.call(winrtRuntime, 'DynCom'))
  t.false(Object.prototype.hasOwnProperty.call(winrtRuntime, 'DynComAsync'))
  t.false(Object.prototype.hasOwnProperty.call(winrtRuntime, 'DynComSink'))
  t.false(Object.prototype.hasOwnProperty.call(winrtRuntime, 'DynComDispatchInvokeResult'))
  t.false(Object.prototype.hasOwnProperty.call(winrtRuntime, 'getErrorInfo'))
  t.false(Object.prototype.hasOwnProperty.call(comRuntime, 'DynComAsync'))
  t.false(Object.prototype.hasOwnProperty.call(comRuntime, '__activateAudioInterfaceAsync'))
  t.false(Object.prototype.hasOwnProperty.call(comRuntime, 'DynCom'))
  t.false(Object.prototype.hasOwnProperty.call(comRuntime, 'DynComUnsafe'))
  t.false(Object.prototype.hasOwnProperty.call(comRuntime, 'DynComMethodSig'))
  t.false(Object.prototype.hasOwnProperty.call(comRuntime, 'DynComInterface'))
  t.false(Object.prototype.hasOwnProperty.call(comRuntime, 'DynComType'))
  t.false(Object.prototype.hasOwnProperty.call(comRuntime, 'DynWinRTValue'))
  t.false(Object.prototype.hasOwnProperty.call(comRuntime, 'WinGUID'))
  t.false(Object.prototype.hasOwnProperty.call(winrtRuntime, 'DynComRawMemory'))
  t.false(Object.prototype.hasOwnProperty.call(comRuntime, 'DynComRawMemory'))
  t.false(Object.prototype.hasOwnProperty.call(comAbiRuntime, 'DynComUnsafe'))
  t.false(Object.prototype.hasOwnProperty.call(comAbiRuntime, 'DynComUnsafeInterface'))
  t.false(Object.prototype.hasOwnProperty.call(comAbiRuntime, 'DynComRawMemory'))
  t.false(Object.prototype.hasOwnProperty.call(comAbiRuntime, 'DynComRawPointer'))
  t.is(typeof comRuntime.initializeCom, 'function')
  t.is(typeof getErrorInfo, 'function')
  t.is(typeof DynComSink, 'function')
  t.is(typeof DynComDispatchInvokeResult, 'function')
  t.is(typeof comAbiRuntime.DynCom, 'function')
  t.is(typeof comAbiRuntime.__registerComProjection, 'function')
  t.is(typeof unsafeComRuntime.DynComRawMemory, 'function')
  t.truthy(DynCom)
  t.truthy(DynComUnsafe)
  t.truthy(DynComRawMemory)

  const assertion =
    "const assert = require('node:assert/strict');" +
    "const winrt = require('@microsoft/dynwinrt');" +
    "const com = require('@microsoft/dynwinrt/com');" +
    "const comAbi = require('@microsoft/dynwinrt/com/abi');" +
    "const unsafeCom = require('@microsoft/dynwinrt/com/unsafe');" +
    "const rawCom = require('@microsoft/dynwinrt/com/unsafe/raw');" +
    "assert.equal(Object.prototype.hasOwnProperty.call(winrt, 'DynCom'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(winrt, 'getErrorInfo'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(winrt, 'DynComSink'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(winrt, 'DynComDispatchInvokeResult'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'DynComUnsafe'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'DynCom'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'DynComMethodSig'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'DynComInterface'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'DynComType'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'DynWinRTValue'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'WinGUID'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(winrt, 'DynComRawMemory'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'DynComRawMemory'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(comAbi, 'DynComUnsafe'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(comAbi, 'DynComUnsafeInterface'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(comAbi, 'DynComRawMemory'), false);" +
    "assert.equal(typeof winrt.DynWinRtType, 'function');" +
    "assert.equal(typeof com.DynComVariant, 'function');" +
    "assert.equal(typeof com.DynComSink, 'function');" +
    "assert.equal(typeof com.DynComDispatchInvokeResult, 'function');" +
    "assert.equal(typeof com.getErrorInfo, 'function');" +
    "assert.equal(typeof com.initializeCom, 'function');" +
    "assert.equal(typeof comAbi.DynCom, 'function');" +
    "assert.equal(typeof comAbi.DynComMethodSig, 'function');" +
    "assert.equal(typeof comAbi.__registerComProjection, 'function');" +
    "assert.equal(typeof unsafeCom.DynComUnsafe, 'function');" +
    "assert.equal(typeof unsafeCom.DynComRawMemory, 'function');" +
    "assert.equal(typeof rawCom.DynComRawMemory, 'function');" +
    "assert.equal(typeof rawCom.DynComRawOwnedComPointer, 'function');" +
    "assert.equal(typeof rawCom.DynComRawCleanup, 'function');" +
    "assert.equal(typeof rawCom.DynComRawStructLayout, 'function');" +
    "assert.equal(typeof rawCom.DynComRawUnionLayout, 'function');" +
    "assert.equal(rawCom, unsafeCom);" +
    "console.log('runtime-entrypoints-ok')"
  const cjs = spawnSync(process.execPath, ['--eval', assertion], {
    cwd: resolve(process.cwd()),
    encoding: 'utf8',
    windowsHide: true,
  })
  t.is(cjs.status, 0, cjs.stderr)
  t.regex(cjs.stdout, /runtime-entrypoints-ok/)

  const esmAssertion =
    "import assert from 'node:assert/strict';" +
    "import * as winrt from '@microsoft/dynwinrt';" +
    "import * as com from '@microsoft/dynwinrt/com';" +
    "import { DynComSink, DynComDispatchInvokeResult, getErrorInfo } from '@microsoft/dynwinrt/com';" +
    "import * as comAbi from '@microsoft/dynwinrt/com/abi';" +
    "import { DynCom as AbiDynCom, __registerComProjection } from '@microsoft/dynwinrt/com/abi';" +
    "import * as unsafeCom from '@microsoft/dynwinrt/com/unsafe';" +
    "import { DynComRawMemory as UnsafeRawMemory, DynComUnsafe } from '@microsoft/dynwinrt/com/unsafe';" +
    "import * as rawCom from '@microsoft/dynwinrt/com/unsafe/raw';" +
    "import { DynComRawMemory as AliasRawMemory } from '@microsoft/dynwinrt/com/unsafe/raw';" +
    "assert.equal(Object.prototype.hasOwnProperty.call(winrt, 'DynCom'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(winrt, 'getErrorInfo'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'DynComUnsafe'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'DynComMethodSig'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'DynComInterface'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'DynComType'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'DynWinRTValue'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'WinGUID'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(winrt, 'DynComRawMemory'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(com, 'DynComRawMemory'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(comAbi, 'DynComUnsafe'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(comAbi, 'DynComUnsafeInterface'), false);" +
    "assert.equal(Object.prototype.hasOwnProperty.call(comAbi, 'DynComRawMemory'), false);" +
    "assert.equal(typeof winrt.DynWinRtType, 'function');" +
    "assert.equal(typeof com.DynComVariant, 'function');" +
    "assert.equal(typeof DynComSink, 'function');" +
    "assert.equal(typeof DynComDispatchInvokeResult, 'function');" +
    "assert.equal(typeof getErrorInfo, 'function');" +
    "assert.equal(typeof com.initializeCom, 'function');" +
    "assert.equal(typeof AbiDynCom, 'function');" +
    "assert.equal(typeof __registerComProjection, 'function');" +
    "assert.equal(typeof DynComUnsafe, 'function');" +
    "assert.equal(UnsafeRawMemory, AliasRawMemory);" +
    "assert.equal(typeof unsafeCom.DynComRawMemory, 'function');" +
    "assert.equal(typeof rawCom.DynComRawMemory, 'function');" +
    "assert.equal(typeof rawCom.DynComRawOwnedComPointer, 'function');" +
    "assert.equal(typeof rawCom.DynComRawCleanup, 'function');" +
    "assert.equal(typeof rawCom.DynComRawStructLayout, 'function');" +
    "assert.equal(typeof rawCom.DynComRawUnionLayout, 'function');" +
    "console.log('runtime-entrypoints-ok')"
  const esm = spawnSync(process.execPath, ['--input-type=module', '--eval', esmAssertion], {
    cwd: resolve(process.cwd()),
    encoding: 'utf8',
    windowsHide: true,
  })

  t.is(esm.status, 0, esm.stderr)
  t.regex(esm.stdout, /runtime-entrypoints-ok/)
})

test('package facades exactly partition native exports', (t) => {
  const nativeKeys = moduleKeys(nativeRuntime)
  const win32NativeNames = new Set([
    'win32WindowCreate', 'win32WindowClosed', 'win32WindowClose', 'win32WindowHwnd',
    'win32WindowRegister', 'win32WindowSubscription', 'win32WindowPost',
    'win32WindowRegisterHotKey', 'win32WindowUnregisterHotKey',
    'win32WindowTrackPopupMenu', 'win32LoadIconFromFile',
    'win32ReadClipboardText', 'win32WriteClipboardText', 'win32ClearClipboard',
    'win32ProtectData', 'win32UnprotectData',
    'win32RestoreBitmap', 'win32BitmapRestored',
    'DynWin32',
    'DynWin32Unsafe',
    'DynWin32Callback',
    'win32Bind',
    'win32CarrierKind',
    'win32HandleBits',
    'win32NativeStructAlignment',
    'win32NativeStructBytes',
    'win32NativeStructClone',
    'win32NativeStructFieldNames',
    'win32NativeStructGetField',
    'win32NativeStructGetNestedView',
    'win32NativeStructLength',
    'win32NativeStructReadAnsiField',
    'win32NativeStructReadUtf16Field',
    'win32NativeStructSetField',
    'win32NativeStructWriteAnsiField',
    'win32NativeStructWriteUtf16Field',
    'win32ResourceValue',
    'win32ResourceClosed',
    'win32ResourceBusy',
    'win32ResourceActive',
    'win32ResourceClose',
    'win32FunctionDll',
    'win32FunctionEntryPoint',
    'win32Invoke',
    'win32InvokeU32',
    'win32InvokeScalar',
    'win32InvokeI32',
    'win32InvokeBool32',
    'win32InvokeVoid',
    'win32InvokeWithSubsystem',
    'win32ResultReturnValue',
    'win32ResultOutputs',
    'win32ResultLastError',
    'win32ResultSucceeded',
    'win32CallErrorCleanupFailures',
    'win32CallErrorRetryCleanup',
    'win32SubsystemName',
    'win32SubsystemClosed',
    'win32SubsystemClose',
    'win32OverlappedCancel',
    'win32OverlappedStart',
  ])
  if (typeof nativeRuntime.win32TestCleanupFailure === 'function') {
    win32NativeNames.add('win32TestCleanupFailure')
  }
  t.deepEqual(
    nativeKeys.filter((name) => name.startsWith('win32') || name.startsWith('DynWin32')),
    [...win32NativeNames].sort(),
  )
  const comOnlyExports = new Set([
    'COM_APARTMENT_STA',
    'COM_APARTMENT_MTA',
    'coGetObject',
    'getRunningObjectTable',
    'initializeCom',
    'coUninitialize',
    'enterComApartment',
    'setProxyImpersonation',
    'getErrorInfo',
  ])
  const expectedWinrt = [
    ...nativeKeys.filter(
      (name) =>
        !name.startsWith('DynCom') &&
        !comOnlyExports.has(name) &&
        !win32NativeNames.has(name),
    ),
    'AsyncStatus',
    'DynWinRtImplementationHandle',
    'MutableObjectValueView',
    'ObjectValueView',
    'PropertyType',
    'WINRT_EPOCH_OFFSET_TICKS',
    'WINRT_TICKS_PER_MILLISECOND',
    'WINRT_TICKS_PER_SECOND',
    'WinAppSdkInitializeOptions',
    'WinRtPropertyValue',
    'dateToWinrtDateTime',
    'findWinappsdkBootstrapDll',
    'isTypedPropertyValue',
    'msToWinrtTimeSpan',
    'objectValueView',
    'typedPropertyValue',
    'winrtDateTimeToDate',
    'winrtDateTimeToEpochMs',
    'winrtTimeSpanToMs',
  ].sort()
  const safeComNames = new Set([
    ...comOnlyExports,
    'DynComApartment',
    'DynComDispatchInvokeResult',
    'DynComDispatchParams',
    'DynComAllocation',
    'DynComAudioFormat',
    'DynComExcepInfo',
    'DynComFormatEtc',
    'DynComNativeStruct',
    'DynComNativeStructArray',
    'DynComNativeUnion',
    'DynComOwnedHandle',
    'DynComPropVariant',
    'DynComSafeArray',
    'DynComSink',
    'DynComStatStg',
    'DynComStgMedium',
    'DynComVariant',
    'DynWinRtValue',
    'WinGuid',
  ])
  const abiComNames = new Set([
    ...safeComNames,
    'DynCom',
    'DynComBorrowedCopyPlan',
    'DynComInterface',
    'DynComMethodHandle',
    'DynComMethodSig',
    'DynComType',
  ])
  const rawComOnlyNames = [
    'DynComRaw',
    'DynComRawCleanup',
    'DynComRawMemory',
    'DynComRawOwnedComPointer',
    'DynComRawPointer',
    'DynComRawStructLayout',
    'DynComRawUnionLayout',
  ]
  const unsafeComNames = new Set([
    ...abiComNames,
    'DynComUnsafe',
    'DynComUnsafeInterface',
    ...rawComOnlyNames,
  ])

  const winrtKeys = moduleKeys(winrtCjsRuntime)
  const comKeys = moduleKeys(comCjsRuntime)
  const comAbiKeys = moduleKeys(comAbiCjsRuntime)
  const unsafeComKeys = moduleKeys(unsafeComRuntime)
  const rawComKeys = moduleKeys(rawComRuntime)

  t.deepEqual(winrtKeys, expectedWinrt)
  t.is(typeof winrtRuntime.inspectError, 'function')
  for (const facade of [
    comCjsRuntime, comAbiCjsRuntime, unsafeComRuntime, rawComRuntime, win32Runtime, win32AbiRuntime, unsafeWin32Runtime,
  ]) {
    t.false('inspectError' in facade)
  }
  t.false(winrtKeys.some((name) => name.startsWith('DynCom') || comOnlyExports.has(name)))
  t.deepEqual(
    comKeys,
    [
      ...nativeKeys.filter((name) => safeComNames.has(name)),
      'DynComClsCtx',
      'DynComDispatch',
      'asHandle',
      'asHwnd',
      'projectAs',
    ].sort(),
  )
  t.deepEqual(
    comAbiKeys,
    [
      ...nativeKeys.filter((name) => abiComNames.has(name)),
      'DynComClsCtx',
      'DynComDispatch',
      'asHandle',
      'asHwnd',
      'projectAs',
      '__registerComProjection',
      '__comProjectionIid',
      '__activateAudioInterfaceAsync',
    ].sort(),
  )
  t.false(
    comAbiKeys.some((name) => name.startsWith('DynComUnsafe') || name.startsWith('DynComRaw')),
  )
  t.deepEqual(
    unsafeComKeys,
    [
      ...nativeKeys.filter((name) => unsafeComNames.has(name)),
      'DynComClsCtx',
      'DynComDispatch',
      'asHandle',
      'asHwnd',
      'projectAs',
      '__registerComProjection',
      '__comProjectionIid',
      '__activateAudioInterfaceAsync',
    ].sort(),
  )
  t.deepEqual(rawComKeys, unsafeComKeys)
  t.is(rawComRuntime, unsafeComRuntime)
  const safeWin32Names = [
    'DynWin32',
    'DynWin32CallError',
    'DynWin32NativeStruct',
    'DynWin32OverlappedOperation',
    'DynWin32Resource',
    'DynWin32SubsystemContext',
    'DynWin32Value',
    'DynWinRtValue',
    'asWin32Handle',
    'asWin32Hwnd',
  ]
  const abiWin32Names = [
    ...safeWin32Names, 'DynWin32CallResult', 'DynWin32Function',
  ]
  const unsafeWin32Names = [
    ...abiWin32Names, 'DynWin32Unsafe', 'DynWin32Callback',
  ]
  for (const facade of [
    winrtCjsRuntime,
    comCjsRuntime,
    comAbiCjsRuntime,
    unsafeComRuntime,
    rawComRuntime,
  ]) {
    for (const name of win32NativeNames) {
      t.false(Object.prototype.hasOwnProperty.call(facade, name))
    }
  }
  const win32Keys = moduleKeys(win32CjsRuntime)
  const win32AbiKeys = moduleKeys(win32AbiCjsRuntime)
  const unsafeWin32Keys = moduleKeys(unsafeWin32Runtime)
  const windowHelpers = [
    'DynWin32MessageWindow', 'loword', 'hiword', 'signedLoword', 'signedHiword', 'loadIconFromFile',
    'readClipboardText', 'writeClipboardText', 'clearClipboard',
    'DpapiScope', 'protectData', 'unprotectData',
    'DynWin32SelectedBitmap', 'selectBitmap', 'readBitmapBgra',
  ]
  t.deepEqual(win32Keys, [...safeWin32Names, ...windowHelpers].sort())
  for (const name of windowHelpers) t.false(Object.hasOwn(winrtCjsRuntime, name))
  t.deepEqual(win32AbiKeys, [...abiWin32Names].sort())
  t.deepEqual(unsafeWin32Keys, [...unsafeWin32Names].sort())
  t.false(Object.hasOwn(win32CjsRuntime, 'DynWin32Function'))
  t.true(win32AbiKeys.length < unsafeWin32Keys.length)
  for (const name of safeWin32Names) {
    if (name === 'DynWin32') continue
    t.is(win32CjsRuntime[name], win32AbiCjsRuntime[name])
    t.is(win32AbiCjsRuntime[name], unsafeWin32Runtime[name])
  }
  t.is(win32AbiCjsRuntime.DynWin32Function, unsafeWin32Runtime.DynWin32Function)
  t.is(win32AbiCjsRuntime.DynWin32CallResult, unsafeWin32Runtime.DynWin32CallResult)
  t.false(Object.prototype.hasOwnProperty.call(win32AbiCjsRuntime, 'DynWin32Unsafe'))
  const win32SafeMethods = Object.getOwnPropertyNames(win32CjsRuntime.DynWin32 as object).sort()
  const win32AbiMethods = Object.getOwnPropertyNames(win32AbiCjsRuntime.DynWin32 as object).sort()
  const win32UnsafeMethods = Object.getOwnPropertyNames(unsafeWin32Runtime.DynWin32 as object).sort()
  t.true(win32SafeMethods.length < win32AbiMethods.length)
  t.true(win32AbiMethods.length < win32UnsafeMethods.length)
  for (const method of win32SafeMethods) {
    t.true(win32AbiMethods.includes(method), `DynWin32.${method} must remain on /win32/abi`)
  }
  for (const method of win32AbiMethods) {
    t.true(win32UnsafeMethods.includes(method), `DynWin32.${method} must remain on /win32/unsafe`)
  }
  for (const unsafeOnly of [
    'initializeMapiUtilities',
    'markNativeStructCallResult',
    'prepareNativeStructCall',
  ]) {
    t.false(win32SafeMethods.includes(unsafeOnly))
    t.false(win32AbiMethods.includes(unsafeOnly))
    t.true(win32UnsafeMethods.includes(unsafeOnly))
  }

  t.is(winrtCjsRuntime.WinGuid, comCjsRuntime.WinGuid)
  t.is(comCjsRuntime.initializeCom, comAbiCjsRuntime.initializeCom)
  t.is(comCjsRuntime.projectAs, comAbiCjsRuntime.projectAs)
  t.is(comCjsRuntime.DynComDispatch, comAbiCjsRuntime.DynComDispatch)
  t.is(comCjsRuntime.getErrorInfo, comAbiCjsRuntime.getErrorInfo)
  t.is(comCjsRuntime.coGetObject, comAbiCjsRuntime.coGetObject)
  t.is(comCjsRuntime.getRunningObjectTable, comAbiCjsRuntime.getRunningObjectTable)
  t.is(typeof DynCom.coGetObject, 'function')
  t.is(typeof DynCom.getRunningObjectTable, 'function')
  t.is(comCjsRuntime.DynComSink, comAbiCjsRuntime.DynComSink)
  t.is(comCjsRuntime.DynComDispatchInvokeResult, comAbiCjsRuntime.DynComDispatchInvokeResult)
  t.false(Object.prototype.hasOwnProperty.call(winrtCjsRuntime, 'projectAs'))
  t.false(Object.prototype.hasOwnProperty.call(comCjsRuntime, '__registerComProjection'))
  t.false(Object.prototype.hasOwnProperty.call(comCjsRuntime, 'DynWinRTValue'))
  t.false(Object.prototype.hasOwnProperty.call(comCjsRuntime, 'WinGUID'))
  t.false(Object.prototype.hasOwnProperty.call(comAbiCjsRuntime, 'DynWinRTValue'))
  t.false(Object.prototype.hasOwnProperty.call(comAbiCjsRuntime, 'WinGUID'))
  t.false(Object.prototype.hasOwnProperty.call(unsafeComRuntime, 'DynWinRTValue'))
  t.false(Object.prototype.hasOwnProperty.call(unsafeComRuntime, 'WinGUID'))
  for (const name of comKeys) {
    t.true(comAbiKeys.includes(name), `${name} must remain available from /com/abi`)
  }
  for (const name of comAbiKeys) {
    t.true(unsafeComKeys.includes(name), `${name} must remain available from /com/unsafe`)
  }
  for (const name of unsafeComKeys) {
    t.true(rawComKeys.includes(name), `${name} must remain available from /com/unsafe/raw`)
  }
  t.true(comKeys.length < comAbiKeys.length)
  t.true(comAbiKeys.length < unsafeComKeys.length)
})

test('flat Win32 is isolated and raw addresses require the unsafe entrypoint', (t) => {
  for (const facade of [winrtRuntime, comRuntime, comAbiRuntime]) {
    t.false(Object.prototype.hasOwnProperty.call(facade, 'DynWin32'))
  }
  t.false(Object.prototype.hasOwnProperty.call(win32Runtime, 'DynWin32Unsafe'))
  t.false(Object.prototype.hasOwnProperty.call(win32Runtime, 'DynWin32Function'))
  t.false(Object.prototype.hasOwnProperty.call(win32Runtime, 'DynWin32CallResult'))
  t.false(Object.prototype.hasOwnProperty.call(win32Runtime.DynWin32, 'createNativeStruct'))
  t.false(Object.prototype.hasOwnProperty.call(win32Runtime.DynWin32, 'initializeMapiUtilities'))
  t.false(Object.prototype.hasOwnProperty.call(win32AbiRuntime, 'DynWin32Unsafe'))
  t.is(typeof win32AbiRuntime.DynWin32Function, 'function')
  t.is(typeof win32AbiRuntime.DynWin32CallResult, 'function')
  t.is(typeof win32AbiRuntime.DynWin32.createNativeStruct, 'function')
  t.false(Object.prototype.hasOwnProperty.call(win32AbiRuntime.DynWin32, 'initializeMapiUtilities'))
  t.false(Object.prototype.hasOwnProperty.call(win32AbiRuntime.DynWin32, 'markNativeStructCallResult'))
  t.false(Object.prototype.hasOwnProperty.call(win32AbiRuntime.DynWin32, 'prepareNativeStructCall'))
  t.is(typeof DynWin32.dataPointer, 'function')
  t.is(typeof win32Runtime.DynWin32Value, 'function')
  t.throws(() => DynWin32.dataPointer(0x1234n as never), { message: /arbitrary numeric addresses/ })
  const pointer = DynWin32.dataPointer(Buffer.alloc(4))
  t.throws(() => DynWin32.toBigint(pointer), { message: /not a 64-bit integer/ })
  t.truthy(DynWin32Unsafe.pointerAddress(pointer))
  t.truthy(DynWin32Unsafe.pointer(0x1234n))
  t.truthy(DynWin32.handle(null, true))
  t.throws(() => DynWin32.handle(null), { message: /explicitly nullable/ })
  t.throws(() => DynWin32.dataPointer(Buffer.alloc(0)), { message: /non-empty backing storage/ })
  t.truthy(DynWin32.dataPointer(Buffer.alloc(0), true))

  const cjsCheck =
    "const assert = require('node:assert/strict');" +
    "const safe = require('@microsoft/dynwinrt/win32');" +
    "const abi = require('@microsoft/dynwinrt/win32/abi');" +
    "const unsafe = require('@microsoft/dynwinrt/win32/unsafe');" +
    "assert.equal(Object.hasOwn(safe, 'DynWin32Function'), false);" +
    "assert.equal(Object.hasOwn(safe, 'DynWin32Unsafe'), false);" +
    "assert.equal(Object.hasOwn(abi, 'DynWin32Unsafe'), false);" +
    "assert.equal(Object.hasOwn(abi.DynWin32, 'initializeMapiUtilities'), false);" +
    "assert.equal(Object.hasOwn(abi.DynWin32, 'markNativeStructCallResult'), false);" +
    "assert.equal(Object.hasOwn(abi.DynWin32, 'prepareNativeStructCall'), false);" +
    "assert.equal(typeof abi.DynWin32.createNativeStruct, 'function');" +
    "assert.equal(typeof abi.DynWin32Function.bind, 'function');" +
    "assert.equal(abi.DynWin32Resource, safe.DynWin32Resource);" +
    "assert.equal(abi.DynWin32Resource, unsafe.DynWin32Resource);" +
    "assert.equal(abi.DynWin32Function, unsafe.DynWin32Function);" +
    "assert.equal(typeof unsafe.DynWin32Unsafe.pointer, 'function');" +
    "console.log('win32-3layer-cjs-ok')"
  const cjs = spawnSync(process.execPath, ['--eval', cjsCheck], {
    cwd: resolve(process.cwd()),
    encoding: 'utf8',
    windowsHide: true,
  })
  t.is(cjs.status, 0, cjs.stderr)
  t.regex(cjs.stdout, /win32-3layer-cjs-ok/)

  const esmCheck =
    "import assert from 'node:assert/strict';" +
    "import * as safe from '@microsoft/dynwinrt/win32';" +
    "import * as abi from '@microsoft/dynwinrt/win32/abi';" +
    "import { DynWin32 as AbiDynWin32, DynWin32Function as AbiDynWin32Function, DynWin32CallResult } from '@microsoft/dynwinrt/win32/abi';" +
    "import * as unsafe from '@microsoft/dynwinrt/win32/unsafe';" +
    "assert.equal(Object.hasOwn(safe, 'DynWin32Function'), false);" +
    "assert.equal(Object.hasOwn(abi, 'DynWin32Unsafe'), false);" +
    "assert.equal(Object.hasOwn(AbiDynWin32, 'initializeMapiUtilities'), false);" +
    "assert.equal(Object.hasOwn(AbiDynWin32, 'markNativeStructCallResult'), false);" +
    "assert.equal(Object.hasOwn(AbiDynWin32, 'prepareNativeStructCall'), false);" +
    "assert.equal(typeof AbiDynWin32.createNativeStruct, 'function');" +
    "assert.equal(AbiDynWin32Function, unsafe.DynWin32Function);" +
    "assert.equal(DynWin32CallResult, unsafe.DynWin32CallResult);" +
    "assert.equal(abi.DynWin32Resource, safe.DynWin32Resource);" +
    "console.log('win32-3layer-esm-ok')"
  const esm = spawnSync(process.execPath, ['--input-type=module', '--eval', esmCheck], {
    cwd: resolve(process.cwd()),
    encoding: 'utf8',
    windowsHide: true,
  })
  t.is(esm.status, 0, esm.stderr)
  t.regex(esm.stdout, /win32-3layer-esm-ok/)
})

test('flat Win32 immutable plans validate ABI before native dispatch', (t) => {
  const mulDiv = DynWin32Function.bind({
    dll: 'kernel32.dll', entryPoint: 'MulDiv',
    parameters: Array.from({ length: 3 }, () => ({ type: 'i32', direction: 'in' })),
    returnType: 'i32', successRule: 'always', captureLastError: false,
  })
  const call = mulDiv.invoke([DynWin32.i32(100), DynWin32.i32(3), DynWin32.i32(2)])
  t.is(DynWin32.toNumber(call.returnValue!), 150)
  t.deepEqual(call.outputs, [])
  t.throws(() => call.outputs, { message: /already consumed/ })
  t.throws(() => mulDiv.invoke([DynWin32.u32(100), DynWin32.i32(3), DynWin32.i32(2)]), {
    message: /does not match I32/,
  })
  const consuming = DynWin32Function.bind({
    dll: 'advapi32.dll', entryPoint: 'RegCloseKey',
    parameters: [{ type: 'handle', direction: 'in', consumesResource: true, resourceCleanup: 'regCloseKey' }],
    returnType: 'i32', successRule: 'zero',
  })
  t.throws(() => consuming.invoke([DynWin32.handle(0x80000002n)]), { message: /managed resource object/ })
})

test('flat Win32 native aggregate storage is aligned and exactly identified', (t) => {
  const layout = { size: 8, alignment: 4, fields: [] }
  const descriptor = JSON.stringify({ name: 'Tests.POINT', kind: 'struct', x86: layout, x64: layout, arm64: layout })
  const bytes = Buffer.from([1, 0, 0, 0, 2, 0, 0, 0])
  const point = DynWin32.createNativeStruct(descriptor, bytes)
  t.is(point.length, 8)
  t.deepEqual(point.bytes, bytes)
  t.truthy(DynWin32.nativeStruct(point, descriptor))
  t.throws(() => DynWin32.nativeStruct(point, descriptor.replace('POINT', 'SIZE')), { message: /type mismatch/ })
  const huge = { size: 16 * 1024 * 1024 + 8, alignment: 8, fields: [] }
  t.throws(() => DynWin32.createNativeStruct(JSON.stringify({
    name: 'Tests.HUGE', kind: 'struct', x86: huge, x64: huge, arm64: huge,
  })), { message: /safety limit/ })
  t.throws(() => DynWin32.createNativeStruct(`${descriptor}${' '.repeat(1024 * 1024)}`), { message: /descriptor exceeds/ })
})

test('flat Win32 multi-strings retain double-NUL ownership', (t) => {
  t.truthy(DynWin32.wideMultiString(['en-US', 'fr-FR']))
  t.truthy(DynWin32.ansiMultiString(['alpha', 'beta']))
  t.throws(() => DynWin32.wideMultiString(Buffer.from([65, 0, 0, 0])), { message: /two NUL code units/ })
  t.throws(() => DynWin32.ansiMultiString(Buffer.from([65, 0])), { message: /two NUL bytes/ })
  t.truthy(DynWin32.wideMultiString(Buffer.from([65, 0, 0, 0, 0, 0])))
  t.truthy(DynWin32.ansiMultiString(Buffer.from([65, 0, 0])))
})

test('flat Win32 subsystem contexts enforce kind and close state', (t) => {
  const winsock = DynWin32.initializeWinsock()
  t.is(winsock.subsystem, 'winsock')
  t.false(winsock.closed)
  t.notThrows(() => DynWin32.requireSubsystem(winsock, 'winsock'))
  t.throws(() => DynWin32.requireSubsystem(winsock, 'gdiplus'), { message: /received winsock/ })
  winsock.close()
  t.true(winsock.closed)
  t.throws(() => DynWin32.requireSubsystem(winsock, 'winsock'), { message: /context is closed/ })
  t.notThrows(() => winsock.close())
  const gdiplus = DynWin32.initializeGdiPlus()
  t.notThrows(() => DynWin32.requireSubsystem(gdiplus, 'gdiplus'))
  gdiplus.close()
  t.is(typeof DynWin32.initializeMapiUtilities, 'function')
})

test('flat Win32 pointer-bearing aggregates retain safe field owners', (t) => {
  const layout = (wide: boolean) => ({
    size: wide ? 24 : 12, alignment: wide ? 8 : 4,
    fields: [
      { name: 'nLength', offset: 0, count: 1, type: { kind: 'u32' } },
      { name: 'lpSecurityDescriptor', offset: wide ? 8 : 4, count: 1, type: { kind: 'pointer' } },
      { name: 'bInheritHandle', offset: wide ? 16 : 8, count: 1, type: { kind: 'i32' } },
    ],
  })
  const descriptor = JSON.stringify({
    name: 'Windows.Win32.Security.SECURITY_ATTRIBUTES', kind: 'struct',
    x86: layout(false), x64: layout(true), arm64: layout(true),
  })
  t.throws(() => DynWin32.createNativeStruct(descriptor, Buffer.alloc(24)), { message: /raw bytes/ })
  const attributes = DynWin32.createNativeStruct(descriptor)
  DynWin32.setNativeStructU32(attributes, descriptor, 'nLength', attributes.length)
  DynWin32.setNativeStructBool32(attributes, descriptor, 'bInheritHandle', true)
  const storage = new Uint8Array(20)
  DynWin32.setNativeStructPointer(attributes, descriptor, 'lpSecurityDescriptor', DynWin32.dataPointer(storage))
  t.throws(() => attributes.bytes, { message: /unavailable/ })
  t.throws(() => DynWin32.setNativeStructPointer(
    attributes, descriptor, 'lpSecurityDescriptor', DynWin32Unsafe.pointer(0x1234n),
  ), { message: /retained Buffer or string storage/ })
  const aggregate = DynWin32.nativeStruct(attributes, descriptor)
  structuredClone(storage.buffer, { transfer: [storage.buffer] })
  const noArgs = DynWin32Function.bind({
    dll: 'kernel32.dll', entryPoint: 'GetLastError', parameters: [], returnType: 'u32',
  })
  t.throws(() => noArgs.invoke([aggregate]), { message: /detached/ })
  const create = DynWin32Function.bind({
    dll: 'kernel32.dll', entryPoint: 'CreateEventW',
    parameters: [
      { type: 'pointer', direction: 'in', pointeeDescriptor: descriptor },
      { type: 'bool32', direction: 'in' },
      { type: 'bool32', direction: 'in' },
      { type: 'pointer', direction: 'in', nullable: true },
    ],
    returnType: 'handle', returnCleanup: 'closeHandle', successRule: 'nonnull',
  })
  const args = [aggregate, DynWin32.bool32(true), DynWin32.bool32(false), DynWin32.nullPointer()]
  t.throws(() => create.invoke(args), { message: /detached/ })
  DynWin32.setNativeStructPointer(attributes, descriptor, 'lpSecurityDescriptor', DynWin32.nullPointer())
  const result = create.invoke(args)
  t.true(result.succeeded)
  const event = DynWin32.toResource(result.returnValue!)!
  try {
    const alias = DynWin32.toResource(DynWin32.handle(event))!
    alias.close()
    t.true(event.closed)
    t.true(alias.closed)
  } finally {
    event.close()
  }
})

test('FORMATETC and STGMEDIUM validate formats and medium-specific access', (t) => {
  const format = DynComFormatEtc.hglobal(13)
  t.is(format.clipboardFormat, 13)
  t.is(format.aspect, 1)
  t.is(format.index, -1)
  t.is(format.tymed, 1)

  const medium = DynComStgMedium.hglobal(Buffer.from([1, 2, 3, 4]))
  t.is(medium.tymed, 1)
  t.deepEqual(medium.toBuffer(), Buffer.from([1, 2, 3, 4]))
  t.throws(() => medium.filePath(), { message: /TYMED_FILE/ })
  t.throws(() => medium.toStream(), { message: /TYMED_ISTREAM/ })
  t.is(DynComFormatEtc.file(13).tymed, 2)
  t.is(DynComFormatEtc.stream(13, 4, 7).tymed, 4)
  t.throws(() => DynComFormatEtc.file(13, 3), { message: /DVASPECT/ })
  t.throws(() => DynComFormatEtc.stream(13, 1, 1.5), { message: /i32/ })
  t.throws(() => DynComStgMedium.fromOwnedFile('relative.bin'), { message: /absolute/ })
  t.throws(() => DynComStgMedium.fromOwnedFile(resolve('invalid\ud800.bin')), { message: /UTF-16/ })
  t.throws(() => DynComStgMedium.fromStream(DynCom.i32(4)), { message: /apartment-bound/ })
  t.throws(() => DynComFormatEtc.hglobal(0), { message: /non-zero/ })
  t.throws(() => DynComFormatEtc.hglobal(0x1_0000), { message: /u16/ })
  t.throws(() => DynComFormatEtc.hglobal(13, 3), { message: /DVASPECT/ })
  t.throws(() => DynComFormatEtc.hglobal(13, 16), { message: /DVASPECT/ })
  t.throws(() => DynComStgMedium.hglobal(Buffer.alloc(0)), { message: /at least one byte/ })
})

test('a TYMED_FILE carrier shares ownership until the last medium is disposed', (t) => {
  const directory = mkdtempSync(resolve('target-medium-'))
  const path = join(directory, '転送.bin')
  try {
    writeFileSync(path, 'file payload')
    const file = DynComStgMedium.fromOwnedFile(path)
    const carrier = DynCom.stgMedium(file)
    file.release()
    t.throws(() => DynCom.stgMedium(file), { message: /released/ })
    const copy = DynCom.takeStgMedium(carrier)
    carrier.release()
    t.is(copy.filePath(), path)
    t.throws(() => copy.toBuffer(), { message: /TYMED_HGLOBAL/ })
    t.is(readFileSync(path, 'utf8'), 'file payload')
    copy.dispose()
    copy.release()
    t.false(existsSync(path))
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
})

test('WAVEFORMATEX values preserve validated variable-length audio formats', (t) => {
  const pcm = DynComAudioFormat.pcm(2, 48_000, 16)
  t.is(pcm.formatTag, 1)
  t.is(pcm.channels, 2)
  t.is(pcm.samplesPerSecond, 48_000)
  t.is(pcm.averageBytesPerSecond, 192_000)
  t.is(pcm.blockAlign, 4)
  t.is(pcm.bitsPerSample, 16)
  t.deepEqual(pcm.extraData, Buffer.alloc(0))
  t.is(pcm.toBuffer().length, 18)
  t.deepEqual(DynComAudioFormat.fromBuffer(pcm.toBuffer()).toBuffer(), pcm.toBuffer())

  const extensible = DynComAudioFormat.waveFormatEx(
    0xfffe,
    2,
    48_000,
    192_000,
    4,
    16,
    Buffer.alloc(22),
  )
  t.is(extensible.formatTag, 0xfffe)
  t.is(extensible.extraData.length, 22)
  t.throws(() => DynComAudioFormat.pcm(2, 48_000, 12), { message: /multiple of eight/ })
  t.throws(() => DynComAudioFormat.fromBuffer(Buffer.alloc(17)), { message: /18-byte header/ })
  t.throws(
    () => DynComAudioFormat.waveFormatEx(0xfffe, 2, 48_000, 192_000, 4, 16, Buffer.alloc(21)),
    { message: /22 extension bytes/ },
  )
})

test('raw COM memory and pointers expose checked owner-retaining primitives', (t) => {
  const pointerSize = DynComRaw.pointerSize()
  t.true(pointerSize === 4 || pointerSize === 8)
  t.throws(() => DynComRawMemory.allocate(0), { message: /greater than zero/ })
  t.throws(() => DynComRawMemory.allocate(8, 3), { message: /power of two/ })

  const memory = DynComRawMemory.allocate(64, 16)
  t.is(memory.size, 64n)
  t.is(memory.alignment, 16n)
  t.false(memory.released)
  t.deepEqual(memory.readBytes(0, 64), Buffer.alloc(64))

  memory.writeBytes(0, Buffer.from([1, 2, 3, 4]))
  t.deepEqual(memory.readBytes(0, 4), Buffer.from([1, 2, 3, 4]))
  memory.writeI8(0, -128)
  memory.writeU16(1, 65535)
  memory.writeI32(3, -123456)
  memory.writeU64(7, 2n ** 64n - 1n)
  memory.writeF32(15, 1.25)
  memory.writeF64(19, -9.5)
  t.is(memory.readI8(0), -128)
  t.is(memory.readU16(1), 65535)
  t.is(memory.readI32(3), -123456)
  t.is(memory.readU64(7), 2n ** 64n - 1n)
  t.is(memory.readF32(15), 1.25)
  t.is(memory.readF64(19), -9.5)

  const external = DynComRawPointer.fromAddress(0x1234n)
  t.is(external.address, 0x1234n)
  t.false(external.isNull)
  t.throws(() => external.offset(1), { message: /owned raw-memory pointer/ })
  t.true(DynComRawPointer.null().isNull)

  memory.writePointer(32, external)
  const read = memory.readPointer(32)
  t.is(read.address, 0x1234n)
  t.throws(() => read.offset(1), { message: /owned raw-memory pointer/ })

  const owned = memory.pointer(40)
  t.is(owned.offset(8).address, owned.address + 8n)
  t.truthy(owned.toValue())
  t.throws(() => memory.readU32(62), { message: /exceeds allocation size/ })

  const externalView = DynComRawMemory.fromUnsafePointer(memory.pointer(), 64, 16)
  externalView.writeU32(52, 0x12345678)
  t.is(memory.readU32(52), 0x12345678)
  externalView.release()
  t.true(externalView.released)
  t.is(memory.readU32(52), 0x12345678)
  const addressView = DynComRawMemory.fromUnsafeAddress(memory.pointer().address, 64, 16)
  t.is(addressView.readU32(52), 0x12345678)
  addressView.release()
  t.throws(() => DynComRawMemory.fromUnsafeAddress(0n, 1, 1), {
    message: /non-null address/,
  })
  t.throws(() => DynComRawMemory.fromUnsafeAddress(memory.pointer().address + 1n, 8, 8), {
    message: /aligned/,
  })

  memory.release()
  memory.release()
  t.true(memory.released)
  t.throws(() => owned.toValue(), { message: /released/ })
})

test('raw bounded views use memmove semantics for overlapping Buffers', (t) => {
  const bytes = Buffer.from([0, 1, 2, 3, 4, 5, 6, 7])
  const pointerValue = DynCom.pointer(bytes)
  const view = DynComRawMemory.fromUnsafeAddress(
    DynCom.asPointerBigint(pointerValue),
    bytes.length,
    1,
  )
  try {
    view.writeBytes(2, bytes.subarray(0, 6))
    t.deepEqual(bytes, Buffer.from([0, 1, 0, 1, 2, 3, 4, 5]))

    bytes.set([0, 1, 2, 3, 4, 5, 6, 7])
    view.writeBytes(0, bytes.subarray(2, 8))
    t.deepEqual(bytes, Buffer.from([2, 3, 4, 5, 6, 7, 6, 7]))
  } finally {
    view.release()
    pointerValue.release()
  }
})

test('raw aggregate descriptors expose validated struct and closed by-value union ABI', (t) => {
  const architecture = {
    size: 8,
    alignment: 4,
    fields: [
      { name: 'first', offset: 0, count: 1, type: { kind: 'u32' } },
      { name: 'values', offset: 4, count: 2, type: { kind: 'u16' } },
    ],
  }
  const descriptor = JSON.stringify({
    name: 'Tests.JsRawAggregate',
    x86: architecture,
    x64: architecture,
    arm64: architecture,
  })

  const layout = DynComRawStructLayout.fromDescriptor(descriptor)
  t.is(layout.qualifiedName, 'Tests.JsRawAggregate')
  t.is(layout.size, 8n)
  t.is(layout.alignment, 4n)
  t.is(layout.descriptor, descriptor)
  t.truthy(layout.byValueType())
  t.truthy(layout.pointerType())
  t.truthy(layout.pointerType(true))
  const value = layout.createValue(Buffer.from([1, 0, 0, 0, 2, 0, 3, 0]))
  t.deepEqual(layout.readValueBytes(value), Buffer.from([1, 0, 0, 0, 2, 0, 3, 0]))

  const unionDescriptor = JSON.stringify({
    name: 'Tests.JsRawUnion',
    x86: {
      size: 8,
      alignment: 8,
      complete: true,
      fields: [{ name: 'integer', count: 1, type: { kind: 'u64' } }],
    },
    x64: {
      size: 8,
      alignment: 8,
      complete: true,
      fields: [{ name: 'integer', count: 1, type: { kind: 'u64' } }],
    },
    arm64: {
      size: 8,
      alignment: 8,
      complete: true,
      fields: [{ name: 'integer', count: 1, type: { kind: 'u64' } }],
    },
  })
  const union = DynComRawUnionLayout.fromDescriptor(unionDescriptor)
  t.is(union.qualifiedName, 'Tests.JsRawUnion')
  t.truthy(union.pointerType())
  if (process.arch === 'arm64') {
    t.throws(() => union.byValueType(), { message: /Raw ARM64 by-value unions are compile-validated but disabled/ })
  } else {
    t.truthy(union.byValueType())
  }
  const unionBytes = Buffer.alloc(8)
  unionBytes.writeBigUInt64LE(42n)
  const unionValue = union.createValue('integer', unionBytes)
  t.is(union.readValueBytes(unionValue).length, 8)
})

test('raw aggregate capability cannot enter semantic or callback APIs', (t) => {
  const architecture = {
    size: 8,
    alignment: 8,
    fields: [
      {
        name: 'value',
        offset: 0,
        count: 1,
        type: {
          kind: 'union',
          name: 'Tests.JsCapabilityUnion',
          layout: {
            size: 8,
            alignment: 8,
            complete: true,
            fields: [{ name: 'integer', count: 1, type: { kind: 'u64' } }],
          },
        },
      },
    ],
  }
  const descriptor = JSON.stringify({
    name: 'Tests.JsStructWithUnion',
    x86: architecture,
    x64: architecture,
    arm64: architecture,
  })

  t.throws(() => DynCom.nativeStructType(descriptor), { message: /contains a union/ })
  t.throws(() => DynCom.nativeStructPointerType(descriptor), { message: /contains a union/ })

  const nestedUnionDescriptor = JSON.stringify({
    name: 'Tests.JsNestedUnion',
    x86: {
      size: 8,
      alignment: 8,
      complete: true,
      fields: [{ name: 'nested', count: 1, type: architecture.fields[0].type }],
    },
    x64: {
      size: 8,
      alignment: 8,
      complete: true,
      fields: [{ name: 'nested', count: 1, type: architecture.fields[0].type }],
    },
    arm64: {
      size: 8,
      alignment: 8,
      complete: true,
      fields: [{ name: 'nested', count: 1, type: architecture.fields[0].type }],
    },
  })
  t.throws(() => DynCom.nativeUnionPointerType(nestedUnionDescriptor), {
    message: /nested union.*unsafe\/raw/,
  })
  t.throws(() => DynCom.createNativeUnion(nestedUnionDescriptor, 'nested'), {
    message: /nested union.*unsafe\/raw/,
  })
  t.truthy(DynComRawUnionLayout.fromDescriptor(nestedUnionDescriptor).pointerType())

  const nestedPodArchitecture = {
    size: 8,
    alignment: 4,
    complete: true,
    fields: [
      {
        name: 'pod',
        count: 1,
        type: {
          kind: 'struct',
          name: 'Tests.JsNestedPod',
          layout: {
            size: 8,
            alignment: 4,
            fields: [
              { name: 'first', offset: 0, count: 1, type: { kind: 'u32' } },
              { name: 'second', offset: 4, count: 1, type: { kind: 'u32' } },
            ],
          },
        },
      },
    ],
  }
  const nestedPodDescriptor = JSON.stringify({
    name: 'Tests.JsUnionWithNestedPod',
    x86: nestedPodArchitecture,
    x64: nestedPodArchitecture,
    arm64: nestedPodArchitecture,
  })
  t.truthy(DynCom.nativeUnionPointerType(nestedPodDescriptor))
  t.is(DynCom.createNativeUnion(nestedPodDescriptor, 'pod').bytes.length, 8)

  const raw = DynComRawStructLayout.fromDescriptor(descriptor)
  t.truthy(raw.pointerType())
  const rawCallbackType = (() => {
    if (process.arch === 'arm64') {
      t.throws(() => raw.byValueType(), { message: /Raw ARM64 by-value unions are compile-validated but disabled/ })
      const podArchitecture = {
        size: 8,
        alignment: 4,
        fields: [
          { name: 'first', offset: 0, count: 1, type: { kind: 'u32' } },
          { name: 'second', offset: 4, count: 1, type: { kind: 'u32' } },
        ],
      }
      return DynComRawStructLayout.fromDescriptor(
        JSON.stringify({
          name: 'Tests.JsRawPodCallbackRejected',
          x86: podArchitecture,
          x64: podArchitecture,
          arm64: podArchitecture,
        }),
      ).byValueType()
    }
    return raw.byValueType()
  })()
  const callbackInterface = DynCom.registerIUnknownInterface(
    'Tests.IJsRawAggregateCallbackRejected',
    WinGuid.parse('34ce63e7-3f27-47b4-8f5d-e76c22dcb24b'),
  ).addMethod('Invoke', new DynComMethodSig().addIn(rawCallbackType))
  t.throws(() => DynCom.createIUnknownSink(callbackInterface, () => 0), {
    message: /callback ABI/,
  })

  const reviewDescriptor = JSON.parse(descriptor) as {
    x86: Record<string, unknown>
    x64: Record<string, unknown>
    arm64: Record<string, unknown>
  }
  for (const architectureName of ['x86', 'x64', 'arm64'] as const) {
    reviewDescriptor[architectureName].packed = true
    reviewDescriptor[architectureName].opaque = true
    reviewDescriptor[architectureName].nontrivial = true
  }
  const pointerOnly = DynComRawStructLayout.fromDescriptor(JSON.stringify(reviewDescriptor))
  t.truthy(pointerOnly.pointerType())
  t.throws(() => pointerOnly.byValueType(), { message: /unsupported ABI marker/ })
})

test('raw COM pointer bridge preserves explicit ownership states', (t) => {
  roInitialize(1)
  const iid = WinGuid.parse('00000035-0000-0000-c000-000000000046')
  const managed = DynWinRtValue.activationFactory('Windows.Foundation.Uri')
  const borrowed = DynComRawPointer.fromManagedBorrowed(managed)
  const owner = DynComRawOwnedComPointer.queryInterface(managed, iid)
  try {
    t.false(borrowed.isNull)
    t.is(typeof borrowed.address, 'bigint')
    t.is(typeof owner.address, 'bigint')
    t.false(owner.released)
    t.is(owner.pointer().address, owner.address)

    const view = owner.query(iid)
    view.release()
    t.true(view.released)

    const transferOwner = DynComRawOwnedComPointer.addRef(managed)
    const slot = DynComRawMemory.allocate(DynComRaw.pointerSize(), DynComRaw.pointerSize())
    transferOwner.transferTo(slot)
    t.true(transferOwner.released)
    const assumed = DynComRawOwnedComPointer.assumeTransferred(slot.readPointer(0), iid)
    assumed.release()
    slot.release()

    const detached = owner.detach()
    t.true(owner.released)
    t.throws(() => owner.detach(), { message: /consumed or released/ })
    const adopted = DynComRawOwnedComPointer.adoptTransferred(detached, iid)
    const managedAgain = adopted.intoManaged(iid)
    try {
      t.true(adopted.released)
      t.throws(() => DynComRawOwnedComPointer.adoptTransferred(detached), {
        message: /consumed/,
      })
    } finally {
      managedAgain.release()
    }
  } finally {
    managed.release()
  }

  const cleanupMethods = [
    DynComRawCleanup.coTaskMemFree,
    DynComRawCleanup.localFree,
    DynComRawCleanup.globalFree,
    DynComRawCleanup.sysFreeString,
    DynComRawCleanup.safeArrayDestroy,
    DynComRawCleanup.variantClear,
    DynComRawCleanup.propVariantClear,
    DynComRawCleanup.releaseStgMedium,
    DynComRawCleanup.closeHandle,
    DynComRawCleanup.destroyIcon,
    DynComRawCleanup.deleteObject,
  ]
  t.true(cleanupMethods.every((method) => typeof method === 'function'))
})

test('published declarations have balanced comments without Rust raw string markers', (t) => {
  const dist = fileURLToPath(new URL('../dist/', import.meta.url))
  const files = readdirSync(dist).filter((name) => name.endsWith('.d.ts'))
  t.true(files.includes('index.d.ts'))
  for (const file of files) {
    const text = readFileSync(join(dist, file), 'utf8')
    t.notRegex(text, /^\s*\*\s*r#*"/m, file)
    t.notRegex(text, /^\s*\/\*\*\s*r#*"|"#+\s*(?:\*\/)?$/m, file)
    let inComment = false
    for (const [token] of text.matchAll(/\/\*|\*\//g)) {
      t.is(inComment, token === '*/', file)
      inComment = token === '/*'
    }
    t.false(inComment, file)
  }
})

test('raw COM declarations do not leak into safe or ABI declaration facades', (t) => {
  for (const name of ['winrt.d.ts', 'com.d.ts', 'com-abi.d.ts']) {
    const declaration = readFileSync(
      fileURLToPath(new URL(`../dist/${name}`, import.meta.url)),
      'utf8',
    )
    t.notRegex(declaration, /DynComRaw(?:Memory|Pointer)?/)
    t.notRegex(declaration, /DynComUnsafe/)
  }
  const unsafeDeclaration = readFileSync(
    fileURLToPath(new URL('../dist/com-unsafe.d.ts', import.meta.url)),
    'utf8',
  )
  t.regex(unsafeDeclaration, /DynComRawMemory/)
  t.regex(unsafeDeclaration, /DynComRawPointer/)
  t.regex(unsafeDeclaration, /DynComRawStructLayout/)
  t.regex(unsafeDeclaration, /DynComRawUnionLayout/)
  t.regex(unsafeDeclaration, /DynComRawOwnedComPointer/)
  t.regex(unsafeDeclaration, /DynComRawCleanup/)
  t.is((unsafeDeclaration.match(/private constructor\(\)/g) ?? []).length, 7)

  const rawDeclaration = readFileSync(
    fileURLToPath(new URL('../dist/com-unsafe-raw.d.ts', import.meta.url)),
    'utf8',
  )
  t.regex(rawDeclaration, /export \* from '\.\/com-unsafe\.js'/)
})

test('COM allocation declaration is opaque and non-constructible', (t) => {
  const declaration = readFileSync(
    fileURLToPath(new URL('../dist/com.d.ts', import.meta.url)),
    'utf8',
  )
  t.regex(declaration, /export interface DynComAllocation/)
  t.notRegex(declaration, /export \{[^}]*DynComAllocation[^}]*\} from/)
})

test('WinRT root facade exposes usable native primitives', (t) => {
  t.truthy(winrtRuntime.DynWinRtType.i32())
  t.is(winrtRuntime.DynWinRtValue.i32(1).toNumber(), 1)
  t.is(winrtRuntime.DynWinRtValue.hstring('root-smoke').toString(), 'root-smoke')
  t.regex(
    winrtRuntime.WinGuid.parse('00000000-0000-0000-c000-000000000046').toString(),
    /00000000-0000-0000-c000-000000000046/i,
  )
  t.is(typeof winrtRuntime.hasPackageIdentity(), 'boolean')
  t.is(typeof winrtRuntime.roInitialize, 'function')
})

test('Classic COM raw ABI access requires the explicit unsafe entrypoint', (t) => {
  const iid = WinGuid.parse('00000000-0000-0000-c000-000000000046')
  t.is(typeof DynCom.projectWinRtAsync, 'function')
  const raw = DynComUnsafe.registerIUnknownInterface('Unsafe.IUnknown', iid).addMethodAt(
    3,
    'Raw',
    new DynComMethodSig().addOut(DynComUnsafe.unclassifiedPointerType()),
  )

  t.truthy(raw.method(3))
  t.is(typeof (raw as unknown as { addMethod?: unknown }).addMethod, 'undefined')
  t.truthy(DynComUnsafe.ownedComOutputType())
  t.truthy(DynComUnsafe.coTaskMemOutputType())
  t.truthy(DynComUnsafe.bstrOutputType())
  t.truthy(DynComUnsafe.borrowedHandleOutputType())
  t.true(DynComUnsafe.adoptOwnedComPointer(0n, iid).isNull())
  t.true(DynComUnsafe.borrowComPointer(0n, iid).isNull())
  t.throws(
    () =>
      (DynComUnsafe.adoptOwnedComPointer as unknown as (value: Buffer, iid: WinGuid) => unknown)(Buffer.alloc(8), iid),
    { message: /numeric pointer bits/ },
  )
})

test('DynCom rejects invalid WinRT async result signatures', (t) => {
  const invalidAsyncType = DynWinRtType.iAsyncOperation(
    DynWinRtType.arrayType(DynWinRtType.i32()),
  )

  const error = t.throws(() =>
    DynCom.projectWinRtAsync(DynWinRtValue.nullValue(), invalidAsyncType),
  )
  t.regex(error.message, /valid WinRT signature/)
})

test('DynCom verifies the projected WinRT async interface IID', (t) => {
  roInitialize(1)
  const factory = DynWinRtValue.activationFactory('Windows.Foundation.Uri')
  try {
    const error = t.throws(() =>
      DynCom.projectWinRtAsync(
        factory,
        DynWinRtType.iAsyncOperation(DynWinRtType.i32()),
      ),
    )
    t.regex(error.message, /0x80004002|interface/i)
  } finally {
    factory.release()
  }
})

test('DynCom rejects pointers after their TypedArray backing store is detached', (t) => {
  const bytes = new Uint8Array(16)
  const pointer = DynCom.pointer(bytes)

  structuredClone(bytes.buffer, { transfer: [bytes.buffer] })

  t.is(bytes.byteLength, 0)
  const error = t.throws(() => DynCom.asPointerBigint(pointer))
  t.regex(error.message, /backing ArrayBuffer is detached/)
})

test('Generated COM pointer helpers reject arbitrary numeric addresses', (t) => {
  t.truthy(DynCom.safeDataPointer(Buffer.alloc(8)))
  t.truthy(DynCom.safeDataPointer(new Uint8Array(8)))
  t.throws(
    () =>
      (DynCom.safeDataPointer as unknown as (value: bigint) => unknown)(0x1234n),
    { message: /arbitrary numeric addresses/ },
  )

  t.truthy(DynCom.safeWideStringPointer('wide'))
  t.truthy(DynCom.safeAnsiStringPointer('ansi'))
  t.throws(
    () =>
      (DynCom.safeWideStringPointer as unknown as (value: bigint) => unknown)(0x1234n),
    { message: /arbitrary numeric addresses/ },
  )
  t.throws(
    () =>
      (DynCom.safeAnsiStringPointer as unknown as (value: number) => unknown)(0x1234),
    { message: /arbitrary numeric addresses/ },
  )
})

test('DynCom rejects detached counted buffers and accepts typed backing widths', (t) => {
  const detached = new Uint8Array(16)
  structuredClone(detached.buffer, { transfer: [detached.buffer] })
  const error = t.throws(() => DynCom.buffer(detached))
  t.regex(error.message, /backing ArrayBuffer is detached/)

  for (const value of [
    Buffer.alloc(8),
    new Uint8Array(8),
    new Uint16Array(4),
    new Uint32Array(2),
    new Float32Array(2),
    new Float64Array(1),
    new BigInt64Array(1),
  ]) {
    t.truthy(DynCom.buffer(value))
  }
})

test('DynCom rejects SharedArrayBuffer-backed native storage', (t) => {
  const shared = new Uint8Array(new SharedArrayBuffer(16))
  const bufferError = t.throws(() => DynCom.buffer(shared))
  t.regex(bufferError.message, /SharedArrayBuffer/)
  const pointerError = t.throws(() => DynCom.pointer(shared))
  t.regex(pointerError.message, /SharedArrayBuffer/)
})

test('DynCom does not adopt borrowed raw pointer bits as owned COM references', (t) => {
  const borrowed = DynCom.pointer(0n)
  const error = t.throws(() => DynCom.adoptComPointer(borrowed))
  t.regex(error.message, /Borrowed provenance; expected ComOutput/)
})

test('DynCom exposes HSTRING and semantic HRESULT primitives', (t) => {
  t.is(DynCom.hstring('dynwinrt').toString(), 'dynwinrt')
  t.truthy(DynCom.hstringType())
  t.truthy(new DynComMethodSig().preserveHresult())
})

test('DynCom BSTR values preserve exact strings and use dedicated signatures', (t) => {
  const values = ['', 'embedded\u0000nul', 'supplementary \u{1f642}', 'x'.repeat(65537)]
  for (const value of values) {
    const original = value
    const bstr = DynCom.bstr(value)
    t.false(bstr.isNull())
    t.is(bstr.toString(), value)
    t.is(value, original)
  }
  t.is(DynCom.nullBstr().toString(), '')
  t.truthy(DynCom.bstrType())
  t.truthy(DynCom.nullableBstrType())
  t.truthy(new DynComMethodSig().addIn(DynCom.bstrType()).addInOut(DynCom.bstrType()))
  t.throws(() => DynCom.bstr(1 as unknown as string), { message: /string/i })
})

test('DynCom owning counted arrays use natural managed inputs', (t) => {
  roInitialize()
  const bstrs = DynCom.bstrArray(['embedded\u0000nul', ''])
  const variants = DynCom.variantArray([DynComVariant.i32(17), DynComVariant.bstr('embedded\u0000nul')])
  const iid = WinGuid.parse('00000035-0000-0000-c000-000000000046')
  const interfaces = DynCom.interfaceArray(iid, [DynWinRtValue.activationFactory('Windows.Foundation.Uri')])

  t.is(DynCom.bufferCount(bstrs), 2n)
  t.is(DynCom.bufferCount(variants), 2n)
  t.is(DynCom.bufferCount(interfaces), 1n)
  t.false(bstrs.isNull())
  t.false(variants.isNull())
  t.false(interfaces.isNull())
  t.truthy(DynCom.callerOutputArray(DynCom.bstrType(), 2n))
  t.truthy(DynCom.enumeratorOutputArray(DynCom.variantType(), 2n))
  t.truthy(DynCom.coTaskMemWideStringType())
  const oneShot = DynCom.callerOutputArray(DynCom.bstrType(), 1n)
  t.throws(() => DynCom.takeBstrArray(oneShot), { message: /does not contain owned string/ })
  t.throws(() => DynCom.takeBstrArray(oneShot), { message: /not an owned BSTR array/ })
  t.throws(() => DynCom.interfaceArray(iid, [DynCom.pointer(0n) as unknown as DynWinRtValue]), {
    message: /managed objects/,
  })
})

test('DynCom Automation wrappers preserve tags, values, bounds, and transfer', (t) => {
  roInitialize()
  const unionDescriptor = JSON.stringify({
    name: 'Tests.NativeUnion',
    x86: {
      size: 8,
      alignment: 8,
      fields: [
        { name: 'integer', count: 1, type: { kind: 'u64' } },
        { name: 'pointer', count: 1, type: { kind: 'pointer' } },
      ],
    },
    x64: {
      size: 8,
      alignment: 8,
      fields: [
        { name: 'integer', count: 1, type: { kind: 'u64' } },
        { name: 'pointer', count: 1, type: { kind: 'pointer' } },
      ],
    },
    arm64: {
      size: 8,
      alignment: 8,
      fields: [
        { name: 'integer', count: 1, type: { kind: 'u64' } },
        { name: 'pointer', count: 1, type: { kind: 'pointer' } },
      ],
    },
  })
  const union = DynCom.createNativeUnion(unionDescriptor, 'integer')
  t.is(union.activeField, 'integer')
  t.deepEqual(union.bytes, Buffer.alloc(8))
  t.throws(() => DynCom.createNativeUnion(unionDescriptor, 'missing'), {
    message: /no active field/,
  })

  const variants = [
    DynComVariant.empty(),
    DynComVariant.null(),
    DynComVariant.i8(-1),
    DynComVariant.u8(1),
    DynComVariant.i16(-2),
    DynComVariant.u16(2),
    DynComVariant.i32(-3),
    DynComVariant.u32(3),
    DynComVariant.int(-4),
    DynComVariant.uint(4),
    DynComVariant.i64(-5n),
    DynComVariant.u64(5n),
    DynComVariant.f32(1.5),
    DynComVariant.f64(2.5),
    DynComVariant.bool(true),
    DynComVariant.bstr('automation'),
  ]
  t.deepEqual(
    variants.map((value) => value.kind),
    [
      'empty',
      'null',
      'i8',
      'u8',
      'i16',
      'u16',
      'i32',
      'u32',
      'int',
      'uint',
      'i64',
      'u64',
      'f32',
      'f64',
      'bool',
      'bstr',
    ],
  )
  t.is(variants[14].toBool(), true)
  t.is(variants[15].toStringValue(), 'automation')
  t.throws(() => DynComVariant.i8(128), { message: /out of range/ })

  const unknown = DynComVariant.unknown(DynWinRtValue.activationFactory('Windows.Foundation.Uri'))
  t.is(unknown.kind, 'unknown')
  t.truthy(unknown.toInterface())
  const dispatch = DynComVariant.dispatch()
  t.is(dispatch.kind, 'dispatch')
  t.is(dispatch.toInterface(), null)

  const bounds = [
    { lowerBound: -2, length: 2 },
    { lowerBound: 5, length: 2 },
  ]
  const arrays = [
    DynComSafeArray.i8([-1]),
    DynComSafeArray.u8([1]),
    DynComSafeArray.i16([-2]),
    DynComSafeArray.u16([2]),
    DynComSafeArray.i32([1, 2, 3, 4], bounds),
    DynComSafeArray.u32([3]),
    DynComSafeArray.i64([-4n]),
    DynComSafeArray.u64([4n]),
    DynComSafeArray.f32([1.25]),
    DynComSafeArray.f64([2.5]),
    DynComSafeArray.bool([true, false]),
    DynComSafeArray.bstr(['a', 'b']),
    DynComSafeArray.unknown([]),
    DynComSafeArray.dispatch([]),
    DynComSafeArray.variant([DynComVariant.i32(7), DynComVariant.bstr('v')]),
  ]
  t.deepEqual(
    arrays.map((value) => value.elementType),
    [
      'i8',
      'u8',
      'i16',
      'u16',
      'i32',
      'u32',
      'i64',
      'u64',
      'f32',
      'f64',
      'bool',
      'bstr',
      'unknown',
      'dispatch',
      'variant',
    ],
  )
  t.deepEqual(arrays[4].bounds, bounds)
  t.deepEqual(arrays[4].toNumbers(), [1, 2, 3, 4])
  t.deepEqual(arrays[10].toBools(), [true, false])
  t.deepEqual(arrays[11].toStrings(), ['a', 'b'])
  t.deepEqual(arrays[12].toInterfaces(), [])
  t.deepEqual(arrays[13].toInterfaces(), [])
  t.deepEqual(
    arrays[14].toVariants().map((value) => value.kind),
    ['i32', 'bstr'],
  )
  t.throws(() => DynComSafeArray.i32([1], [{ lowerBound: 0, length: 2 }]), {
    message: /require 2 element/,
  })
  t.throws(
    () =>
      DynComSafeArray.i32(
        [1],
        Array.from({ length: 9 }, () => ({ lowerBound: 0, length: 1 })),
      ),
    { message: /ranks must be between 1 and 8/ },
  )

  const activationFactoryIid = WinGuid.parse('00000035-0000-0000-c000-000000000046')
  const activationFactory = DynWinRtValue.activationFactory('Windows.Foundation.Uri')
  const interfaceArray = DynComSafeArray.interface(
    activationFactoryIid,
    [activationFactory],
    [{ lowerBound: -4, length: 1 }],
  )
  t.is(interfaceArray.elementType, 'unknown')
  t.is(interfaceArray.interfaceIid?.toString().toLowerCase(), activationFactoryIid.toString().toLowerCase())
  t.deepEqual(interfaceArray.bounds, [{ lowerBound: -4, length: 1 }])
  t.is(interfaceArray.toInterfaces().length, 1)
  t.notThrows(() => DynCom.safeArrayType('unknown', activationFactoryIid))
  t.notThrows(() => DynCom.safeArrayType('unknown', activationFactoryIid, true))
  t.throws(() => DynCom.safeArrayType('i32', activationFactoryIid), {
    message: /requires VT_UNKNOWN/,
  })
  t.throws(
    () => DynComSafeArray.interface(WinGuid.parse('ffffffff-ffff-ffff-ffff-ffffffffffff'), [activationFactory]),
    { message: /80004002|interface is not supported|No such interface supported/i },
  )
  const nullSafeArray = DynWinRtValue.nullValue()
  t.is(DynCom.takeNullableSafeArray(nullSafeArray), null)
  const nullableSafeArray = DynCom.safeArray(interfaceArray)
  const takenNullableSafeArray = DynCom.takeNullableSafeArray(nullableSafeArray)
  t.is(takenNullableSafeArray?.interfaceIid?.toString().toLowerCase(), activationFactoryIid.toString().toLowerCase())

  const arrayVariant = DynComVariant.safeArray(arrays[4])
  t.deepEqual(arrayVariant.toSafeArray().toNumbers(), [1, 2, 3, 4])

  const props = [
    DynComPropVariant.empty(),
    DynComPropVariant.null(),
    DynComPropVariant.i8(-1),
    DynComPropVariant.u8(1),
    DynComPropVariant.i16(-2),
    DynComPropVariant.u16(2),
    DynComPropVariant.i32(-3),
    DynComPropVariant.u32(3),
    DynComPropVariant.int(-4),
    DynComPropVariant.uint(4),
    DynComPropVariant.i64(-5n),
    DynComPropVariant.u64(5n),
    DynComPropVariant.f32(1.5),
    DynComPropVariant.f64(2.5),
    DynComPropVariant.bool(true),
    DynComPropVariant.string('property'),
    DynComPropVariant.guid(WinGuid.parse('00112233-4455-6677-8899-aabbccddeeff')),
    DynComPropVariant.filetime(123n),
    DynComPropVariant.blob(Buffer.from([1, 2, 3])),
  ]
  t.deepEqual(
    props.slice(0, 19).map((value) => value.kind),
    [
      'empty',
      'null',
      'i8',
      'u8',
      'i16',
      'u16',
      'i32',
      'u32',
      'int',
      'uint',
      'i64',
      'u64',
      'f32',
      'f64',
      'bool',
      'string',
      'guid',
      'filetime',
      'blob',
    ],
  )
  t.is(props[15].toStringValue(), 'property')
  t.is(props[17].toBigint(), 123n)
  t.deepEqual(props[18].toBlob(), Buffer.from([1, 2, 3]))
  for (const [value, expected] of [
    [DynComPropVariant.i8Vector([-1]), [-1]],
    [DynComPropVariant.u8Vector([1]), [1]],
    [DynComPropVariant.i16Vector([-2]), [-2]],
    [DynComPropVariant.u16Vector([2]), [2]],
    [DynComPropVariant.i32Vector([-3]), [-3]],
    [DynComPropVariant.u32Vector([3]), [3]],
    [DynComPropVariant.f32Vector([1.5]), [1.5]],
    [DynComPropVariant.f64Vector([2.5]), [2.5]],
  ] as const) {
    t.deepEqual(value.toNumbers(), expected)
  }
  t.deepEqual(DynComPropVariant.i64Vector([-4n]).toBigints(), [-4n])
  t.deepEqual(DynComPropVariant.u64Vector([4n]).toBigints(), [4n])
  t.deepEqual(DynComPropVariant.boolVector([true, false]).toBools(), [true, false])
  t.deepEqual(DynComPropVariant.stringVector(['a', 'b']).toStrings(), ['a', 'b'])
  const guid = WinGuid.parse('00112233-4455-6677-8899-aabbccddeeff')
  const guids = DynComPropVariant.guidVector([guid])
  const copied = guids.toGuids()
  t.is(guids.toGuidStrings()[0].toLowerCase(), guid.toString())
  guids.release()
  t.is(copied[0].toString(), guid.toString())
  t.throws(() => DynComPropVariant.guidVector([]).toNumbers())
  t.throws(() => DynComPropVariant.i64Vector([]).toGuids())
  t.throws(() => DynComPropVariant.filetimeVector([-1n]))
  t.throws(() => DynComPropVariant.u64Vector([1n << 64n]))
  t.throws(() => DynComPropVariant.stringVector(['ok', 'bad\0value']))
  t.deepEqual(DynComPropVariant.filetimeVector([1n, 2n]).toBigints(), [1n, 2n])
  t.deepEqual(DynComPropVariant.boolVector([]).toBools(), [])
  t.deepEqual(DynComPropVariant.stringVector([]).toStrings(), [])
  t.deepEqual(DynComPropVariant.filetimeVector([]).toBigints(), [])

  const stored = DynCom.variant(DynComVariant.bstr('transfer'))
  t.is(DynCom.takeVariant(stored).toStringValue(), 'transfer')
  t.throws(() => DynCom.takeVariant(stored), { message: /not a COM VARIANT/ })

  const released = DynComVariant.i32(1)
  released.release()
  t.throws(() => released.kind, { message: /released/ })

  const dispatchParams = new DynComDispatchParams([DynComVariant.i32(10), DynComVariant.bstr('named')], [42])
  t.is(dispatchParams.argumentCount, 2)
  t.deepEqual(dispatchParams.namedDispids, [42])
  const clonedDispatchParams = dispatchParams.clone()
  dispatchParams.release()
  t.throws(() => dispatchParams.argumentCount, { message: /released/ })
  t.is(clonedDispatchParams.argumentCount, 2)
  t.throws(() => new DynComDispatchParams([DynComVariant.i32(1)], [1, 2]), {
    message: /exceeds argument count/,
  })
  t.throws(() => new DynComDispatchParams([DynComVariant.i32(1)], [1.5]), {
    message: /integral number/,
  })

  const invokeSig = new DynComMethodSig()
    .addIn(DynCom.i32Type())
    .addIn(DynCom.pointerType())
    .addIn(DynCom.u32Type())
    .addIn(DynCom.u16Type())
    .addIn(DynCom.dispatchParamsType())
    .addOptionalOut(DynCom.variantType())
    .addOptionalOut(DynCom.excepInfoType())
    .addOptionalOut(DynCom.u32Type())
    .captureDispatchInvokeHresult()
  const dispatchIid = WinGuid.parse('00020400-0000-0000-c000-000000000046')
  t.notThrows(() =>
    DynCom.registerIUnknownInterface('Windows.Win32.System.Com.IDispatch', dispatchIid).addMethodAt(
      6,
      'Invoke',
      invokeSig,
    ),
  )
  t.throws(
    () =>
      DynCom.registerIUnknownInterface(
        'Tests.INotDispatch',
        WinGuid.parse('10000000-0000-0000-0000-000000000010'),
      ).addMethodAt(6, 'Invoke', invokeSig),
    { message: /restricted to the exact IDispatch::Invoke/ },
  )
})

test('DynCom distinguishes handle-value bytes from data-pointer storage', (t) => {
  const width = process.arch === 'ia32' ? 4 : 8
  const expected = 0x12345678n
  const handle = Buffer.alloc(width)
  if (width === 8) {
    handle.writeBigUInt64LE(expected)
  } else {
    handle.writeUInt32LE(Number(expected))
  }

  t.is(DynCom.handleValue(handle), expected)
  t.is(DynCom.handleValue(expected), expected)
  t.throws(() => DynCom.handleValue(Buffer.alloc(width - 1)), {
    message: /must contain exactly/,
  })
  t.throws(() => DynCom.handleValue(Buffer.alloc(width + 1)), {
    message: /must contain exactly/,
  })
  const wrongTypedArray = new Uint16Array(width / 2) as unknown as Uint8Array
  t.throws(() => DynCom.handleValue(wrongTypedArray), {
    message: /expected bigint, number, Buffer, or Uint8Array/,
  })
  t.throws(() => DynCom.pointer(wrongTypedArray), {
    message: /expected bigint, number, Buffer, Uint8Array/,
  })

  const sid = Buffer.alloc(width)
  sid.set(width === 8 ? [1, 2, 0, 0, 0, 0, 0, 5] : [1, 2, 0, 5])
  const sidPointer = DynCom.pointer(sid)
  t.not(DynCom.asPointerBigint(sidPointer), DynCom.handleValue(sid))
})

test('DynCom rejects a detached handle-value buffer', (t) => {
  const bytes = new Uint8Array(process.arch === 'ia32' ? 4 : 8)
  structuredClone(bytes.buffer, { transfer: [bytes.buffer] })

  const error = t.throws(() => DynCom.handleValue(bytes))
  t.regex(error.message, /detached Buffer/)
})

test('getComputerName', (t) => {
  const name = getComputerName()
  t.truthy(name)
  t.is(typeof name, 'string')
})

test('getWindowsDirectory', (t) => {
  const dir = getWindowsDirectory()
  t.truthy(dir)
  t.is(typeof dir, 'string')
})

test('build WinRT types', (t) => {
  t.truthy(DynWinRtType.i32())
  t.truthy(DynWinRtType.hstring())
  t.truthy(DynWinRtType.object())
  t.truthy(DynWinRtType.iAsyncOperation(DynWinRtType.object()))
})

test('delegate creation failures are reported as JavaScript errors', (t) => {
  const objectType = DynWinRtType.object()
  const emptyStruct = DynWinRtType.structType('DynWinRT.Tests.EmptyDelegateArgument', [])
  t.throws(
      () =>
        DynWinRtDelegate.create(
          WinGuid.parse('f1662550-78fd-4bf1-9022-0a2c85168380'),
          [objectType, emptyStruct],
          () => {},
        ),
      { message: /incomplete ABI layout/ },
  )
})

test('input-only delegates support more than two parameters', (t) => {
  roInitialize(1)
  const iid = WinGuid.parse('699a62d5-a8a5-431c-9c00-a75c70b30524')
  const parameterTypes = Array.from({ length: 3 }, () => DynWinRtType.object())
  let observed: boolean[] = []
  const owner = DynWinRtDelegate.create(iid, parameterTypes, (...args) => {
    observed = args.map((value) => value.isNull())
  })
  const signature = parameterTypes.reduce((result, parameter) => result.addIn(parameter), new DynWinRtMethodSig())
  const value = owner.toValue()
  try {
    t.deepEqual(value.invokeDelegate(iid, signature, parameterTypes.map(() => DynWinRtValue.nullValue())), [])
    t.deepEqual(observed, [true, true, true])
  } finally {
    value.release()
    owner.release()
  }
})

test('invoke WinRT through dynamic metadata', (t) => {
  roInitialize(1)
  const factoryIid = WinGuid.parse('44a9796f-723e-4fdf-a218-033e75b0c084')
  const uriIid = WinGuid.parse('9e365e57-48b2-4160-956f-c7385120bbfc')
  const uriFactoryType = DynWinRtType.registerInterface('IUriRuntimeClassFactory', factoryIid).addMethod(
    'CreateUri',
    new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.object()),
  )
  let uriType = DynWinRtType.registerInterface('IUriRuntimeClass', uriIid)
  for (const name of ['get_AbsoluteUri', 'get_DisplayUri', 'get_Domain', 'get_Extension', 'get_Fragment', 'get_Host']) {
    uriType = uriType.addMethod(name, new DynWinRtMethodSig().addOut(DynWinRtType.hstring()))
  }
  const activationFactory = DynWinRtValue.activationFactory('Windows.Foundation.Uri')
  t.teardown(() => activationFactory.release())
  const uriFactory = activationFactory.cast(factoryIid)
  t.teardown(() => uriFactory.release())
  const expected = 'https://www.example.com/path?q=1#frag'
  const created = uriFactoryType.methodByName('CreateUri').invoke(uriFactory, [DynWinRtValue.hstring(expected)])
  t.teardown(() => created.release())
  const uri = created.cast(uriIid)
  t.teardown(() => uri.release())

  t.is(uriType.method(6).invoke(uri, []).toString(), expected)
  t.is(uriType.methodByName('get_AbsoluteUri').invoke(uri, []).toString(), expected)
  t.is(uriType.method(11).invoke(uri, []).toString(), 'www.example.com')
  t.is(uriType.methodByName('get_Host').invoke(uri, []).toString(), 'www.example.com')
  t.is(uriType.methodByName('get_Fragment').invoke(uri, []).toString(), '#frag')
  t.is(uriType.methodByName('get_Domain').invoke(uri, []).toString(), uriType.method(8).invoke(uri, []).toString())
})

test('explicitly unbox WinRT property values without changing raw objects', (t) => {
  roInitialize(1)
  const staticsIid = WinGuid.parse('629bdbc8-d932-4ff4-96b9-8d96c5c1e858')
  const objectType = DynWinRtType.object()
  const methods: Array<[string, InstanceType<typeof DynWinRtMethodSig>]> = [
    ['CreateEmpty', new DynWinRtMethodSig().addOut(objectType)],
    ['CreateUInt8', new DynWinRtMethodSig().addIn(DynWinRtType.u8()).addOut(objectType)],
    ['CreateInt16', new DynWinRtMethodSig().addIn(DynWinRtType.i16()).addOut(objectType)],
    ['CreateUInt16', new DynWinRtMethodSig().addIn(DynWinRtType.u16()).addOut(objectType)],
    ['CreateInt32', new DynWinRtMethodSig().addIn(DynWinRtType.i32()).addOut(objectType)],
    ['CreateUInt32', new DynWinRtMethodSig().addIn(DynWinRtType.u32()).addOut(objectType)],
    ['CreateInt64', new DynWinRtMethodSig().addIn(DynWinRtType.i64()).addOut(objectType)],
    ['CreateUInt64', new DynWinRtMethodSig().addIn(DynWinRtType.u64()).addOut(objectType)],
    ['CreateSingle', new DynWinRtMethodSig().addIn(DynWinRtType.f32()).addOut(objectType)],
    ['CreateDouble', new DynWinRtMethodSig().addIn(DynWinRtType.f64()).addOut(objectType)],
    ['CreateChar16', new DynWinRtMethodSig().addIn(DynWinRtType.char16()).addOut(objectType)],
    ['CreateBoolean', new DynWinRtMethodSig().addIn(DynWinRtType.boolType()).addOut(objectType)],
    ['CreateString', new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(objectType)],
    ['CreateInspectable', new DynWinRtMethodSig().addIn(objectType).addOut(objectType)],
    ['CreateGuid', new DynWinRtMethodSig().addIn(DynWinRtType.guidType()).addOut(objectType)],
    [
      'CreateDateTime',
      new DynWinRtMethodSig()
        .addIn(DynWinRtType.structType('Windows.Foundation.DateTime', [DynWinRtType.i64()]))
        .addOut(objectType),
    ],
    ['SkippedCreateTimeSpan', new DynWinRtMethodSig()],
    ['SkippedCreatePoint', new DynWinRtMethodSig()],
    ['SkippedCreateSize', new DynWinRtMethodSig()],
    ['SkippedCreateRect', new DynWinRtMethodSig()],
    ['CreateUInt8Array', new DynWinRtMethodSig().addIn(DynWinRtType.arrayType(DynWinRtType.u8())).addOut(objectType)],
    ['SkippedCreateInt16Array', new DynWinRtMethodSig()],
    ['SkippedCreateUInt16Array', new DynWinRtMethodSig()],
    ['CreateInt32Array', new DynWinRtMethodSig().addIn(DynWinRtType.arrayType(DynWinRtType.i32())).addOut(objectType)],
    ['SkippedCreateUInt32Array', new DynWinRtMethodSig()],
    ['SkippedCreateInt64Array', new DynWinRtMethodSig()],
    ['SkippedCreateUInt64Array', new DynWinRtMethodSig()],
    ['SkippedCreateSingleArray', new DynWinRtMethodSig()],
    ['SkippedCreateDoubleArray', new DynWinRtMethodSig()],
    [
      'CreateChar16Array',
      new DynWinRtMethodSig().addIn(DynWinRtType.arrayType(DynWinRtType.char16())).addOut(objectType),
    ],
  ]
  let staticsType = DynWinRtType.registerInterface('IPropertyValueStaticsUnboxTest', staticsIid)
  for (const [name, signature] of methods) {
    staticsType = staticsType.addMethod(name, signature)
  }
  const factory = DynWinRtValue.activationFactory('Windows.Foundation.PropertyValue').cast(staticsIid)

  const boxedString = staticsType.methodByName('CreateString').invoke(factory, [DynWinRtValue.hstring('BLE Device')])
  const boxedInt64 = staticsType.methodByName('CreateInt64').invoke(factory, [DynWinRtValue.i64(-(2n ** 63n))])
  const boxedChar = staticsType.methodByName('CreateChar16').invoke(factory, [DynWinRtValue.u16(0xd800)])
  const sampleGuid = WinGuid.parse('9E365E57-48B2-4160-956F-C7385120BBFC')
  const boxedGuid = staticsType.methodByName('CreateGuid').invoke(factory, [DynWinRtValue.guid(sampleGuid)])
  const boxedBytes = staticsType
    .methodByName('CreateUInt8Array')
    .invoke(factory, [DynWinRtArray.fromU8Values([0, 1, 127, 255]).toValue()])
  const boxedInts = staticsType
    .methodByName('CreateInt32Array')
    .invoke(factory, [DynWinRtArray.fromI32Values([-1, 0, 42]).toValue()])
  const boxedChars = staticsType
    .methodByName('CreateChar16Array')
    .invoke(factory, [DynWinRtArray.fromU16Values([0xd800, 0x61]).toValue()])

  t.is(unboxObject(boxedString), 'BLE Device')
  t.is(unboxObject(boxedInt64), -(2n ** 63n))
  t.is((unboxObject(boxedChar) as string).charCodeAt(0), 0xd800)
  t.is(unboxObject(boxedGuid), '9e365e57-48b2-4160-956f-c7385120bbfc')
  t.deepEqual([...(unboxObject(boxedBytes) as Uint8Array)], [0, 1, 127, 255])
  t.deepEqual(unboxObject(boxedInts), [-1, 0, 42])
  t.deepEqual(
    (unboxObject(boxedChars) as string[]).map((value) => value.charCodeAt(0)),
    [0xd800, 0x61],
  )
  t.is(unboxObject(null), null)
  t.is(unboxObject(DynWinRtValue.nullValue()), null)

  const uriFactory = DynWinRtValue.activationFactory('Windows.Foundation.Uri')
  const identity = uriFactory.identityRaw()
  t.is(unboxObject(uriFactory), uriFactory)
  t.is(uriFactory.identityRaw(), identity)

  const dateTime = DynWinRtStruct.create(DynWinRtType.structType('Windows.Foundation.DateTime', [DynWinRtType.i64()]))
  dateTime.setI64(0, 133_000_000_000_000_001n)
  const boxedDateTime = staticsType.methodByName('CreateDateTime').invoke(factory, [dateTime.toValue()])
  t.deepEqual(unboxObject(boxedDateTime), { universalTime: 133_000_000_000_000_001n })

  const emptyIid = WinGuid.parse('629bdbc8-d932-4ff4-96b9-8d96c5c1e858')
  const emptyStatics = DynWinRtType.registerInterface('IPropertyValueStaticsEmptyTest', emptyIid).addMethod(
    'CreateEmpty',
    new DynWinRtMethodSig().addOut(objectType),
  )
  const emptyBox = emptyStatics.methodByName('CreateEmpty').invoke(factory, [])
  t.is(unboxObject(emptyBox), null)

  const keyType = DynWinRtType.hstring()
  const propertyMap = DynWinRtValue.createMap(
    [DynWinRtValue.hstring('System.Devices.DeviceInstanceId')],
    [boxedString],
    keyType,
    objectType,
  )
  const mapType = DynWinRtType.parameterized(WinGuid.parse('3c2925fe-8519-45c1-aa79-197b6718c1c1'), [
    keyType,
    objectType,
  ])
  const mapInterface = DynWinRtType.registerInterface('IMap_String_Object_UnboxTest', mapType.iid()).addMethod(
    'Lookup',
    new DynWinRtMethodSig().addIn(keyType).addOut(objectType),
  )
  const deviceProperty = mapInterface
    .methodByName('Lookup')
    .invoke(propertyMap.cast(mapType.iid()), [DynWinRtValue.hstring('System.Devices.DeviceInstanceId')])
  const generatedObjectResult: unknown = deviceProperty
  t.is(unboxObject(generatedObjectResult), 'BLE Device')
  t.is(unboxObject(boxedString), 'BLE Device')
  t.throws(() => unboxObject('not a DynWinRtValue'), {
    message: /Failed to recover `DynWinRTValue` type from napi value/,
  })
})

test('resolve WinRT async operations through the Node event loop', async (t) => {
  roInitialize(1)
  const staticsIid = WinGuid.parse('5984c710-daf2-43c8-8bb4-a4d3eacfd03f')
  const storageFileIid = WinGuid.parse('fa3f6186-4214-428c-a64c-14c9ac7315ea')
  const storageFileType = DynWinRtType.runtimeClass(
    'Windows.Storage.StorageFile',
    DynWinRtType.interface(storageFileIid),
  )
  const staticsType = DynWinRtType.registerInterface('IStorageFileStaticsAsyncTest', staticsIid).addMethod(
    'GetFileFromPathAsync',
    new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.iAsyncOperation(storageFileType)),
  )
  const statics = DynWinRtValue.activationFactory('Windows.Storage.StorageFile').cast(staticsIid)
  const operation = staticsType
    .methodByName('GetFileFromPathAsync')
    .invoke(statics, [DynWinRtValue.hstring(process.execPath)])

  const file = await operation.toPromise()

  t.false(file.isNull())
  t.notThrows(() => file.cast(storageFileIid))
})

test('completed operations preserve Node ordering and share one dispatcher', async (t) => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('./async-promise-child.mjs', import.meta.url))], {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  })

  let stdout = ''
  let stderr = ''
  child.stdout.setEncoding('utf8')
  child.stderr.setEncoding('utf8')
  child.stdout.on('data', (chunk) => {
    stdout += chunk
  })
  child.stderr.on('data', (chunk) => {
    stderr += chunk
  })

  const code = await new Promise<number | null>((resolve, reject) => {
    child.once('error', reject)
    child.once('close', resolve)
  })

  t.is(code, 0, stderr)
  t.regex(stdout, /async-promise-ok/)
})

test('addComponentDllDirectory validates inputs, deduplicates canonically, and stays isolated to WinRT root', (t) => {
  // Compile-time negative type checks enforced by `npm run test:types:index` (tsc --strict).
  const _typeCheck = () => {
    // @ts-expect-error addComponentDllDirectory requires a string path
    addComponentDllDirectory(123)
    // @ts-expect-error addComponentDllDirectory requires a path argument
    addComponentDllDirectory()
    const dirs: string[] = componentDllDirectories()
    void dirs
  }
  void _typeCheck

  for (const facade of [comCjsRuntime, unsafeComRuntime, rawComRuntime, win32CjsRuntime, unsafeWin32Runtime]) {
    t.false(Object.prototype.hasOwnProperty.call(facade, 'addComponentDllDirectory'))
    t.false(Object.prototype.hasOwnProperty.call(facade, 'componentDllDirectories'))
  }
  t.is(typeof winrtCjsRuntime.addComponentDllDirectory, 'function')
  t.is(typeof winrtCjsRuntime.componentDllDirectories, 'function')

  for (const bad of ['', '   ', 'C:\\bad\0dir']) {
    const err = t.throws(() => addComponentDllDirectory(bad)) as Error & { hresult?: number }
    t.is(err.hresult, (0x80070057 | 0)) // HRESULT_FROM_WIN32(ERROR_INVALID_PARAMETER)
  }

  const root = mkdtempSync(join(tmpdir(), 'dynwinrt-js-comp-dll-'))
  t.teardown(() => rmSync(root, { recursive: true, force: true }))

  const missingLeafErr = t.throws(() => addComponentDllDirectory(join(root, 'does-not-exist'))) as Error & {
    hresult?: number
  }
  t.is(missingLeafErr.hresult, 0x80070002 | 0) // HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)

  const missingPathErr = t.throws(() =>
    addComponentDllDirectory(join(root, 'missing-parent', 'does-not-exist')),
  ) as Error & { hresult?: number }
  t.is(missingPathErr.hresult, 0x80070003 | 0) // HRESULT_FROM_WIN32(ERROR_PATH_NOT_FOUND)

  const filePath = join(root, 'not-a-dir.dll')
  writeFileSync(filePath, 'stub')
  const fileErr = t.throws(() => addComponentDllDirectory(filePath)) as Error & { hresult?: number }
  t.is(fileErr.hresult, (0x8007010b | 0)) // HRESULT_FROM_WIN32(ERROR_DIRECTORY)

  addComponentDllDirectory(root)
  const afterFirst = componentDllDirectories()
  const lowerRoot = root.toLowerCase()
  t.is(afterFirst.filter((d) => d.toLowerCase().endsWith(lowerRoot.slice(lowerRoot.lastIndexOf('\\')))).length, 1)

  // Repeat registration via trailing `.` segment is a deduplicated no-op.
  addComponentDllDirectory(join(root, '.'))
  const afterSecond = componentDllDirectories()
  t.deepEqual(afterSecond, afterFirst)

  // Standard WinRT activation continues working after registering custom directories.
  const uriFactory = DynWinRtValue.activationFactory('Windows.Foundation.Uri')
  t.teardown(() => uriFactory.release())
  t.false(uriFactory.isNull())
})

test('DispatcherQueue shutdown drains accepted work exactly once', async (t) => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('./dispatcher-shutdown-child.mjs', import.meta.url))], {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  })

  let stdout = ''
  let stderr = ''
  child.stdout.setEncoding('utf8')
  child.stderr.setEncoding('utf8')
  child.stdout.on('data', (chunk) => {
    stdout += chunk
  })
  child.stderr.on('data', (chunk) => {
    stderr += chunk
  })

  const code = await new Promise<number | null>((resolve, reject) => {
    child.once('error', reject)
    child.once('close', resolve)
  })

  t.is(code, 0, stderr)
  t.regex(stdout, /dispatcher-shutdown-ok/)
})

test('environment cleanup prevents late Promise callbacks', async (t) => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('./env-cleanup-child.mjs', import.meta.url))], {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  })

  let stdout = ''
  let stderr = ''
  child.stdout.setEncoding('utf8')
  child.stderr.setEncoding('utf8')
  child.stdout.on('data', (chunk) => {
    stdout += chunk
  })
  child.stderr.on('data', (chunk) => {
    stderr += chunk
  })

  const code = await new Promise<number | null>((resolve, reject) => {
    child.once('error', reject)
    child.once('close', resolve)
  })

  t.is(code, 0, stderr)
  t.regex(stdout, /env-cleanup-ok/)
})

test('resolve WinRT async operations on an STA without a WinUI message pump', async (t) => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('./sta-async-child.mjs', import.meta.url))], {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  })

  let stdout = ''
  let stderr = ''
  child.stdout.setEncoding('utf8')
  child.stderr.setEncoding('utf8')
  child.stdout.on('data', (chunk) => {
    stdout += chunk
  })
  child.stderr.on('data', (chunk) => {
    stderr += chunk
  })

  let timedOut = false
  const timeout = setTimeout(() => {
    timedOut = true
    child.kill()
  }, 10_000)
  t.teardown(() => {
    clearTimeout(timeout)
    if (child.exitCode === null && child.signalCode === null) {
      child.kill()
    }
  })

  const code = await new Promise<number | null>((resolve, reject) => {
    child.once('error', reject)
    child.once('close', resolve)
  })
  clearTimeout(timeout)

  t.false(timedOut, 'STA child hung waiting for the shared Node dispatcher')
  t.is(code, 0, stderr)
  t.regex(stdout, /sta-async-ok/)
})

test('WinRT calls lazily initialize an implicit MTA without blocking later STA', async (t) => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('./implicit-mta-child.mjs', import.meta.url))], {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  })

  let stdout = ''
  let stderr = ''
  child.stdout.setEncoding('utf8')
  child.stderr.setEncoding('utf8')
  child.stdout.on('data', (chunk) => {
    stdout += chunk
  })
  child.stderr.on('data', (chunk) => {
    stderr += chunk
  })

  const code = await new Promise<number | null>((resolveClose, reject) => {
    child.once('error', reject)
    child.once('close', resolveClose)
  })

  t.is(code, 0, stderr)
  t.regex(stdout, /js-implicit-mta-ok/)
})

const testDirectory = fileURLToPath(new URL('.', import.meta.url))
const siblingJsxRoot = resolve(testDirectory, '..', '..', '..', '..', 'dynwinrt-jsx')
const winuiApplicationModule =
  process.env.DYNWINRT_TEST_WINUI_APPLICATION ??
  resolve(siblingJsxRoot, 'examples', 'dashboard', '.winapp', 'bindings', 'Application.js')
const winuiBootstrapDll =
  process.env.DYNWINRT_TEST_WINAPPSDK_BOOTSTRAP ??
  resolve(siblingJsxRoot, '.winapp', 'bin', 'x64', 'Microsoft.WindowsAppRuntime.Bootstrap.dll')
const missingWinuiFixtures = [
  !existsSync(winuiApplicationModule) ? winuiApplicationModule : undefined,
  !existsSync(winuiBootstrapDll) ? winuiBootstrapDll : undefined,
].filter((value): value is string => value !== undefined)

if (missingWinuiFixtures.length > 0) {
  console.warn(
    `[dynwinrt] skipping native WinUI Promise checkpoint test; missing fixture(s): ${missingWinuiFixtures.join(', ')}`,
  )
  test.skip('WinUI scheduled start drains Promise reactions inside Application.Start', () => {})
} else {
  test('WinUI scheduled start drains Promise reactions inside Application.Start', async (t) => {
    const runtimeModule = fileURLToPath(new URL('../dist/winrt.js', import.meta.url))
    const child = spawn(
      process.execPath,
      [
        fileURLToPath(new URL('./dispatcher-queue-winui-child.cjs', import.meta.url)),
        winuiApplicationModule,
        winuiBootstrapDll,
        runtimeModule,
        'scheduled',
      ],
      {
        stdio: ['ignore', 'pipe', 'pipe'],
        windowsHide: true,
      },
    )
    let stdout = ''
    let stderr = ''
    child.stdout.setEncoding('utf8')
    child.stderr.setEncoding('utf8')
    child.stdout.on('data', (chunk) => {
      stdout += chunk
    })
    child.stderr.on('data', (chunk) => {
      stderr += chunk
    })
    let timedOut = false
    const timeout = setTimeout(() => {
      timedOut = true
      child.kill()
    }, 20_000)
    t.teardown(() => {
      clearTimeout(timeout)
      if (child.exitCode === null && child.signalCode === null) {
        child.kill()
      }
    })

    const code = await new Promise<number | null>((resolveClose, reject) => {
      child.once('error', reject)
      child.once('close', resolveClose)
    })
    clearTimeout(timeout)

    t.false(timedOut, 'native WinUI Promise checkpoint test timed out')
    t.is(code, 0, stderr)
    t.regex(stdout, /dispatcher-queue-winui-ok/)
  })
}

test('round-trip WinRT values', (t) => {
  t.is(DynWinRtValue.i32(42).toNumber(), 42)
  t.is(DynWinRtValue.u32(0xffffffff).toNumber(), 0xffffffff)
  t.is(DynWinRtValue.i64(-42n).toI64Bigint(), -42n)
  t.is(DynWinRtValue.u64(2n ** 63n).toU64Bigint(), 2n ** 63n)
  t.is(DynWinRtValue.u64(42).toI64(), 42)
  t.throws(() => DynWinRtValue.i64(9_007_199_254_740_992n).toI64(), {
    message: /safe-integer range.*bigint conversion/,
  })
  t.throws(() => DynWinRtValue.u64(9_007_199_254_740_992n).toI64(), {
    message: /safe-integer range.*bigint conversion/,
  })
  t.throws(() => DynWinRtValue.u64(2n ** 63n).toI64(), {
    message: /greater than i64::MAX/,
  })
  t.throws(() => DynWinRtValue.u64(-1), {
    message: /non-negative safe integer/,
  })
  t.throws(() => DynWinRtValue.i64(1.5), { message: /safe integer/ })
  t.throws(() => DynWinRtValue.u64(Number.POSITIVE_INFINITY), {
    message: /safe integer/,
  })
  t.throws(() => DynWinRtValue.u64(Number.MAX_SAFE_INTEGER + 1), {
    message: /use bigint/,
  })
  t.is(DynWinRtValue.hstring('hello').toString(), 'hello')
  t.true(DynWinRtValue.nullValue().isNull())
})

test('invalid WinRT value conversions throw JavaScript errors', (t) => {
  const value = DynWinRtValue.hstring('not numeric')

  t.throws(() => value.toNumber(), { message: /Cannot convert.*to number/ })
  t.throws(() => value.toBool(), { message: /Cannot convert.*to number/ })
  t.throws(() => value.toI64(), { message: /Cannot convert.*to number/ })
  t.throws(() => value.toF64(), { message: /Cannot convert.*to number/ })
  t.throws(() => value.asRaw(), { message: /non-object/ })
  t.throws(() => DynCom.toNumber(value), { message: /Cannot convert.*to number/ })
})

test('u64 arrays and struct fields preserve the full unsigned range', (t) => {
  const values = [0n, 2n ** 63n, 2n ** 64n - 1n]
  const array = DynWinRtArray.fromU64Values(values)
  t.deepEqual(array.toU64Vec(), values)
  t.deepEqual(DynWinRtArray.fromU64Values([42]).toU64Vec(), [42n])
  t.throws(() => DynWinRtArray.fromU64Values([-1]), {
    message: /non-negative safe integer/,
  })
  t.throws(() => DynWinRtArray.fromU64Values([2n ** 64n]), {
    message: /fit in an unsigned 64-bit integer/,
  })

  const structType = DynWinRtType.structType('DynWinRT.Tests.IntegerBoundary', [
    DynWinRtType.u64(),
    DynWinRtType.i64(),
  ])
  const value = DynWinRtStruct.create(structType)
  value.setU64(0, 2n ** 64n - 1n)
  t.is(value.getU64(0), 2n ** 64n - 1n)
  t.throws(() => value.setU64(0, -1n), {
    message: /fit in an unsigned 64-bit integer/,
  })
  value.setI64(1, -(2n ** 63n))
  t.is(value.getI64(1), -(2n ** 63n))
  t.throws(() => value.setI64(1, 2n ** 63n), {
    message: /fit in a signed 64-bit integer/,
  })

  const signedValues = [-(2n ** 63n), 0n, 2n ** 63n - 1n]
  t.deepEqual(DynWinRtArray.fromI64Values(signedValues).toI64Vec(), signedValues)
  t.throws(() => DynWinRtArray.fromI64Values([2n ** 63n]), {
    message: /fit in a signed 64-bit integer/,
  })
})

test('struct field access rejects invalid indexes, types, ranges, and identities', (t) => {
  t.throws(() => DynWinRtStruct.create(DynWinRtType.i32()), {
    message: /requires a struct type/,
  })

  const scalarType = DynWinRtType.structType('DynWinRT.Tests.ValidatedScalarFields', [
    DynWinRtType.i32(),
    DynWinRtType.u8(),
  ])
  const scalar = DynWinRtStruct.create(scalarType)
  t.throws(() => scalar.getI32(2), { message: /out of bounds/ })
  t.throws(() => scalar.getI32(2 ** 32), { message: /u32 range/ })
  t.throws(() => scalar.getI32(1.9), { message: /integer in the u32 range/ })
  t.throws(() => scalar.getU64(0), { message: /expected u64/ })
  t.throws(() => scalar.setU8(1, 256), { message: /integer in the u8 range/ })
  t.throws(() => scalar.setU8(1, 2 ** 32), { message: /integer in the u8 range/ })
  t.throws(() => scalar.setU8(1, 1.9), { message: /integer in the u8 range/ })
  t.throws(() => scalar.setI32(0, 2 ** 32), { message: /i32 range/ })

  const innerAType = DynWinRtType.structType('DynWinRT.Tests.InnerA', [DynWinRtType.i32()])
  const innerBType = DynWinRtType.structType('DynWinRT.Tests.InnerB', [DynWinRtType.i32()])
  const outerType = DynWinRtType.structType('DynWinRT.Tests.Outer', [innerAType])
  const outer = DynWinRtStruct.create(outerType)
  const innerB = DynWinRtStruct.create(innerBType)
  t.throws(() => outer.setStruct(0, innerB), {
    message: /requires Struct.*found Struct/,
  })
})

test('box IReference values', (t) => {
  const valueType = DynWinRtType.u32()
  const referenceType = DynWinRtType.parameterized(WinGuid.parse('61c17706-2d65-11e0-9ae8-d48564015472'), [valueType])
  const reference = DynWinRtType.registerInterface('IReference_UInt32_Test', referenceType.iid()).addMethod(
    'get_Value',
    new DynWinRtMethodSig().addOut(valueType),
  )
  const boxed = DynWinRtValue.boxReference(DynWinRtValue.u32(17), valueType)

  t.is(reference.method(6).invoke(boxed, []).toNumber(), 17)
  t.true(DynWinRtValue.boxReference(DynWinRtValue.nullValue(), valueType).isNull())
})

test('round-trip IReference struct fields', (t) => {
  roInitialize(1)
  const valueType = DynWinRtType.u64()
  const referenceType = DynWinRtType.parameterized(WinGuid.parse('61c17706-2d65-11e0-9ae8-d48564015472'), [valueType])
  const reference = DynWinRtType.registerInterface('IReference_UInt64_Struct_Test', referenceType.iid()).addMethod(
    'get_Value',
    new DynWinRtMethodSig().addOut(valueType),
  )
  const holderType = DynWinRtType.structType('DynWinRT.Tests.OptionalUInt64Holder', [referenceType])
  const holder = DynWinRtStruct.create(holderType)

  holder.setObject(0, DynWinRtValue.boxReference(DynWinRtValue.u64(17n), valueType))
  t.is(reference.method(6).invoke(holder.getObject(0), []).toU64Bigint(), 17n)

  const incompatible = DynWinRtValue.activationFactory('Windows.Foundation.Uri')
  t.throws(() => holder.setObject(0, incompatible), {
    message: /80004002|No such interface/i,
  })
  incompatible.release()
  t.is(reference.method(6).invoke(holder.getObject(0), []).toU64Bigint(), 17n)

  holder.setObject(0, DynWinRtValue.nullValue())
  t.true(holder.getObject(0).isNull())
  t.throws(() => holder.setObject(0, DynWinRtValue.u64(17n)), {
    message: /WinRT object or null/,
  })
})

test('release WinRT object values deterministically', (t) => {
  const value = DynWinRtValue.activationFactory('Windows.Foundation.Uri')
  value.release()
  t.true(value.isNull())
  t.notThrows(() => value.release())
})

test('copy between WinRT IBuffer and Buffer or Uint8Array', (t) => {
  const empty = DynWinRtValue.fromBuffer(Buffer.alloc(0))
  t.deepEqual(empty.toBuffer(), Buffer.alloc(0))

  const input = Uint8Array.from([0, 1, 2, 0, 255, 128])
  const value = DynWinRtValue.fromBuffer(input)
  input.fill(9)
  const copy = value.toBuffer()
  value.release()

  t.true(Buffer.isBuffer(copy))
  t.deepEqual(copy, Buffer.from([0, 1, 2, 0, 255, 128]))
  t.throws(() => DynWinRtValue.u8Value(1).toBuffer(), {
    message: /Expected a Windows\.Storage\.Streams\.IBuffer/,
  })
  t.throws(() => DynWinRtValue.activationFactory('Windows.Foundation.Uri').toBuffer(), {
    message: /80004002|No such interface/i,
  })
})

test('round-trip WinRT value arrays', (t) => {
  const array = DynWinRtArray.fromI32Values([1, 2, 3])
  const copy = array.toValue()
  const temporary = copy.asArray()
  temporary.release()
  temporary.release()
  t.is(temporary.len(), 0)
  t.deepEqual(copy.asArray().toI32Vec(), [1, 2, 3])
  copy.release()
  t.is(array.len(), 3)
  t.deepEqual(array.toI32Vec(), [1, 2, 3])
  t.deepEqual(
    array.toValues().map((value) => value.toNumber()),
    [1, 2, 3],
  )
  t.deepEqual([...DynWinRtArray.fromU8Values([1, 2, 3]).toBuffer()], [1, 2, 3])
  t.throws(() => array.toU64Vec(), { message: /element type I32/ })
  t.throws(() => array.get(3), { message: /out of bounds/ })
  t.throws(() => array.get(2 ** 32), { message: /u32 range/ })
  t.throws(() => array.get(1.9), { message: /integer in the u32 range/ })
})

test('create vectors for large struct element types', (t) => {
  const rectType = DynWinRtType.structType('Windows.Graphics.RectInt32', [
    DynWinRtType.i32(),
    DynWinRtType.i32(),
    DynWinRtType.i32(),
    DynWinRtType.i32(),
  ])
  const vector = DynWinRtValue.createVector([], rectType)
  const vectorIid = DynWinRtType.parameterized(WinGuid.parse('913337e9-11a1-4345-a3a2-4e7f956e222d'), [rectType]).iid()

  t.notThrows(() => vector.cast(vectorIid))
})

function collectionProducerCases(elementType: DynWinRtType, items: DynWinRtValue[]) {
  const indexes = items.map((_, index) => DynWinRtValue.i32(index))
  return [
    { name: 'vector', create: () => DynWinRtValue.createVector(items, elementType) },
    {
      name: 'map key',
      create: () => DynWinRtValue.createMap(items, indexes, elementType, DynWinRtType.i32()),
    },
    {
      name: 'map value',
      create: () => DynWinRtValue.createMap(indexes, items, DynWinRtType.i32(), elementType),
    },
  ]
}

function collectionVectorReader(elementType: DynWinRtType) {
  const iid = DynWinRtType.parameterized(WinGuid.parse('913337e9-11a1-4345-a3a2-4e7f956e222d'), [elementType]).iid()
  return DynWinRtType.registerInterface(`CollectionBoundary.Vector.${iid.toString()}`, iid)
    .addMethod('GetAt', new DynWinRtMethodSig().addIn(DynWinRtType.u32()).addOut(elementType))
    .addMethod('get_Size', new DynWinRtMethodSig().addOut(DynWinRtType.u32()))
}

function collectionMapReader(keyType: DynWinRtType, valueType: DynWinRtType) {
  const iid = DynWinRtType.parameterized(WinGuid.parse('3c2925fe-8519-45c1-aa79-197b6718c1c1'), [
    keyType,
    valueType,
  ]).iid()
  return DynWinRtType.registerInterface(`CollectionBoundary.Map.${iid.toString()}`, iid)
    .addMethod('Lookup', new DynWinRtMethodSig().addIn(keyType).addOut(valueType))
    .addMethod('get_Size', new DynWinRtMethodSig().addOut(DynWinRtType.u32()))
}

function invokeCollectionReader(reader: DynWinRtType, collection: DynWinRtValue, slot: number, args: DynWinRtValue[]) {
  const typed = collection.cast(reader.iid())
  try {
    return reader.method(slot).invoke(typed, args)
  } finally {
    typed.release()
  }
}

function collectionProducerRoundTrips(elementType: DynWinRtType, item: DynWinRtValue, lookupKey = item) {
  const [vector, keyMap, valueMap] = collectionProducerCases(elementType, [item]).map(({ create }) => create())
  try {
    return [
      invokeCollectionReader(collectionVectorReader(elementType), vector, 6, [DynWinRtValue.u32(0)]),
      invokeCollectionReader(collectionMapReader(DynWinRtType.i32(), elementType), valueMap, 6, [DynWinRtValue.i32(0)]),
      invokeCollectionReader(collectionMapReader(elementType, DynWinRtType.i32()), keyMap, 6, [lookupKey]),
    ]
  } finally {
    vector.release()
    keyMap.release()
    valueMap.release()
  }
}

test('collection producers support recursively owned non-POD structs and reject invalid ones', (t) => {
  const referenceType = DynWinRtType.parameterized(WinGuid.parse('61c17706-2d65-11e0-9ae8-d48564015472'), [
    DynWinRtType.u32(),
  ])
  const referenceIface = DynWinRtType.registerInterface(
    'CollectionBoundary.NonPodReference',
    referenceType.iid(),
  ).addMethod('get_Value', new DynWinRtMethodSig().addOut(DynWinRtType.u32()))

  // Direct and nested HSTRING structs + HSTRING content equality in map lookup
  const strInner = DynWinRtType.structType('CollectionBoundary.OwnedString', [
    DynWinRtType.hstring(),
    DynWinRtType.boolType(),
  ])
  const strOuter = DynWinRtType.structType('CollectionBoundary.NestedOwnedString', [
    DynWinRtType.u8(),
    strInner,
  ])
  const innerVal = DynWinRtStruct.create(strInner)
  innerVal.setHstring(0, 'owned \u03bb')
  innerVal.setU8(1, 1)
  const outerVal = DynWinRtStruct.create(strOuter)
  outerVal.setU8(0, 7)
  outerVal.setStruct(1, innerVal)
  const [fromStrVec, fromStrMap, strKeyLookup] = collectionProducerRoundTrips(strOuter, outerVal.toValue())
  t.is(fromStrVec.asStruct().getStruct(1).getHstring(0), 'owned \u03bb')
  t.is(fromStrMap.asStruct().getStruct(1).getHstring(0), 'owned \u03bb')
  t.is(strKeyLookup.toNumber(), 0)
  fromStrVec.release()
  fromStrMap.release()
  strKeyLookup.release()

  // Direct and nested COM-reference structs (both non-null and null fields), surviving source release
  const refInner = DynWinRtType.structType('CollectionBoundary.OwnedReference', [
    DynWinRtType.hstring(),
    referenceType,
  ])
  const refOuter = DynWinRtType.structType('CollectionBoundary.NestedOwnedReference', [refInner])
  const boxed = DynWinRtValue.boxReference(DynWinRtValue.u32(42), DynWinRtType.u32())
  const populatedInner = DynWinRtStruct.create(refInner)
  populatedInner.setHstring(0, 'ref-item')
  populatedInner.setObject(1, boxed)
  const populatedOuter = DynWinRtStruct.create(refOuter)
  populatedOuter.setStruct(0, populatedInner)
  const nullOuter = DynWinRtStruct.create(refOuter)

  const vector = DynWinRtValue.createVector([populatedOuter.toValue(), nullOuter.toValue()], refOuter)
  const mapping = DynWinRtValue.createMap(
    [DynWinRtValue.i32(0), DynWinRtValue.i32(1)],
    [populatedOuter.toValue(), nullOuter.toValue()],
    DynWinRtType.i32(),
    refOuter,
  )
  boxed.release()
  try {
    const vectorReader = collectionVectorReader(refOuter)
    const mapReader = collectionMapReader(DynWinRtType.i32(), refOuter)
    for (const output of [
      invokeCollectionReader(vectorReader, vector, 6, [DynWinRtValue.u32(0)]),
      invokeCollectionReader(mapReader, mapping, 6, [DynWinRtValue.i32(0)]),
    ]) {
      const readInner = output.asStruct().getStruct(0)
      t.is(readInner.getHstring(0), 'ref-item')
      const obj = readInner.getObject(1)
      const typed = obj.cast(referenceType.iid())
      t.is(referenceIface.method(6).invoke(typed, []).toNumber(), 42)
      typed.release()
      obj.release()
      output.release()
    }
    const nullOut = invokeCollectionReader(vectorReader, vector, 6, [DynWinRtValue.u32(1)])
    t.true(nullOut.asStruct().getStruct(0).getObject(1).isNull())
    nullOut.release()
  } finally {
    vector.release()
    mapping.release()
  }

  // Zero-IID interface field inside a struct is still rejected even when empty
  const zeroIidStruct = DynWinRtType.structType('CollectionBoundary.ZeroIidField', [
    DynWinRtType.interface(WinGuid.parse('00000000-0000-0000-0000-000000000000')),
  ])
  for (const producer of collectionProducerCases(zeroIidStruct, [])) {
    t.throws(producer.create, undefined, producer.name)
  }
})

test('collection producers require exact struct and enum identities', (t) => {
  const expected = DynWinRtType.structType('CollectionBoundary.Expected', [DynWinRtType.i32()])
  const wrongStructs = [
    DynWinRtType.structType('CollectionBoundary.SameShape', [DynWinRtType.i32()]),
    DynWinRtType.structType('CollectionBoundary.Smaller', [DynWinRtType.u8()]),
    DynWinRtType.structType('CollectionBoundary.CrossType', [DynWinRtType.u32()]),
  ]
  const enumType = DynWinRtType.enumType('CollectionBoundary.Enum', ['One'], [1])
  const otherEnum = DynWinRtType.enumType('CollectionBoundary.OtherEnum', ['One'], [1])
  const cases: [DynWinRtType, DynWinRtValue][] = [
    ...wrongStructs.map((type): [DynWinRtType, DynWinRtValue] => [expected, DynWinRtStruct.create(type).toValue()]),
    [expected, DynWinRtValue.i32(1)],
    [DynWinRtType.i32(), DynWinRtStruct.create(expected).toValue()],
    [enumType, DynWinRtValue.enumValue(otherEnum, 1)],
    [DynWinRtType.i32(), DynWinRtValue.u32(1)],
    [DynWinRtType.boolType(), DynWinRtValue.u8Value(1)],
  ]
  for (const [type, value] of cases) {
    for (const producer of collectionProducerCases(type, [value])) {
      t.throws(producer.create, undefined, producer.name)
    }
  }
})

test('collection producers preserve exact scalars and checked projection aliases', (t) => {
  const enumType = DynWinRtType.enumType('CollectionBoundary.ScalarEnum', ['One'], [1])
  const cases: [DynWinRtType, DynWinRtValue, number, DynWinRtValue?][] = [
    [DynWinRtType.boolType(), DynWinRtValue.boolValue(true), 1],
    [DynWinRtType.i8Type(), DynWinRtValue.i8Value(-128), -128],
    [DynWinRtType.u8(), DynWinRtValue.u8Value(255), 255],
    [DynWinRtType.i16(), DynWinRtValue.i16(-32768), -32768],
    [DynWinRtType.u16(), DynWinRtValue.u16(65535), 65535],
    [DynWinRtType.i32(), DynWinRtValue.i32(-123), -123],
    [DynWinRtType.u32(), DynWinRtValue.u32(0xffffffff), 0xffffffff],
    [DynWinRtType.char16(), DynWinRtValue.u16(0x03bb), 0x03bb],
    [enumType, DynWinRtValue.enumValue(enumType, 1), 1],
    [enumType, DynWinRtValue.i32(1), 1],
    // HRESULT and I32 share collection IIDs; Lookup uses the common I32 projection.
    [DynWinRtType.hresult(), DynWinRtValue.hresult(-1), -1, DynWinRtValue.i32(-1)],
    [DynWinRtType.hresult(), DynWinRtValue.i32(-1), -1],
    [DynWinRtType.i8Type(), DynWinRtValue.i32(-128), -128],
    [DynWinRtType.i8Type(), DynWinRtValue.i32(127), 127],
    [DynWinRtType.u8(), DynWinRtValue.i32(0), 0],
    [DynWinRtType.u8(), DynWinRtValue.i32(255), 255],
    [DynWinRtType.char16(), DynWinRtValue.i32(65535), 65535],
  ]
  for (const [type, value, expected, lookupKey] of cases) {
    const [fromVector, fromMap, keyLookup] = collectionProducerRoundTrips(type, value, lookupKey)
    t.is(fromVector.toNumber(), expected)
    t.is(fromMap.toNumber(), expected)
    t.is(keyLookup.toNumber(), 0)
  }
  for (const [type, values] of [
    [DynWinRtType.i8Type(), [-129, 128]],
    [DynWinRtType.u8(), [-1, 256, 257]],
    [DynWinRtType.char16(), [-1, 65536]],
  ] as const) {
    for (const value of values) {
      for (const producer of collectionProducerCases(type, [DynWinRtValue.i32(value)])) {
        t.throws(producer.create, undefined, producer.name)
      }
    }
  }
})

test('collection producers retain direct strings and nullable references with the expected IID', (t) => {
  roInitialize(1)
  const [stringVector, stringMap, stringKey] = collectionProducerRoundTrips(
    DynWinRtType.hstring(),
    DynWinRtValue.hstring('owned \u03bb'),
  )
  t.is(stringVector.toString(), 'owned \u03bb')
  t.is(stringMap.toString(), 'owned \u03bb')
  t.is(stringKey.toNumber(), 0)

  const referenceType = DynWinRtType.parameterized(WinGuid.parse('61c17706-2d65-11e0-9ae8-d48564015472'), [
    DynWinRtType.u32(),
  ])
  const reference = DynWinRtType.registerInterface('CollectionBoundary.Reference', referenceType.iid()).addMethod(
    'get_Value',
    new DynWinRtMethodSig().addOut(DynWinRtType.u32()),
  )
  for (const type of [referenceType, DynWinRtType.interface(referenceType.iid()), DynWinRtType.object()]) {
    const source = DynWinRtValue.boxReference(DynWinRtValue.u32(17), DynWinRtType.u32())
    const items = [source, DynWinRtValue.nullValue()]
    const vector = DynWinRtValue.createVector(items, type)
    const mapping = DynWinRtValue.createMap(
      [DynWinRtValue.i32(0), DynWinRtValue.i32(1)],
      items,
      DynWinRtType.i32(),
      type,
    )
    source.release()
    try {
      const vectorReader = collectionVectorReader(type)
      const mapReader = collectionMapReader(DynWinRtType.i32(), type)
      for (const value of [
        invokeCollectionReader(vectorReader, vector, 6, [DynWinRtValue.u32(0)]),
        invokeCollectionReader(mapReader, mapping, 6, [DynWinRtValue.i32(0)]),
      ]) {
        const typed = value.cast(referenceType.iid())
        t.is(reference.method(6).invoke(typed, []).toNumber(), 17)
        typed.release()
        value.release()
      }
      t.true(invokeCollectionReader(vectorReader, vector, 6, [DynWinRtValue.u32(1)]).isNull())
      t.true(invokeCollectionReader(mapReader, mapping, 6, [DynWinRtValue.i32(1)]).isNull())
    } finally {
      vector.release()
      mapping.release()
    }
  }
  const incompatible = DynWinRtValue.activationFactory('Windows.Foundation.Uri')
  try {
    for (const value of [incompatible, DynWinRtValue.i32(17)]) {
      for (const producer of collectionProducerCases(referenceType, [value])) {
        t.throws(producer.create, undefined, producer.name)
      }
    }
  } finally {
    incompatible.release()
  }
})

test('collection producers support all small POD structs across vectors and maps', (t) => {
  const cases = [
    {
      name: 'CollectionBoundary.Byte',
      fields: [DynWinRtType.u8()],
      write: (s: DynWinRtStruct) => s.setU8(0, 201),
      read: (s: DynWinRtStruct) => s.getU8(0),
      expected: 201,
    },
    {
      name: 'CollectionBoundary.Short',
      fields: [DynWinRtType.i16()],
      write: (s: DynWinRtStruct) => s.setI16(0, -1234),
      read: (s: DynWinRtStruct) => s.getI16(0),
      expected: -1234,
    },
    {
      name: 'CollectionBoundary.Int',
      fields: [DynWinRtType.i32()],
      write: (s: DynWinRtStruct) => s.setI32(0, 123456),
      read: (s: DynWinRtStruct) => s.getI32(0),
      expected: 123456,
    },
    {
      name: 'Windows.Graphics.PointInt32',
      fields: [DynWinRtType.i32(), DynWinRtType.i32()],
      write: (s: DynWinRtStruct) => s.setI32(1, -42),
      read: (s: DynWinRtStruct) => s.getI32(1),
      expected: -42,
    },
    ...['Point', 'Size'].map((name) => ({
      name: `Windows.Foundation.${name}`,
      fields: [DynWinRtType.f32(), DynWinRtType.f32()],
      write: (s: DynWinRtStruct) => s.setF32(1, 2.5),
      read: (s: DynWinRtStruct) => s.getF32(1),
      expected: 2.5,
    })),
  ]
  for (const entry of cases) {
    const type = DynWinRtType.structType(entry.name, entry.fields)
    const value = DynWinRtStruct.create(type)
    entry.write(value)
    for (const producer of collectionProducerCases(type, [])) {
      t.false(producer.create().isNull())
    }
    const [fromVector, fromMap, keyLookup] = collectionProducerRoundTrips(type, value.toValue())
    t.is(entry.read(fromVector.asStruct()), entry.expected)
    t.is(entry.read(fromMap.asStruct()), entry.expected)
    t.is(keyLookup.toNumber(), 0)
  }
})

test('collection producers support empty and populated large POD vectors and maps', (t) => {
  const cases = [
    {
      name: 'Windows.Graphics.RectInt32',
      fields: Array.from({ length: 4 }, () => DynWinRtType.i32()),
      write: (s: DynWinRtStruct) => {
        s.setI32(0, 10)
        s.setI32(3, 40)
      },
      read: (s: DynWinRtStruct) => s.getI32(3),
      expected: 40,
    },
    {
      name: 'Windows.Foundation.Rect',
      fields: Array.from({ length: 4 }, () => DynWinRtType.f32()),
      write: (s: DynWinRtStruct) => {
        s.setF32(0, 1.5)
        s.setF32(3, 9.25)
      },
      read: (s: DynWinRtStruct) => s.getF32(3),
      expected: 9.25,
    },
    {
      name: 'Windows.Devices.Geolocation.BasicGeoposition',
      fields: Array.from({ length: 3 }, () => DynWinRtType.f64()),
      write: (s: DynWinRtStruct) => {
        s.setF64(0, 47.64)
        s.setF64(2, 123.5)
      },
      read: (s: DynWinRtStruct) => s.getF64(2),
      expected: 123.5,
    },
    {
      name: 'Windows.UI.Input.ManipulationDelta',
      fields: [
        DynWinRtType.structType('Windows.Foundation.Point', [DynWinRtType.f32(), DynWinRtType.f32()]),
        DynWinRtType.f32(),
        DynWinRtType.f32(),
        DynWinRtType.f32(),
      ],
      write: (s: DynWinRtStruct) => {
        s.setF32(1, 2.5)
        s.setF32(3, -3.5)
      },
      read: (s: DynWinRtStruct) => s.getF32(3),
      expected: -3.5,
    },
  ]
  for (const entry of cases) {
    const type = DynWinRtType.structType(entry.name, entry.fields)
    for (const producer of collectionProducerCases(type, [])) {
      const col = producer.create()
      t.false(col.isNull())
      col.release()
    }
    const item = DynWinRtStruct.create(type)
    entry.write(item)
    const [fromVector, fromMap, keyLookup] = collectionProducerRoundTrips(type, item.toValue())
    t.is(entry.read(fromVector.asStruct()), entry.expected)
    t.is(entry.read(fromMap.asStruct()), entry.expected)
    t.is(keyLookup.toNumber(), 0)
  }
})

test('collection producers support floating scalars and GUIDs across vectors and maps', (t) => {
  const guidStr = '9e365e57-48b2-4160-956f-c7385120bbfc'
  const cases = [
    {
      type: DynWinRtType.f32(),
      value: DynWinRtValue.f32(1.5),
      read: (v: DynWinRtValue) => v.toF64(),
      expected: 1.5,
    },
    {
      type: DynWinRtType.f64(),
      value: DynWinRtValue.f64(-2.25),
      read: (v: DynWinRtValue) => v.toF64(),
      expected: -2.25,
    },
    {
      type: DynWinRtType.guidType(),
      value: DynWinRtValue.guid(WinGuid.parse(guidStr)),
      read: (v: DynWinRtValue) => v.toGuid().toString().toLowerCase(),
      expected: guidStr,
    },
  ]
  for (const entry of cases) {
    for (const producer of collectionProducerCases(entry.type, [])) {
      const col = producer.create()
      t.false(col.isNull())
      col.release()
    }
    const [fromVector, fromMap, keyLookup] = collectionProducerRoundTrips(entry.type, entry.value)
    t.is(entry.read(fromVector), entry.expected)
    t.is(entry.read(fromMap), entry.expected)
    t.is(keyLookup.toNumber(), 0)
  }
})

test('collection producers support 64-bit scalars on all architectures', (t) => {
  for (const [type, value, read] of [
    [DynWinRtType.i64(), DynWinRtValue.i64(-123n), (value: DynWinRtValue) => value.toI64Bigint()],
    [DynWinRtType.u64(), DynWinRtValue.u64(123n), (value: DynWinRtValue) => value.toU64Bigint()],
  ] as const) {
    const [fromVector, fromMap, keyLookup] = collectionProducerRoundTrips(type, value)
    t.is(read(fromVector), read(value))
    t.is(read(fromMap), read(value))
    t.is(keyLookup.toNumber(), 0)
  }
})

test('parse GUIDs', (t) => {
  const iid = '00000000-0000-0000-c000-000000000046'
  t.is(WinGuid.parse(iid).toString().toLowerCase(), iid)
  t.throws(() => WinGuid.parse('not-a-guid'))
})

test('report package identity state', (t) => {
  t.is(typeof hasPackageIdentity(), 'boolean')
})

test('progress callbacks do not keep Node alive after completion', async (t) => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('./progress-exit-child.mjs', import.meta.url))], {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  })

  let stdout = ''
  let stderr = ''
  child.stdout.setEncoding('utf8')
  child.stderr.setEncoding('utf8')
  child.stdout.on('data', (chunk) => {
    stdout += chunk
  })
  child.stderr.on('data', (chunk) => {
    stderr += chunk
  })

  let timedOut = false
  const timeout = setTimeout(() => {
    timedOut = true
    child.kill()
  }, 10_000)
  t.teardown(() => {
    clearTimeout(timeout)
    if (child.exitCode === null && child.signalCode === null) {
      child.kill()
    }
  })

  const code = await new Promise<number | null>((resolve, reject) => {
    child.once('error', reject)
    child.once('close', resolve)
  })
  clearTimeout(timeout)

  t.false(timedOut, 'child process remained alive after the progress operation completed')
  t.is(code, 0, stderr)
  t.regex(stdout, /progress-exit-ok/)
})

test('WinRT async, progress, delegates, and shutdown survive a broken stderr pipe', async (t) => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('./broken-stderr-child.mjs', import.meta.url))], {
    stdio: ['pipe', 'pipe', 'pipe'],
    env: { ...process.env, DYNWINRT_ASYNC_TRACE: '1' },
    windowsHide: true,
  })

  let stdout = ''
  child.stdout.setEncoding('utf8')
  child.stdout.on('data', (chunk) => {
    stdout += chunk
  })

  let timedOut = false
  const timeout = setTimeout(() => {
    timedOut = true
    child.kill()
  }, 15_000)
  t.teardown(() => {
    clearTimeout(timeout)
    if (child.exitCode === null && child.signalCode === null) {
      child.kill()
    }
  })

  // Close the read end of the child's stderr pipe before letting it proceed.
  await new Promise<void>((resolve) => {
    if (child.stderr.destroyed && child.stderr.closed) {
      resolve()
      return
    }
    child.stderr.once('close', () => resolve())
    child.stderr.destroy()
  })
  child.stdin.end('go\n')

  const [code, signal] = await new Promise<[number | null, NodeJS.Signals | null]>((resolve, reject) => {
    child.once('error', reject)
    child.once('close', (exitCode, exitSignal) => resolve([exitCode, exitSignal]))
  })
  clearTimeout(timeout)

  t.false(timedOut, 'broken-stderr child timed out')
  t.is(signal, null)
  t.is(code, 0, `expected exit code 0 on broken stderr, got ${code}; stdout=${stdout}`)
  t.regex(stdout, /broken-stderr-ok/)
})

test('struct progress callbacks retain nested interface values', async (t) => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('./struct-progress-child.mjs', import.meta.url))], {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  })

  let stdout = ''
  let stderr = ''
  child.stdout.setEncoding('utf8')
  child.stderr.setEncoding('utf8')
  child.stdout.on('data', (chunk) => {
    stdout += chunk
  })
  child.stderr.on('data', (chunk) => {
    stderr += chunk
  })

  let timedOut = false
  const timeout = setTimeout(() => {
    timedOut = true
    child.kill()
  }, 20_000)
  t.teardown(() => {
    clearTimeout(timeout)
    if (child.exitCode === null && child.signalCode === null) {
      child.kill()
    }
  })

  const code = await new Promise<number | null>((resolve, reject) => {
    child.once('error', reject)
    child.once('close', resolve)
  })
  clearTimeout(timeout)

  t.false(timedOut, 'struct progress child timed out')
  t.is(code, 0, stderr)
  t.regex(stdout, /struct-progress-ok/)
})

test('scheduled WinUI starts complete and tear down pending uv_async handles on worker termination', async (t) => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('./scheduled-start-worker-child.mjs', import.meta.url))], {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  })

  let stdout = ''
  let stderr = ''
  child.stdout.setEncoding('utf8')
  child.stderr.setEncoding('utf8')
  child.stdout.on('data', (chunk) => {
    stdout += chunk
  })
  child.stderr.on('data', (chunk) => {
    stderr += chunk
  })

  let timedOut = false
  const timeout = setTimeout(() => {
    timedOut = true
    child.kill()
  }, 15_000)
  t.teardown(() => {
    clearTimeout(timeout)
    if (child.exitCode === null && child.signalCode === null) {
      child.kill()
    }
  })

  const code = await new Promise<number | null>((resolve, reject) => {
    child.once('error', reject)
    child.once('close', resolve)
  })
  clearTimeout(timeout)

  t.false(timedOut, 'scheduled start worker child timed out')
  t.is(code, 0, stderr)
  t.is(stderr, '')
  t.regex(stdout, /scheduled-start-worker-ok/)
})

test('WinRT entrypoints reject Classic COM payloads instead of treating them as null', (t) => {
  roInitialize(1)
  const factoryIid = WinGuid.parse('44a9796f-723e-4fdf-a218-033e75b0c084')
  const uriFactoryType = DynWinRtType.registerInterface('IUriFactoryComRejectionTest', factoryIid).addMethod(
    'CreateUri',
    new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.object()),
  )
  const method = uriFactoryType.method(6)
  const activation = DynWinRtValue.activationFactory('Windows.Foundation.Uri')
  const uriFactory = activation.cast(factoryIid)
  const sidecars = [
    DynCom.bstr('classic-com-bstr'),
    DynCom.variant(DynComVariant.i32(7)),
    DynCom.buffer(Uint8Array.from([1, 2, 3])),
  ]
  t.teardown(() => {
    for (const sidecar of sidecars) sidecar.release()
    uriFactory.release()
    activation.release()
  })

  for (const sidecar of sidecars) {
    t.false(sidecar.isNull())
    t.throws(() => unboxObject(sidecar), { message: /Classic COM payload/ })
    t.throws(() => DynWinRtValue.boxReference(sidecar, DynWinRtType.hstring()), { message: /Classic COM payload/ })
    t.throws(() => DynWinRtValue.createXamlApplication(sidecar), { message: /Classic COM payload/ })
    t.throws(() => DynWinRtValue.createXamlApplication(uriFactory, sidecar), { message: /Classic COM payload/ })
    t.throws(() => sidecar.toBuffer(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.toPromise(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.cancel(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.onProgress(() => {}), { message: /Classic COM payload/ })
    t.throws(() => sidecar.cast(factoryIid), { message: /Classic COM payload/ })
    t.throws(() => sidecar.toNumber(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.toBool(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.toI64(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.toI64Bigint(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.toU64Bigint(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.toF64(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.toGuid(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.asRaw(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.identityRaw(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.asArray(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.asStruct(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.getEnumInt(), { message: /Classic COM payload/ })
    t.throws(() => sidecar.getEnumName(), { message: /Classic COM payload/ })

    t.throws(() => method.invoke(sidecar, []), { message: /Classic COM payload/ })
    t.throws(() => method.invoke(uriFactory, [sidecar]), { message: /Classic COM payload/ })
    t.throws(() => method.invokeAll(sidecar, []), { message: /Classic COM payload/ })
    t.throws(() => method.invokeAll(uriFactory, [sidecar]), { message: /Classic COM payload/ })
    t.throws(() => method.invokeScheduled(sidecar, []), { message: /Classic COM payload/ })
    t.throws(() => method.invokeScheduled(uriFactory, [sidecar]), { message: /Classic COM payload/ })
    t.throws(() => method.getString(sidecar), { message: /Classic COM payload/ })
    t.throws(() => method.getI32(sidecar), { message: /Classic COM payload/ })
    t.throws(() => method.getU32(sidecar), { message: /Classic COM payload/ })
    t.throws(() => method.getI64(sidecar), { message: /Classic COM payload/ })
    t.throws(() => method.getU64(sidecar), { message: /Classic COM payload/ })
    t.throws(() => method.getF32(sidecar), { message: /Classic COM payload/ })
    t.throws(() => method.getF64(sidecar), { message: /Classic COM payload/ })
    t.throws(() => method.getBool(sidecar), { message: /Classic COM payload/ })
    t.throws(() => method.getObj(sidecar), { message: /Classic COM payload/ })
    t.throws(() => method.getStringOnIid(sidecar, factoryIid), { message: /Classic COM payload/ })
    t.throws(() => method.getI32OnIid(sidecar, factoryIid), { message: /Classic COM payload/ })
    t.throws(() => method.getBoolOnIid(sidecar, factoryIid), { message: /Classic COM payload/ })
    t.throws(() => method.getU32OnIid(sidecar, factoryIid), { message: /Classic COM payload/ })
    t.throws(() => method.getF64OnIid(sidecar, factoryIid), { message: /Classic COM payload/ })
    t.throws(() => method.getObjOnIid(sidecar, factoryIid), { message: /Classic COM payload/ })
    t.throws(() => method.setHstring(sidecar, 'x'), { message: /Classic COM payload/ })
    t.throws(() => method.setBool(sidecar, true), { message: /Classic COM payload/ })
    t.throws(() => method.setI32(sidecar, 1), { message: /Classic COM payload/ })
    t.throws(() => method.setU32(sidecar, 1), { message: /Classic COM payload/ })
    t.throws(() => method.setI64(sidecar, 1n), { message: /Classic COM payload/ })
    t.throws(() => method.setU64(sidecar, 1n), { message: /Classic COM payload/ })
    t.throws(() => method.setF32(sidecar, 1.5), { message: /Classic COM payload/ })
    t.throws(() => method.setF64(sidecar, 1.5), { message: /Classic COM payload/ })
    t.throws(() => method.setObj(sidecar, uriFactory), { message: /Classic COM payload/ })
    t.throws(() => method.setObj(uriFactory, sidecar), { message: /Classic COM payload/ })
    t.throws(() => method.invokeHstring(sidecar, 'x'), { message: /Classic COM payload/ })
    t.throws(() => method.invokeHstringToString(sidecar, 'x'), { message: /Classic COM payload/ })
    t.throws(() => method.invoke2Hstring(sidecar, 'a', 'b'), { message: /Classic COM payload/ })
    t.throws(() => method.invokeI32(sidecar, 1), { message: /Classic COM payload/ })
    t.throws(() => method.invokeU32(sidecar, 1), { message: /Classic COM payload/ })
    t.throws(() => method.invokeF64(sidecar, 1.5), { message: /Classic COM payload/ })
    t.throws(() => method.invokeBool(sidecar, true), { message: /Classic COM payload/ })
    t.throws(() => method.invokeObj(sidecar, uriFactory), { message: /Classic COM payload/ })
    t.throws(() => method.invokeObj(uriFactory, sidecar), { message: /Classic COM payload/ })
    t.throws(() => method.invokeObjToBool(sidecar, uriFactory), { message: /Classic COM payload/ })
    t.throws(() => method.invokeObjToBool(uriFactory, sidecar), { message: /Classic COM payload/ })
    t.throws(() => rawGetString(method, sidecar), { message: /Classic COM payload/ })
    t.throws(() => rawGetI32(method, sidecar), { message: /Classic COM payload/ })
  }
})

test('strict numeric validation, float toNumber(), setI64 number support, and canonical GUID casing', (t) => {
  roInitialize(1)
  // Value factories
  t.is(DynWinRtValue.i8Value(-128).toNumber(), -128)
  t.is(DynWinRtValue.i8Value(-0).toNumber(), 0)
  t.is(DynWinRtValue.i8Value(127).toNumber(), 127)
  t.is(DynWinRtValue.u8Value(0).toNumber(), 0)
  t.is(DynWinRtValue.u8Value(255).toNumber(), 255)
  t.is(DynWinRtValue.i16(-32768).toNumber(), -32768)
  t.is(DynWinRtValue.i16(32767).toNumber(), 32767)
  t.is(DynWinRtValue.u16(0).toNumber(), 0)
  t.is(DynWinRtValue.u16(65535).toNumber(), 65535)
  t.is(DynWinRtValue.i32(-2147483648).toNumber(), -2147483648)
  t.is(DynWinRtValue.i32(2147483647).toNumber(), 2147483647)

  for (const invalid of [-129, 128, 1.5, Number.NaN, Number.POSITIVE_INFINITY]) {
    t.throws(() => DynWinRtValue.i8Value(invalid), { message: /i8 range/ })
    t.throws(() => DynWinRtArray.fromI8Values([0, invalid]), { message: /i8 range/ })
  }
  for (const invalid of [-1, 256, 0.5, Number.NaN, Number.POSITIVE_INFINITY]) {
    t.throws(() => DynWinRtValue.u8Value(invalid), { message: /u8 range/ })
    t.throws(() => DynWinRtArray.fromU8Values([0, invalid]), { message: /u8 range/ })
  }
  for (const invalid of [-32769, 32768, 1.25, Number.NaN, Number.NEGATIVE_INFINITY]) {
    t.throws(() => DynWinRtValue.i16(invalid), { message: /i16 range/ })
    t.throws(() => DynWinRtArray.fromI16Values([0, invalid]), { message: /i16 range/ })
  }
  for (const invalid of [-1, 65536, 1.25, Number.NaN, Number.POSITIVE_INFINITY]) {
    t.throws(() => DynWinRtValue.u16(invalid), { message: /u16 range/ })
    t.throws(() => DynWinRtArray.fromU16Values([0, invalid]), { message: /u16 range/ })
  }
  for (const invalid of [-2147483649, 2147483648, 1.5, Number.NaN, Number.POSITIVE_INFINITY]) {
    t.throws(() => DynWinRtValue.i32(invalid), { message: /i32 range/ })
    t.throws(() => DynWinRtArray.fromI32Values([0, invalid]), { message: /i32 range/ })
  }
  for (const overflow of [3.5e38, -3.5e38, Number.MAX_VALUE, -Number.MAX_VALUE]) {
    t.throws(() => DynWinRtValue.f32(overflow), { message: /f32 range/ })
    t.throws(() => DynWinRtArray.fromF32Values([1.5, overflow]), { message: /f32 range/ })
  }

  // Float toNumber() works; toI64()/toBool() reject floats instead of silently truncating.
  const single = DynWinRtValue.f32(1.5)
  const double = DynWinRtValue.f64(-2.25)
  t.is(single.toNumber(), 1.5)
  t.is(double.toNumber(), -2.25)
  t.true(Number.isNaN(DynWinRtValue.f32(Number.NaN).toNumber()))
  t.is(DynWinRtValue.f32(Number.POSITIVE_INFINITY).toNumber(), Number.POSITIVE_INFINITY)
  t.is(DynWinRtValue.f64(Number.NEGATIVE_INFINITY).toNumber(), Number.NEGATIVE_INFINITY)
  t.throws(() => single.toI64(), { message: /Cannot convert.*to number/ })
  t.throws(() => double.toI64(), { message: /Cannot convert.*to number/ })
  t.throws(() => single.toBool(), { message: /Cannot convert.*to number/ })
  t.throws(() => double.toBool(), { message: /Cannot convert.*to number/ })

  // MethodHandle fast-path numeric validation rejects invalid inputs before dispatch.
  const dummyIid = WinGuid.parse('d9b4f2a1-7e3c-4a81-9f25-0c6b3d8e1a42')
  const method = DynWinRtType.registerInterface('INumericValidationMethodTest', dummyIid)
    .addMethod('M', new DynWinRtMethodSig().addIn(DynWinRtType.i32()))
    .method(6)
  const target = DynWinRtValue.nullValue()
  for (const invalid of [1.5, Number.NaN, Number.POSITIVE_INFINITY, 2 ** 31, -2147483649]) {
    t.throws(() => method.setI32(target, invalid), { message: /i32 range/ })
    t.throws(() => method.invokeI32(target, invalid), { message: /i32 range/ })
  }
  for (const invalid of [-1, 1.5, Number.NaN, Number.POSITIVE_INFINITY, 2 ** 32]) {
    t.throws(() => method.setU32(target, invalid), { message: /u32 range/ })
    t.throws(() => method.invokeU32(target, invalid), { message: /u32 range/ })
  }
  for (const invalid of [1.5, Number.NaN, Number.POSITIVE_INFINITY, Number.MAX_SAFE_INTEGER + 1]) {
    t.throws(() => method.setI64(target, invalid), { message: /safe integer/ })
    t.throws(() => method.setU64(target, invalid), { message: /safe integer/ })
  }
  t.throws(() => method.setI64(target, 1n << 63n), { message: /signed 64-bit/ })
  t.throws(() => method.setI64(target, -(1n << 63n) - 1n), { message: /signed 64-bit/ })
  t.throws(() => method.setU64(target, -1), { message: /safe integer/ })
  t.throws(() => method.setU64(target, -1n), { message: /unsigned 64-bit/ })
  t.throws(() => method.setU64(target, 1n << 64n), { message: /unsigned 64-bit/ })
  for (const overflow of [3.5e38, -3.5e38]) {
    t.throws(() => method.setF32(target, overflow), { message: /f32 range/ })
  }

  // DynWinRtStruct.setI64 accepts safe JS numbers as well as bigint, matching setU64 & DynWinRtValue.i64.
  const structType = DynWinRtType.structType('DynWinRT.Tests.NumericContractsStruct', [
    DynWinRtType.i64(),
    DynWinRtType.guidType(),
  ])
  const record = DynWinRtStruct.create(structType)
  record.setI64(0, 42)
  t.is(record.getI64(0), 42n)
  record.setI64(0, -Number.MAX_SAFE_INTEGER)
  t.is(record.getI64(0), -9_007_199_254_740_991n)
  record.setI64(0, -0)
  t.is(record.getI64(0), 0n)
  record.setI64(0, -(2n ** 63n))
  t.is(record.getI64(0), -(2n ** 63n))
  for (const invalid of [1.5, Number.NaN, Number.POSITIVE_INFINITY, Number.MAX_SAFE_INTEGER + 1]) {
    t.throws(() => record.setI64(0, invalid), { message: /safe integer/ })
  }
  t.throws(() => {
    // @ts-expect-error setI64 accepts bigint | number, never string
    record.setI64(0, '42')
  })

  // Canonical lowercase RFC 4122 GUID string formatting across WinGuid, DynWinRtValue, and struct fields.
  const upper = '9E365E57-48B2-4160-956F-C7385120BBFC'
  const expectedLower = '9e365e57-48b2-4160-956f-c7385120bbfc'
  const parsed = WinGuid.parse(upper)
  record.setGuid(1, parsed)
  t.is(parsed.toString(), expectedLower)
  t.is(DynWinRtValue.guid(parsed).toString(), expectedLower)
  t.is(record.getGuid(1).toString(), expectedLower)
})

test('inspectError classifies numbers and projected codes without reading messages', (t) => {
  const { inspectError } = winrtRuntime
  const denied = inspectError({
    hresult: 0x80070005,
    get message() {
      throw new Error('localized')
    },
  })
  t.is(denied.surface, 'unknown')
  t.is(denied.code, 'ERR_ACCESS_DENIED')
  t.is(denied.hresult, 0x80070005 | 0)
  t.is(denied.hresultHex, '0x80070005')
  t.is(denied.win32Error, 5)
  t.deepEqual(denied, inspectError(Object.assign(new Error('\u62d2\u7edd\u8bbf\u95ee'), { win32Error: 5 })))
  t.is(inspectError({ win32Error: 170 }).retryable, true)
  t.is(inspectError({ win32Error: 12345 }).code, 'ERR_WIN32_LAST_ERROR')
  for (const code of ['ERR_WINRT_CANCELED', 'ERR_WINRT_MEMORY_BUFFER_IN_USE', 'ERR_SCOPE_DISPOSED']) {
    const info = inspectError({ code })
    t.is(info.code, code)
    t.is(info.surface, 'winrt')
    t.is(info.retryable, false)
    t.truthy(info.remediation)
  }
  const revoked = Proxy.revocable({}, {})
  revoked.revoke()
  for (const value of [
    undefined, null, 'failure', new Error('0x80070005'), { hresult: NaN }, { win32Error: -1 }, revoked.proxy,
  ]) {
    t.deepEqual(inspectError(value), { code: 'ERR_UNKNOWN', surface: 'unknown', retryable: false })
  }
})

test('synchronous WinRT failures attach signed 32-bit .hresult and preserve .code and .message', (t) => {
  roInitialize(1)
  const missing = t.throws(() => DynWinRtValue.activationFactory('DynWinRT.Tests.NonExistentClass')) as winrtRuntime.DynWinRtError
  t.is(missing.hresult, 0x80040154 | 0) // REGDB_E_CLASSNOTREG
  t.is(missing.code, 'GenericFailure')
  t.is(missing.surface, 'winrt')
  t.is(missing.dynwinrtCode, 'ERR_CLASS_NOT_REGISTERED')
  t.is(missing.hresultHex, '0x80040154')
  t.is(missing.retryable, false)
  t.regex(missing.remediation!, /addComponentDllDirectory/)
  t.is(winrtRuntime.inspectError(missing).remediation, missing.remediation)
  t.regex(missing.message, /Windows App SDK/)
  t.is(winrtRuntime.inspectError(missing).code, 'ERR_CLASS_NOT_REGISTERED')
  t.regex(missing.message, /ActivationFactory 'DynWinRT\.Tests\.NonExistentClass'/)

  const factoryIid = WinGuid.parse('44a9796f-723e-4fdf-a218-033e75b0c084')
  const unknownIid = WinGuid.parse('11111111-2222-3333-4444-555555555555')
  const factory = DynWinRtValue.activationFactory('Windows.Foundation.Uri')
  t.teardown(() => factory.release())

  const qiErr = t.throws(() => factory.cast(unknownIid)) as winrtRuntime.DynWinRtError
  t.is(qiErr.hresult, 0x80004002 | 0) // E_NOINTERFACE
  t.is(qiErr.code, 'GenericFailure')
  t.regex(qiErr.message, /QueryInterface failed: 0x80004002/i)

  const uriFactory = factory.cast(factoryIid)
  t.teardown(() => uriFactory.release())
  const uriFactoryType = DynWinRtType.registerInterface('IUriFactoryHresultErrTest', factoryIid).addMethod(
    'CreateUri',
    new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.object()),
  )
  const invokeErr = t.throws(() =>
    uriFactoryType.method(6).invoke(uriFactory, [DynWinRtValue.hstring('not a valid uri')]),
  ) as winrtRuntime.DynWinRtError
  t.is(invokeErr.hresult, 0x80070057 | 0) // E_INVALIDARG
  t.is(invokeErr.win32Error, 87)
  t.is(winrtRuntime.inspectError(invokeErr).code, 'ERR_INVALID_ARGUMENT')
  t.is(invokeErr.code, 'GenericFailure')
  t.regex(invokeErr.message, /0x80070057/i)
})

test('cached factories survive independent releases and tear down on apartment and Worker exit', (t) => {
  const typecheck = (iid: WinGuid) => {
    // @ts-expect-error release takes no arguments.
    DynWinRtArray.fromI32Values([]).release(1)
    const name = 'Windows.Foundation.Uri'
    const factory: DynWinRtValue = DynWinRtValue._cachedActivationFactory(name, iid)
    DynWinRtValue._cachedActivationFactory(name).release()
    DynWinRtValue._cachedActivationFactory(name, null).release()
    // @ts-expect-error The class name must be a string.
    DynWinRtValue._cachedActivationFactory(42)
    // @ts-expect-error A GUID string must first be parsed into a WinGuid.
    DynWinRtValue._cachedActivationFactory(name, iid.toString())
    return factory
  }
  void typecheck

  for (const mode of ['managed', 'worker']) {
    const child = spawnSync(
      process.execPath,
      [fileURLToPath(new URL('./activation-factory-child.mjs', import.meta.url)), mode],
      { encoding: 'utf8', timeout: 15_000, windowsHide: true },
    )
    t.is(child.status, 0, `${mode}: ${child.error ?? ''}\n${child.stdout}\n${child.stderr}`)
    t.regex(child.stdout, /activation-factory-ok/)
  }
})

test('runtime diagnostics observe live payloads without initializing or draining the apartment', (t) => {
  const child = spawnSync(
    process.execPath,
    ['--expose-gc', fileURLToPath(new URL('./runtime-diagnostics-child.mjs', import.meta.url))],
    { encoding: 'utf8', timeout: 30_000, windowsHide: true },
  )
  t.is(child.status, 0, `${child.error ?? ''}\n${child.stdout}\n${child.stderr}`)
  t.regex(child.stdout, /runtime-diagnostics-ok/)
})

test('roInitialize reports RPC_E_CHANGED_MODE and enterRoApartment provides disposable apartment leases', async (t) => {
  const child = spawnSync(
    process.execPath,
    [fileURLToPath(new URL('./ro-apartment-child.mjs', import.meta.url))],
    { encoding: 'utf8', timeout: 15_000, windowsHide: true },
  )
  t.is(child.status, 0, `${child.stdout}\n${child.stderr}`)
  t.regex(child.stdout, /ro-apartment-ok/)
})
