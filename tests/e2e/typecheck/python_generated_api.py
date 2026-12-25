# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import asyncio
from collections.abc import Callable, Coroutine, Generator, Mapping, MutableMapping, Sequence
from datetime import timedelta
from typing import Any, Awaitable, Dict, List, Tuple, assert_type
from uuid import UUID

from dynwinrt import (
    AsyncEventScope,
    AsyncStatus,
    DynWinRTArray,
    DynWinRtDelegate,
    WinRTAsync,
    WinRTAsyncWithProgress,
    WinRTCoroutine,
    WinRTCoroutineWithProgress,
    DynWinRTMethodSig,
    DynWinRTStruct,
    DynWinRTType,
    DynWinRTValue,
    RoApartment,
    WinGUID,
)
from dynwinrt.values import (
    MutableObjectValueView,
    ObjectValueView,
    UInt32,
    WinRTObjectValue,
    object_value_view,
)
from python_bindings.windows.gaming.input import Gamepad
from python_bindings.windows.application_model.contacts import ContactDate
from python_bindings.windows.devices.enumeration import DeviceInformation
from python_bindings.windows.devices.geolocation import (
    BasicGeoposition,
    GeoboundingBox,
    Geopath,
)
from python_bindings.windows.data.xml.dom import XmlDocument, XmlLoadSettings
from python_bindings.windows.foundation import (
    IMemoryBuffer,
    IMemoryBufferReference,
    IReference_UInt32,
    IWwwFormUrlDecoderEntry,
    MemoryBuffer,
    Point,
    Uri,
)
from python_bindings.windows.ui.input.inking import InkStrokeBuilder
from python_bindings.windows.foundation.collections import (
    CollectionChange,
    IMapChangedEventArgs_String,
    IObservableMap_String_Object,
    IObservableMap_String_String,
    PropertySet,
    StringMap,
    ValueSet,
)
from python_bindings.windows.globalization import Calendar
from python_bindings.windows.media.media_properties import MediaPropertySet
from python_bindings.windows.globalization.number_formatting import DecimalFormatter
from python_bindings.windows.storage import (
    IStorageItem,
    NameCollisionOption,
    StorageFile,
    StorageFolder,
)
from python_bindings.windows.storage.streams import (
    Buffer as WinRTBuffer,
    DataWriter,
    IBuffer,
    IInputStream,
    InMemoryRandomAccessStream,
    IOutputStream,
    IRandomAccessStream,
    RandomAccessStream,
)
from python_bindings.windows.system.threading import (
    ThreadPool,
    ThreadPoolTimer,
    WorkItemOptions,
    WorkItemPriority,
)


class StructuralAsyncAdapter:
    @property
    def id(self) -> int:
        return 1

    @property
    def status(self) -> AsyncStatus:
        return AsyncStatus.Completed

    @property
    def error_code(self) -> int:
        return 0

    def __await__(self) -> Generator[None, None, int]:
        if False:
            yield None
        return self.wait()

    def wait(self) -> int:
        return 1

    def cancel(self) -> None:
        pass

    def release(self) -> None:
        pass


def check_structural_async_compatibility() -> None:
    adapter: WinRTAsync[int] = StructuralAsyncAdapter()
    awaitable: Awaitable[int] = adapter
    _: Tuple[WinRTAsync[int], Awaitable[int]] = (adapter, awaitable)


def check_runtime_stubs() -> None:
    assert_type(RoApartment.recover_pending(), RoApartment)
    iid: WinGUID = WinGUID.parse("00000000-0000-0000-c000-000000000046")
    interface: DynWinRTType = DynWinRTType.register_interface("IUnknown", iid)
    signature: DynWinRTMethodSig = DynWinRTMethodSig().add_out(
        DynWinRTType.hstring()
    )
    method = interface.add_method("GetName", signature).method(6)
    value: DynWinRTValue = DynWinRTValue.null_value()
    assert_type(value.wait_terminal(), bool)
    assert_type(value.wait_terminal(1.0), bool)
    assert_type(value.wait_terminal(None), bool)
    assert_type(value.get_runtime_class_name(), str | None)
    _unboxed = value.unbox()
    _unboxed_exact = value.unbox(preserve_type=True)
    outputs: List[DynWinRTValue] = method.invoke_all(value, [])
    point = DynWinRTType.struct_type("Windows.Foundation.Point", [DynWinRTType.f32_type()] * 2)
    record = DynWinRTStruct.from_fields(point, (1.0, 2.0))
    assert_type(record.to_fields(), tuple[Any, ...])
    assert_type(value.to_struct_fields(), tuple[Any, ...])
    assert_type(record.to_fields(expected_type=point), tuple[Any, ...])
    assert_type(value.to_struct_fields(point), tuple[Any, ...])
    value.to_struct_fields(record)  # type: ignore[arg-type]
    assert_type(method.invoke(value, [record]), DynWinRTValue)
    assert_type(method.bind_factory("Example", iid).invoke_all([(1.0, 2.0)]), list[DynWinRTValue])
    method.invoke(value, [[1.0, 2.0]])  # type: ignore[list-item]
    _: Tuple[List[DynWinRTValue], object, object] = (outputs, _unboxed, _unboxed_exact)


def check_uri() -> None:
    uri: Uri = Uri("https://example.com")
    relative: Uri = Uri("https://example.com/root/", "child")
    host: str = uri.host
    combined: Uri = uri.combine_uri("child")
    absolute: str = combined.absolute_uri
    _: Tuple[str, Uri, Uri, str] = (host, relative, combined, absolute)


def check_nullable_value(
    contact_date: ContactDate, legacy_day: IReference_UInt32
) -> None:
    day: int | None = contact_date.day
    month: int | None = contact_date.month
    year: int | None = contact_date.year
    _: Tuple[int | None, int | None, int | None] = (day, month, year)
    contact_date.day = 17
    contact_date.day = None
    contact_date.day = legacy_day


def check_string_vector(calendar: Calendar) -> None:
    languages: Sequence[str] = calendar.languages
    first: str = languages[0]
    located: int = languages.index(first)
    many: List[str] = list(languages[:4])
    _: Tuple[int, List[str]] = (located, many)


def check_object_vector(
    entries: Sequence[IWwwFormUrlDecoderEntry],
    entry: IWwwFormUrlDecoderEntry,
    buffer: DynWinRTArray,
) -> None:
    first: IWwwFormUrlDecoderEntry = entries[0]
    located: int = entries.index(entry)
    many: List[IWwwFormUrlDecoderEntry] = list(entries[:4])
    _: Tuple[
        IWwwFormUrlDecoderEntry,
        int,
        List[IWwwFormUrlDecoderEntry],
    ] = (first, located, many)


def check_async_types(
    writer: DataWriter,
    output: IOutputStream,
    buffer: IBuffer,
) -> None:
    store: WinRTCoroutine[int] = writer.store_async()
    assert_type(store.id, int)
    assert_type(store.status, AsyncStatus)
    assert_type(store.error_code, int)
    assert_type(store.wait_terminal(), bool)
    assert_type(store.wait_terminal(1.0), bool)
    assert_type(store.wait_terminal(None), bool)
    legacy_store: WinRTAsync[int] = store
    awaitable: Awaitable[int] = store
    coroutine: Coroutine[Any, Any, int] = store
    task: asyncio.Task[int] = asyncio.create_task(store)
    write: WinRTCoroutineWithProgress[int, int] = output.write_async(buffer)
    assert_type(write.id, int)
    assert_type(write.status, AsyncStatus)
    assert_type(write.error_code, int)
    assert_type(write.wait_terminal(), bool)
    assert_type(write.wait_terminal(1.0), bool)
    assert_type(write.wait_terminal(None), bool)
    legacy_write: WinRTAsyncWithProgress[int, int] = write
    write.progress(lambda value: value)
    progress_awaitable: Awaitable[int] = write
    progress_coroutine: Coroutine[Any, Any, int] = write
    progress_task: asyncio.Task[int] = asyncio.TaskGroup().create_task(write)
    _: Tuple[
        WinRTAsync[int],
        Awaitable[int],
        Coroutine[Any, Any, int],
        asyncio.Task[int],
        WinRTAsyncWithProgress[int, int],
        Awaitable[int],
        Coroutine[Any, Any, int],
        asyncio.Task[int],
    ] = (
        legacy_store,
        awaitable,
        coroutine,
        task,
        legacy_write,
        progress_awaitable,
        progress_coroutine,
        progress_task,
    )


def check_documented_overload_names(
    formatter: DecimalFormatter,
    calendar: Calendar,
    document: XmlDocument,
    settings: XmlLoadSettings,
) -> None:
    formatted: List[str] = [
        formatter.format(5),
        formatter.format(2.5),
        formatter.format_int(5),
        formatter.format_u_int(5),
        calendar.month_as_string(),
        calendar.month_as_string(3),
        calendar.month_as_full_string(),
    ]
    document.load_xml("<root />")
    document.load_xml("<root />", settings)
    document.load_xml_with_settings("<root />", settings)
    _: List[str] = formatted


async def check_documented_async_overload_names(
    file: StorageFile,
    folder: StorageFolder,
    source: InMemoryRandomAccessStream,
    target: InMemoryRandomAccessStream,
) -> None:
    option = NameCollisionOption.ReplaceExisting
    copies: List[StorageFile] = [
        await file.copy_async(folder),
        await file.copy_async(folder, "copy.txt"),
        await file.copy_async(folder, "copy.txt", option),
        await file.copy_overload(folder, "copy.txt", option),
    ]
    copied: List[int] = [
        await RandomAccessStream.copy_async(source, target),
        await RandomAccessStream.copy_async(source, target, 4),
        await RandomAccessStream.copy_size_async(source, target, 4),
    ]
    writer: DataWriter = DataWriter(source)
    _: Tuple[List[StorageFile], List[int], DataWriter] = (copies, copied, writer)


def check_ibuffer_bytes() -> None:
    interface_buffer: IBuffer = IBuffer.from_bytes(bytearray(b"\x00\xff"))
    runtime_buffer: WinRTBuffer = WinRTBuffer.from_bytes(b"\x01\x02")
    interface_bytes: bytes = interface_buffer.to_bytes()
    runtime_bytes: bytes = runtime_buffer.to_bytes()
    mem_buf: MemoryBuffer = MemoryBuffer(32)
    mem_iface: IMemoryBuffer = mem_buf.as_interface(IMemoryBuffer)
    mem_ref: IMemoryBufferReference = mem_buf.create_reference()
    with memoryview(mem_buf) as mv_buf, memoryview(mem_iface) as mv_iface, memoryview(mem_ref) as mv_ref:
        arr: DynWinRTArray = DynWinRTArray.from_buffer(mv_buf, DynWinRTType.u8_type())
        with memoryview(arr) as mv_arr:
            _: Tuple[bytes, bytes, memoryview, memoryview, memoryview, memoryview] = (
                interface_bytes,
                runtime_bytes,
                mv_buf,
                mv_iface,
                mv_ref,
                mv_arr,
            )
    DynWinRTArray.from_buffer(123, DynWinRTType.u8_type())  # type: ignore[arg-type]


def check_object_value_views(
    properties: PropertySet,
    value_set: ValueSet,
    device: DeviceInformation,
    strings: StringMap,
    media: MediaPropertySet,
    integers: MutableMapping[int, DynWinRTValue | None],
) -> None:
    view: MutableObjectValueView[str] = object_value_view(properties)
    view["count"] = 5
    view["port"] = UInt32(8080)
    view["uri"] = Uri("https://example.com")
    view.update({"name": "text"}, empty=None)
    view.update([("sizes", (1, 2))], uri=Uri("https://example.com"))
    assert_type(view.setdefault("uri", Uri("https://example.com")), WinRTObjectValue)
    assert_type(view.setdefault("pair", (1, 2)), WinRTObjectValue)
    assert_type(view.setdefault("missing"), WinRTObjectValue)
    count: WinRTObjectValue = view["count"]
    native: object = view.raw["count"]
    exact: MutableObjectValueView[str] = object_value_view(value_set, preserve_type=True)
    device_properties = device.properties
    assert device_properties is not None
    read_only: ObjectValueView[str] = object_value_view(device_properties)
    guid_view: MutableObjectValueView[UUID] = object_value_view(media)
    guid_view[UUID(int=1)] = 5
    snapshot: Dict[str, WinRTObjectValue] = dict(read_only)
    read_only["count"] = 5  # type: ignore[index]
    object_value_view(strings)  # type: ignore[type-var]
    object_value_view(integers)  # type: ignore[type-var]
    invalid_int_view: ObjectValueView[int]  # type: ignore[type-var]
    _: Tuple[
        WinRTObjectValue,
        object,
        MutableObjectValueView[str],
        MutableObjectValueView[UUID],
        Dict[str, WinRTObjectValue],
    ] = (count, native, exact, guid_view, snapshot)


async def check_output_nullability(folder: StorageFolder, values: ValueSet) -> None:
    created: StorageFile = await folder.create_file_async("notes.txt")
    names: List[str] = [
        item.name for item in await folder.get_files_async() if item is not None
    ]
    assert_type(folder.try_get_item_async("notes.txt"), WinRTCoroutine[IStorageItem | None])
    values["text"] = "auto-boxed"
    values["flag"] = True
    values["u32"] = UInt32(7)
    values["empty"] = None
    values["bad_int"] = 42  # type: ignore[assignment]
    values["bad_float"] = 3.14  # type: ignore[assignment]
    val = values["key"]
    unboxed_val: object = None
    if isinstance(val, DynWinRTValue):
        unboxed_val = val.unbox()
    elif isinstance(val, Uri):
        unboxed_val = val.host
    view: MutableObjectValueView[str] = object_value_view(values)
    raw_val: object = view.raw["key"]
    assert_type(view["key"], WinRTObjectValue)
    _: Tuple[StorageFile, List[str], object, object] = (created, names, raw_val, unboxed_val)


def check_subinterface_acceptance(stream: InMemoryRandomAccessStream) -> None:
    def need_ras(s: IRandomAccessStream) -> int:
        return s.size

    def need_in(s: IInputStream) -> IInputStream:
        return s

    def need_out(s: IOutputStream) -> IOutputStream:
        return s

    _: Tuple[int, IInputStream, IOutputStream] = (
        need_ras(stream),
        need_in(stream),
        need_out(stream),
    )


def check_map_changed_handlers(properties: PropertySet, strings: StringMap) -> None:
    def on_properties(
        sender: IObservableMap_String_Object, args: IMapChangedEventArgs_String
    ) -> None:
        size: int = len(sender)
        value: object = sender[args.key]
        sender_view: MutableObjectValueView[str] = object_value_view(sender)
        native: Mapping[str, object] = sender_view.raw
        unboxed: WinRTObjectValue = sender_view[args.key]
        change: CollectionChange = args.collection_change
        _: Tuple[
            int,
            object,
            Mapping[str, object],
            WinRTObjectValue,
            CollectionChange,
        ] = (size, value, native, unboxed, change)

    def on_strings(
        sender: IObservableMap_String_String, args: IMapChangedEventArgs_String
    ) -> None:
        object_value_view(sender)  # type: ignore[type-var]
        assert_type(sender[args.key], str)

    unsubscribe: Callable[[], None] = properties.subscribe_map_changed(on_properties)
    properties.once_map_changed(
        lambda sender, args: assert_type(sender, IObservableMap_String_Object)
    )
    token: DynWinRTValue = properties.on_map_changed(
        lambda sender, args: assert_type(args, IMapChangedEventArgs_String)
    )
    properties.off_map_changed(token)
    strings.subscribe_map_changed(
        lambda sender, args: assert_type(
            (sender, sender[args.key], args.collection_change),
            Tuple[IObservableMap_String_String, str, CollectionChange],
        )
    )
    strings.subscribe_map_changed(on_strings)()
    unsubscribe()


async def check_async_event_scope(properties: PropertySet, strings: StringMap) -> None:
    async def changed(
        sender: IObservableMap_String_Object, args: IMapChangedEventArgs_String,
    ) -> None:
        await asyncio.sleep(0)
        item = sender[args.key]
        if isinstance(item, DynWinRTValue):
            _ = item.unbox()

    def awaitable_handler(
        sender: IObservableMap_String_Object, args: IMapChangedEventArgs_String,
    ) -> Awaitable[None]:
        return changed(sender, args)

    def synchronous(sender: IObservableMap_String_Object, args: IMapChangedEventArgs_String) -> None:
        pass

    async with AsyncEventScope(loop=asyncio.get_running_loop()) as events:
        stop: Callable[[], None] = events.subscribe(properties.subscribe_map_changed, changed)
        events.subscribe(properties.subscribe_map_changed, awaitable_handler)()
        events.subscribe(strings.subscribe_map_changed, changed)  # type: ignore[arg-type]
        events.subscribe(properties.subscribe_map_changed, synchronous)  # type: ignore[arg-type]
        stop()


def check_delegate_callback_parameters() -> None:
    inferred_work: WinRTCoroutine[None] = ThreadPool.run_async(
        lambda operation: assert_type(operation, DynWinRTValue)
    )

    def on_work_item(operation: DynWinRTValue) -> None:
        assert_type(operation, DynWinRTValue)

    work: WinRTCoroutine[None] = ThreadPool.run_async(on_work_item)
    priority_work: WinRTCoroutine[None] = ThreadPool.run_with_priority_async(
        lambda operation: assert_type(operation, DynWinRTValue),
        WorkItemPriority.Normal,
    )
    options_work: WinRTCoroutine[None] = ThreadPool.run_with_priority_and_options_async(
        lambda operation: assert_type(operation, DynWinRTValue),
        WorkItemPriority.Normal,
        WorkItemOptions.TimeSliced,
    )
    timer: ThreadPoolTimer | None = ThreadPoolTimer.create_timer(
        lambda elapsed: assert_type(elapsed.delay, timedelta),
        timedelta(milliseconds=1),
    )
    _: Tuple[
        WinRTCoroutine[None],
        WinRTCoroutine[None],
        WinRTCoroutine[None],
        WinRTCoroutine[None],
        ThreadPoolTimer | None,
    ] = (
        inferred_work,
        work,
        priority_work,
        options_work,
        timer,
    )


def check_native_delegate_inputs(
    native: DynWinRtDelegate,
    raw: DynWinRTValue,
    properties: PropertySet,
) -> None:
    token = properties.on_map_changed(native)
    properties.off_map_changed(token)
    properties.subscribe_map_changed(raw)()
    ThreadPool.run_async(native)
    ThreadPool.run_async(raw)
    ThreadPool.run_with_priority_async(native, WorkItemPriority.Normal)
    ThreadPool.run_with_priority_and_options_async(
        native, WorkItemPriority.Normal, WorkItemOptions.TimeSliced
    )
    static_token = Gamepad.add_gamepad_added(native)
    Gamepad.remove_gamepad_added(static_token)


def check_struct_collection_inputs() -> None:
    builder: InkStrokeBuilder = InkStrokeBuilder()
    stroke = builder.create_stroke([Point(x=1.0, y=2.0)])
    positions: List[BasicGeoposition] = [
        BasicGeoposition(latitude=10.0, longitude=20.0, altitude=30.0)
    ]
    path: Geopath = Geopath.create(positions)
    bounds: GeoboundingBox | None = GeoboundingBox.try_compute(positions)
    Geopath.create(["not-a-position"])  # type: ignore[list-item]
    _: Tuple[object, Geopath, GeoboundingBox | None] = (stroke, path, bounds)
