// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use crate::collection_element::ScopedHStringDuplicateFault;
use crate::com_helpers::E_OUTOFMEMORY;
use crate::map::create_map_from_values;
use crate::{MetadataTable, TypeHandle, WinRTValue};
use std::sync::{
    Arc, Mutex as StdMutex,
    atomic::{AtomicUsize, Ordering},
};
use windows::Foundation::{IClosable, IReference, IStringable, PropertyValue};
use windows::Storage::Search::SortEntry;
use windows::Web::Http::{HttpProgress, HttpProgressStage};
use windows_collections::{IMap, IVector, IVectorView};
use windows_core::{HSTRING, Interface, h};

// ======================================================================
// Custom COM refcount/drop probe
// ======================================================================

#[windows_core::implement(IStringable, IClosable)]
struct OwnedProbe {
    label: String,
    drops: Arc<AtomicUsize>,
}

impl windows::Foundation::IStringable_Impl for OwnedProbe_Impl {
    fn ToString(&self) -> windows_core::Result<HSTRING> {
        Ok(HSTRING::from(self.label.as_str()))
    }
}

impl windows::Foundation::IClosable_Impl for OwnedProbe_Impl {
    fn Close(&self) -> windows_core::Result<()> {
        Ok(())
    }
}

impl Drop for OwnedProbe {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

fn new_probe(label: &str, drops: &Arc<AtomicUsize>) -> IStringable {
    OwnedProbe {
        label: label.to_string(),
        drops: drops.clone(),
    }
    .into()
}

// ======================================================================
// Real Windows SDK HSTRING struct: Windows.Storage.Search.SortEntry
// ======================================================================

fn sort_entry_type(table: &Arc<MetadataTable>) -> TypeHandle {
    table.struct_type(
        "Windows.Storage.Search.SortEntry",
        &[table.hstring(), table.bool_type()],
    )
}

fn sort_entry_value(typ: &TypeHandle, name: &str, ascending: bool) -> WinRTValue {
    let mut data = typ.default_value();
    data.set_field_hstring(0, HSTRING::from(name)).unwrap();
    data.set_field(1, u8::from(ascending));
    WinRTValue::Struct(data)
}

#[test]
fn sdk_sort_entry_vector_and_map_full_lifecycle_and_hstring_equality() {
    let (vec_obj, map_obj, weak) = {
        let table = MetadataTable::new();
        let typ = sort_entry_type(&table);
        assert_eq!(typ.size_of(), size_of::<SortEntry>());
        assert_eq!(typ.align_of(), align_of::<SortEntry>());

        // Write non-zero junk into tail padding on an input struct to verify padding is ignored.
        let mut padded_a = typ.default_value();
        padded_a
            .set_field_hstring(0, HSTRING::from("System.DateModified"))
            .unwrap();
        padded_a.set_field(1, 1u8);
        unsafe {
            let pad_start = size_of::<*mut c_void>() + 1;
            for offset in pad_start..typ.size_of() {
                *padded_a.as_mut_ptr().add(offset) = 0xAA;
            }
        }
        let padded_b = sort_entry_value(&typ, "System.DateModified", true);
        let embedded_nul = sort_entry_value(&typ, "a\0b", false);
        let empty = sort_entry_value(&typ, "", true);

        let vec_obj = create_vector_from_values(
            &[
                WinRTValue::Struct(padded_a.clone()),
                embedded_nul.clone(),
                empty.clone(),
            ],
            &typ,
            table.vector_iids(&typ),
        )
        .unwrap();

        // Duplicate key in map constructor with different HSTRING allocation & different padding:
        // last value wins while preserving first key's position.
        let map_obj = create_map_from_values(
            &[
                (WinRTValue::Struct(padded_a), WinRTValue::I32(10)),
                (embedded_nul, WinRTValue::I32(20)),
                (padded_b, WinRTValue::I32(30)),
                (empty, WinRTValue::I32(40)),
            ],
            &typ,
            &table.i32_type(),
            table.map_iids(&typ, &table.i32_type()),
        )
        .unwrap();
        (vec_obj, map_obj, Arc::downgrade(&table))
    };
    // Collections outlive MetadataTable.
    assert!(weak.upgrade().is_none());

    // --- IVector<SortEntry> + IVectorView<SortEntry> + IIterator<SortEntry> ---
    let vector: IVector<SortEntry> = vec_obj.cast().unwrap();
    let live: IVectorView<SortEntry> = vec_obj.cast().unwrap();
    let snapshot = vector.GetView().unwrap();
    assert_eq!(vector.Size().unwrap(), 3);
    assert_eq!(
        vector.GetAt(0).unwrap(),
        SortEntry {
            PropertyName: HSTRING::from("System.DateModified"),
            AscendingOrder: true,
        }
    );
    assert_eq!(
        vector.GetAt(1).unwrap(),
        SortEntry {
            PropertyName: HSTRING::from("a\0b"),
            AscendingOrder: false,
        }
    );
    assert_eq!(
        vector.GetAt(2).unwrap(),
        SortEntry {
            PropertyName: HSTRING::new(),
            AscendingOrder: true,
        }
    );

    // Content equality with fresh heap HSTRING, fast-pass h!(), case sensitivity, and embedded NUL.
    let mut index = u32::MAX;
    assert!(
        vector
            .IndexOf(
                &SortEntry {
                    PropertyName: h!("System.DateModified").clone(),
                    AscendingOrder: true,
                },
                &mut index
            )
            .unwrap()
    );
    assert_eq!(index, 0);
    assert!(
        !vector
            .IndexOf(
                &SortEntry {
                    PropertyName: HSTRING::from("system.datemodified"),
                    AscendingOrder: true,
                },
                &mut index
            )
            .unwrap()
    );
    assert!(
        !vector
            .IndexOf(
                &SortEntry {
                    PropertyName: HSTRING::from("a\0c"),
                    AscendingOrder: false,
                },
                &mut index
            )
            .unwrap()
    );
    assert!(
        live.IndexOf(
            &SortEntry {
                PropertyName: HSTRING::from("a\0b"),
                AscendingOrder: false,
            },
            &mut index
        )
        .unwrap()
    );
    assert_eq!(index, 1);

    let extra = SortEntry {
        PropertyName: HSTRING::from("System.FileName"),
        AscendingOrder: false,
    };
    let replaced = SortEntry {
        PropertyName: HSTRING::from("System.Size"),
        AscendingOrder: true,
    };
    vector.Append(&extra).unwrap();
    vector.SetAt(0, &replaced).unwrap();
    vector.InsertAt(1, &extra).unwrap();
    assert_eq!(vector.Size().unwrap(), 5);
    assert_eq!(live.GetAt(0).unwrap(), replaced);
    assert_eq!(live.GetAt(1).unwrap(), extra);
    // Snapshot stayed isolated.
    assert_eq!(snapshot.Size().unwrap(), 3);
    assert_eq!(
        snapshot.GetAt(0).unwrap().PropertyName,
        HSTRING::from("System.DateModified")
    );
    assert!(
        snapshot
            .IndexOf(
                &SortEntry {
                    PropertyName: HSTRING::from("System.DateModified"),
                    AscendingOrder: true,
                },
                &mut index
            )
            .unwrap()
    );
    assert_eq!(index, 0);

    // GetMany + ReplaceAll + Iterator survival after Clear & vector drop.
    let batch = [extra.clone(), replaced.clone()];
    vector.ReplaceAll(&batch).unwrap();
    let mut out = [
        SortEntry::default(),
        SortEntry::default(),
        SortEntry::default(),
    ];
    assert_eq!(vector.GetMany(0, &mut out).unwrap(), 2);
    assert_eq!(&out[..2], &batch);
    let iterator = vector.First().unwrap();
    vector.RemoveAt(0).unwrap();
    vector.RemoveAtEnd().unwrap();
    assert_eq!(vector.Size().unwrap(), 0);
    vector.Clear().unwrap();
    drop(live);
    drop(vector);
    drop(vec_obj);

    let mut iter_out = [SortEntry::default(), SortEntry::default()];
    assert_eq!(iterator.GetMany(&mut iter_out).unwrap(), 2);
    assert_eq!(iter_out, batch);
    assert!(!iterator.HasCurrent().unwrap());

    // --- IMap<SortEntry, i32> + IMapView + IKeyValuePair ---
    let map: IMap<SortEntry, i32> = map_obj.cast().unwrap();
    assert_eq!(map.Size().unwrap(), 3);
    let key0 = SortEntry {
        PropertyName: HSTRING::from("System.DateModified"),
        AscendingOrder: true,
    };
    let key1 = SortEntry {
        PropertyName: HSTRING::from("a\0b"),
        AscendingOrder: false,
    };
    assert_eq!(map.Lookup(&key0).unwrap(), 30);
    assert_eq!(map.Lookup(&key1).unwrap(), 20);
    assert!(map.HasKey(&key0).unwrap());
    assert!(!map.HasKey(&extra).unwrap());

    let map_view = map.GetView().unwrap();
    assert!(!map.Insert(&extra, 99).unwrap());
    assert!(map.Insert(&key0, 35).unwrap());
    assert_eq!(map.Lookup(&key0).unwrap(), 35);
    assert_eq!(map.Lookup(&extra).unwrap(), 99);
    // Snapshot isolated
    assert_eq!(map_view.Size().unwrap(), 3);
    assert_eq!(map_view.Lookup(&key0).unwrap(), 30);
    assert!(!map_view.HasKey(&extra).unwrap());

    // Iteration via IKeyValuePair
    let pair_iter = map.First().unwrap();
    let first_pair = pair_iter.Current().unwrap();
    assert_eq!(first_pair.Key().unwrap(), key0);
    assert_eq!(first_pair.Value().unwrap(), 35);

    map.Remove(&key0).unwrap();
    assert!(!map.HasKey(&key0).unwrap());
    assert_eq!(map.Remove(&key0).unwrap_err().code(), E_BOUNDS);
    map.Clear().unwrap();
    assert_eq!(map.Size().unwrap(), 0);
    drop(map);
    drop(map_obj);
    assert_eq!(map_view.Lookup(&key0).unwrap(), 30);
    assert_eq!(first_pair.Key().unwrap(), key0);
}

// ======================================================================
// Real Windows SDK COM-field struct: Windows.Web.Http.HttpProgress
// ======================================================================

fn http_progress_type(table: &Arc<MetadataTable>) -> TypeHandle {
    let stage = table.enum_type("Windows.Web.Http.HttpProgressStage", vec![]);
    let iref_u64 = table.parameterized(
        &table.generic(crate::metadata_table::IREFERENCE, 1),
        &[table.u64_type()],
    );
    table.struct_type(
        "Windows.Web.Http.HttpProgress",
        &[
            stage,
            table.u64_type(),
            iref_u64.clone(),
            table.u64_type(),
            iref_u64,
            table.u32_type(),
        ],
    )
}

fn http_progress_value(
    typ: &TypeHandle,
    stage: i32,
    bytes_sent: u64,
    total_sent: Option<&IReference<u64>>,
    bytes_recv: u64,
    total_recv: Option<&IReference<u64>>,
    retries: u32,
) -> WinRTValue {
    let mut data = typ.default_value();
    data.set_field(0, stage);
    data.set_field(1, bytes_sent);
    let sent_unk = total_sent.map(|r| r.cast::<IUnknown>().unwrap());
    data.set_field_object(2, sent_unk.as_ref()).unwrap();
    data.set_field(3, bytes_recv);
    let recv_unk = total_recv.map(|r| r.cast::<IUnknown>().unwrap());
    data.set_field_object(4, recv_unk.as_ref()).unwrap();
    data.set_field(5, retries);
    WinRTValue::Struct(data)
}

#[test]
fn sdk_http_progress_vector_and_map_with_nullable_and_nonnull_com_fields() {
    crate::test_apartment::initialize_mta();
    let table = MetadataTable::new();
    let typ = http_progress_type(&table);
    assert_eq!(typ.size_of(), size_of::<HttpProgress>());
    assert_eq!(typ.align_of(), align_of::<HttpProgress>());

    let ref_a: IReference<u64> = PropertyValue::CreateUInt64(1024).unwrap().cast().unwrap();
    let ref_b: IReference<u64> = PropertyValue::CreateUInt64(1024).unwrap().cast().unwrap();
    let ref_c: IReference<u64> = PropertyValue::CreateUInt64(4096).unwrap().cast().unwrap();

    let p_with_refs = HttpProgress {
        Stage: HttpProgressStage::SendingContent,
        BytesSent: 512,
        TotalBytesToSend: Some(ref_a.clone()),
        BytesReceived: 0,
        TotalBytesToReceive: None,
        Retries: 1,
    };
    let p_other_ref_same_num = HttpProgress {
        Stage: HttpProgressStage::SendingContent,
        BytesSent: 512,
        TotalBytesToSend: Some(ref_b.clone()),
        BytesReceived: 0,
        TotalBytesToReceive: None,
        Retries: 1,
    };
    let p_other_ref_diff_num = HttpProgress {
        Stage: HttpProgressStage::SendingContent,
        BytesSent: 512,
        TotalBytesToSend: Some(ref_c.clone()),
        BytesReceived: 0,
        TotalBytesToReceive: None,
        Retries: 1,
    };
    let p_null_refs = HttpProgress {
        Stage: HttpProgressStage::ReceivingContent,
        BytesSent: 1024,
        TotalBytesToSend: None,
        BytesReceived: 256,
        TotalBytesToReceive: Some(ref_c.clone()),
        Retries: 2,
    };

    let init0 = http_progress_value(&typ, p_with_refs.Stage.0, 512, Some(&ref_a), 0, None, 1);
    let init1 = http_progress_value(&typ, p_null_refs.Stage.0, 1024, None, 256, Some(&ref_c), 2);

    let vec_obj = create_vector_from_values(
        &[init0.clone(), init1.clone()],
        &typ,
        table.vector_iids(&typ),
    )
    .unwrap();
    let vector: IVector<HttpProgress> = vec_obj.cast().unwrap();
    let snapshot = vector.GetView().unwrap();

    assert_eq!(vector.Size().unwrap(), 2);
    let read0 = vector.GetAt(0).unwrap();
    assert_eq!(read0.BytesSent, 512);
    assert_eq!(
        read0.TotalBytesToSend.as_ref().unwrap().Value().unwrap(),
        1024
    );
    assert!(read0.TotalBytesToReceive.is_none());

    // IReference<u64> fields compare by boxed u64 value equality:
    // distinct ref_b(1024) matches ref_a(1024), while ref_c(4096) does NOT match.
    let mut index = u32::MAX;
    assert!(vector.IndexOf(&p_with_refs, &mut index).unwrap());
    assert_eq!(index, 0);
    assert!(vector.IndexOf(&p_other_ref_same_num, &mut index).unwrap());
    assert_eq!(index, 0);
    assert!(!vector.IndexOf(&p_other_ref_diff_num, &mut index).unwrap());
    assert!(vector.IndexOf(&p_null_refs, &mut index).unwrap());
    assert_eq!(index, 1);

    // Append, SetAt, ReplaceAll, GetMany
    vector.Append(&p_other_ref_diff_num).unwrap();
    assert!(vector.IndexOf(&p_other_ref_diff_num, &mut index).unwrap());
    assert_eq!(index, 2);
    let mut many = [
        HttpProgress::default(),
        HttpProgress::default(),
        HttpProgress::default(),
    ];
    assert_eq!(vector.GetMany(0, &mut many).unwrap(), 3);
    assert_eq!(
        many[0].TotalBytesToSend.as_ref().unwrap().Value().unwrap(),
        1024
    );
    assert_eq!(
        many[1]
            .TotalBytesToReceive
            .as_ref()
            .unwrap()
            .Value()
            .unwrap(),
        4096
    );
    assert_eq!(
        many[2].TotalBytesToSend.as_ref().unwrap().Value().unwrap(),
        4096
    );

    vector.ReplaceAll(&[p_null_refs.clone()]).unwrap();
    assert_eq!(vector.Size().unwrap(), 1);
    assert_eq!(snapshot.Size().unwrap(), 2);
    assert_eq!(
        snapshot
            .GetAt(0)
            .unwrap()
            .TotalBytesToSend
            .as_ref()
            .unwrap()
            .Value()
            .unwrap(),
        1024
    );

    // IMap<HttpProgress, i32> AND IMap<i32, HttpProgress>
    let map_k: IMap<HttpProgress, i32> = create_map_from_values(
        &[
            (init0.clone(), WinRTValue::I32(1)),
            (init1.clone(), WinRTValue::I32(2)),
        ],
        &typ,
        &table.i32_type(),
        table.map_iids(&typ, &table.i32_type()),
    )
    .unwrap()
    .cast()
    .unwrap();
    assert_eq!(map_k.Lookup(&p_with_refs).unwrap(), 1);
    assert!(map_k.HasKey(&p_other_ref_same_num).unwrap());
    assert_eq!(map_k.Lookup(&p_other_ref_same_num).unwrap(), 1);
    assert!(map_k.Insert(&p_other_ref_same_num, 3).unwrap());
    assert_eq!(map_k.Size().unwrap(), 2);
    assert_eq!(map_k.Lookup(&p_with_refs).unwrap(), 3);
    assert!(!map_k.HasKey(&p_other_ref_diff_num).unwrap());
    assert!(!map_k.Insert(&p_other_ref_diff_num, 4).unwrap());
    assert_eq!(map_k.Size().unwrap(), 3);
    assert_eq!(map_k.Lookup(&p_other_ref_diff_num).unwrap(), 4);
    map_k.Remove(&p_with_refs).unwrap();
    assert!(!map_k.HasKey(&p_with_refs).unwrap());
    assert!(!map_k.HasKey(&p_other_ref_same_num).unwrap());
    assert!(map_k.HasKey(&p_other_ref_diff_num).unwrap());

    let map_v: IMap<i32, HttpProgress> = create_map_from_values(
        &[(WinRTValue::I32(7), init0)],
        &table.i32_type(),
        &typ,
        table.map_iids(&table.i32_type(), &typ),
    )
    .unwrap()
    .cast()
    .unwrap();
    assert_eq!(
        map_v
            .Lookup(7)
            .unwrap()
            .TotalBytesToSend
            .as_ref()
            .unwrap()
            .Value()
            .unwrap(),
        1024
    );
    assert!(!map_v.Insert(8, &p_null_refs).unwrap());
    assert_eq!(
        map_v
            .GetView()
            .unwrap()
            .Lookup(8)
            .unwrap()
            .TotalBytesToReceive
            .as_ref()
            .unwrap()
            .Value()
            .unwrap(),
        4096
    );
}

// ======================================================================
// Custom nested non-POD struct with refcount probes & partial rollback
// ======================================================================

#[repr(C)]
#[derive(Clone, Default)]
struct NestedOwnedInner {
    tag: u8,
    text: HSTRING,
    obj: Option<IStringable>,
}

#[repr(C)]
#[derive(Clone, Default)]
struct NestedOwnedOuter {
    score: f32,
    inner: NestedOwnedInner,
    extra_text: HSTRING,
    extra_obj: Option<IStringable>,
}

fn nested_owned_type(table: &Arc<MetadataTable>) -> TypeHandle {
    let stringable = table.interface(IStringable::IID);
    let inner = table.struct_type(
        "DynWinRT.Test.NestedOwnedInner",
        &[table.u8_type(), table.hstring(), stringable.clone()],
    );
    let outer = table.struct_type(
        "DynWinRT.Test.NestedOwnedOuter",
        &[table.f32_type(), inner, table.hstring(), stringable],
    );
    assert_eq!(outer.size_of(), size_of::<NestedOwnedOuter>());
    assert_eq!(outer.align_of(), align_of::<NestedOwnedOuter>());
    outer
}

fn make_nested_value(
    typ: &TypeHandle,
    score: f32,
    tag: u8,
    text: &str,
    obj: Option<&IStringable>,
    extra_text: &str,
    extra_obj: Option<&IStringable>,
) -> WinRTValue {
    let inner_type = typ.field_type(1);
    let mut inner = inner_type.default_value();
    inner.set_field(0, tag);
    inner.set_field_hstring(1, HSTRING::from(text)).unwrap();
    let obj_unk = obj.map(|o| o.cast::<IUnknown>().unwrap());
    inner.set_field_object(2, obj_unk.as_ref()).unwrap();

    let mut outer = typ.default_value();
    outer.set_field(0, score);
    outer.set_field_struct(1, &inner);
    outer
        .set_field_hstring(2, HSTRING::from(extra_text))
        .unwrap();
    let extra_unk = extra_obj.map(|o| o.cast::<IUnknown>().unwrap());
    outer.set_field_object(3, extra_unk.as_ref()).unwrap();
    WinRTValue::Struct(outer)
}

fn borrowed_abi(val: &NestedOwnedOuter) -> std::mem::ManuallyDrop<NestedOwnedOuter> {
    // WinRT ABI passes struct in-parameters as borrowed bitwise copies; the caller retains
    // ownership of `val` and drops it after the COM call returns (matching `windows_core::Param`).
    unsafe { std::ptr::read(std::ptr::from_ref(val).cast()) }
}

#[test]
fn nested_non_pod_struct_exact_refcounts_across_all_vector_and_map_operations() {
    use std::mem::ManuallyDrop;

    let table = MetadataTable::new();
    let typ = nested_owned_type(&table);
    let v_iids = table.vector_iids(&typ);
    let m_iids = table.map_iids(&typ, &typ);

    let d1 = Arc::new(AtomicUsize::new(0));
    let d2 = Arc::new(AtomicUsize::new(0));
    let d3 = Arc::new(AtomicUsize::new(0));
    let d4 = Arc::new(AtomicUsize::new(0));
    let p1 = new_probe("one", &d1);
    let p2 = new_probe("two", &d2);
    let p3 = new_probe("three", &d3);
    let p4 = new_probe("four", &d4);

    let v0 = make_nested_value(&typ, 0.0, 1, "alpha", Some(&p1), "beta", Some(&p2));
    let v1 = make_nested_value(&typ, -0.0, 1, "alpha", Some(&p1), "beta", Some(&p2));
    let v2 = make_nested_value(&typ, 2.5, 2, "gamma", Some(&p3), "delta", None);

    // Vector lifecycle via raw ABI calls matching the exact #[repr(C)] struct signature.
    let vec_obj =
        create_vector_from_values(&[v0.clone(), v2.clone()], &typ, v_iids.clone()).unwrap();
    let mut vec_ptr = std::ptr::null_mut();
    unsafe { vec_obj.query(&v_iids.vector, &mut vec_ptr) }
        .ok()
        .unwrap();
    let vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };

    type GetAtFn = unsafe extern "system" fn(*mut c_void, u32, *mut NestedOwnedOuter) -> HRESULT;
    type IndexOfFn = unsafe extern "system" fn(
        *mut c_void,
        ManuallyDrop<NestedOwnedOuter>,
        *mut u32,
        *mut bool,
    ) -> HRESULT;
    type SetAtFn =
        unsafe extern "system" fn(*mut c_void, u32, ManuallyDrop<NestedOwnedOuter>) -> HRESULT;
    type InsertAtFn =
        unsafe extern "system" fn(*mut c_void, u32, ManuallyDrop<NestedOwnedOuter>) -> HRESULT;
    type AppendFn =
        unsafe extern "system" fn(*mut c_void, ManuallyDrop<NestedOwnedOuter>) -> HRESULT;
    type GetManyFn = unsafe extern "system" fn(
        *mut c_void,
        u32,
        u32,
        *mut NestedOwnedOuter,
        *mut u32,
    ) -> HRESULT;
    type ReplaceAllFn =
        unsafe extern "system" fn(*mut c_void, u32, *const NestedOwnedOuter) -> HRESULT;

    let get_at: GetAtFn = unsafe { std::mem::transmute(vtbl.get_at) };
    let index_of: IndexOfFn = unsafe { std::mem::transmute(vtbl.index_of) };
    let set_at: SetAtFn = unsafe { std::mem::transmute(vtbl.set_at) };
    let insert_at: InsertAtFn = unsafe { std::mem::transmute(vtbl.insert_at) };
    let append: AppendFn = unsafe { std::mem::transmute(vtbl.append) };
    let get_many: GetManyFn = unsafe { std::mem::transmute(vtbl.get_many) };
    let replace_all: ReplaceAllFn = unsafe { std::mem::transmute(vtbl.replace_all) };

    // GetAt returns independently owned HSTRING and COM refs.
    let mut out = NestedOwnedOuter::default();
    assert_eq!(unsafe { get_at(vec_ptr, 0, &mut out) }, S_OK);
    assert_eq!(out.inner.text, "alpha");
    assert_eq!(out.extra_text, "beta");
    assert_eq!(out.inner.obj.as_ref().unwrap().ToString().unwrap(), "one");
    assert_eq!(out.extra_obj.as_ref().unwrap().ToString().unwrap(), "two");

    // IndexOf matches +0.0 vs -0.0, fresh HSTRING allocation, same COM pointers!
    let query_match = NestedOwnedOuter {
        score: -0.0,
        inner: NestedOwnedInner {
            tag: 1,
            text: HSTRING::from("alpha"),
            obj: Some(p1.clone()),
        },
        extra_text: HSTRING::from("beta"),
        extra_obj: Some(p2.clone()),
    };
    let mut idx = u32::MAX;
    let mut found = false;
    assert_eq!(
        unsafe { index_of(vec_ptr, borrowed_abi(&query_match), &mut idx, &mut found) },
        S_OK
    );
    assert!(found);
    assert_eq!(idx, 0);
    drop(query_match);

    // Append, InsertAt, SetAt, RemoveAt, RemoveAtEnd, GetMany, ReplaceAll
    let item_p4 = NestedOwnedOuter {
        score: 9.0,
        inner: NestedOwnedInner {
            tag: 4,
            text: HSTRING::from("eps"),
            obj: Some(p4.clone()),
        },
        extra_text: HSTRING::from("zeta"),
        extra_obj: None,
    };
    assert_eq!(unsafe { append(vec_ptr, borrowed_abi(&item_p4)) }, S_OK);
    assert_eq!(
        unsafe { insert_at(vec_ptr, 0, borrowed_abi(&item_p4)) },
        S_OK
    );
    assert_eq!(unsafe { set_at(vec_ptr, 1, borrowed_abi(&item_p4)) }, S_OK);
    assert_eq!(unsafe { (vtbl.remove_at)(vec_ptr, 0) }, S_OK);
    assert_eq!(unsafe { (vtbl.remove_at_end)(vec_ptr) }, S_OK);

    // Snapshot via GetView & iterator via First
    let mut view_ptr = std::ptr::null_mut();
    assert_eq!(unsafe { (vtbl.get_view)(vec_ptr, &mut view_ptr) }, S_OK);
    let view = unsafe { IUnknown::from_raw(view_ptr) };

    let mut many_out = [NestedOwnedOuter::default(), NestedOwnedOuter::default()];
    let mut actual = 0u32;
    assert_eq!(
        unsafe { get_many(vec_ptr, 0, 2, many_out.as_mut_ptr(), &mut actual) },
        S_OK
    );
    assert_eq!(actual, 2);
    assert_eq!(
        many_out[0].inner.obj.as_ref().unwrap().ToString().unwrap(),
        "four"
    );
    assert_eq!(
        many_out[1].inner.obj.as_ref().unwrap().ToString().unwrap(),
        "three"
    );

    // ReplaceAll replaces everything cleanly; p1 & p2 are now only held by `out`, `v0`, `v1`, `p1`, `p2`.
    let repl = [item_p4.clone()];
    assert_eq!(unsafe { replace_all(vec_ptr, 1, repl.as_ptr()) }, S_OK);
    assert_eq!(unsafe { (vtbl.clear)(vec_ptr) }, S_OK);

    // Test IMap<NestedOwnedOuter, NestedOwnedOuter> duplicate key coalescing & lifecycle.
    let map_obj = create_map_from_values(
        &[(v0.clone(), v2.clone()), (v1.clone(), v0.clone())],
        &typ,
        &typ,
        m_iids.clone(),
    )
    .unwrap();
    let mut map_ptr = std::ptr::null_mut();
    unsafe { map_obj.query(&m_iids.map, &mut map_ptr) }
        .ok()
        .unwrap();
    let map_vtbl = unsafe { &**(map_ptr as *const *const crate::map::MapVtbl) };
    let mut map_size = 0u32;
    assert_eq!(unsafe { (map_vtbl.get_size)(map_ptr, &mut map_size) }, S_OK);
    // v0 (+0.0) and v1 (-0.0) coalesced into 1 entry; v2's value was displaced and dropped!
    assert_eq!(map_size, 1);

    type MapLookupFn = unsafe extern "system" fn(
        *mut c_void,
        ManuallyDrop<NestedOwnedOuter>,
        *mut NestedOwnedOuter,
    ) -> HRESULT;
    let map_lookup: MapLookupFn = unsafe { std::mem::transmute(map_vtbl.lookup) };
    let mut looked = NestedOwnedOuter::default();
    assert_eq!(
        unsafe { map_lookup(map_ptr, borrowed_abi(&out), &mut looked) },
        S_OK
    );
    assert_eq!(
        looked.inner.obj.as_ref().unwrap().ToString().unwrap(),
        "one"
    );
    assert_eq!(
        looked.extra_obj.as_ref().unwrap().ToString().unwrap(),
        "two"
    );

    // Drop every external holder EXCEPT the collections / snapshots / outputs, then drop one by one
    // and assert EXACT drop counts = 1 for every single probe!
    drop(p1);
    drop(p2);
    drop(p3);
    drop(p4);
    drop(v0);
    drop(v1);
    drop(v2);
    drop(item_p4);
    drop(repl);

    // `out` and `looked` and `map_obj` still keep p1/p2 alive; `view` and `many_out` keep p3/p4 alive.
    assert_eq!(d1.load(Ordering::SeqCst), 0);
    assert_eq!(d2.load(Ordering::SeqCst), 0);
    assert_eq!(d3.load(Ordering::SeqCst), 0);
    assert_eq!(d4.load(Ordering::SeqCst), 0);

    drop(out);
    drop(looked);
    let _ = unsafe { IUnknown::from_raw(map_ptr) };
    drop(map_obj);
    assert_eq!(d1.load(Ordering::SeqCst), 1);
    assert_eq!(d2.load(Ordering::SeqCst), 1);
    assert_eq!(d3.load(Ordering::SeqCst), 0);
    assert_eq!(d4.load(Ordering::SeqCst), 0);

    drop(many_out);
    assert_eq!(d3.load(Ordering::SeqCst), 0);
    assert_eq!(d4.load(Ordering::SeqCst), 0);

    drop(view);
    let _ = unsafe { IUnknown::from_raw(vec_ptr) };
    drop(vec_obj);
    assert_eq!(d3.load(Ordering::SeqCst), 1);
    assert_eq!(d4.load(Ordering::SeqCst), 1);
}

#[test]
fn non_pod_struct_input_validates_and_adjusts_com_fields_and_rolls_back_on_error() {
    crate::test_apartment::initialize_mta();
    let table = MetadataTable::new();
    let stringable = table.interface(IStringable::IID);
    let typ = table.struct_type(
        "DynWinRT.Test.AdjustedComStruct",
        &[table.hstring(), stringable.clone(), stringable],
    );

    // Case 1: field 1 holds a raw IClosable pointer to OwnedProbe (which implements IStringable).
    // create_vector_from_values must QI-adjust it to IStringable!
    let d_good = Arc::new(AtomicUsize::new(0));
    let closable: IClosable = OwnedProbe {
        label: "qi-adjusted".into(),
        drops: d_good.clone(),
    }
    .into();
    let mut raw_struct = typ.default_value();
    raw_struct
        .set_field_hstring(0, HSTRING::from("hello"))
        .unwrap();
    unsafe {
        // Deliberately store an IClosable vtable pointer in the IStringable slot.
        raw_struct
            .as_mut_ptr()
            .add(typ.field_offset(1))
            .cast::<*mut c_void>()
            .write_unaligned(closable.into_raw());
    }
    let vec_obj = create_vector_from_values(
        &[WinRTValue::Struct(raw_struct)],
        &typ,
        table.vector_iids(&typ),
    )
    .unwrap();
    let mut vec_ptr = std::ptr::null_mut();
    unsafe { vec_obj.query(&table.vector_iids(&typ).vector, &mut vec_ptr) }
        .ok()
        .unwrap();
    let vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };

    #[repr(C)]
    #[derive(Default)]
    struct TwoRefStruct {
        text: HSTRING,
        first: Option<IStringable>,
        second: Option<IStringable>,
    }
    type GetAtFn = unsafe extern "system" fn(*mut c_void, u32, *mut TwoRefStruct) -> HRESULT;
    let get_at: GetAtFn = unsafe { std::mem::transmute(vtbl.get_at) };
    let mut out = TwoRefStruct::default();
    assert_eq!(unsafe { get_at(vec_ptr, 0, &mut out) }, S_OK);
    assert_eq!(out.text, "hello");
    // Calling IStringable::ToString proves the pointer was QI-adjusted to IStringable!
    assert_eq!(
        out.first.as_ref().unwrap().ToString().unwrap(),
        "qi-adjusted"
    );
    assert!(out.second.is_none());
    let _ = unsafe { IUnknown::from_raw(vec_ptr) };
    drop(vec_obj);
    assert_eq!(d_good.load(Ordering::SeqCst), 0);
    drop(out);
    assert_eq!(d_good.load(Ordering::SeqCst), 1);

    // Case 2: field 1 is valid IStringable, field 2 is an incompatible object (PropertyValue).
    // Must fail with E_NOINTERFACE and roll back field 0, field 1, AND any earlier valid element!
    let d_earlier = Arc::new(AtomicUsize::new(0));
    let d_partial = Arc::new(AtomicUsize::new(0));
    let earlier_probe = new_probe("earlier", &d_earlier);
    let partial_probe = new_probe("partial", &d_partial);

    let mut good_elem = typ.default_value();
    good_elem
        .set_field_hstring(0, HSTRING::from("good"))
        .unwrap();
    good_elem
        .set_field_object(1, Some(&earlier_probe.cast::<IUnknown>().unwrap()))
        .unwrap();

    let mut bad_elem = typ.default_value();
    bad_elem.set_field_hstring(0, HSTRING::from("bad")).unwrap();
    bad_elem
        .set_field_object(1, Some(&partial_probe.cast::<IUnknown>().unwrap()))
        .unwrap();
    let incompatible: IUnknown = PropertyValue::CreateInt32(42).unwrap().cast().unwrap();
    unsafe {
        bad_elem
            .as_mut_ptr()
            .add(typ.field_offset(2))
            .cast::<*mut c_void>()
            .write_unaligned(incompatible.into_raw());
    }

    let err = create_vector_from_values(
        &[WinRTValue::Struct(good_elem), WinRTValue::Struct(bad_elem)],
        &typ,
        table.vector_iids(&typ),
    );
    assert!(err.is_err());
    drop(earlier_probe);
    drop(partial_probe);
    assert_eq!(d_earlier.load(Ordering::SeqCst), 1);
    assert_eq!(d_partial.load(Ordering::SeqCst), 1);
}

#[test]
fn non_pod_struct_partial_hstring_failure_rolls_back_cleanly_across_all_operations() {
    use std::mem::ManuallyDrop;

    let table = MetadataTable::new();
    let typ = nested_owned_type(&table);
    let v_iids = table.vector_iids(&typ);
    let m_iids = table.map_iids(&typ, &typ);

    let d_init = Arc::new(AtomicUsize::new(0));
    let d_new = Arc::new(AtomicUsize::new(0));
    let p_init = new_probe("init", &d_init);
    let p_new = new_probe("new", &d_new);

    let init_val = make_nested_value(
        &typ,
        1.0,
        1,
        "first-a",
        Some(&p_init),
        "first-b",
        Some(&p_init),
    );
    let new_struct = NestedOwnedOuter {
        score: 2.0,
        inner: NestedOwnedInner {
            tag: 2,
            text: HSTRING::from("second-a"),
            obj: Some(p_new.clone()),
        },
        extra_text: HSTRING::from("second-b"),
        extra_obj: Some(p_new.clone()),
    };

    // 1. Failing inside create_vector_from_values on element #1's 2nd HSTRING rolls back element #0 + #1.
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(3);
        let second_val = make_nested_value(
            &typ,
            2.0,
            2,
            "second-a",
            Some(&p_new),
            "second-b",
            Some(&p_new),
        );
        let res = create_vector_from_values(&[init_val.clone(), second_val], &typ, v_iids.clone());
        assert!(res.is_err());
    }

    // Create a valid 2-element vector for mutator / reader / view rollback tests.
    let vec_obj =
        create_vector_from_values(&[init_val.clone(), init_val.clone()], &typ, v_iids.clone())
            .unwrap();
    let mut vec_ptr = std::ptr::null_mut();
    unsafe { vec_obj.query(&v_iids.vector, &mut vec_ptr) }
        .ok()
        .unwrap();
    let vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };

    type GetAtFn = unsafe extern "system" fn(*mut c_void, u32, *mut NestedOwnedOuter) -> HRESULT;
    type SetAtFn =
        unsafe extern "system" fn(*mut c_void, u32, ManuallyDrop<NestedOwnedOuter>) -> HRESULT;
    type InsertAtFn =
        unsafe extern "system" fn(*mut c_void, u32, ManuallyDrop<NestedOwnedOuter>) -> HRESULT;
    type AppendFn =
        unsafe extern "system" fn(*mut c_void, ManuallyDrop<NestedOwnedOuter>) -> HRESULT;
    type GetManyFn = unsafe extern "system" fn(
        *mut c_void,
        u32,
        u32,
        *mut NestedOwnedOuter,
        *mut u32,
    ) -> HRESULT;
    type ReplaceAllFn =
        unsafe extern "system" fn(*mut c_void, u32, *const NestedOwnedOuter) -> HRESULT;

    let get_at: GetAtFn = unsafe { std::mem::transmute(vtbl.get_at) };
    let set_at: SetAtFn = unsafe { std::mem::transmute(vtbl.set_at) };
    let insert_at: InsertAtFn = unsafe { std::mem::transmute(vtbl.insert_at) };
    let append: AppendFn = unsafe { std::mem::transmute(vtbl.append) };
    let get_many: GetManyFn = unsafe { std::mem::transmute(vtbl.get_many) };
    let replace_all: ReplaceAllFn = unsafe { std::mem::transmute(vtbl.replace_all) };

    // 2. GetAt fails on 2nd HSTRING: out-slot is zeroed and earlier COM ref is released.
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        let mut out = NestedOwnedOuter::default();
        assert_eq!(unsafe { get_at(vec_ptr, 0, &mut out) }, E_OUTOFMEMORY);
        assert!(out.inner.text.is_empty());
        assert!(out.inner.obj.is_none());
        assert!(out.extra_text.is_empty());
        assert!(out.extra_obj.is_none());
    }

    // 3. GetMany fails on element #1's 2nd HSTRING: element #0 already written to out-buffer is rolled back & zeroed!
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(3);
        let mut out = [NestedOwnedOuter::default(), NestedOwnedOuter::default()];
        let mut actual = 99u32;
        assert_eq!(
            unsafe { get_many(vec_ptr, 0, 2, out.as_mut_ptr(), &mut actual) },
            E_OUTOFMEMORY
        );
        assert_eq!(actual, 0);
        for slot in &out {
            assert!(slot.inner.text.is_empty());
            assert!(slot.inner.obj.is_none());
        }
    }

    // 4. Append, InsertAt, SetAt, ReplaceAll, GetView, First fail cleanly without mutating vector!
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        assert_eq!(
            unsafe { append(vec_ptr, borrowed_abi(&new_struct)) },
            E_OUTOFMEMORY
        );
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        assert_eq!(
            unsafe { insert_at(vec_ptr, 0, borrowed_abi(&new_struct)) },
            E_OUTOFMEMORY
        );
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        assert_eq!(
            unsafe { set_at(vec_ptr, 0, borrowed_abi(&new_struct)) },
            E_OUTOFMEMORY
        );
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(3);
        let batch = [new_struct.clone(), new_struct.clone()];
        assert_eq!(
            unsafe { replace_all(vec_ptr, 2, batch.as_ptr()) },
            E_OUTOFMEMORY
        );
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(3);
        let mut view_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (vtbl.get_view)(vec_ptr, &mut view_ptr) },
            E_OUTOFMEMORY
        );
        assert!(view_ptr.is_null());
    }
    {
        let mut iter_iface = std::ptr::null_mut();
        unsafe { vec_obj.query(&v_iids.iterable, &mut iter_iface) }
            .ok()
            .unwrap();
        let iter_vtbl = unsafe { &**(iter_iface as *const *const IterableVtbl) };
        let _fault = ScopedHStringDuplicateFault::fail_after(3);
        let mut iter_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (iter_vtbl.first)(iter_iface, &mut iter_ptr) },
            E_OUTOFMEMORY
        );
        assert!(iter_ptr.is_null());
        let _ = unsafe { IUnknown::from_raw(iter_iface) };
    }

    // Vector still intact with 2 original elements!
    let mut size = 0u32;
    assert_eq!(unsafe { (vtbl.get_size)(vec_ptr, &mut size) }, S_OK);
    assert_eq!(size, 2);

    // 5. IMap::Insert rollback (new key pushed, then value fails -> key popped & released!)
    let map_obj = create_map_from_values(
        &[(init_val.clone(), init_val.clone())],
        &typ,
        &typ,
        m_iids.clone(),
    )
    .unwrap();
    let mut map_ptr = std::ptr::null_mut();
    unsafe { map_obj.query(&m_iids.map, &mut map_ptr) }
        .ok()
        .unwrap();
    let map_vtbl = unsafe { &**(map_ptr as *const *const crate::map::MapVtbl) };
    type MapInsertFn = unsafe extern "system" fn(
        *mut c_void,
        ManuallyDrop<NestedOwnedOuter>,
        ManuallyDrop<NestedOwnedOuter>,
        *mut bool,
    ) -> HRESULT;
    let map_insert: MapInsertFn = unsafe { std::mem::transmute(map_vtbl.insert) };
    {
        // Key has 2 HSTRINGs (succeed), Value fails on its 2nd HSTRING (call #3).
        let _fault = ScopedHStringDuplicateFault::fail_after(3);
        let mut replaced = true;
        assert_eq!(
            unsafe {
                map_insert(
                    map_ptr,
                    borrowed_abi(&new_struct),
                    borrowed_abi(&new_struct),
                    &mut replaced,
                )
            },
            E_OUTOFMEMORY
        );
    }
    let mut map_size = 0u32;
    assert_eq!(unsafe { (map_vtbl.get_size)(map_ptr, &mut map_size) }, S_OK);
    assert_eq!(map_size, 1);

    // IMap::GetView & IMap::First failure rollback
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(3);
        let mut mv_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (map_vtbl.get_view)(map_ptr, &mut mv_ptr) },
            E_OUTOFMEMORY
        );
        assert!(mv_ptr.is_null());
    }

    // Release everything and verify ZERO COM leaks for both p_init and p_new!
    drop(new_struct);
    drop(p_new);
    assert_eq!(d_new.load(Ordering::SeqCst), 1);

    drop(init_val);
    drop(p_init);
    let _ = unsafe { IUnknown::from_raw(map_ptr) };
    drop(map_obj);
    let _ = unsafe { IUnknown::from_raw(vec_ptr) };
    drop(vec_obj);
    assert_eq!(d_init.load(Ordering::SeqCst), 1);
}

#[test]
fn poisoned_mutex_drop_releases_non_pod_struct_com_fields() {
    let table = MetadataTable::new();
    let typ = nested_owned_type(&table);
    let drops = Arc::new(AtomicUsize::new(0));
    let probe = new_probe("poisoned", &drops);
    let item = make_nested_value(&typ, 1.0, 1, "a", Some(&probe), "b", Some(&probe));
    let vec_obj = create_vector_from_values(&[item], &typ, table.vector_iids(&typ)).unwrap();
    drop(probe);

    let raw = vec_obj.as_raw() as *const SingleThreadedVector;
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = unsafe { (*raw).items.lock().unwrap() };
        panic!("intentional non-POD poison");
    }));
    assert!(unsafe { (*raw).items.is_poisoned() });
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(vec_obj);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn observable_non_pod_vector_retains_owner_across_final_release_in_callback() {
    crate::test_apartment::initialize_mta();
    let table = MetadataTable::new();
    let typ = sort_entry_type(&table);
    let iids = table.vector_iids(&typ);
    let s1 = SortEntry {
        PropertyName: HSTRING::from("System.ItemName"),
        AscendingOrder: true,
    };
    let s2 = SortEntry {
        PropertyName: HSTRING::from("System.Size"),
        AscendingOrder: false,
    };

    for op in 0..7 {
        let obj = create_vector_from_values(
            &[sort_entry_value(&typ, "System.ItemName", true)],
            &typ,
            iids.clone(),
        )
        .unwrap();
        let vector: IVector<SortEntry> = obj.cast().unwrap();
        let raw_vec = vector.as_raw();
        let mut obs_ptr = std::ptr::null_mut();
        unsafe {
            obj.query(&iids.observable_vector, &mut obs_ptr)
                .ok()
                .unwrap();
        }
        let obs = unsafe { IUnknown::from_raw(obs_ptr) };

        let holder: Arc<StdMutex<Option<(usize, usize)>>> = Arc::new(StdMutex::new(Some((
            obj.into_raw() as usize,
            vector.into_raw() as usize,
        ))));
        let callback_holder = holder.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let callback_calls = calls.clone();
        let handler = crate::delegate::create_delegate(
            iids.vector_changed_handler,
            vec![
                table.object(),
                table.interface(IID_IVECTOR_CHANGED_EVENT_ARGS),
            ],
            Box::new(move |_args| {
                callback_calls.fetch_add(1, Ordering::SeqCst);
                if let Some((a, b)) = callback_holder.lock().unwrap().take() {
                    unsafe {
                        drop(IUnknown::from_raw(a as *mut c_void));
                        drop(IUnknown::from_raw(b as *mut c_void));
                    }
                }
                S_OK
            }),
        );
        let obs_vtbl = unsafe { *(obs.as_raw() as *const *const ObservableVectorVtbl) };
        let mut token = 0i64;
        assert_eq!(
            unsafe { ((*obs_vtbl).add_vector_changed)(obs.as_raw(), handler.as_raw(), &mut token) },
            S_OK
        );
        drop(obs);

        let vec_ref: &IVector<SortEntry> = unsafe { std::mem::transmute(&raw_vec) };
        match op {
            0 => vec_ref.Append(&s2).unwrap(),
            1 => vec_ref.SetAt(0, &s2).unwrap(),
            2 => vec_ref.InsertAt(0, &s1).unwrap(),
            3 => vec_ref.RemoveAt(0).unwrap(),
            4 => vec_ref.RemoveAtEnd().unwrap(),
            5 => vec_ref.Clear().unwrap(),
            6 => vec_ref.ReplaceAll(&[s2.clone()]).unwrap(),
            _ => unreachable!(),
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(holder.lock().unwrap().is_none());
    }
}

#[test]
fn map_insert_rollback_drops_key_outside_entries_lock() {
    use std::mem::ManuallyDrop;

    let table = MetadataTable::new();
    let key_type = table.interface(IStringable::IID);
    let value_type = nested_owned_type(&table);
    let iids = table.map_iids(&key_type, &value_type);
    let map_obj = create_map_from_values(&[], &key_type, &value_type, iids.clone()).unwrap();
    let mut map_ptr = std::ptr::null_mut();
    unsafe { map_obj.query(&iids.map, &mut map_ptr) }
        .ok()
        .unwrap();
    let map_vtbl = unsafe { &**(map_ptr as *const *const crate::map::MapVtbl) };

    type MapInsertFn = unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        ManuallyDrop<NestedOwnedOuter>,
        *mut bool,
    ) -> HRESULT;
    let map_insert: MapInsertFn = unsafe { std::mem::transmute(map_vtbl.insert) };

    // Use a custom IStringable whose Release() on drop re-enters IMap::Size().
    // During Insert, the map AddRefs key (ref=2), fails to clone value's HSTRING,
    // rolls back key, and drops it outside the lock. To trigger Drop inside
    // rollback itself, we release the caller's ref immediately before Insert
    // completes? Even simpler: keep refcount=1 in a raw ManuallyDrop key? No,
    // Insert AddRefs to 2 and rollback Releases back to 1; instead use a custom
    // IUnknown vtable hook OR verify via a raw IStringable with refcount tracking.
    // Better: a custom COM object whose Release() re-enters IMap::Size() on EVERY
    // Release() (not just final drop)!
    #[repr(C)]
    struct ReleaseHookVtbl {
        base: crate::com_helpers::IInspectableVtbl,
        to_string: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    }
    #[repr(C)]
    struct ReleaseHook {
        vtable: *const ReleaseHookVtbl,
        refs: std::sync::atomic::AtomicU32,
        map_ptr: *mut c_void,
        reentered: Arc<AtomicUsize>,
    }
    unsafe extern "system" fn hook_qi(
        this: *mut c_void,
        iid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        let me = unsafe { &*(this as *const ReleaseHook) };
        let iid = unsafe { &*iid };
        if *iid == IUnknown::IID || *iid == IStringable::IID {
            me.refs.fetch_add(1, Ordering::Relaxed);
            unsafe { *ppv = this };
            S_OK
        } else {
            unsafe { *ppv = std::ptr::null_mut() };
            crate::com_helpers::E_NOINTERFACE
        }
    }
    unsafe extern "system" fn hook_add_ref(this: *mut c_void) -> u32 {
        let me = unsafe { &*(this as *const ReleaseHook) };
        me.refs.fetch_add(1, Ordering::Relaxed) + 1
    }
    unsafe extern "system" fn hook_release(this: *mut c_void) -> u32 {
        let me = unsafe { &*(this as *const ReleaseHook) };
        let prev = me.refs.fetch_sub(1, Ordering::SeqCst);
        // Re-enter IMap::Size() on every Release(); if the map held its mutex, this would deadlock!
        let map_vtbl = unsafe { &**(me.map_ptr as *const *const crate::map::MapVtbl) };
        let mut size = u32::MAX;
        assert_eq!(unsafe { (map_vtbl.get_size)(me.map_ptr, &mut size) }, S_OK);
        assert_eq!(size, 0);
        me.reentered.fetch_add(1, Ordering::SeqCst);
        if prev == 1 {
            drop(unsafe { Box::from_raw(this as *mut ReleaseHook) });
            0
        } else {
            prev - 1
        }
    }
    unsafe extern "system" fn stub_iids(_: *mut c_void, c: *mut u32, p: *mut *mut GUID) -> HRESULT {
        unsafe {
            *c = 0;
            *p = std::ptr::null_mut();
        }
        S_OK
    }
    unsafe extern "system" fn stub_name(_: *mut c_void, p: *mut *mut c_void) -> HRESULT {
        unsafe { *p = std::ptr::null_mut() };
        S_OK
    }
    unsafe extern "system" fn stub_trust(_: *mut c_void, l: *mut i32) -> HRESULT {
        unsafe { *l = 0 };
        S_OK
    }
    unsafe extern "system" fn stub_to_string(_: *mut c_void, p: *mut *mut c_void) -> HRESULT {
        unsafe { *p = std::ptr::null_mut() };
        S_OK
    }
    static HOOK_VTBL: ReleaseHookVtbl = ReleaseHookVtbl {
        base: crate::com_helpers::IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: hook_qi,
                AddRef: hook_add_ref,
                Release: hook_release,
            },
            get_iids: stub_iids,
            get_runtime_class_name: stub_name,
            get_trust_level: stub_trust,
        },
        to_string: stub_to_string,
    };

    let reentered = Arc::new(AtomicUsize::new(0));
    let hook = Box::into_raw(Box::new(ReleaseHook {
        vtable: &HOOK_VTBL,
        refs: std::sync::atomic::AtomicU32::new(1),
        map_ptr,
        reentered: reentered.clone(),
    }));
    let value = NestedOwnedOuter {
        score: 1.0,
        inner: NestedOwnedInner {
            tag: 1,
            text: HSTRING::from("ok"),
            obj: None,
        },
        extra_text: HSTRING::from("fail-here"),
        extra_obj: None,
    };
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        let mut replaced = true;
        assert_eq!(
            unsafe { map_insert(map_ptr, hook.cast(), borrowed_abi(&value), &mut replaced) },
            E_OUTOFMEMORY
        );
    }
    // Rollback invoked hook_release() outside `me.entries` mutex and observed Size() == 0!
    assert_eq!(reentered.load(Ordering::SeqCst), 1);

    // Final release of caller's ref on hook (also re-enters Size() == 0 cleanly).
    let _ = unsafe { IUnknown::from_raw(hook.cast()) };
    assert_eq!(reentered.load(Ordering::SeqCst), 2);
    let _ = unsafe { IUnknown::from_raw(map_ptr) };
    drop(map_obj);
}

#[test]
fn collection_com_agility_matches_element_and_observability_truthfulness() {
    crate::test_apartment::initialize_mta();
    let table = MetadataTable::new();

    unsafe fn assert_agile(obj: &IUnknown, expected: bool, label: &str) {
        let mut agile_ptr = std::ptr::null_mut();
        let hr_agile = unsafe { obj.query(&windows_core::imp::IAgileObject::IID, &mut agile_ptr) };
        let mut marshal_ptr = std::ptr::null_mut();
        let hr_marshal = unsafe { obj.query(&windows_core::imp::IMarshal::IID, &mut marshal_ptr) };
        if expected {
            assert_eq!(hr_agile, S_OK, "{label}: expected IAgileObject S_OK");
            assert!(
                !agile_ptr.is_null(),
                "{label}: expected non-null IAgileObject"
            );
            let _ = unsafe { IUnknown::from_raw(agile_ptr) };
            assert_eq!(hr_marshal, S_OK, "{label}: expected IMarshal S_OK");
            assert!(
                !marshal_ptr.is_null(),
                "{label}: expected non-null IMarshal"
            );
            let _ = unsafe { IUnknown::from_raw(marshal_ptr) };
        } else {
            assert_eq!(
                hr_agile,
                crate::com_helpers::E_NOINTERFACE,
                "{label}: expected IAgileObject E_NOINTERFACE"
            );
            assert!(agile_ptr.is_null(), "{label}: expected null IAgileObject");
            assert_eq!(
                hr_marshal,
                crate::com_helpers::E_NOINTERFACE,
                "{label}: expected IMarshal E_NOINTERFACE"
            );
            assert!(marshal_ptr.is_null(), "{label}: expected null IMarshal");
        }
    }

    let i32_t = table.i32_type();
    let hstr_t = table.hstring();
    let point_t = table.struct_type(
        "Windows.Foundation.Point",
        &[table.f32_type(), table.f32_type()],
    );
    let sort_t = sort_entry_type(&table);
    let stringable_t = table.interface(IStringable::IID);
    let nested_t = nested_owned_type(&table);

    let drops = Arc::new(AtomicUsize::new(0));
    let probe = new_probe("agile-probe", &drops);
    let probe_unk: IUnknown = probe.cast().unwrap();
    let nested_val = make_nested_value(&nested_t, 1.0, 1, "a", Some(&probe), "b", None);
    let mut point_val = point_t.default_value();
    point_val.set_field(0, 1.5f32);
    point_val.set_field(1, 2.5f32);
    let sort_val = sort_entry_value(&sort_t, "System.Title", true);

    // 1. Vectors: SingleThreadedVector (and live IVectorView) is ALWAYS non-agile.
    //    Snapshots (GetView) and Iterators (First) are agile iff !contains_com_references().
    let vector_cases: Vec<(&str, crate::TypeHandle, WinRTValue, bool)> = vec![
        ("i32", i32_t.clone(), WinRTValue::I32(42), true),
        (
            "Point",
            point_t.clone(),
            WinRTValue::Struct(point_val.clone()),
            true,
        ),
        ("SortEntry", sort_t.clone(), sort_val.clone(), true),
        (
            "IStringable",
            stringable_t.clone(),
            WinRTValue::object(probe_unk.clone()),
            false,
        ),
        (
            "NestedOwnedOuter",
            nested_t.clone(),
            nested_val.clone(),
            false,
        ),
    ];
    for (name, elem_t, item, snapshot_agile) in vector_cases {
        let iids = table.vector_iids(&elem_t);
        let vec_obj = create_vector_from_values(&[item], &elem_t, iids.clone()).unwrap();
        unsafe { assert_agile(&vec_obj, false, &format!("IVector<{name}>")) };

        // Live IVectorView QI shares identity with SingleThreadedVector -> non-agile.
        let mut live_view = std::ptr::null_mut();
        unsafe { vec_obj.query(&iids.vector_view, &mut live_view) }
            .ok()
            .unwrap();
        let live_view = unsafe { IUnknown::from_raw(live_view) };
        unsafe { assert_agile(&live_view, false, &format!("live IVectorView<{name}>")) };

        // Snapshot GetView -> agile iff !contains_com_references().
        let mut vec_ptr = std::ptr::null_mut();
        unsafe { vec_obj.query(&iids.vector, &mut vec_ptr) }
            .ok()
            .unwrap();
        let vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };
        let mut snap_view_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (vtbl.get_view)(vec_ptr, &mut snap_view_ptr) },
            S_OK
        );
        let snap_view = unsafe { IUnknown::from_raw(snap_view_ptr) };
        unsafe {
            assert_agile(
                &snap_view,
                snapshot_agile,
                &format!("snapshot IVectorView<{name}>"),
            );
        }

        // Iterator First() on vector -> agile iff !contains_com_references().
        let mut iter_iface = std::ptr::null_mut();
        unsafe { vec_obj.query(&iids.iterable, &mut iter_iface) }
            .ok()
            .unwrap();
        let iter_vtbl = unsafe { &**(iter_iface as *const *const IterableVtbl) };
        let mut iter_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (iter_vtbl.first)(iter_iface, &mut iter_ptr) },
            S_OK
        );
        let iter = unsafe { IUnknown::from_raw(iter_ptr) };
        unsafe {
            assert_agile(&iter, snapshot_agile, &format!("IIterator<{name}>"));
        }

        // Iterator First() on snapshot VectorView -> same agility.
        let mut view_iter_iface = std::ptr::null_mut();
        unsafe { snap_view.query(&iids.iterable, &mut view_iter_iface) }
            .ok()
            .unwrap();
        let view_iter_vtbl = unsafe { &**(view_iter_iface as *const *const IterableVtbl) };
        let mut view_iter_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (view_iter_vtbl.first)(view_iter_iface, &mut view_iter_ptr) },
            S_OK
        );
        let view_iter = unsafe { IUnknown::from_raw(view_iter_ptr) };
        unsafe {
            assert_agile(
                &view_iter,
                snapshot_agile,
                &format!("snapshot IIterator<{name}>"),
            );
        }

        let _ = unsafe { IUnknown::from_raw(view_iter_iface) };
        let _ = unsafe { IUnknown::from_raw(iter_iface) };
        let _ = unsafe { IUnknown::from_raw(vec_ptr) };
    }

    // 2. Maps: Map, MapView, Iterator, and KeyValuePair are agile iff neither K nor V
    //    can hold COM references.
    let map_cases: Vec<(
        &str,
        crate::TypeHandle,
        crate::TypeHandle,
        WinRTValue,
        WinRTValue,
        bool,
    )> = vec![
        (
            "HSTRING->i32",
            hstr_t.clone(),
            i32_t.clone(),
            WinRTValue::HString(HSTRING::from("k")),
            WinRTValue::I32(7),
            true,
        ),
        (
            "HSTRING->Point",
            hstr_t.clone(),
            point_t.clone(),
            WinRTValue::HString(HSTRING::from("p")),
            WinRTValue::Struct(point_val),
            true,
        ),
        (
            "HSTRING->SortEntry",
            hstr_t.clone(),
            sort_t.clone(),
            WinRTValue::HString(HSTRING::from("s")),
            sort_val,
            true,
        ),
        (
            "HSTRING->IStringable",
            hstr_t.clone(),
            stringable_t.clone(),
            WinRTValue::HString(HSTRING::from("o")),
            WinRTValue::object(probe_unk.clone()),
            false,
        ),
        (
            "IStringable->i32",
            stringable_t.clone(),
            i32_t.clone(),
            WinRTValue::object(probe_unk.clone()),
            WinRTValue::I32(9),
            false,
        ),
        (
            "HSTRING->NestedOwnedOuter",
            hstr_t.clone(),
            nested_t.clone(),
            WinRTValue::HString(HSTRING::from("n")),
            nested_val.clone(),
            false,
        ),
        (
            "NestedOwnedOuter->i32",
            nested_t.clone(),
            i32_t.clone(),
            nested_val,
            WinRTValue::I32(11),
            false,
        ),
    ];

    for (name, key_t, val_t, key, val, expected_agile) in map_cases {
        let iids = table.map_iids(&key_t, &val_t);
        let map_obj = create_map_from_values(&[(key, val)], &key_t, &val_t, iids.clone()).unwrap();
        unsafe { assert_agile(&map_obj, expected_agile, &format!("IMap<{name}>")) };

        let mut map_ptr = std::ptr::null_mut();
        unsafe { map_obj.query(&iids.map, &mut map_ptr) }
            .ok()
            .unwrap();
        let map_vtbl = unsafe { &**(map_ptr as *const *const crate::map::MapVtbl) };

        let mut view_ptr = std::ptr::null_mut();
        assert_eq!(unsafe { (map_vtbl.get_view)(map_ptr, &mut view_ptr) }, S_OK);
        let view = unsafe { IUnknown::from_raw(view_ptr) };
        unsafe { assert_agile(&view, expected_agile, &format!("IMapView<{name}>")) };

        let mut iter_iface = std::ptr::null_mut();
        unsafe { map_obj.query(&iids.iterable, &mut iter_iface) }
            .ok()
            .unwrap();
        let iter_vtbl = unsafe { &**(iter_iface as *const *const IterableVtbl) };
        let mut iter_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (iter_vtbl.first)(iter_iface, &mut iter_ptr) },
            S_OK
        );
        let iter = unsafe { IUnknown::from_raw(iter_ptr) };
        unsafe { assert_agile(&iter, expected_agile, &format!("Map IIterator<{name}>")) };

        // Extract IKeyValuePair via Iterator::Current and verify its agility too.
        let it_vtbl = unsafe { &**(iter.as_raw() as *const *const IteratorVtbl) };
        let mut kvp_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (it_vtbl.get_current)(iter.as_raw(), &mut kvp_ptr) },
            S_OK
        );
        let kvp = unsafe { IUnknown::from_raw(kvp_ptr) };
        unsafe { assert_agile(&kvp, expected_agile, &format!("IKeyValuePair<{name}>")) };

        let _ = unsafe { IUnknown::from_raw(iter_iface) };
        let _ = unsafe { IUnknown::from_raw(map_ptr) };
    }

    drop(probe_unk);
    drop(probe);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[repr(C)]
struct ComThenHString {
    obj: *mut c_void,
    text: HSTRING,
}

#[repr(C)]
struct CallbackHookVtbl {
    base: crate::com_helpers::IInspectableVtbl,
    to_string: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct CallbackHook {
    vtable: *const CallbackHookVtbl,
    refs: std::sync::atomic::AtomicU32,
    on_release: Box<dyn Fn(u32) + Send + Sync>,
}

impl CallbackHook {
    const VTBL: CallbackHookVtbl = CallbackHookVtbl {
        base: crate::com_helpers::IInspectableVtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::qi,
                AddRef: Self::add_ref,
                Release: Self::release,
            },
            get_iids: Self::stub_iids,
            get_runtime_class_name: Self::stub_name,
            get_trust_level: Self::stub_trust,
        },
        to_string: Self::to_string,
    };

    fn create(on_release: impl Fn(u32) + Send + Sync + 'static) -> IUnknown {
        let raw = Box::into_raw(Box::new(Self {
            vtable: &Self::VTBL,
            refs: std::sync::atomic::AtomicU32::new(1),
            on_release: Box::new(on_release),
        })) as *mut c_void;
        unsafe { IUnknown::from_raw(raw) }
    }

    unsafe extern "system" fn qi(
        this: *mut c_void,
        iid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        let me = unsafe { &*(this as *const Self) };
        let iid = unsafe { &*iid };
        if *iid == IUnknown::IID || *iid == IStringable::IID {
            me.refs.fetch_add(1, Ordering::Relaxed);
            unsafe { *ppv = this };
            S_OK
        } else {
            unsafe { *ppv = std::ptr::null_mut() };
            crate::com_helpers::E_NOINTERFACE
        }
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        let me = unsafe { &*(this as *const Self) };
        me.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        let me = unsafe { &*(this as *const Self) };
        let remaining = me.refs.fetch_sub(1, Ordering::Release) - 1;
        (me.on_release)(remaining);
        if remaining == 0 {
            std::sync::atomic::fence(Ordering::Acquire);
            unsafe { drop(Box::from_raw(this as *mut Self)) };
        }
        remaining
    }

    unsafe extern "system" fn stub_iids(_: *mut c_void, c: *mut u32, p: *mut *mut GUID) -> HRESULT {
        unsafe {
            *c = 0;
            *p = std::ptr::null_mut();
        }
        S_OK
    }

    unsafe extern "system" fn stub_name(_: *mut c_void, n: *mut *mut c_void) -> HRESULT {
        unsafe { *n = std::ptr::null_mut() };
        S_OK
    }

    unsafe extern "system" fn stub_trust(_: *mut c_void, l: *mut i32) -> HRESULT {
        unsafe { *l = 0 };
        S_OK
    }

    unsafe extern "system" fn to_string(_: *mut c_void, out: *mut *mut c_void) -> HRESULT {
        unsafe { *out = std::ptr::null_mut() };
        S_OK
    }
}

fn com_then_hstring_type(table: &Arc<MetadataTable>) -> crate::TypeHandle {
    table.struct_type(
        "DynWinRT.Tests.ComThenHString",
        &[table.interface(IStringable::IID), table.hstring()],
    )
}

fn make_com_then_hstring_value(typ: &crate::TypeHandle, obj: &IUnknown, text: &str) -> WinRTValue {
    let mut data = typ.default_value();
    data.set_field_object(0, Some(obj)).unwrap();
    data.set_field_hstring(1, HSTRING::from(text)).unwrap();
    WinRTValue::Struct(data)
}

#[test]
fn reentrant_release_never_deadlocks_across_vector_and_map_operations_and_rollbacks() {
    use std::mem::ManuallyDrop;

    let table = MetadataTable::new();
    let struct_t = com_then_hstring_type(&table);
    let iface_t = table.interface(IStringable::IID);
    let v_iids = table.vector_iids(&struct_t);
    let m_iids = table.map_iids(&iface_t, &struct_t);

    // ---- 1. IVector<ComThenHString> ----
    let vec_obj = create_vector_from_values(&[], &struct_t, v_iids.clone()).unwrap();
    let mut vec_ptr = std::ptr::null_mut();
    unsafe { vec_obj.query(&v_iids.vector, &mut vec_ptr) }
        .ok()
        .unwrap();
    let vec_vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };

    let vec_ptr_addr = vec_ptr as usize;
    let vec_reentered = Arc::new(AtomicUsize::new(0));
    let vec_reentered_cb = vec_reentered.clone();
    let vec_hook = CallbackHook::create(move |_remaining| {
        let p = vec_ptr_addr as *mut c_void;
        let vt = unsafe { &**(p as *const *const VectorVtbl) };
        let mut sz = u32::MAX;
        assert_eq!(unsafe { (vt.get_size)(p, &mut sz) }, S_OK);
        vec_reentered_cb.fetch_add(1, Ordering::SeqCst);
    });

    type VecAppendFn =
        unsafe extern "system" fn(*mut c_void, ManuallyDrop<ComThenHString>) -> HRESULT;
    type VecSetAtFn =
        unsafe extern "system" fn(*mut c_void, u32, ManuallyDrop<ComThenHString>) -> HRESULT;
    type VecInsertAtFn =
        unsafe extern "system" fn(*mut c_void, u32, ManuallyDrop<ComThenHString>) -> HRESULT;
    type VecGetAtFn = unsafe extern "system" fn(*mut c_void, u32, *mut ComThenHString) -> HRESULT;
    type VecGetManyFn =
        unsafe extern "system" fn(*mut c_void, u32, u32, *mut ComThenHString, *mut u32) -> HRESULT;
    let append: VecAppendFn = unsafe { std::mem::transmute(vec_vtbl.append) };
    let set_at: VecSetAtFn = unsafe { std::mem::transmute(vec_vtbl.set_at) };
    let insert_at: VecInsertAtFn = unsafe { std::mem::transmute(vec_vtbl.insert_at) };
    let get_at: VecGetAtFn = unsafe { std::mem::transmute(vec_vtbl.get_at) };
    let get_many: VecGetManyFn = unsafe { std::mem::transmute(vec_vtbl.get_many) };

    let make_abi = |text: &str| {
        ManuallyDrop::new(ComThenHString {
            obj: vec_hook.as_raw(),
            text: HSTRING::from(text),
        })
    };

    // Populate 2 items cleanly.
    let item0 = make_abi("first");
    let item1 = make_abi("second");
    assert_eq!(unsafe { append(vec_ptr, std::ptr::read(&item0)) }, S_OK);
    assert_eq!(unsafe { append(vec_ptr, std::ptr::read(&item1)) }, S_OK);

    // Fault-injected failure rollbacks across Append, SetAt, InsertAt, GetAt, GetMany, GetView, First:
    // ComPointer is field 0 and HString is field 1.
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(0);
        assert_eq!(
            unsafe { append(vec_ptr, std::ptr::read(&item0)) },
            E_OUTOFMEMORY
        );
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(0);
        assert_eq!(
            unsafe { set_at(vec_ptr, 0, std::ptr::read(&item1)) },
            E_OUTOFMEMORY
        );
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(0);
        assert_eq!(
            unsafe { insert_at(vec_ptr, 0, std::ptr::read(&item1)) },
            E_OUTOFMEMORY
        );
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(0);
        let mut out = std::mem::MaybeUninit::<ComThenHString>::new(ComThenHString {
            obj: 0xdeadusize as *mut c_void,
            text: HSTRING::new(),
        });
        assert_eq!(
            unsafe { get_at(vec_ptr, 0, out.as_mut_ptr()) },
            E_OUTOFMEMORY
        );
        let zeroed = unsafe { out.assume_init() };
        assert!(zeroed.obj.is_null());
        assert!(zeroed.text.is_empty());
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        let mut out: [ComThenHString; 2] = [
            ComThenHString {
                obj: 0xdeadusize as *mut c_void,
                text: HSTRING::new(),
            },
            ComThenHString {
                obj: 0xbeefusize as *mut c_void,
                text: HSTRING::new(),
            },
        ];
        let mut actual = 99u32;
        assert_eq!(
            unsafe { get_many(vec_ptr, 0, 2, out.as_mut_ptr(), &mut actual) },
            E_OUTOFMEMORY
        );
        assert_eq!(actual, 0);
        assert!(out[0].obj.is_null() && out[0].text.is_empty());
        assert!(out[1].obj.is_null() && out[1].text.is_empty());
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        let mut view_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (vec_vtbl.get_view)(vec_ptr, &mut view_ptr) },
            E_OUTOFMEMORY
        );
        assert!(view_ptr.is_null());
    }
    {
        let mut iter_iface = std::ptr::null_mut();
        unsafe { vec_obj.query(&v_iids.iterable, &mut iter_iface) }
            .ok()
            .unwrap();
        let iter_vtbl = unsafe { &**(iter_iface as *const *const IterableVtbl) };
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        let mut iter_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (iter_vtbl.first)(iter_iface, &mut iter_ptr) },
            E_OUTOFMEMORY
        );
        assert!(iter_ptr.is_null());
        let _ = unsafe { IUnknown::from_raw(iter_iface) };
    }

    // Out-of-bounds SetAt/InsertAt stage outside lock (each resolves canonical
    // IUnknown identity + drops unused staged element outside lock = 2 releases each).
    let before = vec_reentered.load(Ordering::SeqCst);
    assert_eq!(
        unsafe { set_at(vec_ptr, 99, std::ptr::read(&item0)) },
        E_BOUNDS
    );
    assert_eq!(
        unsafe { insert_at(vec_ptr, 99, std::ptr::read(&item0)) },
        E_BOUNDS
    );
    assert_eq!(vec_reentered.load(Ordering::SeqCst), before + 4);

    // Mutators release temporary canonical-IUnknown refs and displaced/removed/cleared
    // elements strictly outside lock: set_at (1 QI + 1 displaced), remove_at (1),
    // append (1 QI), remove_at_end (1), clear (1) = 6 releases.
    let before = vec_reentered.load(Ordering::SeqCst);
    assert_eq!(unsafe { set_at(vec_ptr, 0, std::ptr::read(&item1)) }, S_OK);
    assert_eq!(unsafe { (vec_vtbl.remove_at)(vec_ptr, 0) }, S_OK);
    assert_eq!(unsafe { append(vec_ptr, std::ptr::read(&item0)) }, S_OK);
    assert_eq!(unsafe { (vec_vtbl.remove_at_end)(vec_ptr) }, S_OK);
    assert_eq!(unsafe { (vec_vtbl.clear)(vec_ptr) }, S_OK);
    assert_eq!(vec_reentered.load(Ordering::SeqCst), before + 6);

    // Cleanly drop borrowed item0/item1 HSTRINGs (obj field is borrowed from vec_hook).
    drop(ManuallyDrop::into_inner(item0).text);
    drop(ManuallyDrop::into_inner(item1).text);
    drop(vec_hook);
    let _ = unsafe { IUnknown::from_raw(vec_ptr) };
    drop(vec_obj);

    // ---- 2. IMap<IStringable, ComThenHString> ----
    let map_obj = create_map_from_values(&[], &iface_t, &struct_t, m_iids.clone()).unwrap();
    let mut map_ptr = std::ptr::null_mut();
    unsafe { map_obj.query(&m_iids.map, &mut map_ptr) }
        .ok()
        .unwrap();
    let map_vtbl = unsafe { &**(map_ptr as *const *const crate::map::MapVtbl) };

    let map_ptr_addr = map_ptr as usize;
    let map_reentered = Arc::new(AtomicUsize::new(0));
    let map_reentered_cb = map_reentered.clone();
    let map_key_hook = CallbackHook::create(move |_remaining| {
        let p = map_ptr_addr as *mut c_void;
        let vt = unsafe { &**(p as *const *const crate::map::MapVtbl) };
        let mut sz = u32::MAX;
        assert_eq!(unsafe { (vt.get_size)(p, &mut sz) }, S_OK);
        map_reentered_cb.fetch_add(1, Ordering::SeqCst);
    });
    let map_reentered_cb2 = map_reentered.clone();
    let map_val_hook = CallbackHook::create(move |_remaining| {
        let p = map_ptr_addr as *mut c_void;
        let vt = unsafe { &**(p as *const *const crate::map::MapVtbl) };
        let mut sz = u32::MAX;
        assert_eq!(unsafe { (vt.get_size)(p, &mut sz) }, S_OK);
        map_reentered_cb2.fetch_add(1, Ordering::SeqCst);
    });

    type MapInsertFn = unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        ManuallyDrop<ComThenHString>,
        *mut bool,
    ) -> HRESULT;
    type MapLookupFn =
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut ComThenHString) -> HRESULT;
    let map_insert: MapInsertFn = unsafe { std::mem::transmute(map_vtbl.insert) };
    let map_lookup: MapLookupFn = unsafe { std::mem::transmute(map_vtbl.lookup) };

    let val_abi = ManuallyDrop::new(ComThenHString {
        obj: map_val_hook.as_raw(),
        text: HSTRING::from("val"),
    });

    // Populate 1 entry cleanly.
    let mut replaced = true;
    assert_eq!(
        unsafe {
            map_insert(
                map_ptr,
                map_key_hook.as_raw(),
                std::ptr::read(&val_abi),
                &mut replaced,
            )
        },
        S_OK
    );
    assert!(!replaced);

    // Lookup HSTRING failure rollback: no deadlock, output zeroed.
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(0);
        let mut out = std::mem::MaybeUninit::<ComThenHString>::new(ComThenHString {
            obj: 0xdeadusize as *mut c_void,
            text: HSTRING::new(),
        });
        assert_eq!(
            unsafe { map_lookup(map_ptr, map_key_hook.as_raw(), out.as_mut_ptr()) },
            E_OUTOFMEMORY
        );
        let zeroed = unsafe { out.assume_init() };
        assert!(zeroed.obj.is_null() && zeroed.text.is_empty());
    }

    // GetView & First failure AFTER keys.try_clone() AddRef'd map_key_hook:
    // dropping cloned_keys MUST occur outside me.entries lock so map_key_hook
    // re-enters IMap::Size() without deadlocking.
    {
        let before = map_reentered.load(Ordering::SeqCst);
        let _fault = ScopedHStringDuplicateFault::fail_after(0);
        let mut view_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (map_vtbl.get_view)(map_ptr, &mut view_ptr) },
            E_OUTOFMEMORY
        );
        assert!(view_ptr.is_null());
        assert_eq!(map_reentered.load(Ordering::SeqCst), before + 1);
    }
    {
        let mut iter_iface = std::ptr::null_mut();
        unsafe { map_obj.query(&m_iids.iterable, &mut iter_iface) }
            .ok()
            .unwrap();
        let iter_vtbl = unsafe { &**(iter_iface as *const *const IterableVtbl) };
        let before = map_reentered.load(Ordering::SeqCst);
        let _fault = ScopedHStringDuplicateFault::fail_after(0);
        let mut iter_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (iter_vtbl.first)(iter_iface, &mut iter_ptr) },
            E_OUTOFMEMORY
        );
        assert!(iter_ptr.is_null());
        assert_eq!(map_reentered.load(Ordering::SeqCst), before + 1);
        let _ = unsafe { IUnknown::from_raw(iter_iface) };
    }

    // Insert failure rollback drops staged key outside lock.
    {
        let before = map_reentered.load(Ordering::SeqCst);
        let _fault = ScopedHStringDuplicateFault::fail_after(0);
        let mut rep = false;
        assert_eq!(
            unsafe {
                map_insert(
                    map_ptr,
                    map_key_hook.as_raw(),
                    std::ptr::read(&val_abi),
                    &mut rep,
                )
            },
            E_OUTOFMEMORY
        );
        assert_eq!(map_reentered.load(Ordering::SeqCst), before + 1);
    }

    // Replace existing key hits the cached identity fast path (zero QI) and
    // drops both displaced value and unused staged key strictly outside lock.
    {
        let before = map_reentered.load(Ordering::SeqCst);
        let mut rep = false;
        assert_eq!(
            unsafe {
                map_insert(
                    map_ptr,
                    map_key_hook.as_raw(),
                    std::ptr::read(&val_abi),
                    &mut rep,
                )
            },
            S_OK
        );
        assert!(rep);
        assert_eq!(map_reentered.load(Ordering::SeqCst), before + 2);
    }

    // Remove hits the cached identity fast path (zero QI) and drops removed key
    // and value strictly outside lock.
    {
        let before = map_reentered.load(Ordering::SeqCst);
        assert_eq!(
            unsafe { (map_vtbl.remove)(map_ptr, map_key_hook.as_raw()) },
            S_OK
        );
        assert_eq!(map_reentered.load(Ordering::SeqCst), before + 2);
    }

    // Re-insert and Clear drops key and value outside lock.
    {
        let mut rep = false;
        assert_eq!(
            unsafe {
                map_insert(
                    map_ptr,
                    map_key_hook.as_raw(),
                    std::ptr::read(&val_abi),
                    &mut rep,
                )
            },
            S_OK
        );
        let before = map_reentered.load(Ordering::SeqCst);
        assert_eq!(unsafe { (map_vtbl.clear)(map_ptr) }, S_OK);
        assert_eq!(map_reentered.load(Ordering::SeqCst), before + 2);
    }

    drop(ManuallyDrop::into_inner(val_abi).text);
    drop(map_key_hook);
    drop(map_val_hook);
    let _ = unsafe { IUnknown::from_raw(map_ptr) };
    drop(map_obj);
}

#[test]
fn map_retains_owner_across_final_release_during_insert_remove_and_clear() {
    let table = MetadataTable::new();
    let key_t = table.hstring();
    let val_t = com_then_hstring_type(&table);
    let iids = table.map_iids(&key_t, &val_t);

    for op in 0..3 {
        let holder: Arc<StdMutex<Option<(usize, usize)>>> = Arc::new(StdMutex::new(None));
        let holder_cb = holder.clone();
        let triggered = Arc::new(AtomicUsize::new(0));
        let triggered_cb = triggered.clone();
        let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let armed_cb = armed.clone();

        let hook = CallbackHook::create(move |_remaining| {
            if armed_cb.swap(false, Ordering::SeqCst) {
                triggered_cb.fetch_add(1, Ordering::SeqCst);
                if let Some((a, b)) = holder_cb.lock().unwrap().take() {
                    unsafe {
                        drop(IUnknown::from_raw(a as *mut c_void));
                        drop(IUnknown::from_raw(b as *mut c_void));
                    }
                }
            }
        });

        let init_val = make_com_then_hstring_value(&val_t, &hook, "keep-alive");
        let map_obj = create_map_from_values(
            &[(WinRTValue::HString(HSTRING::from("k")), init_val)],
            &key_t,
            &val_t,
            iids.clone(),
        )
        .unwrap();
        let mut map_ptr = std::ptr::null_mut();
        unsafe { map_obj.query(&iids.map, &mut map_ptr) }
            .ok()
            .unwrap();
        let map_vtbl = unsafe { &**(map_ptr as *const *const crate::map::MapVtbl) };

        let raw_map = map_ptr;
        *holder.lock().unwrap() = Some((map_obj.into_raw() as usize, map_ptr as usize));
        armed.store(true, Ordering::SeqCst);

        let key = HSTRING::from("k");
        let key_raw: *mut c_void = unsafe { std::mem::transmute_copy(&key) };
        match op {
            0 => {
                // Insert replacing existing value -> displaced hook drops last external refs.
                type MapInsertFn = unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    std::mem::ManuallyDrop<ComThenHString>,
                    *mut bool,
                ) -> HRESULT;
                let map_insert: MapInsertFn = unsafe { std::mem::transmute(map_vtbl.insert) };
                let replacement = std::mem::ManuallyDrop::new(ComThenHString {
                    obj: std::ptr::null_mut(),
                    text: HSTRING::from("new"),
                });
                let mut replaced = false;
                assert_eq!(
                    unsafe {
                        map_insert(
                            raw_map,
                            key_raw,
                            std::ptr::read(&replacement),
                            &mut replaced,
                        )
                    },
                    S_OK
                );
                assert!(replaced);
                drop(std::mem::ManuallyDrop::into_inner(replacement).text);
            }
            1 => {
                assert_eq!(unsafe { (map_vtbl.remove)(raw_map, key_raw) }, S_OK);
            }
            2 => {
                assert_eq!(unsafe { (map_vtbl.clear)(raw_map) }, S_OK);
            }
            _ => unreachable!(),
        }
        drop(key);
        drop(hook);
        assert_eq!(triggered.load(Ordering::SeqCst), 1);
        assert!(holder.lock().unwrap().is_none());
    }
}

#[test]
fn word_fast_path_hstring_collections_fail_closed_with_rollback_and_zeroing() {
    let table = MetadataTable::new();
    let hstr_t = table.hstring();
    let v_iids = table.vector_iids(&hstr_t);
    let m_iids = table.map_iids(&hstr_t, &hstr_t);

    let vec_obj = create_vector_from_values(
        &[
            WinRTValue::HString(HSTRING::from("alpha")),
            WinRTValue::HString(HSTRING::from("beta")),
        ],
        &hstr_t,
        v_iids.clone(),
    )
    .unwrap();
    let mut vec_ptr = std::ptr::null_mut();
    unsafe { vec_obj.query(&v_iids.vector, &mut vec_ptr) }
        .ok()
        .unwrap();
    let vtbl = unsafe { &**(vec_ptr as *const *const VectorVtbl) };

    let gamma = HSTRING::from("gamma");
    let gamma_raw: *mut c_void = unsafe { std::mem::transmute_copy(&gamma) };

    // GetAt failure zeroes output pointer and returns E_OUTOFMEMORY without panicking.
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(0);
        let mut out = 0xdeadusize as *mut c_void;
        assert_eq!(
            unsafe { (vtbl.get_at)(vec_ptr, 0, &mut out) },
            E_OUTOFMEMORY
        );
        assert!(out.is_null());
    }

    // GetMany partial failure rolls back earlier HSTRINGs and zeroes entire output slice.
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        let mut out = [0xdeadusize as *mut c_void, 0xbeefusize as *mut c_void];
        let mut actual = 99u32;
        assert_eq!(
            unsafe { (vtbl.get_many)(vec_ptr, 0, 2, out.as_mut_ptr(), &mut actual) },
            E_OUTOFMEMORY
        );
        assert_eq!(actual, 0);
        assert!(out[0].is_null() && out[1].is_null());
    }

    // GetView & First partial failures return E_OUTOFMEMORY with null out pointers.
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        let mut view_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (vtbl.get_view)(vec_ptr, &mut view_ptr) },
            E_OUTOFMEMORY
        );
        assert!(view_ptr.is_null());
    }
    {
        let mut iter_iface = std::ptr::null_mut();
        unsafe { vec_obj.query(&v_iids.iterable, &mut iter_iface) }
            .ok()
            .unwrap();
        let iter_vtbl = unsafe { &**(iter_iface as *const *const IterableVtbl) };
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        let mut iter_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (iter_vtbl.first)(iter_iface, &mut iter_ptr) },
            E_OUTOFMEMORY
        );
        assert!(iter_ptr.is_null());
        let _ = unsafe { IUnknown::from_raw(iter_iface) };
    }

    // Append / InsertAt / SetAt / ReplaceAll failures leave vector intact.
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(0);
        assert_eq!(unsafe { (vtbl.append)(vec_ptr, gamma_raw) }, E_OUTOFMEMORY);
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(0);
        assert_eq!(
            unsafe { (vtbl.insert_at)(vec_ptr, 0, gamma_raw) },
            E_OUTOFMEMORY
        );
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(0);
        assert_eq!(
            unsafe { (vtbl.set_at)(vec_ptr, 0, gamma_raw) },
            E_OUTOFMEMORY
        );
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        let batch = [gamma_raw, gamma_raw];
        assert_eq!(
            unsafe { (vtbl.replace_all)(vec_ptr, 2, batch.as_ptr()) },
            E_OUTOFMEMORY
        );
    }

    // Verify original vector elements are completely unchanged.
    let mut size = 0u32;
    assert_eq!(unsafe { (vtbl.get_size)(vec_ptr, &mut size) }, S_OK);
    assert_eq!(size, 2);
    let mut out0 = std::ptr::null_mut();
    assert_eq!(unsafe { (vtbl.get_at)(vec_ptr, 0, &mut out0) }, S_OK);
    let s0: HSTRING = unsafe { std::mem::transmute(out0) };
    assert_eq!(s0.to_string(), "alpha");

    // IMap<HSTRING, HSTRING>: Lookup / Insert / GetView / First / KVP fail closed.
    let map_obj = create_map_from_values(
        &[(
            WinRTValue::HString(HSTRING::from("k1")),
            WinRTValue::HString(HSTRING::from("v1")),
        )],
        &hstr_t,
        &hstr_t,
        m_iids.clone(),
    )
    .unwrap();
    let mut map_ptr = std::ptr::null_mut();
    unsafe { map_obj.query(&m_iids.map, &mut map_ptr) }
        .ok()
        .unwrap();
    let map_vtbl = unsafe { &**(map_ptr as *const *const crate::map::MapVtbl) };

    let k1 = HSTRING::from("k1");
    let k1_raw: *mut c_void = unsafe { std::mem::transmute_copy(&k1) };
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(0);
        let mut out = 0xdeadusize as *mut c_void;
        assert_eq!(
            unsafe { (map_vtbl.lookup)(map_ptr, k1_raw, &mut out) },
            E_OUTOFMEMORY
        );
        assert!(out.is_null());
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        let mut replaced = true;
        assert_eq!(
            unsafe { (map_vtbl.insert)(map_ptr, gamma_raw, gamma_raw, &mut replaced) },
            E_OUTOFMEMORY
        );
    }
    {
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        let mut mv_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (map_vtbl.get_view)(map_ptr, &mut mv_ptr) },
            E_OUTOFMEMORY
        );
        assert!(mv_ptr.is_null());
    }
    {
        let mut iter_iface = std::ptr::null_mut();
        unsafe { map_obj.query(&m_iids.iterable, &mut iter_iface) }
            .ok()
            .unwrap();
        let iter_vtbl = unsafe { &**(iter_iface as *const *const IterableVtbl) };
        let _fault = ScopedHStringDuplicateFault::fail_after(1);
        let mut iter_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (iter_vtbl.first)(iter_iface, &mut iter_ptr) },
            E_OUTOFMEMORY
        );
        assert!(iter_ptr.is_null());
        drop(_fault);

        // Obtain a valid KVP and fail closed on Key / Value out-getters.
        assert_eq!(
            unsafe { (iter_vtbl.first)(iter_iface, &mut iter_ptr) },
            S_OK
        );
        let iter = unsafe { IUnknown::from_raw(iter_ptr) };
        let it_vtbl = unsafe { &**(iter.as_raw() as *const *const IteratorVtbl) };
        let mut kvp_ptr = std::ptr::null_mut();
        assert_eq!(
            unsafe { (it_vtbl.get_current)(iter.as_raw(), &mut kvp_ptr) },
            S_OK
        );
        let kvp = unsafe { IUnknown::from_raw(kvp_ptr) };
        let kvp_vtbl = unsafe { &**(kvp.as_raw() as *const *const crate::map::KeyValuePairVtbl) };
        {
            let _fault = ScopedHStringDuplicateFault::fail_after(0);
            let mut key_out = 0xdeadusize as *mut c_void;
            assert_eq!(
                unsafe { (kvp_vtbl.get_key)(kvp.as_raw(), &mut key_out) },
                E_OUTOFMEMORY
            );
            assert!(key_out.is_null());
        }
        {
            let _fault = ScopedHStringDuplicateFault::fail_after(0);
            let mut val_out = 0xdeadusize as *mut c_void;
            assert_eq!(
                unsafe { (kvp_vtbl.get_value)(kvp.as_raw(), &mut val_out) },
                E_OUTOFMEMORY
            );
            assert!(val_out.is_null());
        }
        let _ = unsafe { IUnknown::from_raw(iter_iface) };
    }
    let mut map_size = 0u32;
    assert_eq!(unsafe { (map_vtbl.get_size)(map_ptr, &mut map_size) }, S_OK);
    assert_eq!(map_size, 1);

    drop(k1);
    drop(gamma);
    let _ = unsafe { IUnknown::from_raw(map_ptr) };
    let _ = unsafe { IUnknown::from_raw(vec_ptr) };
}
