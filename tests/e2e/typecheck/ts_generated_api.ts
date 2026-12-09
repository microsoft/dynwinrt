// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Compile, do not execute. This exercises the real generated WinRT declarations
// under e2e_generated/ts/ against the built runtime declarations in bindings/js/dist/winrt.d.ts.
import {
    DynWinRtArray,
    DynWinRtDelegate,
    DynWinRtImplementationHandle,
    DynWinRtMethodSig,
    DynWinRtObject,
    DynWinRtStruct,
    DynWinRtType,
    DynWinRtValue,
    PropertyType,
    WinGuid,
    WinRtObject,
    dateToWinrtDateTime,
    msToWinrtTimeSpan,
    objectValueView,
    toWinrtObject,
    typedPropertyValue,
    unboxObject,
    winrtDateTimeToDate,
    winrtTimeSpanToMs,
} from '@microsoft/dynwinrt';
import {
    Calendar,
    ContactDate,
    ContactDateKind,
    CryptographicBuffer,
    DataWriter,
    DayOfWeek,
    Deferral,
    DeferralCompletedHandlerCallable,
    DeferralCompletedHandlerCreate,
    DeferralCompletedHandlerFromValue,
    DeviceClass,
    DeviceInformation,
    FileAttributes,
    FileOpenPicker,
    GeoboundingBox,
    Geopath,
    GuidHelper,
    HttpClient,
    HttpCompletionOption,
    HttpProgressStage,
    IBuffer,
    IClosable,
    IMemoryBufferReference,
    IReference_UInt32,
    IReference_UInt64,
    IStringable,
    IWwwFormUrlDecoderEntry,
    InMemoryRandomAccessStream,
    InkStrokeBuilder,
    Language,
    MemoryBuffer,
    NodeType,
    NotificationData,
    PropertyValue,
    StorageFile,
    StorageFolder,
    Uri,
    ValueSet,
    WwwFormUrlDecoder,
    XmlDocument,
    XmlLoadSettings,
    createProjectedLifetimeScope,
    packPlane,
    packPoint,
    packRect,
    packSize,
    packVector3,
    projectAs,
    releaseProjected,
    unpackPlane,
    unpackPoint,
    unpackRect,
    unpackSize,
    unpackVector3,
    type Plane,
    type Vector3,
} from '../e2e_generated/ts/index.js';
import type {
    BasicGeoposition,
} from '../e2e_generated/ts/windows/devices/geolocation/Geopath.js';
import type {
    HttpProgress,
} from '../e2e_generated/ts/windows/web/http/HttpClient.js';
import type {
    DateTime,
    Point,
    Rect,
    Size,
} from '../e2e_generated/ts/windows/foundation/PropertyValue.js';
import {
    Buffer as WinRTBuffer,
} from '../e2e_generated/ts/windows/storage/streams/Buffer.js';
import {
    type DeferralCompletedHandler,
    IID_DeferralCompletedHandler,
    DeferralCompletedHandler_PARAM_TYPES,
} from '../e2e_generated/ts/windows/foundation/DeferralCompletedHandler.js';
import type {
    ProjectedLifetimeScope,
} from '../e2e_generated/ts/lifetime.js';

function checkRuntimeDeclarations(): void {
    const iid: WinGuid = WinGuid.parse('00000000-0000-0000-c000-000000000046');
    const iface: DynWinRtType = DynWinRtType.registerInterface('IUnknown', iid);
    const sig: DynWinRtMethodSig = new DynWinRtMethodSig().addOut(DynWinRtType.hstring());
    const method = iface.addMethod('GetName', sig).method(6);
    const value: DynWinRtValue = DynWinRtValue.nullValue();
    const outputs: DynWinRtValue[] = method.invokeAll(value, []);
    const arr: DynWinRtArray = DynWinRtArray.fromI32Values([1, 2, 3]);
    const unboxed = unboxObject(value);
    void [outputs, arr, unboxed];
}

function checkClassesAndConstructors(): void {
    const uri: Uri = new Uri('https://example.com');
    const relative: Uri = new Uri('https://example.com/root/', 'child');
    const factoryUri: Uri = Uri.createUri('https://example.com');
    const escaped: string = Uri.escapeComponent('hello world');
    const host: string = uri.host;
    const port: number = uri.port;
    const combined: Uri = uri.combineUri('sub/page');
    const same: boolean = uri.equals(factoryUri);
    const stringable: IStringable = uri.as(IStringable);
    const str: string = stringable.toString();

    const language: Language = new Language('en-US');
    const tag: string = language.languageTag;

    const guid: string = GuidHelper.createNewGuid();
    const randomBuf: IBuffer = CryptographicBuffer.generateRandom(16);
    const hex: string = CryptographicBuffer.encodeToHexString(randomBuf);

    // @ts-expect-error Uri has no zero-argument constructor.
    new Uri();
    // @ts-expect-error Uri.createUri requires a string argument.
    Uri.createUri(42);
    // @ts-expect-error PropertyValue is a static-only runtime class.
    new PropertyValue();
    // @ts-expect-error DeviceInformation has no public constructor.
    new DeviceInformation();

    void [relative, escaped, host, port, combined, same, str, tag, guid, hex];
}

function checkNullableValues(contactDate: ContactDate, legacyDay: IReference_UInt32): void {
    const day: number | null = contactDate.day;
    const month: number | null = contactDate.month;
    const year: number | null = contactDate.year;
    const kind: ContactDateKind = contactDate.kind;

    contactDate.day = 17;
    contactDate.day = null;
    contactDate.day = legacyDay;

    // @ts-expect-error Nullable UInt32 getter must be narrowed before assigning to number.
    const nonNullableDay: number = contactDate.day;
    // @ts-expect-error Nullable UInt32 setter rejects strings.
    contactDate.day = '17';

    void [day, month, year, kind, nonNullableDay];
}

function checkStructsAndEnums(raw: DynWinRtValue): void {
    const point: Point = { x: 1.5, y: 2.5 };
    const size: Size = { width: 640, height: 480 };
    const rect: Rect = { x: 0, y: 0, width: 100, height: 200 };
    const packedPoint: DynWinRtStruct = packPoint(point);
    const packedSize: DynWinRtStruct = packSize(size);
    const packedRect: DynWinRtStruct = packRect(rect);
    const v3: Vector3 = { x: 1, y: 2, z: 3 };
    const plane: Plane = { normal: v3, d: 4 };
    const packedV3: DynWinRtStruct = packVector3(v3);
    const packedPlane: DynWinRtStruct = packPlane(plane);
    const unpackedV3: Vector3 = unpackVector3(raw);
    const unpackedPlane: Plane = unpackPlane(raw);
    // @ts-expect-error Standalone Vector3 requires z field.
    packVector3({ x: 1, y: 2 });
    void [packedV3, packedPlane, unpackedV3, unpackedPlane];
    const unpackedPoint: Point = unpackPoint(raw);
    const unpackedSize: Size = unpackSize(raw);
    const unpackedRect: Rect = unpackRect(raw);
    PropertyValue.createPoint(point);
    PropertyValue.createSize(size);
    PropertyValue.createRect(rect);
    PropertyValue.createUInt8Array(new Uint8Array([1, 2, 3]));
    PropertyValue.createInt32Array([1, 2, 3]);
    PropertyValue.createInt32Array(new Int32Array([1, 2, 3]));
    PropertyValue.createSingleArray(new Float32Array([1.5, 2.5]));
    PropertyValue.createInt64Array(new BigInt64Array([1n, -2n]));
    // @ts-expect-error Mismatched TypedArray kind is rejected for Int32Array parameter.
    PropertyValue.createInt32Array(new Float32Array([1.5]));

    const calendar: Calendar = new Calendar();
    const calendarWithLanguages: Calendar = new Calendar(['en-US']);
    const dayOfWeek: DayOfWeek = calendar.dayOfWeek;
    const dt: DateTime = calendar.getDateTime();
    const jsDate: Date = winrtDateTimeToDate(dt);
    const roundtripDt: DateTime = dateToWinrtDateTime(jsDate);
    const spanMs: number = winrtTimeSpanToMs(msToWinrtTimeSpan(250));
    void [roundtripDt, spanMs];
    const monthShort: string = calendar.monthAsString(3);
    const monthFull: string = calendar.monthAsFullString();
    const completion: HttpCompletionOption = HttpCompletionOption.ResponseContentRead;
    const deviceClass: DeviceClass = DeviceClass.All;
    const nodeType: NodeType = NodeType.ElementNode;
    const dayName: string = DayOfWeek[dayOfWeek];
    const nodeTypeName: string = NodeType[nodeType];
    // @ts-expect-error Invalid enum value is rejected by exact literal reverse keys.
    const invalidDayName = DayOfWeek[9999];
    void [dayName, nodeTypeName, invalidDayName];
    const fileAttrs: FileAttributes = FileAttributes.ReadOnly | FileAttributes.Archive;
    const maskedAttrs: FileAttributes = fileAttrs & ~FileAttributes.ReadOnly;

    // @ts-expect-error Struct packing requires all fields.
    packPoint({ x: 1.5 });
    // @ts-expect-error Struct field types are checked strictly.
    packPoint({ x: '1.5', y: 2.5 });
    // @ts-expect-error Closed enum rejects arbitrary numbers.
    const invalidDay: DayOfWeek = 999;
    // @ts-expect-error Flags enum still rejects non-numbers.
    const invalidAttrs: FileAttributes = 'ReadOnly';

    void [
        packedPoint,
        packedSize,
        packedRect,
        unpackedPoint,
        unpackedSize,
        unpackedRect,
        calendarWithLanguages,
        dayOfWeek,
        dt,
        monthShort,
        monthFull,
        completion,
        deviceClass,
        nodeType,
        fileAttrs,
        maskedAttrs,
        invalidDay,
        invalidAttrs,
    ];
}

function checkCollections(
    calendar: Calendar,
    decoder: WwwFormUrlDecoder,
    picker: FileOpenPicker,
    notification: NotificationData,
    valueSet: ValueSet,
): void {
    const languages = calendar.languages;
    if (languages !== null) {
        const first: string = languages.getAt(0);
        const count: number = languages.size;
        const list: string[] = languages.toArray();
        const found: number = languages.indexOf(first);
        void [count, list, found];
    }
    // @ts-expect-error Collection property is nullable and requires null check.
    const unsafeSize: number = calendar.languages.size;

    const entries: IWwwFormUrlDecoderEntry[] = decoder.toArray();
    for (const entry of decoder) {
        const entryName: string = entry.name;
        const entryValue: string = entry.value;
        void [entryName, entryValue];
    }

    const filter = picker.fileTypeFilter;
    if (filter !== null) {
        filter.append('.png');
        const filterLen: number = filter.length;
        void filterLen;
    }

    const notifFromMap: NotificationData = new NotificationData(new Map([['phase', 'start']]));
    const notifValues = notification.values;
    if (notifValues !== null) {
        const chainedNotif = notifValues.set('phase', 'complete');
        const phase: string | undefined = chainedNotif.get('phase');
        const removed: boolean = notifValues.delete('phase');
        for (const [k, v] of notifValues) {
            const key: string = k;
            const val: string = v;
            void [key, val];
        }
        const notifKeys: IterableIterator<string> = notifValues.keys();
        const notifVals: IterableIterator<string> = notifValues.values();
        const notifEntries: IterableIterator<[string, string]> = notifValues.entries();
        notifValues.forEach((v: string, k: string) => { void [v, k]; });
        void [phase, removed, notifKeys, notifVals, notifEntries];
    }

    const boxedCount: DynWinRtValue = toWinrtObject(42, PropertyType.Int32);
    const boxedUnboxed = boxedCount.unbox();
    const boxedPreserved = boxedCount.unbox({ preserveType: true });
    const boxedRuntimeName: string | null = boxedCount.getRuntimeClassName();
    void [boxedUnboxed, boxedPreserved, boxedRuntimeName];
    const chainedSet: ValueSet = valueSet.set('count', boxedCount);
    valueSet.set('nullKey', null);
    valueSet.set('self', notifFromMap);
    valueSet.set('autoString', 'hello');
    valueSet.set('autoBool', true);
    valueSet.set('autoInts', new Int32Array([1, 2, 3]));
    // @ts-expect-error Plain JS numbers are rejected on WinRT Object inputs; box explicitly with toWinrtObject().
    valueSet.set('badNumber', 42);
    // @ts-expect-error Plain JS bigints are rejected on WinRT Object inputs; box explicitly with toWinrtObject().
    valueSet.set('badBigInt', 42n);
    // @ts-expect-error Plain unbranded objects are rejected on WinRT Object inputs.
    valueSet.set('badObj', {});
    const autoProjectedNotif = valueSet.get('self') as NotificationData;
    void autoProjectedNotif;
    const objView = objectValueView(valueSet);
    objView.set('title', 'ready');
    objView.set('port', 8080, PropertyType.UInt32);
    objView.set('tagged', typedPropertyValue(PropertyType.Single, 1.5));
    // @ts-expect-error Plain number requires explicit PropertyType on MutableObjectValueView.set().
    objView.set('ambiguous', 123);
    const hasCount: boolean = chainedSet.has('count');
    const deletedCount: boolean = valueSet.delete('count');
    for (const [k, v] of valueSet) {
        const key: string = k;
        const val: WinRtObject | DynWinRtValue | null = v;
        void [key, val];
    }
    const unsubscribe = valueSet.onMapChanged((...args) => {
        void args;
    });
    valueSet.offMapChanged(unsubscribe);
    unsubscribe();

    void [unsafeSize, entries, hasCount, deletedCount, notifFromMap];
}

function checkInterfacesAndBuffers(raw: DynWinRtValue): void {
    const owner: DynWinRtImplementationHandle<IStringable> = IStringable.implement(
        { toString: () => 'strict consumer' },
        { interfaces: [[IClosable, { close: () => undefined }]] },
    );
    const primary: IStringable = owner.value;
    const secondary: IStringable = IStringable.fromImplementation(owner);
    const closable: IClosable = IClosable.fromImplementation(owner);
    const text: string = primary.toString();
    closable.close();

    const buf: WinRTBuffer = new WinRTBuffer(64);
    const fromBytes: WinRTBuffer = WinRTBuffer.fromBuffer(new Uint8Array([1, 2, 3]));
    const copied: Buffer = fromBytes.toBuffer();
    const firstByte: number = fromBytes.withByteView((view: Uint8Array) => view[0] ?? 0);
    const ifaceBuf: IBuffer = IBuffer.fromBuffer(Buffer.from([4, 5]));
    const ifaceCopied: Buffer = ifaceBuf.toBuffer();
    const ifaceLen: number = ifaceBuf.withByteView((view: Uint8Array) => view.byteLength);
    void [firstByte, ifaceLen];

    const mem = new MemoryBuffer(32);
    const memLen: number = mem.withByteView((view: Uint8Array) => view.byteLength);
    const memRef: IMemoryBufferReference = mem.createReference();
    const memRefLen: number = memRef.withByteView((view: Uint8Array) => view.byteLength);
    // @ts-expect-error MemoryBuffer.withByteView rejects async callbacks.
    mem.withByteView(async (_view) => 1);
    // @ts-expect-error IMemoryBufferReference.withByteView rejects Promise returns.
    memRef.withByteView((_view) => Promise.resolve(1));
    void [memLen, memRefLen];

    const hexFromU8: string = CryptographicBuffer.encodeToHexString(new Uint8Array([0xde, 0xad]));
    const hexFromNodeBuf: string = CryptographicBuffer.encodeToHexString(Buffer.from([0xbe, 0xef]));
    // @ts-expect-error Plain number[] is rejected for IBuffer | Uint8Array inputs.
    CryptographicBuffer.encodeToHexString([1, 2, 3]);
    void [hexFromU8, hexFromNodeBuf];

    const stopClosed: () => void = memRef.onClosed((sender, args) => {
        const cap: number = sender.capacity;
        void [cap, args];
    });
    memRef.offClosed(stopClosed);
    memRef.offClosed(raw);
    // @ts-expect-error offClosed rejects arbitrary numbers.
    memRef.offClosed(42);
    stopClosed();
    mem.close();

    // @ts-expect-error Interface constructors are private.
    new IStringable(raw);
    // @ts-expect-error Interface implementation validates handler return types.
    IStringable.implementation({ toString: () => 123 });
    const closableOwner: DynWinRtImplementationHandle<IClosable> = IClosable.implement({
        close: () => undefined,
    });
    // @ts-expect-error Management handle is not the interface view directly.
    closableOwner.close();
    closableOwner.dispose();

    releaseProjected(secondary);
    releaseProjected(closable);
    owner.dispose();
    void [text, buf, copied, ifaceCopied];
}

function checkDelegates(nativeDelegate: DynWinRtDelegate, raw: DynWinRtValue): void {
    const handler: DeferralCompletedHandler = (): void => {};
    const deferral1: Deferral = new Deferral(handler);
    const deferral2: Deferral = Deferral.create(nativeDelegate);
    const deferral3: Deferral = new Deferral(raw);
    deferral1.complete();
    deferral2.close();
    deferral3.close();

    const created: DynWinRtValue = DeferralCompletedHandlerCreate(handler);
    const callable: DeferralCompletedHandlerCallable | null = DeferralCompletedHandlerFromValue(created);
    if (callable !== null) {
        callable();
        const roundtripDeferral: Deferral = Deferral.create(callable);
        roundtripDeferral.close();
        DeferralCompletedHandlerCreate(callable).release();
        releaseProjected(callable);
    }
    created.release();

    const iid: WinGuid = IID_DeferralCompletedHandler;
    const paramTypes: DynWinRtType[] = DeferralCompletedHandler_PARAM_TYPES;

    // @ts-expect-error Deferral constructor requires a callback, delegate, or raw value.
    new Deferral(42);
    // @ts-expect-error Delegate factory rejects non-callable primitives.
    DeferralCompletedHandlerCreate(42);
    // @ts-expect-error Unbranded { _obj } objects do not satisfy branded delegate inputs.
    DeferralCompletedHandlerCreate({ _obj: raw });
    // @ts-expect-error DeferralCompletedHandler takes zero arguments.
    DeferralCompletedHandlerCreate((unexpected: number) => {
        void unexpected;
    });

    void [iid, paramTypes];
}

async function checkAsyncOperations(
    stream: InMemoryRandomAccessStream,
    writer: DataWriter,
    buffer: IBuffer,
    folder: StorageFolder,
    httpClient: HttpClient,
    uri: Uri,
    signal: AbortSignal,
): Promise<void> {
    const stored: number = await writer.storeAsync(signal);
    const writeOp = stream.writeAsync(buffer, signal);
    const writeU8Op = stream.writeAsync(new Uint8Array([1, 2, 3]), signal);
    void writeU8Op;
    const chained = writeOp.progress((progress: number) => {
        void progress;
    });
    const written: number = await chained.toPromise();
    writeOp.cancel();

    const createdFile: StorageFile = await folder.createFileAsync('notes.txt', signal);
    const files = await folder.getFilesAsync(signal);
    if (files !== null) {
        const count: number = files.size;
        void count;
    }

    const devices = await DeviceInformation.findAllAsync(DeviceClass.All, signal);
    const deviceCount: number = devices.size;

    const httpOp = httpClient.getStringAsync(uri, signal);
    const body: string = await httpOp
        .progress((progress: HttpProgress) => {
            const stage: HttpProgressStage = progress.stage;
            const received: bigint = progress.bytesReceived;
            const total: bigint | null | IReference_UInt64 = progress.totalBytesToReceive;
            void [stage, received, total];
        })
        .toPromise();
    httpOp.cancel();

    // @ts-expect-error HttpClient progress callback receives HttpProgress, not string.
    httpOp.progress((bad: string) => {
        void bad;
    });
    // @ts-expect-error Stream writeAsync resolves to number, not string.
    const wrongWritten: string = await stream.writeAsync(buffer);

    void [stored, written, createdFile, deviceCount, body, wrongWritten];
}

function checkXmlAndLifetimeScope(doc: XmlDocument, settings: XmlLoadSettings, raw: DynWinRtValue): void {
    doc.loadXml('<root />');
    doc.loadXml('<root />', settings);
    // @ts-expect-error Documented nullable property requires null check under strictNullChecks.
    const unsafeTag: string = doc.documentElement.tagName;
    const tag: string = doc.documentElement !== null ? doc.documentElement.tagName : '';

    const scope: ProjectedLifetimeScope = createProjectedLifetimeScope();
    const disposed: boolean = scope.disposed;
    const projected: Uri = projectAs(raw, Uri);
    const projectedFrom: Uri = Uri.from(raw);
    const asWinRtObj: WinRtObject = projected;
    const asDeprecatedObj: DynWinRtObject = asWinRtObj;
    void asDeprecatedObj;
    const projectedIface: IStringable = projectAs(raw, IStringable);
    const fromWrapper: IStringable = projectAs(projected, IStringable);
    // @ts-expect-error projectAs rejects non-generated JS classes.
    projectAs(raw, Date);
    // @ts-expect-error projectAs rejects raw primitives.
    projectAs(42, IStringable);
    releaseProjected(fromWrapper, projectedIface, null, undefined, projectedFrom, projected, raw);
    scope.dispose();

    // @ts-expect-error Scope disposed property is read-only.
    scope.disposed = true;
    // @ts-expect-error releaseProjected requires a generated WinRT wrapper.
    releaseProjected(42);
    // @ts-expect-error releaseProjected rejects plain unbranded objects.
    releaseProjected({});

    void [unsafeTag, tag, disposed];
}

function checkStructCollectionInputs(): void {
    const builder: InkStrokeBuilder = new InkStrokeBuilder();
    const stroke = builder.createStroke([{ x: 1.0, y: 2.0 }]);
    const positions: BasicGeoposition[] = [{ latitude: 10, longitude: 20, altitude: 30 }];
    const path: Geopath = Geopath.create(positions);
    const bounds: GeoboundingBox | null = GeoboundingBox.tryCompute(positions);
    // @ts-expect-error Try* method return requires null narrowing before assigning to non-null.
    const nonNullBounds: GeoboundingBox = GeoboundingBox.tryCompute(positions);

    // @ts-expect-error BasicGeoposition requires latitude, longitude, and altitude.
    Geopath.create([{ latitude: 10 }]);
    // @ts-expect-error InkStrokeBuilder.createStroke requires Point items, not strings.
    builder.createStroke(['bad']);

    void [stroke, path, bounds, nonNullBounds];
}

void [
    checkRuntimeDeclarations,
    checkClassesAndConstructors,
    checkNullableValues,
    checkStructsAndEnums,
    checkCollections,
    checkInterfacesAndBuffers,
    checkDelegates,
    checkAsyncOperations,
    checkXmlAndLifetimeScope,
    checkStructCollectionInputs,
];
