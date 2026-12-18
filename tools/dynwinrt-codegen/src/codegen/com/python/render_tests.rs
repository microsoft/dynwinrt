// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{BTreeMap, BTreeSet};

use super::super::super::ir::{
    ActivationPlan, BufferCountUnit, ComEnumUnderlying, ComParamDirection, ComPrimitive,
    ComReturnConvention, ComScalarRepr, ComType, CopyArguments, CopyResult,
    NativePodArchitectureLayout, NativePodField, NativePodFieldSemantics, NativePodFieldType,
    NativePodInitializer, NativePodLayout, NativePodScalar, NativeUnionArchitectureLayout,
    NativeUnionField, NativeUnionFieldType, NativeUnionLayout, OwnedHandleCleanup,
    PointerAliasKind, ProjectedBorrowedCopy, ProjectedBorrowedOperation, ProjectedBorrowedStorage,
    ProjectedComEnum, ProjectedComEnumMember, ProjectedComInterface, ProjectedComMethod,
    ProjectedComMethodKind, ProjectedComParam, ProjectedComResult, ProjectedEnumValue,
    ResultConversion, ResultSource, SafeArrayElement, SharedCountPlan, StringBufferPlan,
    StringEncoding, TypedBufferPlan, TypedBufferRelation, TypedBufferSizing,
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
        .find("is_strict_index(args[0])")
        .expect("int branch must use is_strict_index");
    assert!(
        bool_pos < int_pos,
        "bool branch MUST precede int branch in runtime dispatcher:\n{}",
        rendered.py
    );

    let pyi_bool = rendered
        .pyi
        .find("def set_value(self, value: bool, /) -> None: ...")
        .expect("bool positional-only overload stub");
    let pyi_int = rendered
        .pyi
        .find("def set_value(self, value: SupportsIndex, /) -> None: ...")
        .expect("int positional-only overload stub");
    assert!(
        pyi_bool < pyi_int,
        "bool @overload must precede int @overload"
    );

    // Verify at real Python runtime that `True` dispatches to the bool slot (4),
    // `1` and a `SupportsIndex`-only object dispatch to the i32 slot (3), and
    // keyword arguments are rejected matching the positional-only `.pyi` stub.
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
    def from_i32(v): return ('i32', int(v.__index__()))
    @staticmethod
    def from_bool(v): return ('bool', v)

m_root = types.ModuleType('dynwinrt')
m_root.WinGUID = _FakeGuid
m_root.DynWinRTValue = _FakeWinRTValue
m_com = types.ModuleType('dynwinrt.com')
m_com.DynComAllocation = object
m_com.DynComNativeStruct = object
m_com.DynComNativeStructArray = object
m_com.DynComNativeUnion = object
m_com.DynComOwnedHandle = object
m_com.DynComSinkHandle = object
m_com.from_winrt = lambda v: v
m_com.project_as = lambda v, cls: cls._from_com_native(v)
m_abi = types.ModuleType('dynwinrt.com.abi')
m_abi.DynComAsync = object
m_abi.DynComBorrowedCopyPlan = object
m_abi.DynComInterface = _FakeInterface
m_abi.DynComMethodHandle = _FakeMethodHandle
m_abi.DynComMethodSig = _FakeSig
m_abi.DynComType = _FakeType
m_abi.DynComValue = _FakeValue
m_abi.create_object_handle = lambda *a, **k: None
m_abi.create_sink_handle = lambda *a, **k: None
m_abi.projection_iid = lambda cls: cls.IID
m_abi.register_projection = lambda cls, iid: None
sys.modules['dynwinrt'] = m_root
sys.modules['dynwinrt.com'] = m_com
sys.modules['dynwinrt.com.abi'] = m_abi
m_root._require_runtime_contract = lambda lo, hi, caps: None
m_com.__path__ = ['../../bindings/py/python/dynwinrt/com']

class IndexOnly:
    def __init__(self, n): self._n = n
    def __index__(self): return self._n

from com.tests.com.i_bool_int_overload import IBoolIntOverload
obj = IBoolIntOverload._from_com_native(_FakeValue('obj', None))
obj.set_value(True)
obj.set_value(False)
obj.set_value(1)
obj.set_value(0)
obj.set_value(IndexOnly(99))
try:
    obj.set_value(value=1)
    raise AssertionError('keyword argument must be rejected for positional-only overload')
except TypeError:
    pass
assert calls == [
    (4, [('bool', True)]),
    (4, [('bool', False)]),
    (3, [('i32', 1)]),
    (3, [('i32', 0)]),
    (3, [('i32', 99)]),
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
fn copy_only_borrowed_storage_facade_renders_bounded_methods_and_no_unsafe_imports() {
    let mut iface = base_interface("IAudioRenderClient", Vec::new());
    iface.borrowed_storage = Some(ProjectedBorrowedStorage {
        copy: Some(ProjectedBorrowedCopy {
            descriptor: "{\"version\":2,\"id\":\"audio-render\"}".into(),
            operations: vec![
                ProjectedBorrowedOperation {
                    op: dynwinrt_com_contracts::OperationId::WriteFramesCopy,
                    arguments: CopyArguments::Bytes,
                    result: CopyResult::Void,
                },
                ProjectedBorrowedOperation {
                    op: dynwinrt_com_contracts::OperationId::WriteSilence,
                    arguments: CopyArguments::Frames,
                    result: CopyResult::Void,
                },
            ],
        }),
        context_effects: BTreeMap::new(),
        copy_only: true,
        evidence_dependencies: crate::contract_registry::EvidenceDependencies::default(),
    });
    let finalized = finalize_py_interface(&iface, &BTreeSet::new()).unwrap();
    let rendered = render_py_com_interface(&finalized).unwrap();

    assert!(
        rendered
            .py
            .contains("def write_frames_copy(self, data: Any) -> None:")
    );
    assert!(
        rendered
            .py
            .contains("def write_silence(self, frames: SupportsIndex) -> None:")
    );
    assert!(
        rendered
            .py
            .contains("_BORROWED_COPY_PLAN = LazyBorrowedCopyPlan(")
    );
    assert!(!rendered.py.contains(".add_method_at("));
    assert!(!rendered.py.contains("com.unsafe"));
    assert!(
        rendered
            .pyi
            .contains("def write_frames_copy(self, data: _Buffer) -> None: ...")
    );
    assert!(
        rendered
            .pyi
            .contains("def write_silence(self, frames: SupportsIndex) -> None: ...")
    );
    assert!(!rendered.pyi.contains("com.unsafe"));
}

#[test]
fn sink_and_context_effect_and_native_completion_render_from_ir() {
    let mut iface = base_interface(
        "ISampleSink",
        vec![
            ProjectedComMethod {
                name: "OnNotify".into(),
                vtable_index: 3,
                params: vec![
                    in_param(
                        "pszName",
                        ComType::PointerAlias {
                            namespace: "Windows.Win32.Foundation".into(),
                            name: "PWSTR".into(),
                            kind: PointerAliasKind::StringPointer(StringEncoding::Wide),
                        },
                    ),
                    in_param("riid", ComType::GuidPointer),
                ],
                return_convention: ComReturnConvention::HResult,
                results: vec![],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            ProjectedComMethod {
                name: "Compute".into(),
                vtable_index: 4,
                params: vec![
                    in_param("input", ComType::Primitive(ComPrimitive::I32)),
                    out_param("output", ComType::Primitive(ComPrimitive::U32)),
                ],
                return_convention: ComReturnConvention::HResult,
                results: vec![ProjectedComResult {
                    typ: ComType::Primitive(ComPrimitive::U32),
                    source: ResultSource::Param(1),
                    conversion: ResultConversion::Value,
                }],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            ProjectedComMethod {
                name: "OnDirect".into(),
                vtable_index: 5,
                params: vec![in_param("flag", ComType::Primitive(ComPrimitive::Bool))],
                return_convention: ComReturnConvention::Direct(ComType::Primitive(
                    ComPrimitive::I32,
                )),
                results: vec![ProjectedComResult {
                    typ: ComType::Primitive(ComPrimitive::I32),
                    source: ResultSource::DirectReturn,
                    conversion: ResultConversion::Value,
                }],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
        ],
    );
    iface.base_iids = vec!["11111111-2222-3333-4444-555555555555".into()];
    iface.sink = Some(crate::codegen::com::ir::ComSinkPlan {
        methods: vec![
            crate::codegen::com::ir::ProjectedComSinkMethod {
                vtable_index: 3,
                method_name: "OnNotify".into(),
                return_convention: crate::codegen::com::ir::ComSinkReturnConvention::HResult,
                output_count: 0,
            },
            crate::codegen::com::ir::ProjectedComSinkMethod {
                vtable_index: 4,
                method_name: "Compute".into(),
                return_convention: crate::codegen::com::ir::ComSinkReturnConvention::HResult,
                output_count: 1,
            },
            crate::codegen::com::ir::ProjectedComSinkMethod {
                vtable_index: 5,
                method_name: "OnDirect".into(),
                return_convention: crate::codegen::com::ir::ComSinkReturnConvention::Direct,
                output_count: 0,
            },
        ],
    });
    iface.borrowed_storage = Some(ProjectedBorrowedStorage {
        copy: None,
        context_effects: BTreeMap::from([(
            3usize,
            "{\"version\":1,\"effect\":\"audio-initialize\"}".into(),
        )]),
        copy_only: false,
        evidence_dependencies: crate::contract_registry::EvidenceDependencies::default(),
    });

    let finalized = finalize_py_interface(&iface, &BTreeSet::new()).unwrap();
    let rendered = render_py_com_interface(&finalized).unwrap();

    assert!(
        rendered
            .py
            .contains(".add_base_interface(WinGUID.parse('11111111-2222-3333-4444-555555555555'))")
    );
    assert!(rendered.py.contains(".with_context_effect("));
    assert!(rendered.py.contains("copy_callback_wide_string(_a[0])"));
    assert!(rendered.py.contains("copy_callback_guid(_a[1])"));
    assert!(
        rendered
            .py
            .contains("def implementation(cls, handlers: Any) -> ComImplementationDescriptor:")
    );
    assert!(rendered.py.contains(
        "def implement(cls, handlers: Any, *additional: ComImplementationDescriptor) -> Self:"
    ));
    assert!(rendered.py.contains("class ISampleSinkHandlers(Protocol):"));
    assert!(!rendered.py.contains("com.unsafe"));
    assert!(
        rendered
            .pyi
            .contains("class ISampleSinkHandlers(Protocol):")
    );
    assert!(
        rendered
            .pyi
            .contains("class _ISampleSinkHandlerMap(TypedDict):")
    );
    assert!(rendered.pyi.contains(
        "def on_notify(self, name: str | None, riid: WinGUID, /) -> SupportsIndex | None: ..."
    ));
    assert!(rendered.pyi.contains("def compute(self, input: int, /) -> SupportsIndex | tuple[SupportsIndex, SupportsIndex]: ..."));
    assert!(
        rendered
            .pyi
            .contains("def on_direct(self, flag: bool, /) -> SupportsIndex: ...")
    );
    assert!(!rendered.pyi.contains("com.unsafe"));

    let mut completion = crate::codegen::com::python::overloads::finalize_py_native_completion(
        crate::codegen::com::ir::ProjectedNativeCompletion {
            namespace: "Windows.Win32.Media.Audio",
            version: 1,
            kind: "audio-activation",
            library: "MMDevAPI.dll".into(),
            export: "ActivateAudioInterfaceAsync".into(),
            calling_convention: "system",
            has_this: false,
            start_parameters: vec![],
            handler: crate::codegen::com::ir::NativeCompletionHandler {
                iid: "41d949ab-9862-444a-80f6-c261334da5eb".into(),
                root: "IUnknown",
                slot: 3,
                input: "borrowed-operation",
                return_type: "hresult",
            },
            result: crate::codegen::com::ir::NativeCompletionResult {
                iid: "72a22d78-cde4-431d-b8cc-843a71199b6d".into(),
                root: "IUnknown",
                slot: 3,
                outputs: vec![],
                return_type: "hresult",
            },
            allowed_targets: vec!["1cb9ad4c-dbfa-4c32-b178-c2f568a703b2".into()],
        },
    );
    assert_eq!(completion.function_name, "activate_audio_interface_async");
    completion.function_name = "renamed_activation".into();
    let comp_rendered =
        crate::codegen::com::python::render::render_py_native_completion(&completion).unwrap();
    assert!(comp_rendered.py.contains("def renamed_activation("));
    assert!(comp_rendered.pyi.contains("def renamed_activation("));
    assert!(comp_rendered.pyi.contains("asyncio.Future[_T]"));
    assert!(!comp_rendered.py.contains("com.unsafe"));
    assert!(!comp_rendered.pyi.contains("com.unsafe"));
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
                semantics: NativePodFieldSemantics::Scalar,
            },
            NativePodField {
                name: "val".into(),
                offset: 4,
                count: 1,
                typ: NativePodFieldType::Scalar(NativePodScalar::I32),
                semantics: NativePodFieldSemantics::Scalar,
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
        nested_pods: Vec::new(),
        referenced_enums: Vec::new(),
    };
    let union_arch = NativeUnionArchitectureLayout {
        size: 8,
        alignment: 8,
        fields: vec![
            NativeUnionField {
                name: "asInt".into(),
                count: 1,
                typ: NativeUnionFieldType::Scalar(NativePodScalar::I64),
                semantics: NativePodFieldSemantics::Scalar,
            },
            NativeUnionField {
                name: "asPtr".into(),
                count: 1,
                typ: NativeUnionFieldType::Pointer,
                semantics: NativePodFieldSemantics::Pointer,
            },
        ],
    };
    let union_layout = NativeUnionLayout {
        namespace: "Tests.Com".into(),
        name: "MyUnion".into(),
        x86: union_arch.clone(),
        x64: union_arch.clone(),
        arm64: union_arch,
        nested_pods: Vec::new(),
        referenced_enums: Vec::new(),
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
            .contains("def take_bitmap(self) -> tuple[int, DynComOwnedHandle[HBITMAP]]: ...")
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

#[test]
fn dispatch_invoke_consumes_w7_3_result_and_excep_info_without_double_unwrap() {
    let iface = base_interface(
        "IFakeDispatch",
        vec![ProjectedComMethod {
            name: "Invoke".into(),
            vtable_index: 6,
            params: vec![
                in_param("dispIdMember", ComType::Primitive(ComPrimitive::I32)),
                in_param("riid", ComType::GuidPointer),
                in_param("lcid", ComType::Primitive(ComPrimitive::U32)),
                in_param("wFlags", ComType::Primitive(ComPrimitive::U16)),
                in_param("pDispParams", ComType::DispatchParams),
                ProjectedComParam {
                    name: "pVarResult".into(),
                    typ: ComType::Variant,
                    direction: ComParamDirection::OptionalOut,
                    surface_input: false,
                    surface_result: true,
                    nullable: false,
                },
                ProjectedComParam {
                    name: "pExcepInfo".into(),
                    typ: ComType::ExcepInfo,
                    direction: ComParamDirection::OptionalOut,
                    surface_input: false,
                    surface_result: false,
                    nullable: false,
                },
                ProjectedComParam {
                    name: "puArgErr".into(),
                    typ: ComType::Primitive(ComPrimitive::U32),
                    direction: ComParamDirection::OptionalOut,
                    surface_input: false,
                    surface_result: false,
                    nullable: false,
                },
            ],
            return_convention: ComReturnConvention::DispatchInvokeHResult,
            results: vec![ProjectedComResult {
                typ: ComType::Variant,
                source: ResultSource::Param(5),
                conversion: ResultConversion::Variant,
            }],
            string_buffer: None,
            typed_buffers: vec![],
            shared_counts: vec![],
            kind: ProjectedComMethodKind::DispatchInvoke {
                result_param_index: 5,
                excep_info_param_index: 6,
                arg_err_param_index: 7,
            },
            doc: None,
        }],
    );

    let finalized = finalize_py_interface(&iface, &BTreeSet::new()).unwrap();
    let rendered = render_py_com_interface(&finalized).unwrap();

    assert!(
        rendered
            .py
            .contains("with (_s_IFakeDispatch[6] or _m_IFakeDispatch(6)).invoke_dispatch("),
        "IDispatch::Invoke must scope DynComDispatchInvokeResult with `with`:\n{}",
        rendered.py
    );
    assert!(
        rendered.py.contains("return _call.take_result()"),
        "IDispatch::Invoke must return _call.take_result() directly without double-unwrap:\n{}",
        rendered.py
    );
    assert!(
        !rendered.py.contains("take_variant()"),
        "IDispatch::Invoke must NOT double-unwrap DynComVariant:\n{}",
        rendered.py
    );
    assert!(
        !rendered.py.contains("if not isinstance(result, bool):"),
        "IDispatch::Invoke must not emit redundant pyright-flagged isinstance checks:\n{}",
        rendered.py
    );

    let tmp = std::env::temp_dir().join(format!(
        "dynwinrt-py-dispatch-invoke-{}",
        std::process::id()
    ));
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
    std::fs::write(pkg.join("i_fake_dispatch.py"), &rendered.py).unwrap();

    let script = r#"
import sys, types

class _FakeVariant:
    """Matches W7-3 DynComVariant (intentionally has NO .take_variant() method)."""
    def __init__(self, v): self.value = v

class _FakeExcepInfo:
    """Matches W7-3 DynComExcepInfo (intentionally has NO .take_excep_info() method)."""
    def __init__(self, description): self.description = description

class _FakeDispatchInvokeResult:
    def __init__(self, hresult, result=None, excep_info=None, arg_err=None, finalization_error=None):
        self.hresult = hresult
        self._result = result
        self._excep_info = excep_info
        self.arg_err = arg_err
        self.finalization_error = finalization_error
        self.released = False
    def take_result(self):
        v, self._result = self._result, None
        return v
    def take_excep_info(self):
        e, self._excep_info = self._excep_info, None
        return e
    def __enter__(self): return self
    def __exit__(self, et, ev, tb):
        self.released = True
        return False

next_results = []
class _FakeGuid:
    @staticmethod
    def parse(s): return s
class _FakeWinRTValue: pass
class _FakeMethodHandle:
    def invoke_dispatch(self, obj, args): return next_results.pop(0)
class _FakeInterface:
    @staticmethod
    def register_iunknown(name, iid): return _FakeInterface()
    def add_method_at(self, slot, name, sig): return self
    def method(self, slot): return _FakeMethodHandle()
class _FakeSig:
    def add_in(self, t): return self
    def add_optional_out(self, t): return self
    def capture_dispatch_invoke_hresult(self): return self
class _FakeType:
    @staticmethod
    def i32(): return 'i32'
    @staticmethod
    def u32(): return 'u32'
    @staticmethod
    def u16(): return 'u16'
    @staticmethod
    def refguid(): return 'refguid'
    @staticmethod
    def dispatch_params(): return 'dp'
    @staticmethod
    def variant(): return 'var'
    @staticmethod
    def excep_info(): return 'ex'
class _FakeValue:
    def cast(self, iid): return self
    @staticmethod
    def from_i32(v): return v
    @staticmethod
    def from_u32(v): return v
    @staticmethod
    def from_u16(v): return v
    @staticmethod
    def from_refguid(v): return v
    @staticmethod
    def from_dispatch_params(v): return v
    @staticmethod
    def from_bool(v):
        if not isinstance(v, bool):
            raise TypeError('must be bool')
        return v

m_root = types.ModuleType('dynwinrt')
m_root.WinGUID = _FakeGuid
m_root.DynWinRTValue = _FakeWinRTValue
m_com = types.ModuleType('dynwinrt.com')
m_com.DynComAllocation = object
m_com.DynComNativeStruct = object
m_com.DynComNativeStructArray = object
m_com.DynComNativeUnion = object
m_com.DynComOwnedHandle = object
m_com.DynComSinkHandle = object
m_com.from_winrt = lambda v: v
m_com.project_as = lambda v, cls: cls._from_com_native(v)
m_abi = types.ModuleType('dynwinrt.com.abi')
m_abi.DynComAsync = object
m_abi.DynComBorrowedCopyPlan = object
m_abi.DynComInterface = _FakeInterface
m_abi.DynComMethodHandle = _FakeMethodHandle
m_abi.DynComMethodSig = _FakeSig
m_abi.DynComType = _FakeType
m_abi.DynComValue = _FakeValue
m_abi.create_object_handle = lambda *a, **k: None
m_abi.create_sink_handle = lambda *a, **k: None
m_abi.projection_iid = lambda cls: cls.IID
m_abi.register_projection = lambda cls, iid: None
sys.modules['dynwinrt'] = m_root
sys.modules['dynwinrt.com'] = m_com
sys.modules['dynwinrt.com.abi'] = m_abi
m_root._require_runtime_contract = lambda lo, hi, caps: None
m_com.__path__ = ['../../bindings/py/python/dynwinrt/com']

from com.tests.com.i_fake_dispatch import IFakeDispatch
disp = IFakeDispatch._from_com_native(_FakeValue())

# 1. Success returning DynComVariant directly (no double-unwrap)
expected_var = _FakeVariant('msxml6-ok')
call_ok = _FakeDispatchInvokeResult(0, result=expected_var)
next_results.append(call_ok)
got = disp.invoke(1, '00000000-0000-0000-0000-000000000000', 0, 1, object())
assert got is expected_var
assert call_ok.released is True

# 2. Success returning None
call_none = _FakeDispatchInvokeResult(0, result=None)
next_results.append(call_none)
assert disp.invoke(1, '00000000-0000-0000-0000-000000000000', 0, 1, object(), result=False) is None
assert call_none.released is True

# 3. Failure with DynComExcepInfo + arg_err + finalization_error (no double-unwrap)
excep = _FakeExcepInfo('xml parse error')
call_err = _FakeDispatchInvokeResult(
    -2147352567,
    excep_info=excep,
    arg_err=2,
    finalization_error='deferred boom',
)
next_results.append(call_err)
try:
    disp.invoke(1, '00000000-0000-0000-0000-000000000000', 0, 1, object())
    raise AssertionError('expected OSError')
except OSError as err:
    assert err.winerror == -2147352567
    assert getattr(err, 'hresult') == -2147352567
    assert getattr(err, 'excep_info') is excep
    assert getattr(err, 'arg_err') == 2
    assert 'xml parse error' in str(err)
    assert isinstance(err.__cause__, RuntimeError)
    assert 'deferred boom' in str(err.__cause__)
assert call_err.released is True
"#;
    let output = std::process::Command::new("python")
        .env("PYTHONPATH", &tmp)
        .args(["-c", script])
        .output();
    let _ = std::fs::remove_dir_all(&tmp);
    if let Ok(output) = output {
        assert!(
            output.status.success(),
            "Python IDispatch::Invoke W7-3 contract check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn interface_safearray_uses_keyword_only_interface_iid() {
    let typ = ComType::SafeArray {
        element: SafeArrayElement::Interface { iid: [0u8; 16] },
    };
    let rendered = super::super::types::abi_type_py(&typ);
    assert!(
        rendered.contains("interface_iid=WinGUID.parse("),
        "DynComType.safe_array must pass interface_iid as keyword argument: {rendered}"
    );
    let nullable = super::super::types::safe_array_abi_type_py(
        SafeArrayElement::Interface { iid: [0u8; 16] },
        true,
    );
    assert!(
        nullable.contains("interface_iid=WinGUID.parse(") && nullable.contains("nullable=True"),
        "nullable interface SAFEARRAY must pass keyword arguments: {nullable}"
    );
}

#[test]
fn native_pod_create_array_accepts_supports_index_and_rejects_bool_at_runtime() {
    let pod_arch = NativePodArchitectureLayout {
        size: 8,
        alignment: 4,
        fields: vec![
            NativePodField {
                name: "x".into(),
                offset: 0,
                count: 1,
                typ: NativePodFieldType::Scalar(NativePodScalar::I32),
                semantics: NativePodFieldSemantics::Scalar,
            },
            NativePodField {
                name: "y".into(),
                offset: 4,
                count: 1,
                typ: NativePodFieldType::Scalar(NativePodScalar::I32),
                semantics: NativePodFieldSemantics::Scalar,
            },
        ],
    };
    let pod_layout = NativePodLayout {
        namespace: "Tests.Com".into(),
        name: "MyPoint".into(),
        initializers: vec![],
        x86: pod_arch.clone(),
        x64: pod_arch.clone(),
        arm64: pod_arch,
        nested_pods: Vec::new(),
        referenced_enums: Vec::new(),
    };
    let pod_py = super::render_native_pod_py(&pod_layout);
    assert!(
        pod_py.contains("isinstance(count_or_data, _DynWinRtSupportsIndex)")
            && pod_py.contains("_dynwinrt_operator.index(count_or_data)"),
        "create_my_point_array must check aliased SupportsIndex and convert via aliased operator.index:\n{pod_py}"
    );

    let tmp = std::env::temp_dir().join(format!(
        "dynwinrt-py-pod-supports-index-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(tmp.join("my_point.py"), &pod_py).unwrap();

    let script = r#"
import sys, types

events = []
class _FakeStruct:
    def __init__(self, desc): self.desc = desc; events.append(('struct_new', desc))
    def assert_layout(self, desc):
        if self.desc != desc: raise TypeError('layout mismatch')
    @staticmethod
    def from_bytes(desc, data): events.append(('struct_bytes', data)); return _FakeStruct(desc)

class _FakeStructArray:
    def __init__(self, desc, count):
        assert type(count) is int
        self.desc = desc
        self.count = count
        events.append(('arr_count', count))
    def assert_layout(self, desc):
        if self.desc != desc: raise TypeError('layout mismatch')
    def __len__(self): return self.count
    @staticmethod
    def from_bytes(desc, data):
        events.append(('arr_bytes', bytes(data)))
        return _FakeStructArray(desc, len(data) // 8)

m_com = types.ModuleType('dynwinrt.com')
m_com.DynComNativeStruct = _FakeStruct
m_com.DynComNativeStructArray = _FakeStructArray
sys.modules['dynwinrt'] = types.ModuleType('dynwinrt')
sys.modules['dynwinrt.com'] = m_com

class IndexOnly:
    def __init__(self, n): self._n = n
    def __index__(self): return self._n

from my_point import create_my_point_array
arr_idx = create_my_point_array(IndexOnly(3))
assert len(arr_idx) == 3
arr_int = create_my_point_array(2)
assert len(arr_int) == 2
arr_bytes = create_my_point_array(b'\x00' * 16)
assert len(arr_bytes) == 2
try:
    create_my_point_array(True)
    raise AssertionError('bool must be rejected')
except TypeError:
    pass
assert ('arr_count', 3) in events
assert ('arr_count', 2) in events
assert ('arr_bytes', b'\x00' * 16) in events
"#;
    let output = std::process::Command::new("python")
        .env("PYTHONPATH", &tmp)
        .args(["-c", script])
        .output();
    let _ = std::fs::remove_dir_all(&tmp);
    if let Ok(output) = output {
        assert!(
            output.status.success(),
            "Python create_*_array SupportsIndex check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn shared_count_parallel_with_native_pod_input_uses_len_and_unpacks_pod_output() {
    let pod_arch = NativePodArchitectureLayout {
        size: 8,
        alignment: 4,
        fields: vec![
            NativePodField {
                name: "x".into(),
                offset: 0,
                count: 1,
                typ: NativePodFieldType::Scalar(NativePodScalar::I32),
                semantics: NativePodFieldSemantics::Scalar,
            },
            NativePodField {
                name: "y".into(),
                offset: 4,
                count: 1,
                typ: NativePodFieldType::Scalar(NativePodScalar::I32),
                semantics: NativePodFieldSemantics::Scalar,
            },
        ],
    };
    let pod_layout = NativePodLayout {
        namespace: "Tests.Com".into(),
        name: "MyPod".into(),
        initializers: vec![],
        x86: pod_arch.clone(),
        x64: pod_arch.clone(),
        arm64: pod_arch,
        nested_pods: Vec::new(),
        referenced_enums: Vec::new(),
    };

    let make_parallel = |name: &str, slot: usize, nullable_input: bool| ProjectedComMethod {
        name: name.into(),
        vtable_index: slot,
        params: vec![
            ProjectedComParam {
                name: "inputs".into(),
                typ: ComType::TypedBuffer {
                    element: Box::new(ComType::NativePod {
                        layout: pod_layout.clone(),
                    }),
                },
                direction: ComParamDirection::InputBuffer,
                surface_input: true,
                surface_result: false,
                nullable: nullable_input,
            },
            ProjectedComParam {
                name: "outputs".into(),
                typ: ComType::TypedBuffer {
                    element: Box::new(ComType::NativePod {
                        layout: pod_layout.clone(),
                    }),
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
                element: Box::new(ComType::NativePod {
                    layout: pod_layout.clone(),
                }),
            },
            source: ResultSource::Param(1),
            conversion: ResultConversion::PlainArray,
        }],
        string_buffer: None,
        typed_buffers: vec![
            TypedBufferPlan {
                buffer_param_index: 0,
                element: ComType::NativePod {
                    layout: pod_layout.clone(),
                },
                relation: TypedBufferRelation::Input {
                    count_param_index: 2,
                    actual_length_param_index: None,
                    unit: BufferCountUnit::Elements,
                },
            },
            TypedBufferPlan {
                buffer_param_index: 1,
                element: ComType::NativePod {
                    layout: pod_layout.clone(),
                },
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
    };

    let iface = base_interface(
        "IPodParallel",
        vec![
            make_parallel("TransformPods", 3, false),
            make_parallel("TransformOptionalPods", 4, true),
        ],
    );
    let finalized = finalize_py_interface(&iface, &BTreeSet::new()).unwrap();
    let rendered = render_py_com_interface(&finalized).unwrap();

    assert!(
        rendered
            .py
            .contains("_shared_count_2 = native_struct_array_len(inputs)"),
        "NativePod parallel input must compute count via native_struct_array_len(inputs):\n{}",
        rendered.py
    );
    assert!(
        rendered.py.contains(
            "_shared_count_2 = (0 if inputs is None else native_struct_array_len(inputs))"
        ),
        "Nullable NativePod parallel input must guard None before native_struct_array_len(inputs):\n{}",
        rendered.py
    );
    assert!(
        !rendered.py.contains(".buffer_count()"),
        "NativePod parallel input must NOT call .buffer_count():\n{}",
        rendered.py
    );
    assert!(
        rendered.py.contains(
            "DynComValue.from_caller_output_buffer(DynComType.native_struct(NATIVE_LAYOUT_MyPod), _shared_count_2)"
        ),
        "NativePod parallel output must allocate caller output buffer with native_struct layout:\n{}",
        rendered.py
    );
    assert!(
        rendered
            .py
            .contains("unpack_native_struct_list(_out, NATIVE_LAYOUT_MyPod, MyPod)"),
        "NativePod PlainArray output must unpack via unpack_native_struct_list:\n{}",
        rendered.py
    );

    // Execute generated module under Python using a NativeStructArray wrapper
    // whose DynComValue raises TypeError on .buffer_count() (matching bindings/py).
    let tmp = std::env::temp_dir().join(format!("dynwinrt-py-pod-parallel-{}", std::process::id()));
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
    for (rel, content) in &rendered.extra_files {
        if rel.ends_with(".py") {
            let full = tmp.join("com").join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
        }
    }
    std::fs::write(pkg.join("i_pod_parallel.py"), &rendered.py).unwrap();

    let script = r#"
import sys, types

recorded = []
class _FakeGuid:
    @staticmethod
    def parse(s): return s
class _FakeWinRTValue: pass
class _FakeStruct:
    def __init__(self, idx, desc=None): self.idx = idx; self.desc = desc
    def assert_layout(self, desc):
        if self.desc is not None and self.desc != desc: raise TypeError('layout mismatch')
    def clone(self): return _FakeStruct(self.idx, self.desc)
class _FakeStructArray:
    def __init__(self, desc, count):
        self.desc = desc
        self._items = [_FakeStruct(i, desc) for i in range(count)]
    def assert_layout(self, desc):
        if self.desc != desc: raise TypeError('layout mismatch')
    def __len__(self): return len(self._items)
    def __getitem__(self, i): return self._items[i]
    def __enter__(self): return self
    def __exit__(self, et, ev, tb): return False
    @staticmethod
    def from_bytes(desc, data): return _FakeStructArray(desc, len(data) // 8)
class _FakeMethodHandle:
    def __init__(self, slot): self.slot = slot
    def invoke(self, obj, args):
        recorded.append((self.slot, args[0].kind, args[1].count))
        return _FakeValue('out_buf', count=args[1].count)
class _FakeInterface:
    @staticmethod
    def register_iunknown(name, iid): return _FakeInterface()
    def add_method_at(self, slot, name, sig): return self
    def method(self, slot): return _FakeMethodHandle(slot)
class _FakeSig:
    def add_input_buffer(self, *a, **kw): return self
    def add_caller_output_buffer(self, *a, **kw): return self
    def add_in(self, *a, **kw): return self
class _FakeType:
    @staticmethod
    def native_struct(desc): return ('struct', desc)
    @staticmethod
    def u32(): return 'u32'
class _FakeValue:
    def __init__(self, kind, count=0): self.kind, self.count = kind, count
    def cast(self, iid): return self
    def buffer_count(self):
        if self.kind == 'NativeStructArray':
            raise TypeError('DynComValue of kind NativeStructArray is not a COM buffer')
        return self.count
    def to_native_struct_array(self, desc):
        return _FakeStructArray(desc, self.count)
    @staticmethod
    def from_native_struct_array(arr):
        return _FakeValue('NativeStructArray', count=len(arr))
    @staticmethod
    def null_buffer():
        return _FakeValue('NullBuffer', count=0)
    @staticmethod
    def from_caller_output_buffer(typ, count):
        return _FakeValue('CallerOutput', count=count)

m_root = types.ModuleType('dynwinrt')
m_root.WinGUID = _FakeGuid
m_root.DynWinRTValue = _FakeWinRTValue
m_com = types.ModuleType('dynwinrt.com')
m_com.DynComAllocation = object
m_com.DynComNativeStruct = _FakeStruct
m_com.DynComNativeStructArray = _FakeStructArray
m_com.DynComNativeUnion = object
m_com.DynComOwnedHandle = object
m_com.DynComSinkHandle = object
m_com.from_winrt = lambda v: v
m_com.project_as = lambda v, cls: cls._from_com_native(v)
m_abi = types.ModuleType('dynwinrt.com.abi')
m_abi.DynComAsync = object
m_abi.DynComBorrowedCopyPlan = object
m_abi.DynComInterface = _FakeInterface
m_abi.DynComMethodHandle = _FakeMethodHandle
m_abi.DynComMethodSig = _FakeSig
m_abi.DynComType = _FakeType
m_abi.DynComValue = _FakeValue
m_abi.create_object_handle = lambda *a, **k: None
m_abi.create_sink_handle = lambda *a, **k: None
m_abi.projection_iid = lambda cls: cls.IID
m_abi.register_projection = lambda cls, iid: None
sys.modules['dynwinrt'] = m_root
sys.modules['dynwinrt.com'] = m_com
sys.modules['dynwinrt.com.abi'] = m_abi
m_root._require_runtime_contract = lambda lo, hi, caps: None
m_com.__path__ = ['../../bindings/py/python/dynwinrt/com']

from com.tests.com.i_pod_parallel import IPodParallel, MyPod, create_my_pod_array
obj = IPodParallel._from_com_native(_FakeValue('obj'))
res = obj.transform_pods(create_my_pod_array(3))
assert len(res) == 3 and all(isinstance(x, MyPod) and isinstance(x.native_struct, _FakeStruct) for x in res)
res_none = obj.transform_optional_pods(None)
assert res_none == []
assert recorded == [(3, 'NativeStructArray', 3), (4, 'NullBuffer', 0)], f'unexpected: {recorded}'
"#;
    let output = std::process::Command::new("python")
        .env("PYTHONPATH", &tmp)
        .args(["-c", script])
        .output();
    let _ = std::fs::remove_dir_all(&tmp);
    if let Ok(output) = output {
        assert!(
            output.status.success(),
            "Python SharedCountPlan::Parallel NativePod check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn flag_selected_string_derives_identifier_param_when_not_at_index_zero() {
    let iface = base_interface(
        "IFlagOrder",
        vec![ProjectedComMethod {
            name: "QueryStr".into(),
            vtable_index: 3,
            params: vec![
                in_param("flag", ComType::Primitive(ComPrimitive::U32)),
                in_param("itemId", ComType::Primitive(ComPrimitive::U32)),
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
                discriminator_param_index: 0,
                reserved_null_param_index: 2,
                buffer_param_index: 3,
                capacity_param_index: 4,
                string_flags: [1, 2],
                validation_flag: 3,
            },
            doc: None,
        }],
    );

    let finalized = finalize_py_interface(&iface, &BTreeSet::new()).unwrap();
    let rendered = render_py_com_interface(&finalized).unwrap();
    assert!(
        rendered
            .py
            .contains("def query_str(self, item_id: Any, flag: SupportsIndex, cch: SupportsIndex = 260) -> str | bool:"),
        "expected derived identifier `item_id`, not duplicate `flag`:\n{}",
        rendered.py
    );
    assert!(
        rendered.pyi.contains(
            "def query_str(self, item_id: SupportsIndex, flag: Literal[1, 2], cch: SupportsIndex = ...) -> str: ..."
        ),
        "expected matching stub signature:\n{}",
        rendered.pyi
    );
}

#[test]
fn shared_count_parallel_with_param_named_len_does_not_shadow_builtin_len() {
    let pod_arch = NativePodArchitectureLayout {
        size: 8,
        alignment: 4,
        fields: vec![
            NativePodField {
                name: "x".into(),
                offset: 0,
                count: 1,
                typ: NativePodFieldType::Scalar(NativePodScalar::I32),
                semantics: NativePodFieldSemantics::Scalar,
            },
            NativePodField {
                name: "y".into(),
                offset: 4,
                count: 1,
                typ: NativePodFieldType::Scalar(NativePodScalar::I32),
                semantics: NativePodFieldSemantics::Scalar,
            },
        ],
    };
    let pod_layout = NativePodLayout {
        namespace: "Tests.Com".into(),
        name: "LenPod".into(),
        initializers: vec![],
        x86: pod_arch.clone(),
        x64: pod_arch.clone(),
        arm64: pod_arch,
        nested_pods: Vec::new(),
        referenced_enums: Vec::new(),
    };

    let iface = base_interface(
        "IPodLenShadow",
        vec![ProjectedComMethod {
            name: "CopyPods".into(),
            vtable_index: 3,
            params: vec![
                ProjectedComParam {
                    name: "inputs".into(),
                    typ: ComType::TypedBuffer {
                        element: Box::new(ComType::NativePod {
                            layout: pod_layout.clone(),
                        }),
                    },
                    direction: ComParamDirection::InputBuffer,
                    surface_input: true,
                    surface_result: false,
                    nullable: false,
                },
                ProjectedComParam {
                    name: "outputs".into(),
                    typ: ComType::TypedBuffer {
                        element: Box::new(ComType::NativePod {
                            layout: pod_layout.clone(),
                        }),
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
                // Visible parameter whose normalized Python name is literally `len`!
                in_param("dwLen", ComType::Primitive(ComPrimitive::U32)),
            ],
            return_convention: ComReturnConvention::HResult,
            results: vec![ProjectedComResult {
                typ: ComType::TypedBuffer {
                    element: Box::new(ComType::NativePod {
                        layout: pod_layout.clone(),
                    }),
                },
                source: ResultSource::Param(1),
                conversion: ResultConversion::PlainArray,
            }],
            string_buffer: None,
            typed_buffers: vec![
                TypedBufferPlan {
                    buffer_param_index: 0,
                    element: ComType::NativePod {
                        layout: pod_layout.clone(),
                    },
                    relation: TypedBufferRelation::Input {
                        count_param_index: 2,
                        actual_length_param_index: None,
                        unit: BufferCountUnit::Elements,
                    },
                },
                TypedBufferPlan {
                    buffer_param_index: 1,
                    element: ComType::NativePod {
                        layout: pod_layout.clone(),
                    },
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
        }],
    );

    let finalized = finalize_py_interface(&iface, &BTreeSet::new()).unwrap();
    let rendered = render_py_com_interface(&finalized).unwrap();
    assert!(
        rendered
            .py
            .contains("def copy_pods(self, inputs: Any, len: Any) -> Any:"),
        "public parameter name `len` must be preserved:\n{}",
        rendered.py
    );
    assert!(
        rendered
            .py
            .contains("_shared_count_2 = native_struct_array_len(inputs)"),
        "must call native_struct_array_len(inputs) instead of bare len(...):\n{}",
        rendered.py
    );

    let tmp =
        std::env::temp_dir().join(format!("dynwinrt-py-pod-len-shadow-{}", std::process::id()));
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
    for (rel, content) in &rendered.extra_files {
        if rel.ends_with(".py") {
            let full = tmp.join("com").join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
        }
    }
    std::fs::write(pkg.join("i_pod_len_shadow.py"), &rendered.py).unwrap();

    let script = r#"
import sys, types

seen = []
class _FakeGuid:
    @staticmethod
    def parse(s): return s
class _FakeWinRTValue: pass
class _FakeStruct:
    def __init__(self, idx, desc=None): self.idx = idx; self.desc = desc
    def assert_layout(self, desc):
        if self.desc is not None and self.desc != desc: raise TypeError('layout mismatch')
    def clone(self): return _FakeStruct(self.idx, self.desc)
class _FakeStructArray:
    def __init__(self, desc, count):
        self.desc = desc
        self._items = [_FakeStruct(i, desc) for i in range(count)]
    def assert_layout(self, desc):
        if self.desc != desc: raise TypeError('layout mismatch')
    def __len__(self): return len(self._items)
    def __getitem__(self, i): return self._items[i]
    def __enter__(self): return self
    def __exit__(self, et, ev, tb): return False
    @staticmethod
    def from_bytes(desc, data): return _FakeStructArray(desc, len(data) // 8)
class _FakeMethodHandle:
    def invoke(self, obj, args):
        seen.append((args[0].kind, args[1].count, args[2].count))
        return _FakeValue('out', count=args[1].count)
class _FakeInterface:
    @staticmethod
    def register_iunknown(name, iid): return _FakeInterface()
    def add_method_at(self, slot, name, sig): return self
    def method(self, slot): return _FakeMethodHandle()
class _FakeSig:
    def add_input_buffer(self, *a, **kw): return self
    def add_caller_output_buffer(self, *a, **kw): return self
    def add_in(self, *a, **kw): return self
class _FakeType:
    @staticmethod
    def native_struct(desc): return ('struct', desc)
    @staticmethod
    def u32(): return 'u32'
class _FakeValue:
    def __init__(self, kind, count=0): self.kind, self.count = kind, count
    def cast(self, iid): return self
    def to_native_struct_array(self, desc): return _FakeStructArray(desc, self.count)
    @staticmethod
    def from_native_struct_array(arr): return _FakeValue('NativeStructArray', count=len(arr))
    @staticmethod
    def from_caller_output_buffer(typ, count): return _FakeValue('CallerOutput', count=count)
    @staticmethod
    def from_u32(v): return _FakeValue('u32', count=int(v))

m_root = types.ModuleType('dynwinrt')
m_root.WinGUID = _FakeGuid
m_root.DynWinRTValue = _FakeWinRTValue
m_com = types.ModuleType('dynwinrt.com')
m_com.DynComAllocation = object
m_com.DynComNativeStruct = _FakeStruct
m_com.DynComNativeStructArray = _FakeStructArray
m_com.DynComNativeUnion = object
m_com.DynComOwnedHandle = object
m_com.DynComSinkHandle = object
m_com.from_winrt = lambda v: v
m_com.project_as = lambda v, cls: cls._from_com_native(v)
m_abi = types.ModuleType('dynwinrt.com.abi')
m_abi.DynComAsync = object
m_abi.DynComBorrowedCopyPlan = object
m_abi.DynComInterface = _FakeInterface
m_abi.DynComMethodHandle = _FakeMethodHandle
m_abi.DynComMethodSig = _FakeSig
m_abi.DynComType = _FakeType
m_abi.DynComValue = _FakeValue
m_abi.create_object_handle = lambda *a, **k: None
m_abi.create_sink_handle = lambda *a, **k: None
m_abi.projection_iid = lambda cls: cls.IID
m_abi.register_projection = lambda cls, iid: None
sys.modules['dynwinrt'] = m_root
sys.modules['dynwinrt.com'] = m_com
sys.modules['dynwinrt.com.abi'] = m_abi
m_root._require_runtime_contract = lambda lo, hi, caps: None
m_com.__path__ = ['../../bindings/py/python/dynwinrt/com']

from com.tests.com.i_pod_len_shadow import IPodLenShadow, create_len_pod_array
obj = IPodLenShadow._from_com_native(_FakeValue('obj'))
res = obj.copy_pods(create_len_pod_array(4), len=99)
assert len(res) == 4
assert seen == [('NativeStructArray', 4, 99)], f'unexpected: {seen}'
"#;
    let output = std::process::Command::new("python")
        .env("PYTHONPATH", &tmp)
        .args(["-c", script])
        .output();
    let _ = std::fs::remove_dir_all(&tmp);
    if let Ok(output) = output {
        assert!(
            output.status.success(),
            "Python SharedCountPlan::Parallel parameter `len` shadow test failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn native_pod_named_operator_or_supports_index_does_not_shadow_imports() {
    let pod_arch = NativePodArchitectureLayout {
        size: 8,
        alignment: 4,
        fields: vec![
            NativePodField {
                name: "a".into(),
                offset: 0,
                count: 1,
                typ: NativePodFieldType::Scalar(NativePodScalar::I32),
                semantics: NativePodFieldSemantics::Scalar,
            },
            NativePodField {
                name: "b".into(),
                offset: 4,
                count: 1,
                typ: NativePodFieldType::Scalar(NativePodScalar::I32),
                semantics: NativePodFieldSemantics::Scalar,
            },
        ],
    };

    let tmp = std::env::temp_dir().join(format!(
        "dynwinrt-py-pod-shadow-imports-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    for (name, mod_file) in [
        ("operator", "pod_operator.py"),
        ("SupportsIndex", "pod_supports_index.py"),
    ] {
        let layout = NativePodLayout {
            namespace: "Tests.Com".into(),
            name: name.into(),
            initializers: vec![],
            x86: pod_arch.clone(),
            x64: pod_arch.clone(),
            arm64: pod_arch.clone(),
            nested_pods: Vec::new(),
            referenced_enums: Vec::new(),
        };
        let py = super::render_native_pod_py(&layout);
        let pyi = super::super::stubs::render_native_pod_pyi(&layout);
        assert!(
            py.contains("import operator as _dynwinrt_operator")
                && py.contains("SupportsIndex as _DynWinRtSupportsIndex"),
            "POD .py must alias runtime imports:\n{py}"
        );
        assert!(
            pyi.contains("SupportsIndex as _DynWinRtSupportsIndex"),
            "POD .pyi must alias typing imports:\n{pyi}"
        );
        std::fs::write(tmp.join(mod_file), &py).unwrap();
    }

    let script = r#"
import sys, types

class _FakeStruct:
    def __init__(self, desc): self.desc = desc
    def assert_layout(self, desc):
        if self.desc != desc: raise TypeError('layout mismatch')
    @staticmethod
    def from_bytes(desc, data): return _FakeStruct(desc)

class _FakeStructArray:
    def __init__(self, desc, count):
        assert type(count) is int
        self.desc = desc
        self.count = count
    def assert_layout(self, desc):
        if self.desc != desc: raise TypeError('layout mismatch')
    def __len__(self): return self.count
    @staticmethod
    def from_bytes(desc, data): return _FakeStructArray(desc, len(data) // 8)

m_com = types.ModuleType('dynwinrt.com')
m_com.DynComNativeStruct = _FakeStruct
m_com.DynComNativeStructArray = _FakeStructArray
sys.modules['dynwinrt'] = types.ModuleType('dynwinrt')
sys.modules['dynwinrt.com'] = m_com

class IndexOnly:
    def __init__(self, n): self._n = n
    def __index__(self): return self._n

import pod_operator
import pod_supports_index

assert len(pod_operator.create_operator_array(IndexOnly(3))) == 3
assert len(pod_supports_index.create_supports_index_array(IndexOnly(5))) == 5
assert isinstance(pod_operator.create_operator(), pod_operator.operator)
assert isinstance(pod_operator.create_operator().native_struct, _FakeStruct)
assert isinstance(pod_supports_index.create_supports_index(), pod_supports_index.SupportsIndex)
assert isinstance(pod_supports_index.create_supports_index().native_struct, _FakeStruct)
"#;
    let output = std::process::Command::new("python")
        .env("PYTHONPATH", &tmp)
        .args(["-c", script])
        .output();
    let _ = std::fs::remove_dir_all(&tmp);
    if let Ok(output) = output {
        assert!(
            output.status.success(),
            "Python POD shadowed-name runtime check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn slot_cache_and_scalar_fast_paths_render_fail_closed_and_support_pre_p8_fallback() {
    let signed_enum = ProjectedComEnum {
        namespace: "Tests.Com".into(),
        name: "MyMode".into(),
        underlying: ComEnumUnderlying::I32,
        members: vec![ProjectedComEnumMember {
            name: "Default".into(),
            value: ProjectedEnumValue::Signed(0),
        }],
    };
    let mut iface = base_interface(
        "IFastProbe",
        vec![
            // Slot 3: 0-in 0-out HRESULT -> invoke_void_hr
            ProjectedComMethod {
                name: "Ping".into(),
                vtable_index: 3,
                params: vec![],
                return_convention: ComReturnConvention::HResult,
                results: vec![],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            // Slot 4: 0-in 0-out Void -> invoke_void
            ProjectedComMethod {
                name: "Flush".into(),
                vtable_index: 4,
                params: vec![],
                return_convention: ComReturnConvention::Void,
                results: vec![],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            // Slot 5: 0-in SemanticHResult -> invoke_semantic_hr
            ProjectedComMethod {
                name: "IsDirty".into(),
                vtable_index: 5,
                params: vec![],
                return_convention: ComReturnConvention::SemanticHResult,
                results: vec![ProjectedComResult {
                    typ: ComType::HResult,
                    source: ResultSource::DirectReturn,
                    conversion: ResultConversion::Value,
                }],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            // Slot 6: 0-in -> Enum(i32) -> coerce_enum(MyMode, ...get_i32)
            ProjectedComMethod {
                name: "GetMode".into(),
                vtable_index: 6,
                params: vec![out_param(
                    "mode",
                    ComType::Enum {
                        namespace: "Tests.Com".into(),
                        name: "MyMode".into(),
                        underlying: ComEnumUnderlying::I32,
                        signed_bit_pattern_input: false,
                    },
                )],
                return_convention: ComReturnConvention::HResult,
                results: vec![ProjectedComResult {
                    typ: ComType::Enum {
                        namespace: "Tests.Com".into(),
                        name: "MyMode".into(),
                        underlying: ComEnumUnderlying::I32,
                        signed_bit_pattern_input: false,
                    },
                    source: ResultSource::Param(0),
                    conversion: ResultConversion::Value,
                }],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            // Slot 7: 1-in u32 flags with signed_bit_pattern_input -> invoke_u32_void(..., normalize_u32_flags(...))
            ProjectedComMethod {
                name: "SetFlags".into(),
                vtable_index: 7,
                params: vec![in_param(
                    "flags",
                    ComType::Enum {
                        namespace: "Tests.Com".into(),
                        name: "MyMode".into(),
                        underlying: ComEnumUnderlying::U32,
                        signed_bit_pattern_input: true,
                    },
                )],
                return_convention: ComReturnConvention::HResult,
                results: vec![],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            // Slot 8: 2-in (i64, u32) -> u64 -> invoke_scalar2
            ProjectedComMethod {
                name: "Seek".into(),
                vtable_index: 8,
                params: vec![
                    in_param("offset", ComType::Primitive(ComPrimitive::I64)),
                    in_param("origin", ComType::Primitive(ComPrimitive::U32)),
                    out_param("pos", ComType::Primitive(ComPrimitive::U64)),
                ],
                return_convention: ComReturnConvention::HResult,
                results: vec![ProjectedComResult {
                    typ: ComType::Primitive(ComPrimitive::U64),
                    source: ResultSource::Param(2),
                    conversion: ResultConversion::Value,
                }],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            // Slot 9: 0-in 0-out HRESULT WITH context_effect -> MUST fail closed to .invoke()
            ProjectedComMethod {
                name: "ContextOp".into(),
                vtable_index: 9,
                params: vec![],
                return_convention: ComReturnConvention::HResult,
                results: vec![],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            // Slot 10: OwnedHandle(DeleteObject) -> MUST fail closed to .invoke()
            ProjectedComMethod {
                name: "TakeHandle".into(),
                vtable_index: 10,
                params: vec![out_param(
                    "hbmp",
                    ComType::PointerAlias {
                        namespace: "Tests.Com".into(),
                        name: "HBITMAP".into(),
                        kind: PointerAliasKind::HandleValue,
                    },
                )],
                return_convention: ComReturnConvention::HResult,
                results: vec![ProjectedComResult {
                    typ: ComType::PointerAlias {
                        namespace: "Tests.Com".into(),
                        name: "HBITMAP".into(),
                        kind: PointerAliasKind::HandleValue,
                    },
                    source: ResultSource::Param(0),
                    conversion: ResultConversion::OwnedHandle(OwnedHandleCleanup::DeleteObject),
                }],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
            // Slot 11: SemanticHResult + Out u32 (2 results) -> MUST fail closed to .invoke_all()
            ProjectedComMethod {
                name: "TryCount".into(),
                vtable_index: 11,
                params: vec![out_param("count", ComType::Primitive(ComPrimitive::U32))],
                return_convention: ComReturnConvention::SemanticHResult,
                results: vec![
                    ProjectedComResult {
                        typ: ComType::HResult,
                        source: ResultSource::DirectReturn,
                        conversion: ResultConversion::Value,
                    },
                    ProjectedComResult {
                        typ: ComType::Primitive(ComPrimitive::U32),
                        source: ResultSource::Param(0),
                        conversion: ResultConversion::Value,
                    },
                ],
                string_buffer: None,
                typed_buffers: vec![],
                shared_counts: vec![],
                kind: ProjectedComMethodKind::Normal,
                doc: None,
            },
        ],
    );
    iface.referenced_enums = vec![signed_enum];
    iface.borrowed_storage = Some(ProjectedBorrowedStorage {
        copy: None,
        context_effects: BTreeMap::from([(9usize, "{\"version\":1,\"effect\":\"probe\"}".into())]),
        copy_only: false,
        evidence_dependencies: crate::contract_registry::EvidenceDependencies::default(),
    });

    let finalized = finalize_py_interface(&iface, &BTreeSet::new()).unwrap();
    let rendered = render_py_com_interface(&finalized).unwrap();

    // Slot cache structure + zero per-call `.method(` outside `_m_IFastProbe` + zero `.unsafe`.
    assert!(rendered.py.contains("_c_IFastProbe = LazyComInterface("));
    assert!(
        rendered
            .py
            .contains("_s_IFastProbe: list[DynComMethodHandle | None] = [None] * 12")
    );
    assert!(
        rendered
            .py
            .contains("def _m_IFastProbe(slot: int) -> DynComMethodHandle:")
    );
    assert_eq!(
        rendered.py.matches(".method(").count(),
        1,
        "only _m_IFastProbe may call .method(slot):\n{}",
        rendered.py
    );
    assert!(!rendered.py.contains("com.unsafe"));
    assert!(!rendered.pyi.contains("com.unsafe"));

    // Fast-path adoptions.
    assert!(
        rendered
            .py
            .contains("(_s_IFastProbe[3] or _m_IFastProbe(3)).invoke_void_hr(self._obj)")
    );
    assert!(
        rendered
            .py
            .contains("(_s_IFastProbe[4] or _m_IFastProbe(4)).invoke_void(self._obj)")
    );
    assert!(
        rendered.py.contains(
            "return (_s_IFastProbe[5] or _m_IFastProbe(5)).invoke_semantic_hr(self._obj)"
        )
    );
    assert!(rendered.py.contains(
        "return coerce_enum(MyMode, (_s_IFastProbe[6] or _m_IFastProbe(6)).get_i32(self._obj))"
    ));
    assert!(rendered.py.contains(
        "(_s_IFastProbe[7] or _m_IFastProbe(7)).invoke_u32_void(self._obj, normalize_u32_flags(flags))"
    ));
    assert!(rendered.py.contains(
        "return (_s_IFastProbe[8] or _m_IFastProbe(8)).invoke_scalar2(self._obj, offset, origin)"
    ));

    // Fail-closed exclusions keep general invoke/invoke_all while still using slot cache.
    assert!(
        rendered
            .py
            .contains("(_s_IFastProbe[9] or _m_IFastProbe(9)).invoke(self._obj, [])")
    );
    assert!(
        rendered
            .py
            .contains("_out = (_s_IFastProbe[10] or _m_IFastProbe(10)).invoke(self._obj, [])")
    );
    assert!(
        rendered
            .py
            .contains("_r = (_s_IFastProbe[11] or _m_IFastProbe(11)).invoke_all(self._obj, [])")
    );

    // Execute generated module against BOTH a P8 runtime mock AND a pre-P8 mock
    // to verify slot caching (method(slot) called once) and pre-P8 fallback.
    let tmp = std::env::temp_dir().join(format!("dynwinrt-py-fast-cache-{}", std::process::id()));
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
    for (rel, content) in &rendered.extra_files {
        if rel.ends_with(".py") {
            let full = tmp.join("com").join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
        }
    }
    std::fs::write(pkg.join("i_fast_probe.py"), &rendered.py).unwrap();

    let script = r#"
import importlib, sys, types

method_lookups = []
fast_calls = []
legacy_calls = []
use_p8 = True

class _FakeGuid:
    @staticmethod
    def parse(s): return s
class _FakeWinRTValue: pass
class _FakeValue:
    def __init__(self, v): self.v = v
    def cast(self, iid): return self
    def to_int(self): return int(self.v)
    def to_hresult(self): return int(self.v)
    def take_owned_handle(self): return self.v
    @staticmethod
    def from_u32(v): return ('u32', int(v))
    @staticmethod
    def from_i64(v): return ('i64', int(v))

class _P8Handle:
    def __init__(self, slot): self.slot = slot
    def invoke(self, obj, args): fast_calls.append(('invoke', self.slot, args)); return _FakeValue(77)
    def invoke_all(self, obj, args): fast_calls.append(('invoke_all', self.slot, args)); return [_FakeValue(1), _FakeValue(2)]
    def invoke_void_hr(self, obj): fast_calls.append(('invoke_void_hr', self.slot))
    def invoke_void(self, obj): fast_calls.append(('invoke_void', self.slot))
    def invoke_semantic_hr(self, obj): fast_calls.append(('invoke_semantic_hr', self.slot)); return 1
    def get_i32(self, obj): fast_calls.append(('get_i32', self.slot)); return 0
    def invoke_u32_void(self, obj, a0): fast_calls.append(('invoke_u32_void', self.slot, a0))
    def invoke_scalar2(self, obj, a0, a1): fast_calls.append(('invoke_scalar2', self.slot, a0, a1)); return 42
    def invoke_scalar3(self, obj, a0, a1, a2): fast_calls.append(('invoke_scalar3', self.slot, a0, a1, a2))

class _PreP8Handle:
    def __init__(self, slot): self.slot = slot
    def invoke(self, obj, args):
        legacy_calls.append((self.slot, args))
        if self.slot == 5: return _FakeValue(1)
        if self.slot == 6: return _FakeValue(0)
        if self.slot == 8: return _FakeValue(99)
        return _FakeValue(0)
    def invoke_all(self, obj, args):
        legacy_calls.append((self.slot, args))
        return [_FakeValue(1), _FakeValue(5)]

class _FakeInterface:
    @staticmethod
    def register_iunknown(name, iid): return _FakeInterface()
    def add_method_at(self, slot, name, sig): return self
    def method(self, slot):
        method_lookups.append(slot)
        return _P8Handle(slot) if use_p8 else _PreP8Handle(slot)
class _FakeSig:
    def add_in(self, t): return self
    def add_out(self, t): return self
    def void_return(self): return self
    def semantic_hresult(self): return self
    def with_context_effect(self, d): return self
class _FakeType:
    @staticmethod
    def i32(): return 'i32'
    @staticmethod
    def u32(): return 'u32'
    @staticmethod
    def i64(): return 'i64'
    @staticmethod
    def u64(): return 'u64'
    @staticmethod
    def delete_object_handle(): return 'h'

m_root = types.ModuleType('dynwinrt')
m_root.WinGUID = _FakeGuid
m_root.DynWinRTValue = _FakeWinRTValue
m_com = types.ModuleType('dynwinrt.com')
m_com.DynComAllocation = object
m_com.DynComNativeStruct = object
m_com.DynComNativeStructArray = object
m_com.DynComNativeUnion = object
m_com.DynComOwnedHandle = object
m_com.DynComSinkHandle = object
m_com.from_winrt = lambda v: v
m_com.project_as = lambda v, cls: cls._from_com_native(v)
m_abi = types.ModuleType('dynwinrt.com.abi')
m_abi.DynComAsync = object
m_abi.DynComBorrowedCopyPlan = object
m_abi.DynComInterface = _FakeInterface
m_abi.DynComMethodHandle = _P8Handle
m_abi.DynComMethodSig = _FakeSig
m_abi.DynComType = _FakeType
m_abi.DynComValue = _FakeValue
m_abi.create_object_handle = lambda *a, **k: None
m_abi.create_sink_handle = lambda *a, **k: None
m_abi.projection_iid = lambda cls: cls.IID
m_abi.register_projection = lambda cls, iid: None
sys.modules['dynwinrt'] = m_root
sys.modules['dynwinrt.com'] = m_com
sys.modules['dynwinrt.com.abi'] = m_abi
m_root._require_runtime_contract = lambda lo, hi, caps: None
m_com.__path__ = ['../../bindings/py/python/dynwinrt/com']

import com.tests.com.i_fast_probe as mod
obj = mod.IFastProbe._from_com_native(_FakeValue('obj'))

# P8 path: call each method twice -> .method(slot) only called ONCE per slot!
for _ in range(2):
    obj.ping()
    obj.flush()
    assert obj.is_dirty() == 1
    assert obj.get_mode() == 0
    obj.set_flags(-1)
    assert obj.seek(10, 2) == 42
    obj.context_op()
    assert obj.try_count() == (1, 2)

assert sorted(method_lookups) == [3, 4, 5, 6, 7, 8, 9, 11], f'unexpected lookups: {method_lookups}'
assert ('invoke_void_hr', 3) in fast_calls
assert ('invoke_u32_void', 7, 0xFFFFFFFF) in fast_calls
assert ('invoke_scalar2', 8, 10, 2) in fast_calls
assert isinstance(mod._s_IFastProbe[3], _P8Handle)

# Pre-P8 fallback path: reload module with pre-P8 handle lacking invoke_scalar3
use_p8 = False
method_lookups.clear()
mod = importlib.reload(mod)
obj2 = mod.IFastProbe._from_com_native(_FakeValue('obj'))
obj2.ping()
obj2.flush()
assert obj2.is_dirty() == 1
assert obj2.get_mode() == 0
obj2.set_flags(-1)
assert obj2.seek(10, 2) == 99
assert (3, []) in legacy_calls
assert (4, []) in legacy_calls
assert (7, [('u32', 0xFFFFFFFF)]) in legacy_calls
assert (8, [('i64', 10), ('u32', 2)]) in legacy_calls
"#;
    let output = std::process::Command::new("python")
        .env("PYTHONPATH", &tmp)
        .args(["-c", script])
        .output();
    let _ = std::fs::remove_dir_all(&tmp);
    if let Ok(output) = output {
        assert!(
            output.status.success(),
            "Python slot-cache + fast-path + pre-P8 fallback check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn python_pod_and_union_emit_atomic_active_read_layout_checks_and_pep688_buffer() {
    let pod_arch = NativePodArchitectureLayout {
        size: 8,
        alignment: 4,
        fields: vec![
            NativePodField {
                name: "x".into(),
                offset: 0,
                count: 1,
                typ: NativePodFieldType::Scalar(NativePodScalar::I32),
                semantics: NativePodFieldSemantics::Scalar,
            },
            NativePodField {
                name: "y".into(),
                offset: 4,
                count: 1,
                typ: NativePodFieldType::Scalar(NativePodScalar::I32),
                semantics: NativePodFieldSemantics::Scalar,
            },
        ],
    };
    let pod = NativePodLayout {
        namespace: "Tests.Com".into(),
        name: "MyPoint".into(),
        initializers: vec![],
        x86: pod_arch.clone(),
        x64: pod_arch.clone(),
        arm64: pod_arch,
        nested_pods: Vec::new(),
        referenced_enums: Vec::new(),
    };
    let pod_py = super::render_native_pod_py(&pod);
    let pod_pyi = super::super::stubs::render_native_pod_pyi(&pod);
    assert!(pod_py.contains("native.assert_layout(NATIVE_LAYOUT_MyPoint)"));
    assert!(pod_py.contains("def __buffer__(self, flags: int, /) -> memoryview:"));
    assert!(pod_py.contains("def __release_buffer__(self, buffer: memoryview, /) -> None:"));
    assert!(pod_pyi.contains(    "if sys.version_info >= (3, 12):\n        def __buffer__(self, flags: int, /) -> memoryview: ..."));
    assert!(pod_pyi.contains("def __release_buffer__(self, buffer: memoryview, /) -> None: ..."));

    let union_arch = NativeUnionArchitectureLayout {
        size: 8,
        alignment: 8,
        fields: vec![
            NativeUnionField {
                name: "asU64".into(),
                count: 1,
                typ: NativeUnionFieldType::Scalar(NativePodScalar::U64),
                semantics: NativePodFieldSemantics::Scalar,
            },
            NativeUnionField {
                name: "asBytes".into(),
                count: 8,
                typ: NativeUnionFieldType::Scalar(NativePodScalar::U8),
                semantics: NativePodFieldSemantics::Scalar,
            },
        ],
    };
    let union = NativeUnionLayout {
        namespace: "Tests.Com".into(),
        name: "MyUnion".into(),
        x86: union_arch.clone(),
        x64: union_arch.clone(),
        arm64: union_arch,
        nested_pods: Vec::new(),
        referenced_enums: Vec::new(),
    };
    let union_py = super::render_native_union_py(&union);
    assert!(
        union_py.contains("self._union.get_field(\"asU64\", require_active=True)")
            && union_py.contains("self._union.get_field(\"asBytes\", require_active=True)")
            && !union_py.contains("if self._union.active_field !="),
        "Python union getters must read atomically via require_active=True:\n{union_py}"
    );
    assert!(
        union_py.contains("native.assert_layout(NATIVE_UNION_LAYOUT_MyUnion)"),
        "Python union from_native must enforce nominal layout:\n{union_py}"
    );
}
