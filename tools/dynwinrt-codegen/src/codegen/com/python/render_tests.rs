// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{BTreeMap, BTreeSet};

use super::super::super::ir::{
    ActivationPlan, BufferCountUnit, ComEnumUnderlying, ComParamDirection, ComPrimitive,
    ComReturnConvention, ComScalarRepr, ComType, CopyArguments, CopyResult,
    NativePodArchitectureLayout, NativePodField, NativePodFieldType, NativePodInitializer,
    NativePodLayout, NativePodScalar, NativeUnionArchitectureLayout, NativeUnionField,
    NativeUnionFieldType, NativeUnionLayout, OwnedHandleCleanup, PointerAliasKind,
    ProjectedBorrowedCopy, ProjectedBorrowedOperation, ProjectedBorrowedStorage, ProjectedComEnum,
    ProjectedComEnumMember, ProjectedComInterface, ProjectedComMethod, ProjectedComMethodKind,
    ProjectedComParam, ProjectedComResult, ProjectedEnumValue, ResultConversion, ResultSource,
    SafeArrayElement, SharedCountPlan, StringBufferPlan, StringEncoding, TypedBufferPlan,
    TypedBufferRelation, TypedBufferSizing,
};
use super::super::overloads::finalize_py_interface;
use super::render_py_com_interface;

fn base_interface(name: &str, methods: Vec<ProjectedComMethod>) -> ProjectedComInterface {
    ProjectedComInterface {
        name: name.into(),
        namespace: "Tests.Com".into(),
        iid: "11111111-2222-3333-4444-555555555555".into(),
        base_iids: Vec::new(),
        is_iunknown_rooted: true,
        methods,
        activation: ActivationPlan::None,
        referenced_enums: Vec::new(),
        sink: None,
        borrowed_storage: None,
        evidence_dependencies: crate::contract_registry::EvidenceDependencies::default(),
    }
}

fn in_param(name: &str, typ: ComType) -> ProjectedComParam {
    ProjectedComParam {
        name: name.into(),
        typ,
        direction: ComParamDirection::In,
        surface_input: true,
        surface_result: false,
        nullable: false,
    }
}

fn out_param(name: &str, typ: ComType) -> ProjectedComParam {
    ProjectedComParam {
        name: name.into(),
        typ,
        direction: ComParamDirection::Out,
        surface_input: false,
        surface_result: true,
        nullable: false,
    }
}

#[test]
fn bool_before_int_overload_emits_bool_branch_first_even_when_int_has_lower_slot() {
    let iface = base_interface(
        "IBoolIntOverload",
        vec![
            ProjectedComMethod {
                name: "SetValue".into(),
                vtable_index: 3,
                params: vec![in_param("value", ComType::Primitive(ComPrimitive::I32))],
                return_convention: ComReturnConvention::HResult,
                results: vec![],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            ProjectedComMethod {
                name: "SetValue".into(),
                vtable_index: 4,
                params: vec![in_param("value", ComType::Primitive(ComPrimitive::Bool))],
                return_convention: ComReturnConvention::HResult,
                results: vec![],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
        ],
    );
    let finalized = finalize_py_interface(&iface, &BTreeSet::new()).unwrap();
    let rendered = render_py_com_interface(&finalized).unwrap();

    let bool_pos = rendered
        .py
        .find("isinstance(args[0], bool)")
        .expect("bool branch must exist");
    let int_pos = rendered
        .py
        .find("isinstance(args[0], int) and not isinstance(args[0], bool)")
        .expect("int branch must exist");
    assert!(
        bool_pos < int_pos,
        "bool branch MUST precede int branch in runtime dispatcher:\n{}",
        rendered.py
    );

    let pyi_bool = rendered
        .pyi
        .find("def set_value(self, value: bool) -> None: ...")
        .expect("bool overload stub");
    let pyi_int = rendered
        .pyi
        .find("def set_value(self, value: SupportsIndex) -> None: ...")
        .expect("int overload stub");
    assert!(
        pyi_bool < pyi_int,
        "bool @overload must precede int @overload"
    );

    // Verify at real Python runtime that `True` dispatches to the bool slot (4)
    // and `1` dispatches to the i32 slot (3), even though `isinstance(True, int)`.
    let tmp = std::env::temp_dir().join(format!("dynwinrt-py-bool-int-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("com").join("tests").join("com");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(tmp.join("com").join("__init__.py"), "").unwrap();
    std::fs::write(tmp.join("com").join("tests").join("__init__.py"), "").unwrap();
    std::fs::write(pkg.join("__init__.py"), "").unwrap();
    std::fs::write(
        tmp.join("com").join("_com_runtime.py"),
        super::super::runtime::render_com_runtime_py(),
    )
    .unwrap();
    std::fs::write(pkg.join("i_bool_int_overload.py"), &rendered.py).unwrap();

    let script = r#"
import sys, types

calls = []
class _FakeGuid:
    @staticmethod
    def parse(s): return s
class _FakeWinRTValue: pass
class _FakeMethodHandle:
    def __init__(self, slot): self.slot = slot
    def invoke(self, obj, args): calls.append((self.slot, args))
class _FakeInterface:
    @staticmethod
    def register_iunknown(name, iid): return _FakeInterface()
    def add_method_at(self, slot, name, sig): return self
    def method(self, slot): return _FakeMethodHandle(slot)
class _FakeSig:
    def add_in(self, t): return self
class _FakeType:
    @staticmethod
    def i32(): return 'i32'
    @staticmethod
    def bool_type(): return 'bool'
class _FakeValue:
    def __init__(self, kind, val): self.kind, self.val = kind, val
    def cast(self, iid): return self
    @staticmethod
    def from_i32(v): return ('i32', v)
    @staticmethod
    def from_bool(v): return ('bool', v)

m_root = types.ModuleType('dynwinrt')
m_root.WinGUID = _FakeGuid
m_root.DynWinRTValue = _FakeWinRTValue
m_com = types.ModuleType('dynwinrt.com')
m_com.DynComAllocation = object
m_com.DynComNativeStruct = object
m_com.DynComOwnedHandle = object
m_com.from_winrt = lambda v: v
m_com.project_as = lambda v, cls: cls._from_com_native(v)
m_unsafe = types.ModuleType('dynwinrt.com.unsafe')
m_unsafe.DynComInterface = _FakeInterface
m_unsafe.DynComMethodHandle = _FakeMethodHandle
m_unsafe.DynComMethodSig = _FakeSig
m_unsafe.DynComType = _FakeType
m_unsafe.DynComValue = _FakeValue
m_unsafe.projection_iid = lambda cls: cls.IID
m_unsafe.register_projection = lambda cls, iid: None
sys.modules['dynwinrt'] = m_root
sys.modules['dynwinrt.com'] = m_com
sys.modules['dynwinrt.com.unsafe'] = m_unsafe

from com.tests.com.i_bool_int_overload import IBoolIntOverload
obj = IBoolIntOverload._from_com_native(_FakeValue('obj', None))
obj.set_value(True)
obj.set_value(False)
obj.set_value(1)
obj.set_value(0)
assert calls == [
    (4, [('bool', True)]),
    (4, [('bool', False)]),
    (3, [('i32', 1)]),
    (3, [('i32', 0)]),
], f'unexpected dispatch calls: {calls}'
"#;
    let output = std::process::Command::new("python")
        .env("PYTHONPATH", &tmp)
        .args(["-c", script])
        .output();
    let _ = std::fs::remove_dir_all(&tmp);
    if let Ok(output) = output {
        assert!(
            output.status.success(),
            "Python bool-before-int runtime dispatch failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn colliding_overloads_emit_only_slot_suffixed_methods_and_no_unsuffixed_method() {
    let iface = base_interface(
        "IColliding",
        vec![
            ProjectedComMethod {
                name: "SetNum".into(),
                vtable_index: 3,
                params: vec![in_param("v", ComType::Primitive(ComPrimitive::I32))],
                return_convention: ComReturnConvention::HResult,
                results: vec![],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            ProjectedComMethod {
                name: "SetNum".into(),
                vtable_index: 7,
                params: vec![in_param("v", ComType::Primitive(ComPrimitive::U64))],
                return_convention: ComReturnConvention::HResult,
                results: vec![],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
        ],
    );
    let finalized = finalize_py_interface(&iface, &BTreeSet::new()).unwrap();
    let rendered = render_py_com_interface(&finalized).unwrap();

    assert!(rendered.py.contains("def set_num_at_slot_3("));
    assert!(rendered.py.contains("def set_num_at_slot_7("));
    assert!(!rendered.py.contains("def set_num("));
    assert!(rendered.pyi.contains("def set_num_at_slot_3("));
    assert!(rendered.pyi.contains("def set_num_at_slot_7("));
    assert!(!rendered.pyi.contains("def set_num("));
}

#[test]
fn copy_only_borrowed_storage_facade_fails_closed_for_python() {
    let mut iface = base_interface("IAudioRenderClient", Vec::new());
    iface.borrowed_storage = Some(ProjectedBorrowedStorage {
        copy: Some(ProjectedBorrowedCopy {
            descriptor: "{}".into(),
            operations: vec![ProjectedBorrowedOperation {
                op: dynwinrt_com_contracts::OperationId::WriteSilence,
                arguments: CopyArguments::Frames,
                result: CopyResult::Void,
            }],
        }),
        context_effects: BTreeMap::new(),
        copy_only: true,
        evidence_dependencies: crate::contract_registry::EvidenceDependencies::default(),
    });
    let err = finalize_py_interface(&iface, &BTreeSet::new()).unwrap_err();
    assert!(err.contains("bounded owned-copy"), "{err}");
}

#[test]
fn semantic_hresult_and_special_method_kinds_render_exhaustively() {
    let pod_arch = NativePodArchitectureLayout {
        size: 8,
        alignment: 4,
        fields: vec![
            NativePodField {
                name: "cbSize".into(),
                offset: 0,
                count: 1,
                typ: NativePodFieldType::Scalar(NativePodScalar::U32),
            },
            NativePodField {
                name: "val".into(),
                offset: 4,
                count: 1,
                typ: NativePodFieldType::Scalar(NativePodScalar::I32),
            },
        ],
    };
    let pod_layout = NativePodLayout {
        namespace: "Tests.Com".into(),
        name: "MyPod".into(),
        initializers: vec![NativePodInitializer::SizeOfLayout {
            field: "cbSize".into(),
        }],
        x86: pod_arch.clone(),
        x64: pod_arch.clone(),
        arm64: pod_arch,
    };
    let union_arch = NativeUnionArchitectureLayout {
        size: 8,
        alignment: 8,
        fields: vec![
            NativeUnionField {
                name: "asInt".into(),
                count: 1,
                typ: NativeUnionFieldType::Scalar(NativePodScalar::I64),
            },
            NativeUnionField {
                name: "asPtr".into(),
                count: 1,
                typ: NativeUnionFieldType::Pointer,
            },
        ],
    };
    let union_layout = NativeUnionLayout {
        namespace: "Tests.Com".into(),
        name: "MyUnion".into(),
        x86: union_arch.clone(),
        x64: union_arch.clone(),
        arm64: union_arch,
    };

    let mut iface = base_interface(
        "IAllShapes",
        vec![
            // Semantic HRESULT returning tuple[int, DynComOwnedHandle]
            ProjectedComMethod {
                name: "TakeBitmap".into(),
                vtable_index: 3,
                params: vec![out_param(
                    "hbmp",
                    ComType::PointerAlias {
                        namespace: "Tests.Com".into(),
                        name: "HBITMAP".into(),
                        kind: PointerAliasKind::HandleValue,
                    },
                )],
                return_convention: ComReturnConvention::SemanticHResult,
                results: vec![
                    ProjectedComResult {
                        typ: ComType::HResult,
                        source: ResultSource::DirectReturn,
                        conversion: ResultConversion::Value,
                    },
                    ProjectedComResult {
                        typ: ComType::PointerAlias {
                            namespace: "Tests.Com".into(),
                            name: "HBITMAP".into(),
                            kind: PointerAliasKind::HandleValue,
                        },
                        source: ResultSource::Param(0),
                        conversion: ResultConversion::OwnedHandle(OwnedHandleCleanup::DeleteObject),
                    },
                ],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            // CanonicalFormatEtc
            ProjectedComMethod {
                name: "GetCanonicalFormatEtc".into(),
                vtable_index: 4,
                params: vec![
                    in_param("inFmt", ComType::FormatEtc),
                    out_param("outFmt", ComType::FormatEtc),
                ],
                return_convention: ComReturnConvention::SemanticHResult,
                results: vec![
                    ProjectedComResult {
                        typ: ComType::HResult,
                        source: ResultSource::DirectReturn,
                        conversion: ResultConversion::Value,
                    },
                    ProjectedComResult {
                        typ: ComType::FormatEtc,
                        source: ResultSource::Param(1),
                        conversion: ResultConversion::FormatEtc,
                    },
                ],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::CanonicalFormatEtc {
                    input_param_index: 0,
                    output_param_index: 1,
                },
                doc: None,
            },
            // POD + Union + SafeArray + Variant + PropVariant + Bstr + ScalarAlias
            ProjectedComMethod {
                name: "PassCompound".into(),
                vtable_index: 5,
                params: vec![
                    in_param(
                        "pod",
                        ComType::NativePodPointer {
                            layout: pod_layout.clone(),
                        },
                    ),
                    in_param(
                        "uni",
                        ComType::NativeUnionPointer {
                            layout: union_layout.clone(),
                        },
                    ),
                    in_param("var", ComType::Variant),
                    in_param(
                        "sa",
                        ComType::SafeArray {
                            element: SafeArrayElement::I32,
                        },
                    ),
                    in_param("pv", ComType::PropVariant),
                    in_param(
                        "color",
                        ComType::ScalarAlias {
                            namespace: "Tests.Com".into(),
                            name: "COLORREF".into(),
                            underlying: ComScalarRepr::Primitive(ComPrimitive::U32),
                        },
                    ),
                    out_param("text", ComType::Bstr),
                ],
                return_convention: ComReturnConvention::HResult,
                results: vec![ProjectedComResult {
                    typ: ComType::Bstr,
                    source: ResultSource::Param(6),
                    conversion: ResultConversion::Bstr,
                }],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            // RestrictedActivation
            ProjectedComMethod {
                name: "Activate".into(),
                vtable_index: 6,
                params: vec![
                    in_param("iid", ComType::GuidPointer),
                    ProjectedComParam {
                        name: "ctx".into(),
                        typ: ComType::Primitive(ComPrimitive::U32),
                        direction: ComParamDirection::In,
                        surface_input: false,
                        surface_result: false,
                        nullable: false,
                    },
                    ProjectedComParam {
                        name: "params".into(),
                        typ: ComType::ExactNullPointer,
                        direction: ComParamDirection::In,
                        surface_input: false,
                        surface_result: false,
                        nullable: true,
                    },
                    out_param("ppv", ComType::RawPointer),
                ],
                return_convention: ComReturnConvention::HResult,
                results: vec![ProjectedComResult {
                    typ: ComType::RawPointer,
                    source: ResultSource::Param(3),
                    conversion: ResultConversion::DynamicIidAdoption,
                }],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::RestrictedActivation {
                    iid_param_index: 0,
                    context_param_index: 1,
                    null_param_index: 2,
                    output_param_index: 3,
                    context: 23,
                    allowed_iids: vec!["1cb9ad4c-dbfa-4c32-b178-c2f568a703b2".into()],
                },
                doc: None,
            },
            // FlagSelectedString
            ProjectedComMethod {
                name: "QueryStr".into(),
                vtable_index: 7,
                params: vec![
                    in_param("id", ComType::Primitive(ComPrimitive::U32)),
                    in_param("flag", ComType::Primitive(ComPrimitive::U32)),
                    ProjectedComParam {
                        name: "reserved".into(),
                        typ: ComType::ExactNullPointer,
                        direction: ComParamDirection::In,
                        surface_input: false,
                        surface_result: false,
                        nullable: true,
                    },
                    ProjectedComParam {
                        name: "buf".into(),
                        typ: ComType::PointerAlias {
                            namespace: "Tests.Com".into(),
                            name: "PWSTR".into(),
                            kind: PointerAliasKind::StringPointer(StringEncoding::Wide),
                        },
                        direction: ComParamDirection::OutStringBuffer,
                        surface_input: false,
                        surface_result: false,
                        nullable: true,
                    },
                    in_param("cch", ComType::Primitive(ComPrimitive::U32)),
                ],
                return_convention: ComReturnConvention::SemanticHResult,
                results: vec![ProjectedComResult {
                    typ: ComType::HResult,
                    source: ResultSource::DirectReturn,
                    conversion: ResultConversion::Value,
                }],
                string_buffer: Some(StringBufferPlan {
                    buffer_param_index: 3,
                    count_param_index: 4,
                    encoding: StringEncoding::Wide,
                    optional_param_indices: vec![4],
                }),
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::FlagSelectedString {
                    discriminator_param_index: 1,
                    reserved_null_param_index: 2,
                    buffer_param_index: 3,
                    capacity_param_index: 4,
                    string_flags: [1, 2],
                    validation_flag: 3,
                },
                doc: None,
            },
            // TwoCall byte buffer
            ProjectedComMethod {
                name: "GetData".into(),
                vtable_index: 8,
                params: vec![
                    ProjectedComParam {
                        name: "buf".into(),
                        typ: ComType::TypedBuffer {
                            element: Box::new(ComType::Primitive(ComPrimitive::U8)),
                        },
                        direction: ComParamDirection::CallerOutputBuffer,
                        surface_input: false,
                        surface_result: true,
                        nullable: false,
                    },
                    ProjectedComParam {
                        name: "cb".into(),
                        typ: ComType::Primitive(ComPrimitive::U32),
                        direction: ComParamDirection::InOut,
                        surface_input: false,
                        surface_result: false,
                        nullable: false,
                    },
                ],
                return_convention: ComReturnConvention::HResult,
                results: vec![ProjectedComResult {
                    typ: ComType::TypedBuffer {
                        element: Box::new(ComType::Primitive(ComPrimitive::U8)),
                    },
                    source: ResultSource::Param(0),
                    conversion: ResultConversion::Buffer,
                }],
                string_buffer: None,
                typed_buffers: vec![TypedBufferPlan {
                    buffer_param_index: 0,
                    element: ComType::Primitive(ComPrimitive::U8),
                    relation: TypedBufferRelation::CallerOutput {
                        capacity_param_index: 1,
                        actual_length_param_index: Some(1),
                        unit: BufferCountUnit::Bytes,
                        sizing: TypedBufferSizing::TwoCall { max_retries: 2 },
                    },
                }],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            // Parallel shared count
            ProjectedComMethod {
                name: "MapIds".into(),
                vtable_index: 9,
                params: vec![
                    ProjectedComParam {
                        name: "inputs".into(),
                        typ: ComType::TypedBuffer {
                            element: Box::new(ComType::Primitive(ComPrimitive::U32)),
                        },
                        direction: ComParamDirection::InputBuffer,
                        surface_input: true,
                        surface_result: false,
                        nullable: false,
                    },
                    ProjectedComParam {
                        name: "outputs".into(),
                        typ: ComType::TypedBuffer {
                            element: Box::new(ComType::Guid),
                        },
                        direction: ComParamDirection::CallerOutputBuffer,
                        surface_input: false,
                        surface_result: true,
                        nullable: false,
                    },
                    ProjectedComParam {
                        name: "count".into(),
                        typ: ComType::Primitive(ComPrimitive::U32),
                        direction: ComParamDirection::In,
                        surface_input: false,
                        surface_result: false,
                        nullable: false,
                    },
                ],
                return_convention: ComReturnConvention::HResult,
                results: vec![ProjectedComResult {
                    typ: ComType::TypedBuffer {
                        element: Box::new(ComType::Guid),
                    },
                    source: ResultSource::Param(1),
                    conversion: ResultConversion::PlainArray,
                }],
                string_buffer: None,
                typed_buffers: vec![
                    TypedBufferPlan {
                        buffer_param_index: 0,
                        element: ComType::Primitive(ComPrimitive::U32),
                        relation: TypedBufferRelation::Input {
                            count_param_index: 2,
                            actual_length_param_index: None,
                            unit: BufferCountUnit::Elements,
                        },
                    },
                    TypedBufferPlan {
                        buffer_param_index: 1,
                        element: ComType::Guid,
                        relation: TypedBufferRelation::CallerOutput {
                            capacity_param_index: 2,
                            actual_length_param_index: None,
                            unit: BufferCountUnit::Elements,
                            sizing: TypedBufferSizing::SingleCall,
                        },
                    },
                ],
                shared_counts: vec![SharedCountPlan::Parallel {
                    count_param_index: 2,
                    input_param_indices: vec![0],
                    output_param_indices: vec![1],
                }],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            // Keyword-named method & parameters
            ProjectedComMethod {
                name: "From".into(),
                vtable_index: 10,
                params: vec![
                    in_param("class", ComType::Primitive(ComPrimitive::I32)),
                    in_param("async", ComType::Primitive(ComPrimitive::Bool)),
                    in_param("type", ComType::Primitive(ComPrimitive::U32)),
                ],
                return_convention: ComReturnConvention::HResult,
                results: vec![],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
        ],
    );
    iface.referenced_enums = vec![ProjectedComEnum {
        namespace: "Tests.Com".into(),
        name: "MyFlags".into(),
        underlying: ComEnumUnderlying::U32,
        members: vec![
            ProjectedComEnumMember {
                name: "None".into(),
                value: ProjectedEnumValue::Unsigned(0),
            },
            ProjectedComEnumMember {
                name: "Read".into(),
                value: ProjectedEnumValue::Unsigned(1),
            },
        ],
    }];
    let flags = BTreeSet::from([("Tests.Com".to_string(), "MyFlags".to_string())]);
    let finalized = finalize_py_interface(&iface, &flags).unwrap();
    let rendered = render_py_com_interface(&finalized).unwrap();

    assert!(rendered.py.contains(".canonical_format_etc_result(0, 1)"));
    assert!(rendered.py.contains("take_owned_handle("));
    assert!(rendered.py.contains("DynComType.delete_object_handle()"));
    assert!(
        rendered
            .py
            .contains("def from_(self, class_: Any, async_: Any, type_: Any)")
    );
    assert!(
        rendered
            .pyi
            .contains("def take_bitmap(self) -> tuple[int, DynComOwnedHandle]: ...")
    );
    assert!(rendered.pyi.contains("def get_canonical_format_etc(self, in_fmt: DynComFormatEtc) -> tuple[int, DynComFormatEtc]: ..."));
    assert!(
        rendered
            .pyi
            .contains("def activate(self, interface_cls: type[_T]) -> _T: ...")
    );
    assert!(rendered.pyi.contains("def query_str(self, id: SupportsIndex, flag: Literal[1, 2], cch: SupportsIndex = ...) -> str: ..."));
    assert!(rendered.pyi.contains("def query_str(self, id: SupportsIndex, flag: Literal[3], cch: SupportsIndex = ...) -> bool: ..."));
    assert!(rendered.pyi.contains("def get_data(self) -> bytes: ..."));
    assert!(
        rendered
            .pyi
            .contains("def map_ids(self, inputs: _Buffer) -> list[WinGUID]: ...")
    );
    assert!(rendered.pyi.contains(
        "def from_(self, class_: SupportsIndex, async_: bool, type_: SupportsIndex) -> None: ..."
    ));

    let enum_file = rendered
        .extra_files
        .iter()
        .find(|(path, _)| path == "tests/com/my_flags.py")
        .map(|(_, content)| content.as_str())
        .expect("enum module emitted");
    assert!(enum_file.contains("class MyFlags(IntFlag, boundary=KEEP):"));
    assert!(enum_file.contains("None_ = 0"));

    let union_pyi = rendered
        .extra_files
        .iter()
        .find(|(path, _)| path == "tests/com/my_union.pyi")
        .map(|(_, content)| content.as_str())
        .expect("union stub emitted");
    assert!(union_pyi.contains("Literal[\"asInt\", \"asPtr\"]"));
}
