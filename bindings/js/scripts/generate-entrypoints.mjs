// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const packageDir = fileURLToPath(new URL('..', import.meta.url))
const distDir = join(packageDir, 'dist')
// Native import and require share function identity. Bundlers supporting the
// module condition get static Node imports and can drop the unused factory.
const support = readFileSync(join(packageDir, 'runtime', 'winrt-support-v1.js'), 'utf8')
const supportExports = 'WINRT_SUPPORT_VERSION, requireWinrtSupport, createWinrtSupport, unwrapNativeValue'
writeFileSync(join(distDir, 'winrt-support-v1.mjs'), `import support from './winrt-support-v1.cjs'
export const { ${supportExports} } = support
`)
writeFileSync(join(distDir, 'winrt-support-v1.esm.mjs'), `import { AsyncLocalStorage, AsyncResource } from 'node:async_hooks'
import { types as utilTypes } from 'node:util'
import { createRequire } from 'node:module'
function unwrapNativeValue(value) {
  const load = createRequire(typeof __filename === 'string' ? __filename : import.meta.url)
  return load('@microsoft/dynwinrt').unwrapNativeValue(value)
}
${support}
export { ${supportExports} }
`)
writeFileSync(join(distDir, 'winrt-support-v1.cjs'), `'use strict'
let AsyncLocalStorage, AsyncResource, utilTypes
try { ({ AsyncLocalStorage, AsyncResource } = require('node:async_hooks')) } catch {}
try { utilTypes = require('node:util').types } catch {}
function unwrapNativeValue(value) { return require('@microsoft/dynwinrt').unwrapNativeValue(value) }
${support}
module.exports = { ${supportExports} }
`)
writeFileSync(join(distDir, 'winrt-support-v1.d.ts'), readFileSync(join(packageDir, 'runtime', 'winrt-support-v1.d.ts')))
const comSupport = readFileSync(join(packageDir, 'runtime', 'com-support-v1.js'), 'utf8')
writeFileSync(join(distDir, 'com-support-v1.cjs'), `'use strict'
${comSupport}
module.exports = { createComSupport }
`)
writeFileSync(join(distDir, 'com-support-v1.mjs'), `import support from './com-support-v1.cjs'
export const { createComSupport } = support
`)
writeFileSync(join(distDir, 'com-support-v1.esm.mjs'), `${comSupport}
export { createComSupport }
`)
writeFileSync(join(distDir, 'com-support-v1.d.ts'), readFileSync(join(packageDir, 'runtime', 'com-support-v1.d.ts')))
const loader = readFileSync(join(distDir, 'index.js'), 'utf8')
const nativeExports = [
  ...loader.matchAll(/^module\.exports\.([A-Za-z_$][\w$]*) = nativeBinding\.\1$/gm),
].map((match) => match[1])

if (nativeExports.length === 0) {
  throw new Error('No N-API exports found in dist/index.js')
}

const comOnlyExports = new Set([
  'COM_APARTMENT_STA',
  'COM_APARTMENT_MTA',
  'coGetObject',
  'coUninitialize',
  'enterComApartment',
  'getErrorInfo',
  'getRunningObjectTable',
  'initializeCom',
  'setProxyImpersonation',
])
const comExports = new Set([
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
const comTypeAliases = ['DynWinRTValue', 'WinGUID', 'DynComDecimal']
const opaqueComTypes = new Set(['DynComAllocation'])
const comTypeExports = [
  ...[...comExports].filter((name) => !opaqueComTypes.has(name)),
  ...comTypeAliases,
  'DynComSafeArrayBound',
]
const disposableComClasses = [
  'DynWin32Callback',
  'DynComApartment',
  'DynComAllocation',
  'DynComDispatchInvokeResult',
  'DynComDispatchParams',
  'DynComExcepInfo',
  'DynComNativeStruct',
  'DynComNativeStructArray',
  'DynComNativeUnion',
  'DynComOwnedHandle',
  'DynComPropVariant',
  'DynComRawMemory',
  'DynComRawOwnedComPointer',
  'DynComSafeArray',
  'DynComSink',
  'DynComStatStg',
  'DynComStgMedium',
  'DynComVariant',
]
const win32BrandedHandleNames = [
  'HANDLE',
  'HWND',
  'HACCEL',
  'HBITMAP',
  'HBRUSH',
  'HCURSOR',
  'HDC',
  'HDESK',
  'HDWP',
  'HENHMETAFILE',
  'HFILE',
  'HFONT',
  'HGDIOBJ',
  'HGLOBAL',
  'HHOOK',
  'HICON',
  'HIMAGELIST',
  'HINSTANCE',
  'HKEY',
  'HKL',
  'HLOCAL',
  'HMENU',
  'HMETAFILE',
  'HMODULE',
  'HMONITOR',
  'HPALETTE',
  'HPEN',
  'HRAWINPUT',
  'HRGN',
  'HRSRC',
  'HTHEME',
  'HWINSTA',
  'SC_HANDLE',
  'SERVICE_STATUS_HANDLE',
  'DPI_AWARENESS_CONTEXT',
]
const comHandleTypeExports = [
  'DynComHandle',
  'DynComHandleInput',
  ...win32BrandedHandleNames,
  'HwndInput',
  'HgdiobjInput',
  'HmoduleInput',
]
const optionalDiagnosticFields = [
  '  readonly hresult?: number',
  '  readonly hresultHex?: string',
  '  readonly win32Error?: number',
  '  readonly remediation?: string',
]
const legacyErrorFields = [
  '  readonly dynwinrtCode?: string',
  ...optionalDiagnosticFields,
  '  readonly retryable?: boolean',
]
const opaqueComDeclarations = [
  '/** Structured COM error metadata attached to synchronous and asynchronous Classic COM failures. */',
  'export interface DynComError extends Error {',
  ...legacyErrorFields,
  "  readonly surface?: 'com'",
  '  readonly code?: string',
  '  readonly stage?: string',
  '}',
  '/** `CLSCTX` activation flags accepted by `DynCom.coCreateInstance()` and `DynCom.coGetClassObject()`. */',
  'export declare const DynComClsCtx: {',
  '  readonly InprocServer: 1',
  '  readonly InprocHandler: 2',
  '  readonly LocalServer: 4',
  '  readonly RemoteServer: 16',
  '  readonly All: 23',
  '}',
  'export type DynComClsCtx = (typeof DynComClsCtx)[keyof typeof DynComClsCtx]',
  'type _DisposableComResource = SymbolConstructor extends {',
  '  readonly dispose: infer DisposeSymbol extends symbol',
  '}',
  '  ? { [K in DisposeSymbol]: () => void }',
  '  : {}',
  'declare const _DisposableComResourceBase: abstract new () => _DisposableComResource',
  'declare const dynComAllocationBrand: unique symbol',
  'declare const dynComImplementationBrand: unique symbol',
  'export interface DynComAllocation extends _DisposableComResource {',
  '  readonly [dynComAllocationBrand]: never',
  '  readonly released: boolean',
  '  release(): void',
  '  dispose(): void',
  '}',
  'export interface DynComImplementation {',
  '  readonly [dynComImplementationBrand]: never',
  '}',
]
const comAbiExports = new Set([
  ...comExports,
  'DynCom',
  'DynComBorrowedCopyPlan',
  'DynComInterface',
  'DynComMethodHandle',
  'DynComMethodSig',
  'DynComType',
])
const comAbiTypeExports = [
  ...[...comAbiExports].filter((name) => !opaqueComTypes.has(name)),
  ...comTypeAliases,
  'DynComSafeArrayBound',
]
const rawComTypeNames = new Set([
  'DynComRaw',
  'DynComRawCleanup',
  'DynComRawMemory',
  'DynComRawOwnedComPointer',
  'DynComRawPointer',
  'DynComRawStructLayout',
  'DynComRawUnionLayout',
])
const comUnsafeExports = new Set([
  ...comAbiExports,
  'DynComUnsafe',
  'DynComUnsafeInterface',
  ...rawComTypeNames,
])
const comUnsafeTypeExports = [
  ...[...comUnsafeExports].filter(
    (name) => !opaqueComTypes.has(name) && !rawComTypeNames.has(name),
  ),
  ...comTypeAliases,
  'DynComSafeArrayBound',
]
const rawComDeclarations = [
  'export declare class DynComRaw {',
  '  private constructor()',
  '  static pointerSize(): number',
  '}',
  'export declare class DynComRawCleanup {',
  '  private constructor()',
  '  static coTaskMemFree(pointer: DynComRawPointer): void',
  '  static localFree(pointer: DynComRawPointer): void',
  '  static globalFree(pointer: DynComRawPointer): void',
  '  static sysFreeString(pointer: DynComRawPointer): void',
  '  static safeArrayDestroy(pointer: DynComRawPointer): void',
  '  static variantClear(memory: DynComRawMemory, offset?: bigint | number | null): void',
  '  static propVariantClear(memory: DynComRawMemory, offset?: bigint | number | null): void',
  '  static releaseStgMedium(memory: DynComRawMemory, offset?: bigint | number | null): void',
  '  static closeHandle(pointer: DynComRawPointer): void',
  '  static destroyIcon(pointer: DynComRawPointer): void',
  '  static deleteObject(pointer: DynComRawPointer): void',
  '  static regCloseKey(pointer: DynComRawPointer): void',
  '  static destroyMenu(pointer: DynComRawPointer): void',
  '  static deleteDC(pointer: DynComRawPointer): void',
  '}',
  'export declare class DynComRawMemory extends _DisposableComResourceBase {',
  '  private constructor()',
  '  static allocate(size: bigint | number, alignment?: bigint | number | null): DynComRawMemory',
  '  static fromUnsafeAddress(address: bigint | number, size: bigint | number, alignment: bigint | number): DynComRawMemory',
  '  static fromUnsafePointer(pointer: DynComRawPointer, size: bigint | number, alignment: bigint | number): DynComRawMemory',
  '  readonly size: bigint',
  '  readonly alignment: bigint',
  '  readonly released: boolean',
  '  release(): void',
  '  dispose(): void',
  '  pointer(offset?: bigint | number | null): DynComRawPointer',
  '  readBytes(offset: bigint | number, length: bigint | number): Buffer',
  '  writeBytes(offset: bigint | number, value: Buffer | Uint8Array): void',
  '  readI8(offset: bigint | number): number',
  '  writeI8(offset: bigint | number, value: number): void',
  '  readU8(offset: bigint | number): number',
  '  writeU8(offset: bigint | number, value: number): void',
  '  readI16(offset: bigint | number): number',
  '  writeI16(offset: bigint | number, value: number): void',
  '  readU16(offset: bigint | number): number',
  '  writeU16(offset: bigint | number, value: number): void',
  '  readI32(offset: bigint | number): number',
  '  writeI32(offset: bigint | number, value: number): void',
  '  readU32(offset: bigint | number): number',
  '  writeU32(offset: bigint | number, value: number): void',
  '  readI64(offset: bigint | number): bigint',
  '  writeI64(offset: bigint | number, value: bigint): void',
  '  readU64(offset: bigint | number): bigint',
  '  writeU64(offset: bigint | number, value: bigint): void',
  '  readF32(offset: bigint | number): number',
  '  writeF32(offset: bigint | number, value: number): void',
  '  readF64(offset: bigint | number): number',
  '  writeF64(offset: bigint | number, value: number): void',
  '  readIsize(offset: bigint | number): bigint',
  '  writeIsize(offset: bigint | number, value: bigint): void',
  '  readUsize(offset: bigint | number): bigint',
  '  writeUsize(offset: bigint | number, value: bigint): void',
  '  readPointer(offset: bigint | number): DynComRawPointer',
  '  writePointer(offset: bigint | number, value: DynComRawPointer): void',
  '}',
  'export declare class DynComRawPointer {',
  '  private constructor()',
  '  static fromAddress(bits: bigint | number): DynComRawPointer',
  "  static fromManagedBorrowed(value: import('./index.js').DynWinRTValue): DynComRawPointer",
  '  static null(): DynComRawPointer',
  '  readonly address: bigint',
  '  readonly isNull: boolean',
  '  offset(byteOffset: bigint | number): DynComRawPointer',
  "  toValue(): import('./index.js').DynWinRTValue",
  '}',
  'export declare class DynComRawOwnedComPointer extends _DisposableComResourceBase {',
  '  private constructor()',
  "  static addRef(value: import('./index.js').DynWinRTValue): DynComRawOwnedComPointer",
  "  static queryInterface(value: import('./index.js').DynWinRTValue, iid: import('./index.js').WinGuid): DynComRawOwnedComPointer",
  "  static adoptTransferred(pointer: DynComRawPointer, iid?: import('./index.js').WinGuid | null): DynComRawOwnedComPointer",
  "  static assumeTransferred(pointer: DynComRawPointer, iid?: import('./index.js').WinGuid | null): DynComRawOwnedComPointer",
  '  readonly address: bigint',
  '  readonly released: boolean',
  '  pointer(): DynComRawPointer',
  '  retain(): DynComRawOwnedComPointer',
  "  query(iid: import('./index.js').WinGuid): DynComRawOwnedComPointer",
  '  release(): void',
  '  dispose(): void',
  '  detach(): DynComRawPointer',
  '  transferTo(memory: DynComRawMemory, offset?: bigint | number | null): void',
  "  intoManaged(iid?: import('./index.js').WinGuid | null): import('./index.js').DynWinRTValue",
  '}',
  'export declare class DynComRawStructLayout {',
  '  private constructor()',
  '  static fromDescriptor(descriptor: string): DynComRawStructLayout',
  '  readonly qualifiedName: string',
  '  readonly descriptor: string',
  '  readonly size: bigint',
  '  readonly alignment: bigint',
  "  byValueType(): import('./index.js').DynComType",
  "  pointerType(nullable?: boolean | null): import('./index.js').DynComType",
  "  createValue(bytes?: Buffer | Uint8Array | null): import('./index.js').DynWinRTValue",
  "  readValueBytes(value: import('./index.js').DynWinRTValue): Buffer",
  '}',
  'export declare class DynComRawUnionLayout {',
  '  private constructor()',
  '  static fromDescriptor(descriptor: string): DynComRawUnionLayout',
  '  readonly qualifiedName: string',
  '  readonly descriptor: string',
  '  readonly size: bigint',
  '  readonly alignment: bigint',
  "  pointerType(nullable?: boolean | null): import('./index.js').DynComType",
  "  byValueType(): import('./index.js').DynComType",
  "  createValue(activeField: string, bytes?: Buffer | Uint8Array | null): import('./index.js').DynWinRTValue",
  "  readValueBytes(value: import('./index.js').DynWinRTValue): Buffer",
  "  assertActiveField(value: import('./index.js').DynWinRTValue, activeField: string): Buffer",
  '}',
]

const winrtExports = nativeExports.filter(
  (name) => !name.startsWith('DynCom') && !name.startsWith('DynWin32') &&
    !name.startsWith('win32') && !comOnlyExports.has(name),
)
const winrtValueHelpers = [
  'AsyncStatus',
  'PropertyType',
  'WinRtPropertyValue',
  'typedPropertyValue',
  'isTypedPropertyValue',
  'ObjectValueView',
  'MutableObjectValueView',
  'objectValueView',
  'WINRT_TICKS_PER_MILLISECOND',
  'WINRT_TICKS_PER_SECOND',
  'WINRT_EPOCH_OFFSET_TICKS',
  'dateToWinrtDateTime',
  'winrtDateTimeToDate',
  'winrtDateTimeToEpochMs',
  'msToWinrtTimeSpan',
  'winrtTimeSpanToMs',
]
const customWinrtTypeExports = new Set([
  'inspectError',
  'getRuntimeDiagnostics',
  'initWinappsdk',
  'enterWinappsdk',
  'DynWinRtWinAppSdkContext',
  'shutdownWinappsdk',
  'initializeWithWindow',
  'getWindowIdFromWindow',
  'getWindowFromWindowId',
  'getDisplayIdFromMonitor',
  'getMonitorFromDisplayId',
  'getIconIdFromIcon',
  'getIconFromIconId',
  'unboxObject',
  'toWinrtObject',
  'toWinrtObjectWithOwnership',
  'DynWinRtApartment',
  'enterRoApartment',
  'DynWinRtCompositionOwner',
  'sameWinrtObject',
  'withByteView',
])
writeFacade('winrt', winrtExports, [
  ...winrtExports.filter((name) => !customWinrtTypeExports.has(name)),
  'DynWinRtImplementationMethod',
  'DynWinRtCancelOptions',
  'DynWinRtOverrideInterfaceSpec',
  'DynWinRtCompositionResult',
], [], [
  '/** Point-in-time diagnostics. Counts may overlap, and are not a synchronization barrier. */',
  'export interface RuntimeDiagnostics {',
  '  readonly thread: {',
  '    readonly managedApartmentDepth: number',
  '    readonly manualWinrtApartmentDepth: number',
  '    readonly manualComApartmentDepth: number',
  '    readonly apartmentOwnersLive: number',
  '    readonly activeProjectedScopes: number',
  '    readonly cachedActivationFactories: number',
  '  }',
  '  readonly winrt: {',
  '    readonly values: number',
  '    readonly structs: number',
  '    readonly arrays: number',
  '    readonly delegates: number',
  '    readonly eventTokens: number',
  '    readonly asyncOperations: number',
  '    readonly asyncPendingWaits: number',
  '    readonly memoryBufferPins: number',
  '  }',
  '  readonly com: {',
  '    readonly values: number',
  '    readonly references: number',
  '    readonly variants: number',
  '    readonly safeArrays: number',
  '    readonly allocations: number',
  '    readonly sinks: number',
  '    readonly pendingCompletions: number',
  '  }',
  '  readonly win32: {',
  '    readonly resources: number',
  '    /** Allocator-backed subset of resources. */',
  '    readonly allocations: number',
  '    readonly pendingIo: number',
  '    readonly messageWindows: number',
  '    readonly callbacks: number',
  '  }',
  '}',
  'export declare function getRuntimeDiagnostics(): RuntimeDiagnostics',
  '/** Structural interface satisfied by generated WinRT classes, interfaces, callable delegates, and `_obj` adapters. */',
  'export interface WinRtObject {',
  '  /** @internal */',
  "  readonly _obj: import('./index.js').DynWinRtValue",
  '}',
  '/** Accepted inputs for raw WinRT `Object` (`IInspectable`) parameter positions without auto-boxing. */',
  "export type WinRtObjectInput = import('./index.js').DynWinRtValue | WinRtObject | null",
  '/** @deprecated Use `WinRtObject` instead. */',
  'export type DynWinRtObject = WinRtObject',
  '/** @deprecated Use `WinRtObjectInput` or `WinRtAutoBoxable` instead. */',
  'export type DynWinRtObjectInput = WinRtObjectInput',
  '/** Structural shape of `Windows.Foundation.DateTime` (100ns ticks since 1601-01-01 UTC). */',
  'export interface WinRtDateTime { universalTime: bigint }',
  '/** Structural shape of `Windows.Foundation.TimeSpan` (signed 100ns ticks). */',
  'export interface WinRtTimeSpan { duration: bigint }',
  '/** Structural shape of `Windows.Foundation.Point`. */',
  'export interface WinRtPoint { x: number; y: number }',
  '/** Structural shape of `Windows.Foundation.Size`. */',
  'export interface WinRtSize { width: number; height: number }',
  '/** Structural shape of `Windows.Foundation.Rect`. */',
  'export interface WinRtRect { x: number; y: number; width: number; height: number }',
  'export declare const WINRT_TICKS_PER_MILLISECOND: 10000n',
  'export declare const WINRT_TICKS_PER_SECOND: 10000000n',
  'export declare const WINRT_EPOCH_OFFSET_TICKS: 116444736000000000n',
  'export declare function dateToWinrtDateTime(value: Date | number): WinRtDateTime',
  'export declare function winrtDateTimeToDate(value: WinRtDateTime | bigint): Date',
  'export declare function winrtDateTimeToEpochMs(value: WinRtDateTime | bigint): number',
  'export declare function msToWinrtTimeSpan(milliseconds: number): WinRtTimeSpan',
  'export declare function winrtTimeSpanToMs(value: WinRtTimeSpan | bigint): number',
  'export declare const AsyncStatus: {',
  '  readonly Started: 0',
  '  readonly Completed: 1',
  '  readonly Canceled: 2',
  '  readonly Error: 3',
  '}',
  'export type AsyncStatus = (typeof AsyncStatus)[keyof typeof AsyncStatus]',
  'export declare const PropertyType: {',
  '  readonly Empty: 0',
  '  readonly UInt8: 1',
  '  readonly Int16: 2',
  '  readonly UInt16: 3',
  '  readonly Int32: 4',
  '  readonly UInt32: 5',
  '  readonly Int64: 6',
  '  readonly UInt64: 7',
  '  readonly Single: 8',
  '  readonly Double: 9',
  '  readonly Char16: 10',
  '  readonly Boolean: 11',
  '  readonly String: 12',
  '  readonly Inspectable: 13',
  '  readonly DateTime: 14',
  '  readonly TimeSpan: 15',
  '  readonly Guid: 16',
  '  readonly Point: 17',
  '  readonly Size: 18',
  '  readonly Rect: 19',
  '  readonly OtherType: 20',
  '  readonly UInt8Array: 1025',
  '  readonly Int16Array: 1026',
  '  readonly UInt16Array: 1027',
  '  readonly Int32Array: 1028',
  '  readonly UInt32Array: 1029',
  '  readonly Int64Array: 1030',
  '  readonly UInt64Array: 1031',
  '  readonly SingleArray: 1032',
  '  readonly DoubleArray: 1033',
  '  readonly Char16Array: 1034',
  '  readonly BooleanArray: 1035',
  '  readonly StringArray: 1036',
  '  readonly InspectableArray: 1037',
  '  readonly DateTimeArray: 1038',
  '  readonly TimeSpanArray: 1039',
  '  readonly GuidArray: 1040',
  '  readonly PointArray: 1041',
  '  readonly SizeArray: 1042',
  '  readonly RectArray: 1043',
  '  readonly OtherTypeArray: 1044',
  '}',
  'export type PropertyType = (typeof PropertyType)[keyof typeof PropertyType]',
  'export declare class WinRtPropertyValue<T = unknown> {',
  '  readonly propertyType: PropertyType',
  '  readonly value: T',
  '  constructor(propertyType: PropertyType, value: T)',
  '}',
  'export declare function typedPropertyValue<T>(propertyType: PropertyType, value: T): WinRtPropertyValue<T>',
  'export declare function isTypedPropertyValue(value: unknown): value is WinRtPropertyValue',
  'export type WinRtTypedArray =',
  '  | Uint8Array',
  '  | Int16Array',
  '  | Uint16Array',
  '  | Int32Array',
  '  | Uint32Array',
  '  | BigInt64Array',
  '  | BigUint64Array',
  '  | Float32Array',
  '  | Float64Array',
  'export type WinRtAutoBoxable =',
  '  | WinRtObjectInput',
  '  | boolean',
  '  | string',
  "  | import('./index.js').WinGuid",
  '  | Date',
  '  | WinRtTypedArray',
  '  | WinRtPropertyValue',
  '  | readonly boolean[]',
  '  | readonly string[]',
  "  | readonly import('./index.js').WinGuid[]",
  '  | readonly Date[]',
  'export type WinRtUnboxedObject =',
  '  | boolean',
  '  | number',
  '  | bigint',
  '  | string',
  '  | WinRtDateTime',
  '  | WinRtTimeSpan',
  '  | WinRtPoint',
  '  | WinRtSize',
  '  | WinRtRect',
  '  | WinRtTypedArray',
  '  | WinRtPropertyValue',
  '  | number[]',
  '  | bigint[]',
  '  | boolean[]',
  '  | string[]',
  '  | WinRtDateTime[]',
  '  | WinRtTimeSpan[]',
  '  | WinRtPoint[]',
  '  | WinRtSize[]',
  '  | WinRtRect[]',
  '  | WinRtUnboxedObject[]',
  '  | WinRtObject',
  "  | import('./index.js').DynWinRtValue",
  '  | null',
  'export interface UnboxObjectOptions {',
  '  readonly preserveType?: boolean',
  '}',
  'export declare function unboxObject(value: unknown, options?: UnboxObjectOptions): WinRtUnboxedObject',
  "export declare function toWinrtObject(value: WinRtAutoBoxable): import('./index.js').DynWinRtValue",
  "export declare function toWinrtObject(value: unknown, propertyType: PropertyType): import('./index.js').DynWinRtValue",
  "export declare function toWinrtObject(value: WinRtAutoBoxable, propertyType?: PropertyType): import('./index.js').DynWinRtValue",
  '/** @internal Atomic single-read boxing helper returning `[value, owned]` so generated code and map views release only newly boxed handles. */',
  "export declare function toWinrtObjectWithOwnership(value: WinRtAutoBoxable, propertyType?: PropertyType): [import('./index.js').DynWinRtValue, boolean]",
  'export interface WinRtReadOnlyObjectMap<K extends string = string> extends WinRtObject {',
  '  readonly size: number',
  '  has(key: K): boolean',
  "  get(key: K): WinRtObject | import('./index.js').DynWinRtValue | null | undefined",
  "  lookup(key: K): WinRtObject | import('./index.js').DynWinRtValue | null",
  '  keys(): IterableIterator<K>',
  "  values(): IterableIterator<WinRtObject | import('./index.js').DynWinRtValue | null>",
  "  entries(): IterableIterator<[K, WinRtObject | import('./index.js').DynWinRtValue | null]>",
  "  [Symbol.iterator](): IterableIterator<[K, WinRtObject | import('./index.js').DynWinRtValue | null]>",
  '}',
  'export interface WinRtMutableObjectMap<K extends string = string> extends WinRtReadOnlyObjectMap<K> {',
  '  set(key: K, value: WinRtObjectInput): this',
  '  insert(key: K, value: WinRtObjectInput): boolean',
  '  delete(key: K): boolean',
  '  remove(key: K): void',
  '  clear(): void',
  '}',
  'export declare class ObjectValueView<K extends string = string, TRaw extends WinRtReadOnlyObjectMap<K> = WinRtReadOnlyObjectMap<K>> {',
  '  constructor(mapping: TRaw, options?: UnboxObjectOptions)',
  '  readonly raw: TRaw',
  '  readonly preserveType: boolean',
  '  readonly size: number',
  '  readonly length: number',
  '  has(key: K): boolean',
  '  hasKey(key: K): boolean',
  '  get(key: K): WinRtUnboxedObject | undefined',
  '  lookup(key: K): WinRtUnboxedObject',
  '  keys(): IterableIterator<K>',
  '  values(): IterableIterator<WinRtUnboxedObject>',
  '  entries(): IterableIterator<[K, WinRtUnboxedObject]>',
  '  [Symbol.iterator](): IterableIterator<[K, WinRtUnboxedObject]>',
  '  forEach(callbackfn: (value: WinRtUnboxedObject, key: K, map: this) => void, thisArg?: unknown): void',
  '}',
  'export declare class MutableObjectValueView<K extends string = string, TRaw extends WinRtMutableObjectMap<K> = WinRtMutableObjectMap<K>> extends ObjectValueView<K, TRaw> {',
  '  constructor(mapping: TRaw, options?: UnboxObjectOptions)',
  '  readonly raw: TRaw',
  '  set(key: K, value: WinRtAutoBoxable): this',
  '  set(key: K, value: unknown, propertyType: PropertyType): this',
  '  insert(key: K, value: WinRtAutoBoxable): boolean',
  '  insert(key: K, value: unknown, propertyType: PropertyType): boolean',
  '  delete(key: K): boolean',
  '  remove(key: K): void',
  '  clear(): void',
  '}',
  'export declare function objectValueView<K extends string, TRaw extends WinRtMutableObjectMap<K>>(mapping: TRaw, options?: UnboxObjectOptions): MutableObjectValueView<K, TRaw>',
  'export declare function objectValueView<K extends string, TRaw extends WinRtReadOnlyObjectMap<K>>(mapping: TRaw, options?: UnboxObjectOptions): ObjectValueView<K, TRaw>',
  '/** Option flags for `MddBootstrapInitialize2` (`MddBootstrapInitializeOptions`). */',
  'export declare const WinAppSdkInitializeOptions: {',
  '  readonly None: 0',
  '  readonly OnErrorDebugBreak: 1',
  '  readonly OnErrorDebugBreakIfDebuggerAttached: 2',
  '  readonly OnErrorFailFast: 4',
  '  readonly OnNoMatchShowUi: 8',
  '  readonly OnPackageIdentityNoop: 16',
  '}',
  'export type WinAppSdkInitializeOptions = number',
  '/** Locate a candidate without loading it; version filters require a versioned path. */',
  "export declare function findWinappsdkBootstrapDll(options?: { major?: number; minor?: number; arch?: 'x64' | 'arm64'; searchRoots?: readonly string[] }): string | null",
  '/** Full parameter bag for `initWinappsdk(options)` and `enterWinappsdk(options)`. */',
  'export interface WinAppSdkBootstrapOptions {',
  '  readonly major?: number',
  '  readonly minor?: number',
  '  readonly versionTag?: string',
  '  readonly minVersion?: bigint | number | string | readonly [number, number, number, number]',
  '  readonly options?: number',
  '  readonly bootstrapDllPath?: string',
  '}',
  '/** Initialize from the imported generated SDK configuration; does not initialize COM. */',
  'export declare function initWinappsdk(): void',
  '/** Explicit versions keep the existing native/environment initialization behavior. */',
  'export declare function initWinappsdk(major: number, minor: number, bootstrapDllPath?: string): void',
  '/** Initialize with full `MddBootstrapInitialize2` options. */',
  'export declare function initWinappsdk(options: WinAppSdkBootstrapOptions): void',
  '/** Balance one active Windows App SDK bootstrap initialization via `MddBootstrapShutdown()`. */',
  'export declare function shutdownWinappsdk(): void',
  '/** Accepted inputs for numeric Win32 handle parameters (`HMONITOR`, `HICON`). */',
  'export type WinRtHandleInput = bigint | number',
  '/** Accepted inputs for Win32 `HWND` parameters, including Electron `BrowserWindow.getNativeWindowHandle()` buffers. */',
  'export type WinRtHwndInput = bigint | number | Buffer | Uint8Array',
  '/** Structural shape of `Microsoft.UI.WindowId`. */',
  'export interface WinRtWindowId { value: bigint }',
  '/** Structural shape of `Microsoft.UI.DisplayId`. */',
  'export interface WinRtDisplayId { value: bigint }',
  '/** Structural shape of `Microsoft.UI.IconId`. */',
  'export interface WinRtIconId { value: bigint }',
  '/** Bind a WinRT desktop UI object to an owner `HWND` via `IInitializeWithWindow::Initialize`. */',
  "export declare function initializeWithWindow(obj: import('./index.js').DynWinRtValue | WinRtObject, hwnd: WinRtHwndInput): void",
  '/** Compare two `IUnknown`-backed `DynWinRtValue` objects (WinRT objects, WinRT delegates, or COM interface wrappers) by canonical COM `IUnknown` identity (`QueryInterface(IID_IUnknown)`), rejecting non-object values and COM sidecar payloads. */',
  "export declare function sameWinrtObject(a: import('./index.js').DynWinRtValue | WinRtObject | null | undefined, b: import('./index.js').DynWinRtValue | WinRtObject | null | undefined): boolean",
  '/** Borrow a raw or projected WinRT buffer as a zero-copy byte view for a synchronous callback only. */',
  "export declare function withByteView<T>(value: import('./index.js').DynWinRtValue | WinRtObject, callback: (view: Uint8Array) => T extends PromiseLike<unknown> ? never : T): T",
  '/** Convert a Win32 `HWND` to a `Microsoft.UI.WindowId`. */',
  'export declare function getWindowIdFromWindow(hwnd: WinRtHwndInput): WinRtWindowId',
  '/** Convert a `Microsoft.UI.WindowId` (or raw integer) to a Win32 `HWND`. */',
  'export declare function getWindowFromWindowId(windowId: WinRtWindowId | bigint | number): bigint',
  '/** Convert a Win32 `HMONITOR` to a `Microsoft.UI.DisplayId`. */',
  'export declare function getDisplayIdFromMonitor(hmonitor: WinRtHandleInput): WinRtDisplayId',
  '/** Convert a `Microsoft.UI.DisplayId` (or raw integer) to a Win32 `HMONITOR`. */',
  'export declare function getMonitorFromDisplayId(displayId: WinRtDisplayId | bigint | number): bigint',
  '/** Convert a Win32 `HICON` to a `Microsoft.UI.IconId`. */',
  'export declare function getIconIdFromIcon(hicon: WinRtHandleInput): WinRtIconId',
  '/** Convert a `Microsoft.UI.IconId` (or raw integer) to a Win32 `HICON`. */',
  'export declare function getIconFromIconId(iconId: WinRtIconId | bigint | number): bigint',
  "export type DynApiSurface = 'winrt' | 'com' | 'win32' | 'unknown'",
  'export interface DynErrorInfo {',
  '  readonly code: string',
  '  readonly surface: DynApiSurface',
  '  readonly stage?: string',
  ...optionalDiagnosticFields,
  '  readonly retryable: boolean',
  '}',
  '/** Normalize native and projected diagnostics without parsing the error message. */',
  'export declare function inspectError(error: unknown): DynErrorInfo',
  '/** Structured WinRT error metadata attached to synchronous and asynchronous WinRT failures. */',
  'export interface DynWinRtError extends Error {',
  ...legacyErrorFields,
  "  readonly surface?: 'winrt'",
  '  readonly code?: string',
  '}',
  'type _DisposableWinRtResource = SymbolConstructor extends {',
  '  readonly dispose: infer DisposeSymbol extends symbol',
  '}',
  '  ? { [K in DisposeSymbol]: () => void }',
  '  : {}',
  'declare const _DisposableWinRtResourceBase: abstract new () => _DisposableWinRtResource',
  'export declare class DynWinRtWinAppSdkContext extends _DisposableWinRtResourceBase {',
  '  private constructor()',
  '  readonly disposed: boolean',
  '  resourcePriPath(): string',
  '  shutdown(): void',
  '  dispose(): void',
  '}',
  'export declare function enterWinappsdk(): DynWinRtWinAppSdkContext',
  'export declare function enterWinappsdk(major: number, minor: number, bootstrapDllPath?: string): DynWinRtWinAppSdkContext',
  'export declare function enterWinappsdk(options: WinAppSdkBootstrapOptions): DynWinRtWinAppSdkContext',
  'export declare class DynWinRtApartment extends _DisposableWinRtResourceBase {',
  '  private constructor()',
  '  readonly apartmentType: number',
  '  readonly disposed: boolean',
  '  dispose(): void',
  '}',
  '/**',
  ' * Enter WinRT: `0` = single-threaded apartment (STA), `1` = multi-threaded apartment (MTA, default).',
  ' * Unlike Win32 `COINIT_MULTITHREADED = 0`, zero selects STA. Prefer this lease over',
  ' * `roInitialize()` and use `using` or `.dispose()` before thread or Worker exit.',
  ' */',
  'export declare function enterRoApartment(apartmentType?: number | undefined | null): DynWinRtApartment',
  'export declare class DynWinRtCompositionOwner extends _DisposableWinRtResourceBase {',
  '  private constructor()',
  '  disconnect(): void',
  '  dispose(): void',
  '  readonly isClosed: boolean',
  '  readonly isAlive: boolean',
  '  takeError(): string | null',
  '}',
  '/** A generated interface plan and its synchronous, metadata-ordered dispatcher. */',
  'export interface DynWinRtImplementationDescriptor {',
  "  readonly plan: import('./index.js').DynWinRtInterfacePlan",
  "  readonly dispatch: (vtableIndex: number, args: import('./index.js').DynWinRtValue[]) => import('./index.js').DynWinRtValue[]",
  '}',
  'export interface DynWinRtImplementationType { implementation(handlers: never): DynWinRtImplementationDescriptor }',
  'type ImplementationHandlers<T> = T extends { implementation(handlers: infer H): DynWinRtImplementationDescriptor } ? H : never',
  'export type DynWinRtImplementationOptions<T extends readonly DynWinRtImplementationType[]> = {',
  '  readonly interfaces: { readonly [K in keyof T]: readonly [T[K], NoInfer<ImplementationHandlers<T[K]>>] }',
  '}',
  'export declare class DynWinRtImplementationHandle<T> extends _DisposableWinRtResourceBase {',
  '  private constructor()',
  '  readonly value: T',
  "  toValue(): import('./index.js').DynWinRtValue",
  '  release(): void',
  '  disconnect(): void',
  '  dispose(): void',
  '  readonly isClosed: boolean',
  '  takeError(): string | null',
  '}',
])
writeFileSync(
  join(distDir, 'com-handles.d.ts'),
  [
    '// Generated by scripts/generate-entrypoints.mjs - do not edit',
    'declare const dynComHandleBrand: unique symbol',
    '/** Nominal zero-runtime-cost Win32 handle brand (still a plain `bigint` at runtime). */',
    'export type DynComHandle<Tag extends string> = bigint & {',
    '  readonly [dynComHandleBrand]: Tag',
    '}',
    '/** Accepts a matching branded handle or an unbranded numeric/bigint literal, while rejecting mismatched branded handles (e.g. `HICON` -> `HWND`). */',
    'export type DynComHandleInput<Tag extends string> =',
    '  | DynComHandle<Tag>',
    '  | (bigint & { readonly [dynComHandleBrand]?: never })',
    '  | (number & { readonly [dynComHandleBrand]?: never })',
    ...win32BrandedHandleNames.map((name) => `export type ${name} = DynComHandle<'${name}'>`),
    '/** Accepted inputs for Win32 `HWND` parameters, including Electron `BrowserWindow.getNativeWindowHandle()` buffers. */',
    "export type HwndInput = DynComHandleInput<'HWND'> | Buffer | Uint8Array",
    '/** Accepted inputs for Win32 `HGDIOBJ` parameters (GDI object handle hierarchy). */',
    "export type HgdiobjInput = DynComHandleInput<'HGDIOBJ' | 'HBITMAP' | 'HBRUSH' | 'HFONT' | 'HPEN' | 'HRGN' | 'HPALETTE'>",
    '/** Accepted inputs for Win32 `HMODULE` / `HINSTANCE` parameters. */',
    "export type HmoduleInput = DynComHandleInput<'HMODULE' | 'HINSTANCE'>",
    '',
  ].join('\n'),
)
writeFacade(
  'com',
  nativeExports.filter((name) => comExports.has(name)),
  comTypeExports,
  comExports,
  opaqueComDeclarations,
  true,
)
writeFacade(
  'com-abi',
  nativeExports.filter((name) => comAbiExports.has(name)),
  comAbiTypeExports,
  comAbiExports,
  opaqueComDeclarations,
  true,
)
writeFacade(
  'com-unsafe',
  nativeExports.filter((name) => comUnsafeExports.has(name)),
  comUnsafeTypeExports,
  comUnsafeExports,
  [...opaqueComDeclarations, ...rawComDeclarations],
  true,
)
writeFileSync(
  join(distDir, 'com-unsafe-raw.js'),
  [
    '// Generated by scripts/generate-entrypoints.mjs - do not edit',
    "'use strict'",
    "module.exports = require('./com-unsafe.js')",
    '',
  ].join('\n'),
)
writeFileSync(
  join(distDir, 'com-unsafe-raw.d.ts'),
  [
    '// Generated by scripts/generate-entrypoints.mjs - do not edit',
    "export * from './com-unsafe.js'",
    '',
  ].join('\n'),
)

const win32NativeExports = [
  'win32WindowCreate', 'win32WindowClosed', 'win32WindowClose', 'win32WindowHwnd',
  'win32WindowRegister', 'win32WindowSubscription', 'win32WindowPost',
  'win32WindowRegisterHotKey', 'win32WindowUnregisterHotKey',
  'win32WindowTrackPopupMenu', 'win32LoadIconFromFile',
  'win32ReadClipboardText', 'win32WriteClipboardText', 'win32ClearClipboard',
  'win32ProtectData', 'win32UnprotectData',
  'win32RestoreBitmap', 'win32BitmapRestored',
  'DynWin32', 'DynWin32Unsafe', 'DynWin32Callback', 'win32CarrierKind',
  'win32NativeStructBytes', 'win32NativeStructLength',
  'win32NativeStructAlignment', 'win32NativeStructFieldNames',
  'win32NativeStructGetField', 'win32NativeStructSetField',
  'win32NativeStructGetNestedView',
  'win32NativeStructReadUtf16Field', 'win32NativeStructWriteUtf16Field',
  'win32NativeStructReadAnsiField', 'win32NativeStructWriteAnsiField',
  'win32NativeStructClone', 'win32HandleBits',
  'win32ResourceValue', 'win32ResourceClosed', 'win32ResourceBusy',
  'win32ResourceActive', 'win32ResourceClose', 'win32Bind',
  'win32FunctionDll', 'win32FunctionEntryPoint', 'win32Invoke',
  'win32InvokeU32', 'win32InvokeI32', 'win32InvokeBool32', 'win32InvokeVoid', 'win32InvokeScalar',
  'win32InvokeWithSubsystem',
  'win32ResultReturnValue', 'win32ResultOutputs', 'win32ResultLastError', 'win32ResultSucceeded',
  'win32CallErrorCleanupFailures', 'win32CallErrorRetryCleanup',
  'win32SubsystemName', 'win32SubsystemClosed', 'win32SubsystemClose',
  'win32OverlappedCancel', 'win32OverlappedStart',
]
const missingWin32 = win32NativeExports.filter((name) => !nativeExports.includes(name))
if (missingWin32.length) throw new Error(`Missing required Win32 exports: ${missingWin32.join(', ')}`)
const unsafeOnlyWin32Methods = [
  'initializeMapiUtilities',
  'markNativeStructCallResult',
  'prepareNativeStructCall',
]
const abiOnlyWin32Methods = [
  'enumWindows',
  'enumChildWindows',
  'enumThreadWindows',
  'enumDisplayMonitors',
  'createNativeStruct',
  'assertNativeStructLayout',
  'getNativeStructField',
  'setNativeStructField',
  'getNativeStructNestedView',
  'readNativeStructUtf16Field',
  'writeNativeStructUtf16Field',
  'readNativeStructAnsiField',
  'writeNativeStructAnsiField',
  'cloneNativeStruct',
  'setNativeStructU16',
  'setNativeStructI32',
  'setNativeStructU32',
  'setNativeStructBool32',
  'setNativeStructHandle',
  'setNativeStructPointer',
  'setNativeStructCountedBuffer',
  'getNativeStructU32',
  'takeNativeStructResource',
  'takeNativeStructBytes',
  'nativeStruct',
  'nativeStructValue',
  'toNativeStruct',
]
const nonSafeWin32Methods = [...unsafeOnlyWin32Methods, ...abiOnlyWin32Methods]
const win32CarrierNames = [
  'DynWin32Value', 'DynWin32NativeStruct', 'DynWin32Resource', 'DynWin32Function',
  'DynWin32CallResult', 'DynWin32SubsystemContext', 'DynWin32OverlappedOperation',
  'DynWin32CallError',
  'DynWin32SelectedBitmap',
]
const disposableWin32Carriers = new Set(['DynWin32Resource', 'DynWin32SubsystemContext', 'DynWin32SelectedBitmap'])
const safeWin32Names = [
  'DynWin32', 'DynWin32CallError', 'DynWin32NativeStruct', 'DynWin32OverlappedOperation',
  'DynWin32Resource', 'DynWin32SubsystemContext', 'DynWin32Value', 'DynWinRtValue',
]
const abiWin32Names = [
  ...safeWin32Names, 'DynWin32CallResult', 'DynWin32Function',
]
const unsafeWin32Names = [
  ...abiWin32Names, 'DynWin32Unsafe', 'DynWin32Callback',
]
const win32HandleTypeExports = [
  'DynWin32Handle',
  'DynWin32HandleInput',
  'DynWin32HwndInput',
  'DynWin32BrandedNativeStruct',
]
writeFileSync(
  join(distDir, 'win32-handles.d.ts'),
  [
    '// Generated by scripts/generate-entrypoints.mjs - do not edit',
    'declare const dynWin32HandleBrand: unique symbol',
    'declare const dynWin32NativeStructBrand: unique symbol',
    '/** Nominal zero-runtime-cost Win32 handle brand (still a plain `bigint` at runtime). */',
    'export type DynWin32Handle<Tag extends string> = bigint & {',
    '  readonly [dynWin32HandleBrand]: Tag',
    '}',
    '/** Accepts a matching branded handle, a matching managed `DynWin32Resource<Tag>`, or an unbranded numeric/bigint literal while rejecting mismatched branded handles (e.g. `HKEY` -> `HWND`, `HICON` -> `HWND`). */',
    'export type DynWin32HandleInput<Tag extends string> =',
    '  | DynWin32Handle<Tag>',
    "  | import('./index.js').DynWin32Resource<Tag>",
    '  | (bigint & { readonly [dynWin32HandleBrand]?: never })',
    '  | (number & { readonly [dynWin32HandleBrand]?: never })',
    '/** Accepted inputs for `asWin32Hwnd()`, including Electron `BrowserWindow.getNativeWindowHandle()` buffers. */',
    "export type DynWin32HwndInput = DynWin32HandleInput<'HWND'> | Buffer | Uint8Array",
    '/** Nominal branded `DynWin32NativeStruct` subtype for builder/union structs. */',
    "export type DynWin32BrandedNativeStruct<Layout extends string> = import('./index.js').DynWin32NativeStruct & {",
    '  readonly [dynWin32NativeStructBrand]: Layout',
    '}',
    '',
  ].join('\n'),
)
writeFileSync(join(distDir, 'win32-internal.js'), [
  '// Generated by scripts/generate-entrypoints.mjs - do not edit',
  "'use strict'",
  "const native = require('./index.js')",
  'const recoveryRecords = new WeakMap()',
  'const RecoveryAggregateError = AggregateError',
  'const defineProperties = Object.defineProperties',
  'class DynWin32Value {',
  "  constructor() { throw new TypeError('Win32 values originate from native runtime helpers') }",
  '}',
  'class DynWin32NativeStruct {',
  "  constructor() { throw new TypeError('Use a generated native struct builder') }",
  '  get bytes() { return native.win32NativeStructBytes(this) }',
  '  get length() { return native.win32NativeStructLength(this) }',
  '  get byteSize() { return native.win32NativeStructLength(this) }',
  '  get alignment() { return native.win32NativeStructAlignment(this) }',
  '  get fieldNames() { return native.win32NativeStructFieldNames(this) }',
  '  getField(field) { return project(native.win32NativeStructGetField(this, field)) }',
  '  setField(field, value) { return native.win32NativeStructSetField(this, field, value) }',
  '  getNestedStructView(field) { return project(native.win32NativeStructGetNestedView(this, field)) }',
  '  readUtf16Field(field) { return native.win32NativeStructReadUtf16Field(this, field) }',
  '  writeUtf16Field(field, text) { return native.win32NativeStructWriteUtf16Field(this, field, text) }',
  '  readAnsiField(field) { return native.win32NativeStructReadAnsiField(this, field) }',
  '  writeAnsiField(field, text) { return native.win32NativeStructWriteAnsiField(this, field, text) }',
  '  clone() { return project(native.win32NativeStructClone(this)) }',
  '}',
  'class DynWin32Resource {',
  "  constructor() { throw new TypeError('Resources originate only from native owned outputs') }",
  '  get value() { return native.win32ResourceValue(this) }',
  '  get closed() { return native.win32ResourceClosed(this) }',
  '  get busy() { return native.win32ResourceBusy(this) }',
  '  get active() { return native.win32ResourceActive(this) }',
  '  close() { return native.win32ResourceClose(this) }',
  '  dispose() { return native.win32ResourceClose(this) }',
  '}',
  'class DynWin32SelectedBitmap {',
  "  constructor() { throw new TypeError('Use selectBitmap(dc, bitmap)') }",
  '  get restored() { return native.win32BitmapRestored(this) }',
  '  restore() { return native.win32RestoreBitmap(this) }',
  '  close() { return native.win32RestoreBitmap(this) }',
  '  dispose() { return native.win32RestoreBitmap(this) }',
  '}',
  'class DynWin32Function {',
  "  constructor() { throw new TypeError('Use DynWin32Function.bind with an exact native descriptor') }",
  '  static bind(spec) { return project(native.win32Bind(spec)) }',
  '  get dll() { return native.win32FunctionDll(this) }',
  '  get entryPoint() { return native.win32FunctionEntryPoint(this) }',
  '  invoke(args) { return invokeNative(() => native.win32Invoke(this, args)) }',
  '  invokeU32(args) { try { return native.win32InvokeU32(this, args) } catch (error) { rethrowInvokeError(error) } }',
  '  invokeI32(args) { try { return native.win32InvokeI32(this, args) } catch (error) { rethrowInvokeError(error) } }',
  '  invokeBool32(args) { try { return native.win32InvokeBool32(this, args) } catch (error) { rethrowInvokeError(error) } }',
  '  invokeVoid(args) { try { return native.win32InvokeVoid(this, args) } catch (error) { rethrowInvokeError(error) } }',
  '  invokeScalar(args) {',
  "    if (!Array.isArray(args)) throw new TypeError('Win32 invocation arguments must be an array')",
  '    const count = args.length',
  '    const first = count > 0 ? args[0] : undefined',
  '    const second = count > 1 ? args[1] : undefined',
  '    try { return native.win32InvokeScalar(this, count, first, second) } catch (error) { rethrowInvokeError(error) }',
  '  }',
  '  invokeWithSubsystem(context, subsystem, args) { return invokeNative(() => native.win32InvokeWithSubsystem(this, context, subsystem, args)) }',
  '}',
  'class DynWin32CallResult {',
  "  constructor() { throw new TypeError('Win32 call results originate only from native dispatch') }",
  '  get returnValue() { return project(native.win32ResultReturnValue(this)) }',
  '  get outputs() { return project(native.win32ResultOutputs(this)) }',
  '  get lastError() { return native.win32ResultLastError(this) }',
  '  get succeeded() { return native.win32ResultSucceeded(this) }',
  '}',
  'class DynWin32SubsystemContext {',
  "  constructor() { throw new TypeError('Use an explicit Win32 subsystem initializer') }",
  '  get subsystem() { return native.win32SubsystemName(this) }',
  '  get closed() { return native.win32SubsystemClosed(this) }',
  '  close() { return native.win32SubsystemClose(this) }',
  '  dispose() { return native.win32SubsystemClose(this) }',
  '}',
  'if (typeof Symbol.dispose === "symbol") {',
  `  for (const ctor of [${[...disposableWin32Carriers].join(', ')}]) {`,
  '    Object.defineProperty(ctor.prototype, Symbol.dispose, {',
  '      __proto__: null,',
  '      value: ctor.prototype.dispose,',
  '      writable: true,',
  '      configurable: true,',
  '    })',
  '  }',
  '}',
  'class DynWin32OverlappedOperation {',
  "  constructor() { throw new TypeError('Use a generated asynchronous Win32 I/O wrapper') }",
  '  cancel() { return native.win32OverlappedCancel(this) }',
  '  start(callback) { return native.win32OverlappedStart(this, callback) }',
  '}',
  'class DynWin32CallError extends Error {',
  "  constructor() { throw new TypeError('Win32 call errors originate only from native dispatch') }",
  '  static getCleanupFailures(error) { return cleanupFailures(error) }',
  '  static retryCleanup(error) { return native.win32CallErrorRetryCleanup(error) }',
  '  get cleanupFailures() { return cleanupFailures(this) }',
  '  retryCleanup() { return native.win32CallErrorRetryCleanup(this) }',
  '}',
  // Tag 9 is the private message window carrier, not a projected class.
  `const classes = [null, ${win32CarrierNames.slice(0, 8).join(', ')}, null, ${win32CarrierNames.slice(8).join(', ')}]`,
  'function project(value) {',
  '  if (value === null || typeof value !== "object") return value',
  '  if (Array.isArray(value)) return value.map(project)',
  '  const kind = native.win32CarrierKind(value)',
  '  if (kind) Object.setPrototypeOf(value, classes[kind].prototype)',
  '  return value',
  '}',
  'function recoveryProjectionError(value, error) {',
  '  try {',
  '    const aggregate = new RecoveryAggregateError([value, error], "Win32 cleanup error projection failed", { __proto__: null, cause: value })',
  '    defineProperties(aggregate, {',
  '      __proto__: null,',
  '      cleanupFailures: { __proto__: null, get: () => cleanupFailures(value) },',
  '      retryCleanup: { __proto__: null, value: () => native.win32CallErrorRetryCleanup(value) },',
  '    })',
  '    return aggregate',
  '  } catch {',
  '    // Never replace the owning carrier; static recovery does not require its projection.',
  '    return value',
  '  }',
  '}',
  'function cleanupFailures(value) {',
  '  const cached = recoveryRecords.get(value)',
  '  if (cached) return cached',
  '  try {',
  '    const records = native.win32CallErrorCleanupFailures(value).map((record) => Object.freeze({',
  '      target: Object.freeze(record.target),',
  '      error: Object.freeze(record.error),',
  '      resource: project(record.resource),',
  '    }))',
  '    Object.freeze(records)',
  '    recoveryRecords.set(value, records)',
  '    return records',
  '  } catch (error) {',
  '    if (native.win32CarrierKind(value) !== 8) throw error',
  '    throw recoveryProjectionError(value, error)',
  '  }',
  '}',
  'function rethrowInvokeError(error) {',
  '  if (error === null || typeof error !== "object") throw error',
  '  try {',
  '    if (native.win32CarrierKind(error) === 8) project(error)',
  '  } catch (projectionError) {',
  '    throw recoveryProjectionError(error, projectionError)',
  '  }',
  '  throw error',
  '}',
  'function invokeNative(call) {',
  '  let result',
  '  try { result = call() } catch (error) {',
  '    rethrowInvokeError(error)',
  '  }',
  '  return project(result)',
  '}',
  'function statics(source, omitted = []) {',
  '  class Runtime { constructor() { throw new TypeError("Win32 runtime helpers are static") } }',
  '  for (const name of Object.getOwnPropertyNames(source)) {',
  '    if (["name", "length", "prototype"].includes(name) || omitted.includes(name)) continue',
  '    const method = Object.getOwnPropertyDescriptor(source, name).value',
  '    if (typeof method === "function") Object.defineProperty(Runtime, name, {',
  '      value: (...args) => project(Reflect.apply(method, source, args)),',
  '    })',
  '  }',
  '  return Runtime',
  '}',
  `module.exports.safeDynWin32 = statics(native.DynWin32, ${JSON.stringify(nonSafeWin32Methods)})`,
  `module.exports.abiDynWin32 = statics(native.DynWin32, ${JSON.stringify(unsafeOnlyWin32Methods)})`,
  'module.exports.DynWin32 = statics(native.DynWin32)',
  'module.exports.DynWin32Unsafe = statics(native.DynWin32Unsafe)',
  'module.exports.DynWin32Callback = native.DynWin32Callback',
  'module.exports.DynWinRtValue = native.DynWinRtValue',
  'module.exports.asWin32Handle = function asWin32Handle(value) { return native.win32HandleBits(value, false) }',
  'module.exports.asWin32Hwnd = function asWin32Hwnd(value) { return native.win32HandleBits(value, true) }',
  'module.exports.loadIconFromFile = (...args) => project(native.win32LoadIconFromFile(...args))',
  ...win32CarrierNames.map((name) => `module.exports.${name} = ${name}`),
  '',
].join('\n'))
const carrierMembers = [
  [],
  [
    'readonly bytes: Buffer',
    'readonly length: number',
    'readonly byteSize: number',
    'readonly alignment: number',
    'readonly fieldNames: string[]',
    'getField(field: number | string): unknown',
    'setField(field: number | string, value: unknown): void',
    'getNestedStructView(field: number | string): DynWin32NativeStruct',
    'readUtf16Field(field: number | string): string',
    'writeUtf16Field(field: number | string, text: string): void',
    'readAnsiField(field: number | string): string',
    'writeAnsiField(field: number | string, text: string): void',
    'clone(): DynWin32NativeStruct',
  ],
  [
    "readonly value: import('./win32-handles.js').DynWin32Handle<Tag>",
    'readonly closed: boolean',
    'readonly busy: boolean',
    'readonly active: boolean',
    'close(): void',
    'dispose(): void',
  ],
  [
    'static bind(spec: DynWin32FunctionSpec): DynWin32Function',
    'readonly dll: string', 'readonly entryPoint: string',
    'invoke(args: readonly (DynWin32Value | number | bigint | boolean | Uint8Array | null | undefined)[]): DynWin32CallResult',
    'invokeU32(args: DynWin32Value[]): number',
    'invokeI32(args: DynWin32Value[]): number',
    'invokeBool32(args: DynWin32Value[]): boolean',
    'invokeVoid(args: DynWin32Value[]): void',
    'invokeScalar(args: readonly [] | readonly [number | bigint | boolean] | readonly [number | bigint | boolean, number | bigint | boolean]): number | bigint | boolean | void',
    'invokeWithSubsystem(context: DynWin32SubsystemContext, subsystem: string, args: DynWin32Value[]): DynWin32CallResult',
  ],
  ['readonly returnValue: DynWin32Value | null', 'readonly outputs: DynWin32Value[]', 'readonly lastError: number | null', 'readonly succeeded: boolean'],
  ['readonly subsystem: string', 'readonly closed: boolean', 'close(): void', 'dispose(): void'],
  ['cancel(): void', 'start(callback: (error: Error | null, bytesTransferred?: number) => void): void'],
  [
    ...optionalDiagnosticFields.map((field) => field.trim()),
    'readonly dynwinrtCode: string',
    'readonly retryable: boolean',
    "readonly surface: 'win32'",
    "readonly code: 'GenericFailure'",
    'static getCleanupFailures(error: unknown): readonly DynWin32CleanupFailure[]',
    'static retryCleanup(error: unknown): void',
    'readonly cleanupFailures: readonly DynWin32CleanupFailure[]',
    'retryCleanup(): void',
  ],
  ['readonly restored: boolean', 'restore(): void', 'close(): void', 'dispose(): void'],
]
const win32CleanupDeclarations = [
  'export type DynWin32ResultTarget =',
  "  | { readonly kind: 'return' }",
  "  | { readonly kind: 'parameter'; readonly index: number }",
  "  | { readonly kind: 'aggregate-field'; readonly parameter: number; readonly field: number }",
  '/** Original cleanup diagnostics and a shared, managed owner; retained after successful retry. */',
  'export interface DynWin32CleanupFailure {',
  '  readonly target: DynWin32ResultTarget',
  '  /** code is the signed Windows HRESULT; message is the original cleanup error text. */',
  '  readonly error: { readonly code: number; readonly message: string }',
  '  readonly resource: DynWin32Resource',
  '}',
]
const carrierMarker = '// Win32 native carrier declarations (generated)'
const disposableComDeclarationClasses = [...disposableComClasses]
const disposableComBaseSnippet = [
  'type _DisposableComResource = SymbolConstructor extends {',
  '  readonly dispose: infer DisposeSymbol extends symbol',
  '}',
  '  ? { [K in DisposeSymbol]: () => void }',
  '  : {}',
  'declare const _DisposableComResourceBase: abstract new () => _DisposableComResource',
].join('\n')

let nativeDeclaration = readFileSync(join(distDir, 'index.d.ts'), 'utf8')
  .split(carrierMarker)[0]
  // napi-rs can leave Rust raw literal delimiters on class docs, often without the closing quote.
  .replace(/^([ \t]*(?:\/\*\*|\*)) r(#*)"([^\r\n]*?)(?:"\2)?(?= \*\/$|$)/gm, '$1$3')
  .replace(
    /(export declare class DynWinRtFactoryMethodHandle \{\n)(?:  private constructor\(\)\n)?/,
    '$1  private constructor()\n',
  )
  .replace(
    /export declare class WinGuid \{\n(?:  private constructor\(\)\n)?(?:  private readonly __WinGuidBrand: never\n)?  static parse\(guidStr: string\): WinGuid\n  toString\(\): string\n\}/,
    'export declare class WinGuid {\n  private readonly __WinGuidBrand: never\n  static parse(guidStr: string): WinGuid\n  toString(): string\n}',
  )
  .replace(
    /  toBuffer\(\): Buffer\n(?:  withByteView<T>\(callback: \(view: Uint8Array\) => [^\n]+\): T\n)?(?:  unbox\(options\?: [^\n]+\n)?  isNull\(\): boolean/,
    "  toBuffer(): Buffer\n  withByteView<T>(callback: (view: Uint8Array) => T extends PromiseLike<unknown> ? never : T): T\n  unbox(options?: import('./winrt.js').UnboxObjectOptions): import('./winrt.js').WinRtUnboxedObject\n  isNull(): boolean",
  )
  .replace(
    /  asyncStatus\(\): (?:number|0 \| 1 \| 2 \| 3)\n/,
    '  asyncStatus(): 0 | 1 | 2 | 3\n',
  )
  .replace(
    /(?:type _DisposableWinRtNative = [\s\S]*?declare const _DisposableWinRtNativeBase: abstract new \(\) => _DisposableWinRtNative\n)?(?:type _DisposableCompositionOwner = [\s\S]*?declare const _DisposableCompositionOwnerBase: abstract new \(\) => _DisposableCompositionOwner\n)?export declare class DynWinRtCompositionOwner(?: extends _(?:DisposableCompositionOwner|DisposableWinRtNative)Base)? \{/,
    'type _DisposableWinRtNative = SymbolConstructor extends {\n  readonly dispose: infer DisposeSymbol extends symbol\n}\n  ? { [K in DisposeSymbol]: () => void }\n  : {}\ndeclare const _DisposableWinRtNativeBase: abstract new () => _DisposableWinRtNative\nexport declare class DynWinRtCompositionOwner extends _DisposableWinRtNativeBase {',
  )
  .replace(
    /export declare class DynWinRtImplementation(?: extends _DisposableWinRtNativeBase)? \{/,
    'export declare class DynWinRtImplementation extends _DisposableWinRtNativeBase {',
  )
  .replace(
    /type _DisposableComResource = [\s\S]*?declare const _DisposableComResourceBase: abstract new \(\) => _DisposableComResource\n/,
    '',
  )
nativeDeclaration = `${disposableComBaseSnippet}\n${nativeDeclaration}`
const nonConstructibleComClasses = new Set([
  'DynWin32Callback',
  'DynComApartment',
  'DynComDispatchInvokeResult',
  'DynComNativeStruct',
  'DynComNativeStructArray',
  'DynComNativeUnion',
  'DynComOwnedHandle',
  'DynComPropVariant',
  'DynComSink',
  'DynComStgMedium',
])
for (const className of disposableComDeclarationClasses) {
  const genericSuffix = className === 'DynComOwnedHandle' ? '(?:<Tag extends string = string>)?' : ''
  const pattern = new RegExp(
    `export declare class ${className}${genericSuffix}(?: extends _DisposableComResourceBase)? \\{\n(?:  private constructor\\(\\)\n)?`,
  )
  if (!pattern.test(nativeDeclaration)) {
    throw new Error(
      `generate-entrypoints: failed to inject Symbol.dispose onto dist/index.d.ts ${className}`,
    )
  }
  const privateCtor = nonConstructibleComClasses.has(className) ? '  private constructor()\n' : ''
  const emittedGeneric = className === 'DynComOwnedHandle' ? '<Tag extends string = string>' : ''
  nativeDeclaration = nativeDeclaration.replace(
    pattern,
    `export declare class ${className}${emittedGeneric} extends _DisposableComResourceBase {\n${privateCtor}`,
  )
}
const ownedHandleValuePattern =
  /(export declare class DynComOwnedHandle<Tag extends string = string> extends _DisposableComResourceBase \{\n  private constructor\(\)\n  (?:get value\(\)|readonly value): )(?:bigint|import\('\.\/com-handles\.js'\)\.DynComHandle<Tag>)\n/
if (!ownedHandleValuePattern.test(nativeDeclaration)) {
  throw new Error(
    'generate-entrypoints: failed to brand DynComOwnedHandle<Tag>.value in dist/index.d.ts',
  )
}
nativeDeclaration = nativeDeclaration.replace(
  ownedHandleValuePattern,
  "$1import('./com-handles.js').DynComHandle<Tag>\n",
)
if (!nativeDeclaration.includes('private readonly __WinGuidBrand: never')) {
  throw new Error(
    'generate-entrypoints: failed to inject __WinGuidBrand into dist/index.d.ts WinGuid declaration',
  )
}
if (
  !nativeDeclaration.includes(
    'withByteView<T>(callback: (view: Uint8Array) => T extends PromiseLike<unknown> ? never : T): T',
  )
) {
  throw new Error(
    'generate-entrypoints: failed to inject constrained withByteView declaration into dist/index.d.ts DynWinRtValue',
  )
}
if (
  !nativeDeclaration.includes(
    "unbox(options?: import('./winrt.js').UnboxObjectOptions): import('./winrt.js').WinRtUnboxedObject",
  )
) {
  throw new Error(
    'generate-entrypoints: failed to inject unbox declaration into dist/index.d.ts DynWinRtValue',
  )
}
if (!nativeDeclaration.includes('  asyncStatus(): 0 | 1 | 2 | 3\n')) {
  throw new Error(
    'generate-entrypoints: failed to refine asyncStatus return type in dist/index.d.ts DynWinRtValue',
  )
}
if (
  !nativeDeclaration.includes(
    'export declare class DynWinRtCompositionOwner extends _DisposableWinRtNativeBase {',
  )
) {
  throw new Error(
    'generate-entrypoints: failed to inject Symbol.dispose onto dist/index.d.ts DynWinRtCompositionOwner',
  )
}
if (
  !nativeDeclaration.includes(
    'export declare class DynWinRtImplementation extends _DisposableWinRtNativeBase {',
  )
) {
  throw new Error(
    'generate-entrypoints: failed to inject Symbol.dispose onto dist/index.d.ts DynWinRtImplementation',
  )
}
const disposableWin32BaseDeclarations = [
  'type _DisposableWin32Resource = SymbolConstructor extends {',
  '  readonly dispose: infer DisposeSymbol extends symbol',
  '}',
  '  ? { [K in DisposeSymbol]: () => void }',
  '  : {}',
  'declare const _DisposableWin32ResourceBase: abstract new () => _DisposableWin32Resource',
]
writeFileSync(join(distDir, 'index.d.ts'), [
  nativeDeclaration.trimEnd(), '', carrierMarker,
  'declare class WindowCarrier { private constructor(); private readonly __window: never }',
  ...disposableWin32BaseDeclarations,
  ...win32CleanupDeclarations,
  ...win32CarrierNames.flatMap((name, index) => {
    const genericClause = name === 'DynWin32Resource' ? '<Tag extends string = string>' : ''
    const brandType = name === 'DynWin32Resource' ? 'Tag' : 'never'
    const extendsClause =
      name === 'DynWin32CallError'
        ? ' extends Error'
        : disposableWin32Carriers.has(name)
          ? ' extends _DisposableWin32ResourceBase'
          : ''
    return [
      `export declare class ${name}${genericClause}${extendsClause} {`,
      '  private constructor()',
      `  private readonly __${name}Brand: ${brandType}`,
      ...carrierMembers[index].map((member) => `  ${member}`),
      '}',
    ]
  }),
  '',
].join('\n'))
for (const { file, names, dynWin32Runtime, omittedDynWin32Methods, includeFunctionSpecTypes } of [
  {
    file: 'win32',
    names: safeWin32Names,
    dynWin32Runtime: 'safeDynWin32',
    omittedDynWin32Methods: nonSafeWin32Methods,
    includeFunctionSpecTypes: false,
  },
  {
    file: 'win32-abi',
    names: abiWin32Names,
    dynWin32Runtime: 'abiDynWin32',
    omittedDynWin32Methods: unsafeOnlyWin32Methods,
    includeFunctionSpecTypes: true,
  },
  {
    file: 'win32-unsafe',
    names: unsafeWin32Names,
    dynWin32Runtime: 'DynWin32',
    omittedDynWin32Methods: [],
    includeFunctionSpecTypes: true,
  },
]) {
  const omitsDynWin32 = omittedDynWin32Methods.length > 0
  writeFileSync(join(distDir, `${file}.js`), [
    '// Generated by scripts/generate-entrypoints.mjs - do not edit',
    "'use strict'",
    "const runtime = require('./win32-internal.js')",
    ...(file === 'win32' ? [readFileSync(join(packageDir, 'runtime', 'win32-message-window.js'), 'utf8')] : []),
    ...(file === 'win32' ? [readFileSync(join(packageDir, 'runtime', 'win32-dpapi.js'), 'utf8')] : []),
    ...(file === 'win32' ? [
      'module.exports.DynWin32SelectedBitmap = runtime.DynWin32SelectedBitmap',
      'module.exports.selectBitmap = runtime.safeDynWin32.selectBitmap',
      'module.exports.readBitmapBgra = runtime.safeDynWin32.readBitmapBgra',
    ] : []),
    ...names.map(
      (name) =>
        `module.exports.${name} = runtime.${name === 'DynWin32' ? dynWin32Runtime : name}`,
    ),
    'module.exports.asWin32Handle = runtime.asWin32Handle',
    'module.exports.asWin32Hwnd = runtime.asWin32Hwnd',
    '',
  ].join('\n'))
  writeFileSync(join(distDir, `${file}.d.ts`), [
    '// Generated by scripts/generate-entrypoints.mjs - do not edit',
    `export { ${names.filter((name) => !omitsDynWin32 || name !== 'DynWin32').join(', ')} } from './index.js'`,
    "export type { DynWin32CleanupFailure, DynWin32ResultTarget } from './index.js'",
    `export type { ${win32HandleTypeExports.join(', ')} } from './win32-handles.js'`,
    ...(file === 'win32' ? [readFileSync(join(packageDir, 'runtime', 'win32-message-window.d.ts'), 'utf8')] : []),
    ...(file === 'win32' ? [readFileSync(join(packageDir, 'runtime', 'win32-dpapi.d.ts'), 'utf8')] : []),
    ...(file === 'win32' ? [
      "export { DynWin32SelectedBitmap } from './index.js'",
      "export type { DynWin32BitmapBgra } from './index.js'",
      '/** Select a managed bitmap into a memory DC until restore() or disposal. */',
      'export declare const selectBitmap: typeof DynWin32.selectBitmap',
      '/** Copy a deselected bitmap into a top-down, 32-bit BGRA buffer. */',
      'export declare const readBitmapBgra: typeof DynWin32.readBitmapBgra',
    ] : []),
    "export declare function asWin32Handle<Tag extends string>(value: bigint | number): import('./win32-handles.js').DynWin32Handle<Tag>",
    "export declare function asWin32Hwnd(value: import('./win32-handles.js').DynWin32HwndInput): import('./win32-handles.js').DynWin32Handle<'HWND'>",
    ...(omitsDynWin32
      ? [
          `export declare const DynWin32: Omit<typeof import('./index.js').DynWin32, ${omittedDynWin32Methods.map((name) => JSON.stringify(name)).join(' | ')}>`,
        ]
      : []),
    ...(includeFunctionSpecTypes
      ? ["export type { DynWin32FunctionSpec, DynWin32ParameterSpec } from './index.js'"]
      : []),
    '',
  ].join('\n'))
}

writeFileSync(
  join(distDir, 'asar.cjs'),
  readFileSync(join(packageDir, 'runtime', 'asar.cjs'), 'utf8'),
)
writeFileSync(
  join(distDir, 'native-loader.cjs'),
  readFileSync(join(packageDir, 'runtime', 'native-loader.cjs'), 'utf8'),
)
writeFileSync(
  join(distDir, 'index.js'),
  [
    '// Generated by scripts/generate-entrypoints.mjs - do not edit',
    "'use strict'",
    "const { resolveNativeBinding } = require('./native-loader.cjs')",
    'const nativeBinding = resolveNativeBinding(__dirname)',
    "if (typeof Symbol.dispose === 'symbol') {",
    `  for (const name of ${JSON.stringify(disposableComClasses)}) {`,
    '    const ctor = nativeBinding[name]',
    "    if (ctor && ctor.prototype && typeof ctor.prototype.dispose === 'function' && !Object.prototype.hasOwnProperty.call(ctor.prototype, Symbol.dispose)) {",
    '      Object.defineProperty(ctor.prototype, Symbol.dispose, {',
    '        value: ctor.prototype.dispose,',
    '        writable: true,',
    '        configurable: true,',
    '      })',
    '    }',
    '  }',
    '}',
    ...nativeExports.map((name) => `module.exports.${name} = nativeBinding.${name}`),
    '',
  ].join('\n'),
)
writeFileSync(
  join(distDir, 'winrt-implementation.cjs'),
  readFileSync(join(packageDir, 'runtime', 'winrt-implementation.cjs'), 'utf8'),
)
writeFileSync(
  join(distDir, 'winrt-values.cjs'),
  readFileSync(join(packageDir, 'runtime', 'winrt-values.cjs'), 'utf8'),
)
writeFileSync(
  join(distDir, 'com-projection.js'),
  readFileSync(join(packageDir, 'runtime', 'com-projection.cjs'), 'utf8'),
)
writeFileSync(
  join(distDir, 'com-dispatch.cjs'),
  readFileSync(join(packageDir, 'runtime', 'com-dispatch.cjs'), 'utf8'),
)
writeFileSync(
  join(distDir, 'winappsdk-internal.cjs'),
  readFileSync(join(packageDir, 'runtime', 'winappsdk.cjs'), 'utf8'),
)
writeFileSync(join(distDir, 'winappsdk-config.js'), [
  '// Generated by scripts/generate-entrypoints.mjs - do not edit',
  "'use strict'",
  "module.exports.__registerWinAppSdkConfig = require('./winappsdk-internal.cjs').registerConfig",
  '',
].join('\n'))
writeFileSync(join(distDir, 'winappsdk-config.d.ts'), [
  '// Generated by scripts/generate-entrypoints.mjs - do not edit',
  '/** @internal Used by generated packages. Registration does not initialize the Runtime or COM. */',
  'export declare function __registerWinAppSdkConfig(source: string, config: unknown): void',
  '',
].join('\n'))
writeFileSync(join(distDir, 'auto-init.js'), [
  '// Generated by scripts/generate-entrypoints.mjs - do not edit',
  "'use strict'",
  "const runtime = require('./winrt.js')",
  'if (!runtime.hasPackageIdentity()) runtime.initWinappsdk()',
  '',
].join('\n'))
writeFileSync(join(distDir, 'auto-init.d.ts'), [
  '// Generated by scripts/generate-entrypoints.mjs - do not edit',
  '/** Opt-in Bootstrap initialization for identityless processes; does not initialize COM. */',
  'export {}',
  '',
].join('\n'))

function writeFacade(
  name,
  exports,
  typeExports = exports,
  requiredExports = [],
  extraTypeDeclarations = [],
  comProjection = false,
) {
  const missing = [...requiredExports].filter((value) => !exports.includes(value))
  if (missing.length > 0) {
    throw new Error(`Missing required ${name} exports: ${missing.join(', ')}`)
  }

  const js = [
    '// Generated by scripts/generate-entrypoints.mjs - do not edit',
    "'use strict'",
    "const native = require('./index.js')",
    ...exports.filter((value) => value !== 'inspectError' && value !== 'getRuntimeDiagnostics')
      .map((value) => `module.exports.${value} = native.${value}`),
    ...(name === 'winrt' ? [
      readFileSync(join(packageDir, 'runtime', 'inspect-error.js'), 'utf8'),
      readFileSync(join(packageDir, 'runtime', 'diagnostics.js'), 'utf8'),
      "const winappsdkInternal = require('./winappsdk-internal.cjs')",
      'module.exports.findWinappsdkBootstrapDll = winappsdkInternal.findWinappsdkBootstrapDll',
      'module.exports.initWinappsdk = winappsdkInternal.createInitializer(native.initWinappsdk)',
      'module.exports.enterWinappsdk = winappsdkInternal.createInitializer(native.enterWinappsdk)',
      'module.exports.WinAppSdkInitializeOptions = winappsdkInternal.WinAppSdkInitializeOptions',
      "module.exports.DynWinRtImplementationHandle = require('./winrt-implementation.cjs').DynWinRtImplementationHandle",
      "const winrtValues = require('./winrt-values.cjs')",
      ...winrtValueHelpers.map((helper) => `module.exports.${helper} = winrtValues.${helper}`),
    ] : []),
    ...(comProjection ? [
      "const projection = require('./com-projection.js')",
      'module.exports.DynComClsCtx = projection.DynComClsCtx',
      'module.exports.projectAs = projection.projectAs',
      'module.exports.asHwnd = function asHwnd(value) { return native.DynCom.handleValue(value) }',
      'module.exports.asHandle = function asHandle(value) {',
      "  if (typeof value !== 'bigint' && typeof value !== 'number') {",
      "    throw new TypeError('asHandle(): expected bigint or number; Buffer/Uint8Array is only accepted for HWND via asHwnd()')",
      '  }',
      '  return native.DynCom.handleValue(value)',
      '}',
      "module.exports.DynComDispatch = require('./com-dispatch.cjs').DynComDispatch",
      ...(name === 'com' ? [] : [
        'module.exports.__registerComProjection = projection.registerProjection',
        'module.exports.__comProjectionIid = projection.projectionIid',
        'module.exports.__activateAudioInterfaceAsync = projection.activateAudioInterfaceAsync',
      ]),
    ] : []),
    '',
  ].join('\n')
  const dts = [
    '// Generated by scripts/generate-entrypoints.mjs - do not edit',
    `export { ${typeExports.join(', ')} } from './index.js'`,
    ...extraTypeDeclarations,
    ...(comProjection ? [
      `export type { ${comHandleTypeExports.join(', ')} } from './com-handles.js'`,
      "export declare function asHwnd(value: import('./com-handles.js').HwndInput): import('./com-handles.js').HWND",
      "export declare function asHandle<Tag extends string>(value: bigint | number): import('./com-handles.js').DynComHandle<Tag>",
      "export interface ComInterfaceType<T> { readonly IID: import('./index.js').WinGuid; _fromNative(value: unknown): T }",
      'export declare function projectAs<T>(value: unknown, type: ComInterfaceType<T>): T',
      readFileSync(join(packageDir, 'runtime', 'com-dispatch.d.ts'), 'utf8'),
      ...(name === 'com' ? [] : [
        "export declare function __registerComProjection<T>(type: ComInterfaceType<T>, iid: import('./index.js').WinGuid): void",
        "export declare function __comProjectionIid<T>(type: ComInterfaceType<T>): import('./index.js').WinGuid",
        'export declare function __activateAudioInterfaceAsync<T>(descriptor: string, deviceInterfacePath: string, type: ComInterfaceType<T>): Promise<T>',
      ]),
    ] : []),
    '',
  ].join('\n')

  writeFileSync(join(distDir, `${name}.js`), js)
  writeFileSync(join(distDir, `${name}.d.ts`), dts)
}
