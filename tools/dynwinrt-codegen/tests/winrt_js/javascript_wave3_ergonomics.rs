// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end codegen, strict TypeScript (`tsc --noEmit --strict`), and live
//! Windows runtime tests for Wave 3-5 JS/TS ergonomics:
//! - B17: Object `.d.ts` tightening (`DynWinRtObjectInput` / `DynWinRtValue | null`),
//!        `toWinrtObject`, `unboxObject`, `PropertyType`, `objectValueView`
//! - B24: `documented_nulls`, `Try*`, and `contract_nullable_outputs` in `.d.ts`
//! - C05: Scoped zero-copy `IBuffer.withByteView` / `Buffer.withByteView`
//! - C03: Full scalar TypedArray parameters in codegen
//! - C13: Standalone interface `required_interfaces` flattening (`IPropertySet`)
//! - C15: JS `Map` inputs for `IIterable<IKeyValuePair<K, V>>` (`NotificationData`)
//! - C10: `IMap.create(map)` overload alongside `IMap.create(keys, values)`
//! - B12: `projectAs` interface support & removal of `any` in `from()` / `as()`
//! - B02: `DateTime` / `TimeSpan` helpers with generated `Calendar` & `PropertyValue`

use crate::support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace_root() -> PathBuf {
    support::repo_root()
}

fn generate_wave3_sdk_slice(winmd: &Path, out_dir: &Path) {
    let classes = [
        "Windows.Foundation.Uri",
        "Windows.Foundation.PropertyValue",
        "Windows.Foundation.Collections.PropertySet",
        "Windows.Foundation.Collections.IPropertySet",
        "Windows.Foundation.Collections.StringMap",
        "Windows.Storage.Streams.Buffer",
        "Windows.Storage.Streams.DataWriter",
        "Windows.Security.Cryptography.CryptographicBuffer",
        "Windows.UI.Notifications.NotificationData",
        "Windows.Data.Xml.Dom.XmlDocument",
        "Windows.Devices.Sensors.Accelerometer",
        "Windows.Devices.Geolocation.GeoboundingBox",
        "Windows.Storage.StorageFolder",
        "Windows.Globalization.Calendar",
    ]
    .join(",");

    let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(winmd)
        .args(["--class-name", &classes, "--output"])
        .arg(out_dir)
        .output()
        .expect("run dynwinrt-codegen");
    assert!(
        status.status.success(),
        "dynwinrt-codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );
}

#[test]
fn wave3_generated_declarations_pass_strict_tsc_positive_and_negative_checks() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    };
    let Some(tsc) = support::resolve_tsc() else {
        eprintln!("Skipping: tsc not found");
        return;
    };

    let temp = support::TempDir::new("wave3-js-ergonomics-dts");
    let dir = temp.path();
    generate_wave3_sdk_slice(&winmd, dir);
    support::write_winrt_runtime_stub(dir);

    let iproperty_set_dts =
        fs::read_to_string(dir.join("windows/foundation/collections/IPropertySet.d.ts"))
            .expect("IPropertySet.d.ts must be generated");
    assert!(
        iproperty_set_dts
            .contains("get(key: string): WinRtObject | DynWinRtValue | null | undefined;"),
        "IPropertySet must flatten IMap<String, Object>:\n{iproperty_set_dts}"
    );
    assert!(
        iproperty_set_dts.contains("set(key: string, value: WinRtAutoBoxable): this;"),
        "IPropertySet must flatten IMap.set:\n{iproperty_set_dts}"
    );
    assert!(
        iproperty_set_dts.contains("onMapChanged("),
        "IPropertySet must flatten IObservableMap.onMapChanged:\n{iproperty_set_dts}"
    );
    assert!(
        iproperty_set_dts.contains(
            "[Symbol.iterator](): IterableIterator<[string, WinRtObject | DynWinRtValue | null]>;"
        ),
        "IPropertySet iterator must yield [string, WinRtObject | DynWinRtValue | null] tuples:\n{iproperty_set_dts}"
    );

    let consumer = r#"
import {
    DynWinRtValue,
    PropertyType,
    WINRT_EPOCH_OFFSET_TICKS,
    WINRT_TICKS_PER_MILLISECOND,
    WINRT_TICKS_PER_SECOND,
    WinRtObject,
    dateToWinrtDateTime,
    msToWinrtTimeSpan,
    objectValueView,
    toWinrtObject,
    typedPropertyValue,
    unboxObject,
    winrtDateTimeToDate,
    winrtDateTimeToEpochMs,
    winrtTimeSpanToMs,
} from '@microsoft/dynwinrt';
import {
    Accelerometer,
    Calendar,
    CryptographicBuffer,
    DataWriter,
    GeoboundingBox,
    IBuffer,
    IMap_String_Object,
    IMap_String_String,
    IPropertySet,
    IStringable,
    NotificationData,
    PropertySet,
    PropertyValue,
    StorageFolder,
    StringMap,
    Uri,
    XmlDocument,
    createProjectedLifetimeScope,
    projectAs,
    releaseProjected,
} from './index.js';
import { Buffer as WinRtBuffer } from './windows/storage/streams/Buffer.js';

function checkB17AndC13(ps: PropertySet, ips: IPropertySet, uri: Uri, raw: DynWinRtValue): void {
    // B17 + W6-1: Object inputs accept WinRtAutoBoxable (DynWinRtValue, WinRtObject, unambiguous JS values, or null).
    ps.set('uri', uri);
    ps.set('raw', raw);
    ps.set('adapter', { _obj: raw });
    ps.set('nil', null);
    ps.set('str', 'hello');
    ps.set('bool', true);
    ps.set('num', toWinrtObject(42, PropertyType.Int32));
    const readVal: WinRtObject | DynWinRtValue | null | undefined = ps.get('num');
    const unboxed = unboxObject(readVal);
    void unboxed;

    // @ts-expect-error B17: raw JS number rejected for WinRT Object input.
    ps.set('badNum', 42);
    // @ts-expect-error B17: raw JS bigint rejected for WinRT Object input.
    ps.set('badBigInt', 42n);
    // @ts-expect-error B17: plain object literal without _obj rejected for WinRT Object input.
    ps.set('badObj', {});

    // C13: IPropertySet is a full usable map + observable map + compatible with objectValueView.
    ips.set('uri', uri);
    ips.set('boxed', toWinrtObject('ok'));
    const ipsRead: WinRtObject | DynWinRtValue | null | undefined = ips.get('uri');
    const ipsHas: boolean = ips.has('uri');
    const ipsDeleted: boolean = ips.delete('uri');
    const ipsSize: number = ips.size;
    const ipsLen: number = ips.length;
    for (const [k, v] of ips) {
        const key: string = k;
        const val: WinRtObject | DynWinRtValue | null = v;
        void [key, val];
    }
    const unsub: () => void = ips.onMapChanged((_sender, _args) => {});
    ips.offMapChanged(unsub);
    const ipsView = objectValueView(ips);
    ipsView.set('host', 'example.com');
    ipsView.set('port', 443, PropertyType.UInt32);
    ipsView.set('tag', typedPropertyValue(PropertyType.Single, 1.5));
    // @ts-expect-error B17: plain number rejected on MutableObjectValueView.set without PropertyType.
    ipsView.set('ambiguous', 100);

    const ro = ps.getView();
    if (ro !== null) {
        const roView = objectValueView(ro);
        const roVal = roView.get('host');
        // @ts-expect-error B17: read-only ObjectValueView has no set method.
        roView.set('x', 'y');
        void roVal;
    }

    void [ipsRead, ipsHas, ipsDeleted, ipsSize, ipsLen];
}

async function checkB24(
    doc: XmlDocument,
    folder: StorageFolder,
    writer: DataWriter,
): Promise<void> {
    const accel: Accelerometer | null = Accelerometer.getDefault();
    // @ts-expect-error B24: documented-null static method requires null check.
    const unsafeAccel: Accelerometer = Accelerometer.getDefault();

    const asyncAccel: Accelerometer | null = await Accelerometer.fromIdAsync('id');
    // @ts-expect-error B24: documented-null async result requires null check.
    const unsafeAsyncAccel: Accelerometer = await Accelerometer.fromIdAsync('id');

    const root = doc.documentElement;
    // @ts-expect-error B24: documented-null property requires null check.
    const unsafeTag: string = doc.documentElement.tagName;
    const safeTag: string = root !== null ? root.tagName : '';

    const bounds = GeoboundingBox.tryCompute([]);
    // @ts-expect-error B24: Try* method requires null check.
    const unsafeBounds: GeoboundingBox = GeoboundingBox.tryCompute([]);

    const item = await folder.tryGetItemAsync('missing.txt');
    // @ts-expect-error B24: Try* async method requires null check.
    const unsafeItem: NonNullable<typeof item> = await folder.tryGetItemAsync('missing.txt');

    const stream = writer.detachStream();
    // @ts-expect-error B24: documented-null DetachStream requires null check.
    const unsafeStream: NonNullable<typeof stream> = writer.detachStream();

    void [accel, unsafeAccel, asyncAccel, unsafeAsyncAccel, safeTag, unsafeTag, bounds, unsafeBounds, item, unsafeItem, stream, unsafeStream];
}

function checkC05AndC03(rawBuf: IBuffer, clsBuf: WinRtBuffer): void {
    const a: number = rawBuf.withByteView((view: Uint8Array) => view.byteLength);
    const b: string = clsBuf.withByteView((view: Uint8Array) => String(view[0] ?? 0));
    const c: void = rawBuf.withByteView((view: Uint8Array) => { void view.byteLength; });
    const d: Uint8Array = clsBuf.withByteView((view: Uint8Array) => new Uint8Array(view));
    const e: { a: number } = rawBuf.withByteView((view: Uint8Array) => ({ a: view.byteLength }));
    // @ts-expect-error C05: async callback is rejected at compile time on IBuffer.withByteView.
    rawBuf.withByteView(async () => 1);
    // @ts-expect-error C05: Promise-returning callback is rejected at compile time on IBuffer.withByteView.
    rawBuf.withByteView(() => Promise.resolve(1));
    // @ts-expect-error C05: async callback is rejected at compile time on Buffer.withByteView.
    clsBuf.withByteView(async () => 1);
    // @ts-expect-error C05: Promise-returning callback is rejected at compile time on Buffer.withByteView.
    clsBuf.withByteView(() => Promise.resolve(1));
    // @ts-expect-error C05: union return containing Promise is rejected at compile time.
    clsBuf.withByteView((view: Uint8Array) => (view.byteLength > 0 ? 1 : Promise.resolve(1)));

    PropertyValue.createUInt8Array(new Uint8Array([1, 2]));
    PropertyValue.createInt16Array(new Int16Array([-1, 2]));
    PropertyValue.createUInt16Array(new Uint16Array([1, 2]));
    PropertyValue.createInt32Array(new Int32Array([-1, 2]));
    PropertyValue.createUInt32Array(new Uint32Array([1, 2]));
    PropertyValue.createInt64Array(new BigInt64Array([-1n, 2n]));
    PropertyValue.createUInt64Array(new BigUint64Array([1n, 2n]));
    PropertyValue.createSingleArray(new Float32Array([0.5, 1.5]));
    PropertyValue.createDoubleArray(new Float64Array([0.5, 1.5]));
    // @ts-expect-error C03: mismatched TypedArray rejected for Int32Array param.
    PropertyValue.createInt32Array(new Float32Array([1.5]));

    void [a, b, c, d, e];
}

function checkC15AndC10(): void {
    const n1 = new NotificationData(new Map([['a', '1']]));
    const n2 = new NotificationData(new Map([['a', '1']]), 3);
    const m1: IMap_String_String = IMap_String_String.create(new Map([['k', 'v']]));
    const m2: IMap_String_String = IMap_String_String.create(['k'], ['v']);
    const m3: IMap_String_Object = IMap_String_Object.create(
        new Map([['k', toWinrtObject(1, PropertyType.Int32)]]),
    );
    // @ts-expect-error C10 + B17: IMap_String_Object.create(Map) rejects unboxed number values.
    IMap_String_Object.create(new Map([['k', 1]]));
    void [n1, n2, m1, m2, m3];
}

function checkB12AndB02(uri: Uri, ps: PropertySet, raw: DynWinRtValue, sm: StringMap, cal: Calendar): void {
    const scope = createProjectedLifetimeScope();
    const s1: IStringable = projectAs(uri, IStringable);
    const s2: IStringable = projectAs(raw, IStringable);
    const ips: IPropertySet = projectAs(ps, IPropertySet);
    const s3: IStringable = IStringable.from(uri);
    const s4: IStringable = uri.as(IStringable);
    // @ts-expect-error B12: projectAs rejects non-generated JS classes.
    projectAs(raw, Date);
    // @ts-expect-error B12: IStringable.from rejects raw primitives.
    IStringable.from(42);
    // @ts-expect-error B12: uri.as rejects incompatible from(obj: string) signature.
    uri.as({ from: (_x: string) => _x });
    // @ts-expect-error B17: StringMap is not an Object-valued map.
    objectValueView(sm);

    const dt = cal.getDateTime();
    cal.setDateTime(dt);
    const convertedDt = dateToWinrtDateTime(new Date(0));
    const backDate: Date = winrtDateTimeToDate(convertedDt);
    const backMs: number = winrtDateTimeToEpochMs(convertedDt);
    const ts = msToWinrtTimeSpan(250);
    const tsMs: number = winrtTimeSpanToMs(ts);
    const ticks: bigint = WINRT_TICKS_PER_MILLISECOND + WINRT_TICKS_PER_SECOND + WINRT_EPOCH_OFFSET_TICKS;
    void [backDate, backMs, tsMs, ticks];

    releaseProjected(s4);
    releaseProjected(s3);
    releaseProjected(ips);
    releaseProjected(s2);
    releaseProjected(s1);
    scope.dispose();
}

void [checkB17AndC13, checkB24, checkC05AndC03, checkC15AndC10, checkB12AndB02, CryptographicBuffer];
"#;

    fs::write(dir.join("consumer.ts"), consumer).expect("write consumer.ts");
    support::run_strict_tsc(&tsc, dir);
}

#[test]
fn wave3_generated_bindings_execute_live_windows_apis() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    };
    let js_pkg = workspace_root().join("bindings").join("js");
    if !js_pkg.join("dist").join("winrt.js").is_file() {
        eprintln!("Skipping live Node execution: bindings/js/dist/winrt.js not built");
        return;
    }

    let temp = support::TempDir::new("wave3-js-ergonomics-live");
    let dir = temp.path();
    generate_wave3_sdk_slice(&winmd, dir);

    // Link @microsoft/dynwinrt to the local bindings/js package.
    let scope_dir = dir.join("node_modules").join("@microsoft");
    fs::create_dir_all(&scope_dir).expect("create node_modules/@microsoft");
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&js_pkg, scope_dir.join("dynwinrt"))
        .expect("symlink @microsoft/dynwinrt");

    let script = r#"
'use strict';
const assert = require('node:assert/strict');
const {
    PropertyType,
    dateToWinrtDateTime,
    msToWinrtTimeSpan,
    objectValueView,
    roInitialize,
    toWinrtObject,
    typedPropertyValue,
    unboxObject,
    winrtDateTimeToDate,
    winrtTimeSpanToMs,
} = require('@microsoft/dynwinrt');
const {
    Calendar,
    CryptographicBuffer,
    IMap_String_Object,
    IMap_String_String,
    IPropertySet,
    IStringable,
    NotificationData,
    PropertySet,
    PropertyValue,
    StringMap,
    Uri,
    createProjectedLifetimeScope,
    projectAs,
    releaseProjected,
} = require('./index.js');
const { Buffer: WinRtBuffer } = require('./windows/storage/streams/Buffer.js');
const { isTypedArray } = require('./lifetime.js');

roInitialize(1);

const scope = createProjectedLifetimeScope();
try {
    // B12: projectAs works for standalone interfaces + tracks in ProjectedLifetimeScope.
    const uri = new Uri('https://example.com/wave3');
    const str1 = projectAs(uri, IStringable);
    assert.equal(str1.toString(), 'https://example.com/wave3');
    const str2 = IStringable.from(uri);
    assert.equal(str2.toString(), 'https://example.com/wave3');
    // Callable function wrappers with `_obj` (like WinRT delegate callables) unwrap cleanly in `IFoo.from` and stay alive in `objectValueView.set`.
    const fnWrapper = Object.assign(() => {}, { _obj: uri._obj });
    const strFromFn = IStringable.from(fnWrapper);
    assert.equal(strFromFn.toString(), 'https://example.com/wave3');
    releaseProjected(strFromFn);
    assert.throws(() => projectAs(uri, Array), /generated runtime class or interface/);

    // C13 + B17: IPropertySet flattened map + objectValueView (mutable & read-only).
    const ps = new PropertySet();
    const ips = projectAs(ps, IPropertySet);
    const events = [];
    const unsub = ips.onMapChanged((_sender, args) => {
        events.push(args);
    });
    const view = objectValueView(ips);
    assert.equal(view.raw, ips);
    view.set('name', 'dynwinrt');
    view.set('port', 8080, PropertyType.UInt32);
    view.set('scale', typedPropertyValue(PropertyType.Single, 1.5));
    view.set('uri', uri);
    view.set('fnWrapper', fnWrapper);
    assert.equal(fnWrapper._obj.isNull(), false);
    assert.equal(ips.delete('fnWrapper'), true);
    assert.equal(ips.size, 4);
    assert.equal(ips.length, 4);
    assert.equal(view.get('name'), 'dynwinrt');
    assert.equal(view.get('port'), 8080);
    assert.equal(view.get('scale'), 1.5);
    const autoUri = view.get('uri');
    assert.ok(autoUri instanceof Uri, 'Object return for known runtime class auto-projects to Uri');
    assert.equal(autoUri.host, 'example.com');
    assert.equal(projectAs(autoUri, Uri).host, 'example.com');
    releaseProjected(autoUri);

    // preserveType round-trip through objectValueView.
    const preservedView = objectValueView(ips, { preserveType: true });
    const preservedPort = preservedView.get('port');
    assert.equal(preservedPort.propertyType, PropertyType.UInt32);
    assert.equal(preservedPort.value, 8080);
    preservedView.set('portCopy', preservedPort);
    assert.equal(preservedView.get('portCopy').propertyType, PropertyType.UInt32);

    // Iteration over IPropertySet yields [string, DynWinRtValue | null] tuples.
    const keys = [...ips].map(([k]) => k).sort();
    assert.deepEqual(keys, ['name', 'port', 'portCopy', 'scale', 'uri']);
    assert.equal(ips.delete('portCopy'), true);
    assert.equal(ips.delete('nonexistent'), false);
    ips.offMapChanged(unsub);

    // Read-only IMapView via objectValueView (including direct `.values()` delegation without reading keys via `entries()`).
    const roMap = ps.getView();
    const roView = objectValueView(roMap);
    assert.equal(roView.get('name'), 'dynwinrt');
    assert.equal(roView.get('missing'), undefined);
    assert.equal(typeof roView.set, 'undefined');
    let valuesCalled = 0;
    let entriesCalled = 0;
    const spiedMap = Object.assign(Object.create(Object.getPrototypeOf(roMap)), {
        _obj: roMap._obj,
        values() {
            valuesCalled += 1;
            return roMap.values();
        },
        entries() {
            entriesCalled += 1;
            return roMap.entries();
        },
    });
    const unboxedValues = [...objectValueView(spiedMap).values()];
    assert.equal(valuesCalled, 1);
    assert.equal(entriesCalled, 0);
    assert.equal(unboxedValues.length, roMap.size);
    for (const v of unboxedValues) {
        if (v && typeof v === 'object' && typeof v.release === 'function') v.release();
    }

    // Non-Object map (StringMap) rejected by objectValueView.
    const sm = new StringMap();
    assert.throws(() => objectValueView(sm), /not a map with Object values/);

    // C15: JS Map input for IIterable<IKeyValuePair<String, String>>.
    const notif1 = new NotificationData(new Map([['phase', 'build'], ['target', 'js']]));
    assert.equal(notif1.values.get('phase'), 'build');
    assert.equal(notif1.values.get('target'), 'js');
    const notif2 = new NotificationData(new Map([['step', 'verify']]), 9);
    assert.equal(notif2.values.get('step'), 'verify');
    assert.equal(notif2.sequenceNumber, 9);

    // C10: IMap.create(Map) AND backward-compatible IMap.create(keys, values).
    const mapFromJsMap = IMap_String_String.create(new Map([['a', '1'], ['b', '2']]));
    assert.equal(mapFromJsMap.size, 2);
    assert.equal(mapFromJsMap.get('a'), '1');
    assert.equal(mapFromJsMap.get('b'), '2');
    const mapFromArrays = IMap_String_String.create(['x'], ['9']);
    assert.equal(mapFromArrays.get('x'), '9');
    const boxedOne = toWinrtObject(1, PropertyType.Int32);
    try {
        const objMap = IMap_String_Object.create(new Map([['one', boxedOne]]));
        assert.equal(objectValueView(objMap).get('one'), 1);
    } finally {
        boxedOne.release();
    }

    // C05: IBuffer / Buffer zero-copy withByteView.
    const buf = WinRtBuffer.fromBuffer(new Uint8Array([10, 20, 30, 40]));
    let leaked;
    const total = buf.withByteView((bytes) => {
        leaked = bytes;
        bytes[2] = 99;
        return bytes[0] + bytes[1] + bytes[2] + bytes[3];
    });
    assert.equal(total, 169);
    assert.equal(leaked.buffer.detached, true);
    assert.deepEqual([...buf.toBuffer()], [10, 20, 99, 40]);

    const randBuf = CryptographicBuffer.generateRandom(16);
    assert.equal(randBuf.withByteView((bytes) => bytes.byteLength), 16);

    // C03: Scalar TypedArrays (both same-realm and cross-realm via node:vm) passed directly to generated WinRT methods.
    const vm = require('node:vm');
    const pvI32 = PropertyValue.createInt32Array(new Int32Array([-7, 0, 42]));
    assert.deepEqual(unboxObject(pvI32), [-7, 0, 42]);
    pvI32.release();
    const pvI32Cross = PropertyValue.createInt32Array(vm.runInNewContext('new Int32Array([-9, 12, 99])'));
    assert.deepEqual(unboxObject(pvI32Cross), [-9, 12, 99]);
    pvI32Cross.release();
    const pvF32 = PropertyValue.createSingleArray(vm.runInNewContext('new Float32Array([0.5, -1.25])'));
    assert.deepEqual(unboxObject(pvF32), [0.5, -1.25]);
    pvF32.release();
    const pvI64 = PropertyValue.createInt64Array(vm.runInNewContext('new BigInt64Array([-(1n << 60n), 9n])'));
    assert.deepEqual(unboxObject(pvI64), [-(1n << 60n), 9n]);
    pvI64.release();
    const pvU8Cross = PropertyValue.createUInt8Array(vm.runInNewContext('new Uint8Array([1, 2, 255])'));
    assert.deepEqual([...unboxObject(pvU8Cross)], [1, 2, 255]);
    pvU8Cross.release();
    class TaggedInt32Array extends Int32Array {
        get [Symbol.toStringTag]() { return 'TaggedInt32Array'; }
    }
    const pvI32Sub = PropertyValue.createInt32Array(new TaggedInt32Array([-3, 8, 15]));
    assert.deepEqual(unboxObject(pvI32Sub), [-3, 8, 15]);
    pvI32Sub.release();
    assert.equal(isTypedArray({ [Symbol.toStringTag]: 'Int32Array' }, 'Int32Array'), false);
    assert.equal(isTypedArray(new DataView(new ArrayBuffer(4)), 'Uint8Array'), false);

    // C15: Single-pass Map.prototype.entries() check on NotificationData (Map subclass verifying entries() is read once).
    let entriesCalls = 0;
    class CountingMap extends Map {
        entries() { entriesCalls++; return super.entries(); }
        keys() { throw new Error('IterableMap must not call keys() separately'); }
        values() { throw new Error('IterableMap must not call values() separately'); }
    }
    const notifSinglePass = new NotificationData(new CountingMap([['single', 'pass']]));
    assert.equal(entriesCalls, 1);
    assert.equal(notifSinglePass.values.get('single'), 'pass');

    // B02: DateTime / TimeSpan helpers with real Windows Calendar & PropertyValue.
    const cal = new Calendar();
    const targetDate = new Date('2026-07-04T15:30:00.000Z');
    cal.setDateTime(dateToWinrtDateTime(targetDate));
    const readBack = winrtDateTimeToDate(cal.getDateTime());
    assert.equal(readBack.toISOString(), targetDate.toISOString());

    const pvSpan = PropertyValue.createTimeSpan(msToWinrtTimeSpan(1250));
    assert.equal(winrtTimeSpanToMs(unboxObject(pvSpan)), 1250);
    pvSpan.release();

    releaseProjected(str1);
    releaseProjected(str2);
} finally {
    scope.dispose();
}
console.log('wave3-live-ok');
"#;

    let script_path = dir.join("run_live.cjs");
    fs::write(&script_path, script).expect("write run_live.cjs");
    let output = Command::new("node")
        .arg(&script_path)
        .current_dir(&dir)
        .output()
        .expect("run live Wave 3-5 Node script");
    assert!(
        output.status.success(),
        "Live Node Wave 3-5 verification failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("wave3-live-ok"),
        "missing wave3-live-ok marker"
    );
}

#[test]
fn nullable_activation_factory_and_constructor_guard_null_results() {
    use dynwinrt_codegen::codegen::{project, render_dts, render_js};
    use dynwinrt_codegen::meta::{
        ClassMeta, ConstructorKind, ConstructorMeta, InterfaceMeta, MethodMeta, ParamDirection,
        ParamMeta,
    };
    use dynwinrt_codegen::types::{TypeKind, TypeMeta, TypeRef};
    use std::collections::{HashMap, HashSet};

    let class_type = TypeMeta::RuntimeClass {
        namespace: "Contoso".into(),
        name: "NullableWidget".into(),
        default_interface: None,
    };
    let factory_iface = InterfaceMeta {
        name: "INullableWidgetFactory".into(),
        namespace: "Contoso".into(),
        iid: "22222222-2222-2222-2222-222222222222".into(),
        methods: vec![MethodMeta {
            name: "TryCreate".into(),
            raw_name: "TryCreate".into(),
            vtable_index: 6,
            params: vec![ParamMeta {
                name: "tag".into(),
                typ: TypeMeta::String,
                direction: ParamDirection::In,
            }],
            return_type: Some(class_type.clone()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let default_iface = InterfaceMeta {
        name: "INullableWidget".into(),
        namespace: "Contoso".into(),
        iid: "11111111-1111-1111-1111-111111111111".into(),
        ..Default::default()
    };
    let class = ClassMeta {
        name: "NullableWidget".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.NullableWidget".into(),
        default_interface: Some(default_iface),
        factory_interfaces: vec![factory_iface],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::FactoryActivation,
            factory_interface: Some(TypeRef {
                namespace: "Contoso".into(),
                name: "INullableWidgetFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };

    let known = HashSet::from(["NullableWidget".into()]);
    let projected = project::project_class(
        &Default::default(),
        &class,
        &known,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);
    let dts = render_dts::render(&projected);

    assert!(
        dts.contains("static tryCreate(tag: string): NullableWidget | null;"),
        "{dts}"
    );
    assert!(dts.contains("constructor(tag: string);"), "{dts}");
    assert!(
        js.contains("const _inst = NullableWidget.tryCreate(args[0]);"),
        "{js}"
    );
    assert!(
        js.contains("if (_inst === null) throw new Error('Failed to construct NullableWidget: activation factory returned null');"),
        "{js}"
    );

    // Execute generated JS in Node with a mocked factory returning null and non-null.
    let dir = support::TempDir::new("nullable-ctor-live");
    fs::write(dir.path().join("NullableWidget.js"), &js).unwrap();
    fs::write(
        dir.path().join("lifetime.js"),
        dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_JS,
    )
    .unwrap();
    let mock_pkg = dir.path().join("node_modules/@microsoft/dynwinrt");
    fs::create_dir_all(&mock_pkg).unwrap();
    fs::write(
        mock_pkg.join("package.json"),
        r#"{"name":"@microsoft/dynwinrt","main":"index.js"}"#,
    )
    .unwrap();
    fs::write(
        mock_pkg.join("index.js"),
        r#"
let returnNull = true;
const makeVal = (isNull) => ({ isNull: () => isNull, cast: () => makeVal(isNull), release: () => {} });
const iface = {
  addMethod() { return this; },
  method() { return { invoke: () => makeVal(returnNull) }; },
};
module.exports = {
  __setReturnNull(v) { returnNull = v; },
  DynWinRtType: { registerInterface: () => iface, hstring: () => ({}), object: () => ({}), runtimeClass: () => ({}), interface: () => ({}) },
  DynWinRtMethodSig: class { addIn() { return this; } addOut() { return this; } },
  DynWinRtValue: { activationFactory: () => makeVal(false), hstring: (s) => s },
  DynWinRtArray: class {},
  DynWinRtDelegate: class {},
  WinGuid: { parse: (s) => s },
};
"#,
    )
    .unwrap();
    let check = Command::new("node")
        .arg("-e")
        .arg(
            r#"
const assert = require('node:assert/strict');
const rt = require('@microsoft/dynwinrt');
const { NullableWidget } = require('./NullableWidget.js');
rt.__setReturnNull(true);
assert.equal(NullableWidget.tryCreate('missing'), null);
assert.throws(() => new NullableWidget('missing'), /Failed to construct NullableWidget: activation factory returned null/);
rt.__setReturnNull(false);
const w = new NullableWidget('ok');
assert.ok(w._obj);
"#,
        )
        .current_dir(dir.path())
        .output()
        .expect("run node nullable constructor check");
    assert!(
        check.status.success(),
        "nullable constructor check failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
}

#[test]
fn storage_file_closure_has_no_cjs_event_cycle_when_loading_derived_interface_first() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        eprintln!("Skipping Windows SDK test: Windows.winmd not found");
        return;
    };

    let temp = support::TempDir::new("storage-file-cjs-cycle");
    let dir = temp.path();

    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--namespace",
            "Windows.Storage",
            "--class-name",
            "StorageFile",
            "--lang",
            "js",
            "--winmd",
        ])
        .arg(&winmd)
        .arg("--output")
        .arg(dir)
        .output()
        .expect("run dynwinrt-codegen on Windows.Storage.StorageFile");
    assert!(
        output.status.success(),
        "dynwinrt-codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // 1. Static source assertions: delegate file has no eager require on
    //    IStorageQueryResultBase, and event host interfaces access event
    //    IID_* / *_PARAM_TYPES lazily.
    let q2_path = dir.join("windows/storage/search/IStorageFileQueryResult2.js");
    let qbase_path = dir.join("windows/storage/search/IStorageQueryResultBase.js");
    let q2_src = fs::read_to_string(&q2_path).expect("read IStorageFileQueryResult2.js");
    let qbase_src = fs::read_to_string(&qbase_path).expect("read IStorageQueryResultBase.js");
    assert_eq!(
        qbase_src.matches("require('../../../lifetime.js')").count(),
        1
    );
    assert!(qbase_src.contains("__rt.ev.") && !qbase_src.contains("__get_ev"));
    assert!(!qbase_src.contains("__load_lifetime"));
    let foundation_dir = dir.join("windows/foundation");
    let delegate_path = fs::read_dir(&foundation_dir)
        .expect("read windows/foundation")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.starts_with("TypedEventHandler_WindowsStorageSearchIStorageQueryResultBase_")
                    && n.ends_with(".js")
            })
        })
        .expect("TypedEventHandler for IStorageQueryResultBase should be generated");
    let delegate_stem = delegate_path
        .file_stem()
        .and_then(|s| s.to_str())
        .expect("delegate stem")
        .to_string();
    let delegate_src = fs::read_to_string(&delegate_path).expect("read delegate js");

    assert!(
        !delegate_src.contains("\nrequire('./../storage/search/IStorageQueryResultBase.js');"),
        "delegate must not emit top-level eager require for unused interface IID:\n{delegate_src}"
    );
    assert!(
        !q2_src.contains(&format!("const {{ IID_{delegate_stem}")),
        "IStorageFileQueryResult2 must access event IID/PARAM_TYPES lazily:\n{q2_src}"
    );
    assert!(
        !qbase_src.contains(&format!("const {{ IID_{delegate_stem}")),
        "IStorageQueryResultBase must access event IID/PARAM_TYPES lazily:\n{qbase_src}"
    );
    assert!(
        q2_src.contains(&format!("__get_IID_{delegate_stem}()"))
            && q2_src.contains(&format!("__get_{delegate_stem}_PARAM_TYPES()")),
        "IStorageFileQueryResult2 should call lazy getters for event delegate constants:\n{q2_src}"
    );
    assert!(
        qbase_src.contains(&format!("__get_IID_{delegate_stem}()"))
            && qbase_src.contains(&format!("__get_{delegate_stem}_PARAM_TYPES()")),
        "IStorageQueryResultBase should call lazy getters for event delegate constants:\n{qbase_src}"
    );

    // 2. Runtime Node check with a mock runtime that spies on DynWinRtDelegate.create
    //    AND checks the entire closure has zero eager destructuring cycles.
    let mock_pkg = dir.join("node_modules/@microsoft/dynwinrt");
    fs::create_dir_all(&mock_pkg).unwrap();
    fs::write(
        mock_pkg.join("package.json"),
        r#"{"name":"@microsoft/dynwinrt","main":"index.js"}"#,
    )
    .unwrap();
    crate::mock_winrt_support(&mock_pkg, false);
    fs::write(
        mock_pkg.join("index.js"),
        r#"
const createdDelegates = [];
const makeVal = () => ({
  isNull: () => false,
  cast: () => makeVal(),
  release: () => {},
});
const iface = {
  addMethod() { return this; },
  method() { return { invoke: () => makeVal() }; },
};
const makeType = (label) => ({ label, iid: () => ({ guid: label }) });
module.exports = {
  __createdDelegates: createdDelegates,
  DynWinRtType: {
    registerInterface: () => iface,
    hstring: () => makeType('hstring'),
    object: () => makeType('object'),
    boolType: () => makeType('bool'),
    i8Type: () => makeType('i8'),
    u8: () => makeType('u8'),
    i16: () => makeType('i16'),
    u16: () => makeType('u16'),
    i32: () => makeType('i32'),
    u32: () => makeType('u32'),
    i64: () => makeType('i64'),
    u64: () => makeType('u64'),
    f32: () => makeType('f32'),
    f64: () => makeType('f64'),
    char16: () => makeType('char16'),
    guidType: () => makeType('guid'),
    hresult: () => makeType('hresult'),
    runtimeClass: (n) => makeType('rc:' + n),
    interface: (id) => makeType('iface:' + id.guid),
    delegate: (id) => makeType('del:' + id.guid),
    parameterized: (id, args) => makeType('param:' + id.guid + ':' + args.length),
    structType: (n) => makeType('struct:' + n),
    enumType: (n) => makeType('enum:' + n),
    arrayType: (t) => makeType('arr:' + t.label),
    iAsyncAction: () => makeType('asyncAction'),
    iAsyncActionWithProgress: () => makeType('asyncActionP'),
    iAsyncOperation: () => makeType('asyncOp'),
    iAsyncOperationWithProgress: () => makeType('asyncOpP'),
  },
  DynWinRtMethodSig: class {
    addIn() { return this; }
    addOut() { return this; }
    addOutFill() { return this; }
  },
  DynWinRtValue: class DynWinRtValue {
    static activationFactory() { return makeVal(); }
    static nullValue() { return makeVal(); }
    static hstring(s) { return s; }
  },
  DynWinRtArray: class {},
  DynWinRtStruct: { create: () => makeVal() },
  DynWinRtDelegate: {
    create(iid, paramTypes, cb) {
      createdDelegates.push({ iid, paramTypes, cb });
      return { toValue: () => makeVal(), release: () => {} };
    },
  },
  DynWinRtDelegateMethod: { create: () => ({ invoke: () => [] }) },
  DynWinRtInterfacePlan: { create: () => ({}) },
  DynWinRtImplementation: class {},
  DynWinRtImplementationHandle: class {},
  WinGuid: { parse: (s) => ({ guid: s }) },
};
"#,
    )
    .unwrap();

    let node_script = format!(
        r#"
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const warnings = [];
process.on('warning', (w) => warnings.push(String(w)));

// Load IStorageFileQueryResult2 FIRST (previously triggered the CJS cycle).
const q2Mod = require('./windows/storage/search/IStorageFileQueryResult2.js');
const qbaseMod = require('./windows/storage/search/IStorageQueryResultBase.js');
const delMod = require('./windows/foundation/{delegate_stem}.js');
const rt = require('@microsoft/dynwinrt');

assert.ok(q2Mod.IID_IStorageFileQueryResult2, 'IID_IStorageFileQueryResult2 defined');
assert.ok(qbaseMod.IID_IStorageQueryResultBase, 'IID_IStorageQueryResultBase defined');
assert.ok(delMod.IID_{delegate_stem}, 'delegate IID defined');
assert.ok(Array.isArray(delMod.{delegate_stem}_PARAM_TYPES), 'delegate PARAM_TYPES defined');
assert.equal(delMod.{delegate_stem}_PARAM_TYPES.length, 2);

// Subscribe on both IStorageQueryResultBase and IStorageFileQueryResult2 and verify
// DynWinRtDelegate.create receives defined IID and PARAM_TYPES (never undefined).
const fakeObj = {{ isNull: () => false, cast: () => fakeObj, release: () => {{}} }};
const qbaseInst = Object.assign(Object.create(qbaseMod.IStorageQueryResultBase.prototype), {{ _obj: fakeObj }});
const q2Inst = Object.assign(Object.create(q2Mod.IStorageFileQueryResult2.prototype), {{ _obj: fakeObj }});
qbaseInst.onContentsChanged(() => {{}});
q2Inst.onContentsChanged(() => {{}});
assert.equal(rt.__createdDelegates.length, 2);
for (const entry of rt.__createdDelegates) {{
  assert.strictEqual(entry.iid, delMod.IID_{delegate_stem});
  assert.strictEqual(entry.paramTypes, delMod.{delegate_stem}_PARAM_TYPES);
}}

// Also scan every generated .js file in the StorageFile closure for any eager
// top-level destructuring cycle.
const files = [];
(function walk(d) {{
  for (const ent of fs.readdirSync(d, {{ withFileTypes: true }})) {{
    if (ent.name === 'node_modules') continue;
    const p = path.join(d, ent.name);
    if (ent.isDirectory()) walk(p);
    else if (ent.name.endsWith('.js') && ent.name !== 'index.js' && ent.name !== 'lifetime.js') files.push(p);
  }}
}})(process.cwd());
const graph = new Map();
for (const f of files) {{
  const edges = [];
  for (const line of fs.readFileSync(f, 'utf8').split('\n')) {{
    let m = line.match(/^const \{{ ([^}}]+) \}} = require\('(\.[^']+)'\);/);
    if (m) {{ edges.push({{ target: path.resolve(path.dirname(f), m[2]), hasDestructure: true }}); continue; }}
    m = line.match(/^require\('(\.[^']+)'\);/);
    if (m) {{ edges.push({{ target: path.resolve(path.dirname(f), m[1]), hasDestructure: false }}); }}
  }}
  graph.set(f, edges);
}}
const visited = new Set();
const cycles = [];
function dfs(u, stack, edgeStack) {{
  const idx = stack.indexOf(u);
  if (idx !== -1) {{
    if (edgeStack.slice(idx).some((e) => e.hasDestructure)) cycles.push(stack.slice(idx));
    return;
  }}
  if (visited.has(u)) return;
  stack.push(u);
  for (const e of (graph.get(u) || [])) {{
    edgeStack.push(e);
    dfs(e.target, stack, edgeStack);
    edgeStack.pop();
  }}
  stack.pop();
  visited.add(u);
}}
for (const f of files) dfs(f, [], []);
assert.equal(cycles.length, 0, 'expected zero eager CJS destructuring cycles');
assert.deepEqual(warnings, [], 'expected zero Node.js warnings');
"#
    );

    let check = Command::new("node")
        .arg("-e")
        .arg(&node_script)
        .current_dir(dir)
        .output()
        .expect("run node CJS cycle regression test");
    assert!(
        check.status.success(),
        "StorageFile CJS cycle regression test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
}
