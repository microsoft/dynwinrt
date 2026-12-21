// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{ir::*, test_support::*, *};
use crate::win32_metadata::*;

#[test]
fn synchronous_enumerations_require_exact_callback_and_context_evidence() {
    let Some(path) = metadata() else { return };
    for (namespace, names) in [
        (
            "Windows.Win32.UI.WindowsAndMessaging",
            &["EnumWindows", "EnumThreadWindows", "EnumChildWindows"][..],
        ),
        ("Windows.Win32.Graphics.Gdi", &["EnumDisplayMonitors"][..]),
    ] {
        let mut raw = parse_apis(&path, namespace, "Apis").unwrap();
        raw.functions.retain(|f| names.contains(&f.name.as_str()));
        let js = project_apis(&raw);
        let py = project_apis_py(&raw);
        assert_eq!(
            js.projected.enumerations.len(),
            names.len(),
            "{:?}",
            js.omitted
        );
        assert_eq!(
            py.projected.enumerations.len(),
            names.len(),
            "{:?}",
            py.omitted
        );
        for mut f in raw.functions {
            let mut uncontracted = f.clone();
            uncontracted.name.push_str("Other");
            uncontracted.entry_point = uncontracted.name.clone();
            uncontracted.evidence = None;
            let rejected = project_apis(&apis(vec![uncontracted]));
            assert_eq!(rejected.complete_count(), 0);
            assert!(
                rejected.omitted[0]
                    .reason
                    .contains("managed callback thunks")
            );
            f.parameters.last_mut().unwrap().typ = scalar(RawScalar::U32);
            let drifted = apis(vec![f]);
            assert_eq!(project_apis(&drifted).complete_count(), 0);
            assert_eq!(project_apis_py(&drifted).complete_count(), 0);
        }
    }
}

#[test]
fn metadata_complete_exports_do_not_require_method_allowlisting() {
    let Some(path) = metadata() else { return };
    for (namespace, name, abi, shape) in [
        (
            "Windows.Win32.System.SystemInformation",
            "GetTickCount",
            AbiType::U32,
            SurfaceType::Number,
        ),
        (
            "Windows.Win32.System.SystemInformation",
            "GetTickCount64",
            AbiType::U64,
            SurfaceType::BigInt,
        ),
    ] {
        let raw = metadata_function(&path, namespace, name);
        assert!(
            crate::win32_contracts::Registry::builtin()
                .unwrap()
                .function_entry(&raw)
                .is_none()
        );
        let projected = project_one(raw);
        assert!(projected.parameters.is_empty() && projected.inputs.is_empty());
        assert_eq!(projected.runtime.return_abi, Some(abi));
        assert_eq!(projected.runtime.success_rule, SuccessRule::Always);
        assert_eq!(projected.runtime.return_cleanup, Cleanup::None);
        assert_eq!(
            projected.runtime.call_contract,
            CallContract::defaults(&projected.runtime.signature_shape(64))
        );
        assert!(matches!(&projected.return_shape,ReturnShape::Direct { typ,.. } if typ == &shape));
    }
    let function = metadata_function(
        &path,
        "Windows.Win32.System.SystemInformation",
        "GetFirmwareType",
    );
    assert!(
        crate::win32_contracts::Registry::builtin()
            .unwrap()
            .function_entry(&function)
            .is_none()
    );
    assert_eq!(function.parameters[0].direction, RawDirection::InOut);
    let projected = project_one(function);
    assert_eq!(projected.runtime.parameters[0].direction, Direction::InOut);
    assert_eq!(projected.runtime.parameters[0].abi, AbiType::I32);
    assert!(
        matches!(&projected.return_shape,ReturnShape::Object { outputs,.. }
        if outputs[0].typ == SurfaceType::Enum("FIRMWARE_TYPE".into()))
    );
}

#[test]
fn subsystem_contexts_exemptions_and_managed_startup_follow_native_evidence() {
    let Some(path) = metadata() else { return };
    let mut functions = Vec::new();
    for (namespace, regular, start, stop, subsystem) in [
        (
            "Windows.Win32.Networking.WinSock",
            "WSASetLastError",
            "WSAStartup",
            "WSACleanup",
            Subsystem::Winsock,
        ),
        (
            "Windows.Win32.Graphics.GdiPlus",
            "GdipGetImageDecodersSize",
            "GdiplusStartup",
            "GdiplusShutdown",
            Subsystem::GdiPlus,
        ),
        (
            "Windows.Win32.Media.MediaFoundation",
            "MFGetSystemTime",
            "MFStartup",
            "MFShutdown",
            Subsystem::MediaFoundation,
        ),
    ] {
        let mut raw = crate::win32_metadata::parse_apis(&path, namespace, "Apis").unwrap();
        raw.functions
            .retain(|f| [regular, start, stop].contains(&f.name.as_str()));
        let projected = project_apis(&raw);
        let function = projected
            .projected
            .functions
            .iter()
            .find(|f| f.metadata_name == regular)
            .unwrap();
        assert_eq!(function.subsystem, Some(subsystem));
        for name in [start, stop] {
            let omission = projected
                .omitted
                .iter()
                .find(|o| o.identity.ends_with(&format!("::{name}")))
                .unwrap();
            assert!(omission.reason.contains("lifecycle"));
            assert!(
                !projected
                    .projected
                    .functions
                    .iter()
                    .any(|f| f.metadata_name == name)
            );
        }
        functions.push(
            raw.functions
                .into_iter()
                .find(|f| f.name == regular)
                .unwrap(),
        );
    }
    let exempt = metadata_function(&path, "Windows.Win32.Networking.WinSock", "WSAGetLastError");
    assert!(exempt.supports_last_error);
    assert!(matches!(&exempt.return_type.base, RawBaseType::Named {
        name, kind: RawNamedKind::Enum { underlying: RawScalar::I32, .. }, ..
    } if name == "WSA_ERROR"));
    let projected = project_one(exempt.clone());
    assert_eq!(projected.subsystem, None);
    assert_eq!(projected.runtime.return_abi, Some(AbiType::I32));
    assert_eq!(
        projected.return_shape,
        ReturnShape::Object {
            status: false,
            return_may_be_unavailable: false,
            return_value: Some((SurfaceType::Enum("WSA_ERROR".into()), Conversion::Number)),
            outputs: vec![],
            last_error: true,
        }
    );
    functions.push(exempt);
    let (generated, omitted) = generate_apis_files(&apis(functions), "@test/runtime/win32");
    assert!(omitted.is_empty());
    run_js(
        &generated,
        r#"
const assert=require('node:assert/strict')
const calls=[]
const runtime={DynWin32:{
  initializeWinsock:()=>({kind:'winsock'}),
  initializeGdiPlus:()=>({kind:'gdiplus'}),
  initializeMediaFoundation:()=>({kind:'mediaFoundation'}),
  i32:value=>value,toNumber:Number,toBigint:BigInt,isUnavailable:()=>false,
},DynWin32Function:{bind(spec){return {
  invoke(args){calls.push({spec,args});return {returnValue:7,outputs:[],lastError:19}},
  invokeWithSubsystem(context,kind,args){assert.equal(context.kind,kind);calls.push({spec,args,kind});return {returnValue:7,outputs:[2,32]}}
}}}}
"#,
        r#"
projected.wsaSetLastError(projected.initializeWinsock(),123)
assert.equal(calls.at(-1).kind,'winsock')
assert.deepEqual(Array.from(calls.at(-1).args),[123])
projected.gdipGetImageDecodersSize(projected.initializeGdiPlus())
assert.equal(calls.at(-1).kind,'gdiplus')
assert.equal(projected.mfGetSystemTime(projected.initializeMediaFoundation()),7n)
assert.equal(calls.at(-1).kind,'mediaFoundation')
const error=projected.wsaGetLastError()
assert.equal(error.result,7)
assert.equal(error.lastError,19)
assert.equal(calls.at(-1).kind,undefined)
"#,
    );
}

#[test]
fn snapshot_owns_only_a_successful_audited_handle() {
    let Some(path) = metadata() else { return };
    let raw = metadata_function(
        &path,
        "Windows.Win32.System.Diagnostics.ToolHelp",
        "CreateToolhelp32Snapshot",
    );
    let projected = project_one(raw.clone());
    assert!(projected.runtime.capture_last_error);
    assert_eq!(projected.runtime.return_cleanup, Cleanup::CloseHandle);
    for width in [32, 64] {
        let shape = projected.runtime.signature_shape(width);
        assert!(!shape.succeeds(if width == 32 {
            u32::MAX.into()
        } else {
            u64::MAX
        }));
        assert!(shape.succeeds(42));
    }
    let mut unaudited = raw;
    unaudited.evidence = None;
    assert_eq!(project_apis(&apis(vec![unaudited])).complete_count(), 0);
}

#[test]
fn pipe_and_directory_operations_require_exact_async_evidence() {
    let Some(path) = metadata() else { return };
    for (ns, kind) in [
        ("Windows.Win32.System.Pipes", AsyncIoKind::ConnectNamedPipe),
        (
            "Windows.Win32.Storage.FileSystem",
            AsyncIoKind::ReadDirectoryChanges,
        ),
    ] {
        let raw = metadata_function(&path, ns, kind.entry_point());
        let projected = project_apis(&apis(vec![raw.clone()]));
        assert_eq!(projected.projected.async_functions[0].kind, kind);
        assert!(projected.projected.functions.is_empty());
        for index in 0..raw.parameters.len() {
            let mut changed = raw.clone();
            changed.parameters[index].nullable ^= true;
            let rejected = apis(vec![changed]);
            assert_eq!(project_apis(&rejected).complete_count(), 0);
            assert_eq!(project_apis_py(&rejected).complete_count(), 0);
        }
    }
}

#[test]
fn directory_watch_reports_overflow_without_exposing_native_callback_slots() {
    let Some(path) = metadata() else { return };
    let raw = metadata_function(
        &path,
        "Windows.Win32.Storage.FileSystem",
        "ReadDirectoryChangesW",
    );
    let (generated, omitted) = generate_apis_files(&apis(vec![raw]), "@test/runtime/win32");
    assert!(omitted.is_empty());
    run_js(
        &generated,
        r#"
const assert = require('node:assert/strict')
const directory = {}, buffer = Buffer.alloc(16)
const runtime = { DynWin32: { beginReadDirectoryChanges(...args) {
  assert.deepEqual(args, [directory, buffer, true, 3])
  return { start(callback) { callback(null, 0) } }
} } }
"#,
        r#"
projected.readDirectoryChangesWAsync(directory, buffer, true, 3).then(result => {
  assert.equal(result.bytesTransferred, 0)
  assert.equal(result.overflow, true)
}).catch(error => { console.error(error); process.exitCode = 1 })
"#,
    );
}

#[test]
fn overlapped_read_write_require_exact_native_roles_and_emit_the_correct_async_helper() {
    let Some(path) = metadata() else { return };
    let mut raw =
        crate::win32_metadata::parse_apis(&path, "Windows.Win32.Storage.FileSystem", "Apis")
            .unwrap();
    raw.functions
        .retain(|f| ["ReadFile", "WriteFile"].contains(&f.name.as_str()));
    for function in &raw.functions {
        assert_eq!(function.calling_convention, RawCallingConvention::System);
        assert!(!function.variadic);
        assert!(function.supports_last_error);
        assert_eq!(
            function.return_type.base,
            RawBaseType::Scalar(RawScalar::Bool32)
        );
        assert_eq!(function.parameters.len(), 5);
        let read = function.name == "ReadFile";
        assert_eq!(
            function
                .parameters
                .iter()
                .map(|p| p.direction)
                .collect::<Vec<_>>(),
            [
                RawDirection::In,
                if read {
                    RawDirection::Out
                } else {
                    RawDirection::In
                },
                RawDirection::In,
                RawDirection::Out,
                RawDirection::InOut,
            ]
        );
        assert_eq!(
            function.parameters[1].buffer.as_ref().unwrap().size,
            RawBufferSize::ByteCountParam(2)
        );
        assert_eq!(
            function.parameters[2].typ.base,
            RawBaseType::Scalar(RawScalar::U32)
        );
        assert_eq!(function.parameters[3].typ.pointer_depth, 1);
        assert!(function.parameters[4].nullable);
        assert!(
            matches!(&function.parameters[4].typ.base,RawBaseType::Named { namespace,name,kind:RawNamedKind::NativeStruct { .. } }
            if namespace == "Windows.Win32.System.IO" && name == "OVERLAPPED")
        );
        let mut changed = function.clone();
        changed.parameters[1].buffer.as_mut().unwrap().size = RawBufferSize::ByteCountParam(3);
        let rejected = project_apis(&apis(vec![changed]));
        assert!(rejected.projected.functions.is_empty());
        assert!(rejected.projected.async_functions.is_empty());
        assert!(rejected.omitted[0].reason.contains("drift"));
    }
    let projected = project_apis(&raw);
    assert!(projected.omitted.is_empty());
    assert!(projected.projected.functions.is_empty());
    assert_eq!(
        projected.projected.async_functions,
        vec![
            ProjectedAsyncFunction {
                metadata_name: "ReadFile".into(),
                js_name: "readFileAsync".into(),
                kind: AsyncIoKind::Read
            },
            ProjectedAsyncFunction {
                metadata_name: "WriteFile".into(),
                js_name: "writeFileAsync".into(),
                kind: AsyncIoKind::Write
            },
        ]
    );
    let (generated, omitted) = generate_apis_files(&raw, "@test/runtime/win32");
    assert!(omitted.is_empty());
    run_js(
        &generated,
        r#"
const assert=require('node:assert/strict')
const calls=[]
const begin=kind=>(file,buffer,offset)=>({
  cancel(){calls.push({kind:'cancel'})},
  start(callback){calls.push({kind,file,buffer,offset});callback(null,4)}
})
const runtime={DynWin32:{beginReadFile:begin('read'),beginWriteFile:begin('write')},DynWin32Function:{}}
"#,
        r#"
;(async()=>{
  const file={}
  const buffer=Buffer.alloc(8)
  assert.equal(await projected.readFileAsync(file,buffer),4)
  assert.equal(calls.at(-1).kind,'read')
  assert.equal(calls.at(-1).file,file)
  assert.equal(calls.at(-1).buffer,buffer)
  assert.equal(calls.at(-1).offset,0n)
  assert.equal(await projected.writeFileAsync(file,buffer,12n),4)
  assert.equal(calls.at(-1).kind,'write')
  assert.equal(calls.at(-1).offset,12n)
  const before=calls.length
  await assert.rejects(projected.readFileAsync(file,buffer,0n,{}),/AbortSignal/)
  await assert.rejects(projected.readFileAsync(file,buffer,0n,{
    aborted:true,addEventListener(){},removeEventListener(){}
  }),error=>error.name==='AbortError')
  assert.equal(calls.length,before)
})().catch(error=>{console.error(error);process.exitCode=1})
"#,
    );
}

#[test]
fn native_builders_encode_size_retention_and_native_owned_result_fields() {
    let Some(path) = metadata() else { return };
    let mut raw =
        crate::win32_metadata::parse_apis(&path, "Windows.Win32.System.Threading", "Apis").unwrap();
    raw.functions
        .retain(|f| ["CreateProcessA", "CreateProcessW"].contains(&f.name.as_str()));
    let projection = project_apis(&raw);
    assert!(projection.omitted.is_empty(), "{:?}", projection.omitted);
    let builders = &projection.projected.native_builders;
    let security = builders
        .iter()
        .find(|b| b.layout_name == "SECURITY_ATTRIBUTES")
        .unwrap();
    assert_eq!(security.js_name, "SecurityAttributes");
    assert_eq!(security.size_field.as_deref(), Some("nLength"));
    assert_eq!(
        security.fields,
        vec![
            ProjectedNativeBuilderField {
                native_name: "lpSecurityDescriptor".into(),
                surface_name: "securityDescriptor".into(),
                kind: NativeBuilderFieldKind::DataPointer { nullable: true },
                optional: true
            },
            ProjectedNativeBuilderField {
                native_name: "bInheritHandle".into(),
                surface_name: "inheritHandle".into(),
                kind: NativeBuilderFieldKind::Boolean,
                optional: true
            },
        ]
    );
    assert!(security.outputs.is_empty());
    for (native, name, encoding) in [
        ("STARTUPINFOA", "StartupInfoA", StringEncoding::Ansi),
        ("STARTUPINFOW", "StartupInfoW", StringEncoding::Wide),
    ] {
        let builder = builders.iter().find(|b| b.layout_name == native).unwrap();
        assert_eq!(builder.js_name, name);
        assert_eq!(builder.size_field.as_deref(), Some("cb"));
        assert_eq!(
            builder.fields,
            vec![
                ProjectedNativeBuilderField {
                    native_name: "lpTitle".into(),
                    surface_name: "title".into(),
                    kind: NativeBuilderFieldKind::String {
                        encoding,
                        nullable: true,
                    },
                    optional: true,
                },
                ProjectedNativeBuilderField {
                    native_name: "dwFlags".into(),
                    surface_name: "flags".into(),
                    kind: NativeBuilderFieldKind::U32 {
                        enum_name: Some("STARTUPINFOW_FLAGS".into()),
                        allowed_bits: None,
                    },
                    optional: true,
                },
                ProjectedNativeBuilderField {
                    native_name: "wShowWindow".into(),
                    surface_name: "showWindow".into(),
                    kind: NativeBuilderFieldKind::U16 { enum_name: None },
                    optional: true,
                },
                ProjectedNativeBuilderField {
                    native_name: "hStdInput".into(),
                    surface_name: "stdInput".into(),
                    kind: NativeBuilderFieldKind::BorrowedHandle {
                        handle_name: Some("HANDLE".into()),
                        cleanup: Cleanup::CloseHandle,
                        nullable: true,
                    },
                    optional: true,
                },
                ProjectedNativeBuilderField {
                    native_name: "hStdOutput".into(),
                    surface_name: "stdOutput".into(),
                    kind: NativeBuilderFieldKind::BorrowedHandle {
                        handle_name: Some("HANDLE".into()),
                        cleanup: Cleanup::CloseHandle,
                        nullable: true,
                    },
                    optional: true,
                },
                ProjectedNativeBuilderField {
                    native_name: "hStdError".into(),
                    surface_name: "stdError".into(),
                    kind: NativeBuilderFieldKind::BorrowedHandle {
                        handle_name: Some("HANDLE".into()),
                        cleanup: Cleanup::CloseHandle,
                        nullable: true,
                    },
                    optional: true,
                },
            ]
        );
        assert!(builder.outputs.is_empty());
    }
    let process = builders
        .iter()
        .find(|b| b.layout_name == "PROCESS_INFORMATION")
        .unwrap();
    assert_eq!(process.size_field, None);
    assert!(process.fields.is_empty());
    assert_eq!(
        process.outputs,
        vec![
            ProjectedNativeOutputField {
                native_name: "hProcess".into(),
                surface_name: "process".into(),
                kind: NativeOutputFieldKind::Resource {
                    cleanup: Cleanup::CloseHandle,
                    handle_name: Some("HANDLE".into()),
                }
            },
            ProjectedNativeOutputField {
                native_name: "hThread".into(),
                surface_name: "thread".into(),
                kind: NativeOutputFieldKind::Resource {
                    cleanup: Cleanup::CloseHandle,
                    handle_name: Some("HANDLE".into()),
                }
            },
            ProjectedNativeOutputField {
                native_name: "dwProcessId".into(),
                surface_name: "processId".into(),
                kind: NativeOutputFieldKind::U32
            },
            ProjectedNativeOutputField {
                native_name: "dwThreadId".into(),
                surface_name: "threadId".into(),
                kind: NativeOutputFieldKind::U32
            },
        ]
    );
    for function in &projection.projected.functions {
        assert_eq!(function.runtime.success_rule, SuccessRule::ReturnNonZero);
        assert!(function.runtime.capture_last_error);
        let original = raw
            .functions
            .iter()
            .find(|f| f.name == function.metadata_name)
            .unwrap();
        let native = semantic(original);
        assert_eq!(original.parameters[1].direction, RawDirection::InOut);
        assert_eq!(native.parameters[1].direction, Direction::In);
        assert_eq!(original.parameters[9].direction, RawDirection::Out);
        assert_eq!(original.parameters[9].typ.pointer_depth, 1);
        let result = &function.runtime.parameters[9];
        assert_eq!(result.abi, AbiType::Pointer);
        assert_eq!(result.direction, Direction::In);
        assert_eq!(result.cleanup, Cleanup::None);
        assert!(result.aggregate.is_none());
        let result_layout = result.pointee_aggregate.as_ref().unwrap();
        assert_eq!(result_layout.name, "PROCESS_INFORMATION");
        assert_eq!(
            result_layout.output_fields,
            ["hProcess", "hThread", "dwProcessId", "dwThreadId"]
        );
        for (layout, size, alignment, offsets) in [
            (&result_layout.x86, 16, 4, [0, 4, 8, 12]),
            (&result_layout.x64, 24, 8, [0, 8, 16, 20]),
            (&result_layout.arm64, 24, 8, [0, 8, 16, 20]),
        ] {
            assert_eq!((layout.size, layout.alignment), (size, alignment));
            assert_eq!(
                layout
                    .fields
                    .iter()
                    .map(|field| field.offset)
                    .collect::<Vec<_>>(),
                offsets
            );
            for field in &layout.fields[..2] {
                assert_eq!(field.count, 1);
                assert_eq!(
                    field.typ,
                    NativeFieldType::Handle {
                        cleanup: Cleanup::CloseHandle
                    }
                );
            }
        }
        assert!(
            function.runtime.parameters[..9]
                .iter()
                .all(|parameter| parameter.pointee_aggregate.is_none())
        );
        let call_contract = &function.runtime.call_contract;
        assert_eq!(
            call_contract.version,
            dynwinrt_win32_contracts::CURRENT_VERSION
        );
        assert_eq!(call_contract.results.len(), 5);
        assert!(
            call_contract
                .result(ResultTarget::Parameter { index: 9 })
                .is_none()
        );
        for width in [32, 64] {
            let shape = function.runtime.signature_shape(width);
            call_contract.validate_signature(&shape).unwrap();
            assert_eq!(shape.parameters[9].result_fields.len(), 4);
            for field in 0..4 {
                let target = ResultTarget::AggregateField {
                    parameter: 9,
                    field,
                };
                let policy = call_contract.result(target).unwrap();
                let ownership = if field < 2 {
                    assert_eq!(
                        shape.result_type(target).unwrap(),
                        dynwinrt_win32_contracts::NativeType::Handle
                    );
                    assert_eq!(shape.result_cleanup(target), Cleanup::CloseHandle);
                    ResultOwnership::Owned {
                        cleanup: Cleanup::CloseHandle,
                    }
                } else {
                    assert_eq!(
                        shape.result_type(target).unwrap(),
                        dynwinrt_win32_contracts::NativeType::U32
                    );
                    assert_eq!(shape.result_cleanup(target), Cleanup::None);
                    ResultOwnership::Value {}
                };
                assert_eq!(policy.on_success, ResultPolicy::delivered(ownership));
                assert_eq!(policy.on_failure, ResultPolicy::Undefined {});
            }
        }
        for (layout_name, x86_size, x64_size) in [
            ("SECURITY_ATTRIBUTES", 12, 24),
            ("PROCESS_INFORMATION", 16, 24),
            (
                if function.metadata_name.ends_with('W') {
                    "STARTUPINFOW"
                } else {
                    "STARTUPINFOA"
                },
                68,
                104,
            ),
        ] {
            let native = function
                .inputs
                .iter()
                .find_map(|input| match input {
                    InputExpression::NativeAggregate {
                        layout,
                        by_value: false,
                        ..
                    } if layout.name == layout_name => Some(layout),
                    _ => None,
                })
                .unwrap();
            assert_eq!(native.x86.size, x86_size);
            assert_eq!(native.x64.size, x64_size);
            assert_eq!(native.arm64.size, x64_size);
        }
    }
    let (generated, omitted) = generate_apis_files(&raw, "@test/runtime/win32");
    assert!(omitted.is_empty());
    assert!(!generated.js.contains("prepareNativeStructCall"));
    assert!(!generated.js.contains("markNativeStructCallResult"));
    assert_eq!(
        generated
            .js
            .matches("pointeeDescriptor: _nativeLayout_PROCESS_INFORMATION")
            .count(),
        2
    );
    assert!(
        generated
            .js
            .contains("\"outputFields\":[\"hProcess\",\"hThread\",\"dwProcessId\",\"dwThreadId\"]")
    );
    run_js(
        &generated,
        r#"
const assert=require('node:assert/strict')
const log=[]
const aggregate={
  createNativeStruct(descriptor){const d=JSON.parse(descriptor);return {length:d.x64.size,fields:{},name:d.name}},
  setNativeStructU32(value,descriptor,field,bits){value.fields[field]=bits},
  setNativeStructBool32(value,descriptor,field,flag){value.fields[field]=flag},
  setNativeStructPointer(value,descriptor,field,pointer){value.fields[field]=pointer},
  getNativeStructU32(value,descriptor,field){return value.fields[field]},
  takeNativeStructResource(value,descriptor,field,cleanup){return {field,cleanup}},
}
const safe={dataPointer:(value,nullable)=>({value,nullable})}
const runtime={DynWin32:new Proxy(safe,{get(target,key){return key in target?target[key]:aggregate[key]}}),DynWin32Function:{}}
"#,
        r#"
const descriptor=Buffer.from([1,2,3])
const security=projected.createSecurityAttributes({securityDescriptor:descriptor,inheritHandle:true})
assert.equal(security.fields.nLength,24)
assert.equal(security.fields.lpSecurityDescriptor.value,descriptor)
assert.equal(security.fields.lpSecurityDescriptor.nullable,true)
assert.equal(security.fields.bInheritHandle,true)
for(const create of [projected.createStartupInfoA,projected.createStartupInfoW]) {
  const value=create()
  assert.deepEqual(Object.keys(value.fields),['cb'])
  assert.equal(value.fields.cb,104)
}
const info=projected.createProcessInformation()
info.fields.dwProcessId=31
info.fields.dwThreadId=47
assert.equal(projected.getProcessInformationProcessId(info),31)
assert.equal(projected.getProcessInformationThreadId(info),47)
assert.equal(projected.takeProcessInformationProcess(info).field,'hProcess')
assert.equal(projected.takeProcessInformationThread(info).field,'hThread')
assert.equal(projected.takeProcessInformationThread(info).cleanup,'closeHandle')
"#,
    );
}

#[test]
fn shell_execute_info_builders_enforce_fmask_allowlist_before_dispatch() {
    let Some(path) = metadata() else { return };
    let raw = apis(vec![
        metadata_function(&path, "Windows.Win32.UI.Shell", "ShellExecuteExW"),
        metadata_function(&path, "Windows.Win32.UI.Shell", "ShellExecuteExA"),
    ]);
    let projected = project_apis(&raw);
    assert!(projected.omitted.is_empty(), "{:?}", projected.omitted);
    for (builder_name, expected_mask) in [
        ("ShellExecuteInfoW", 0x0690_C740u32),
        ("ShellExecuteInfoA", 0x0690_8740u32),
    ] {
        let builder = projected
            .projected
            .native_builders
            .iter()
            .find(|b| b.js_name == builder_name)
            .expect(builder_name);
        let fmask = builder
            .fields
            .iter()
            .find(|f| f.native_name == "fMask")
            .expect("fMask field");
        assert_eq!(fmask.surface_name, "mask");
        assert_eq!(
            fmask.kind,
            NativeBuilderFieldKind::U32 {
                enum_name: None,
                allowed_bits: Some(expected_mask),
            }
        );
        assert!(
            builder.fields.iter().all(|f| f.native_name != "dwHotKey"),
            "{builder_name} must not expose dwHotKey while SEE_MASK_HOTKEY is disallowed"
        );
    }
    let (generated, omitted) = generate_apis_files(&raw, "@test/runtime/win32");
    assert!(omitted.is_empty());
    run_js(
        &generated,
        r#"
const assert=require('node:assert/strict')
const aggregate={
  createNativeStruct(descriptor){const d=JSON.parse(descriptor);return {length:d.x64.size,fields:{},name:d.name}},
  setNativeStructU32(value,descriptor,field,bits){value.fields[field]=bits},
  setNativeStructI32(value,descriptor,field,bits){value.fields[field]=bits},
  setNativeStructPointer(value,descriptor,field,pointer){value.fields[field]=pointer},
  setNativeStructHandle(value,descriptor,field,handle){value.fields[field]=handle},
  takeNativeStructResource(value,descriptor,field,cleanup){return {field,cleanup}},
}
const safe={wideString:(value,nullable)=>({value,nullable}),ansiString:(value,nullable)=>({value,nullable})}
const runtime={DynWin32:new Proxy(safe,{get(target,key){return key in target?target[key]:aggregate[key]}}),DynWin32Function:{}}
"#,
        r#"
// Allowed flag combinations succeed on ShellExecuteInfoW
const okWide = projected.createShellExecuteInfoW({ mask: 0x0690c740, verb: 'open', file: 'cmd.exe', show: 0 })
assert.equal(okWide.fields.cbSize, 112)
assert.equal(okWide.fields.fMask, 0x0690c740)

// Allowed flag combinations succeed on ShellExecuteInfoA
const okAnsi = projected.createShellExecuteInfoA({ mask: 0x00000440 })
assert.equal(okAnsi.fields.fMask, 0x00000440)

// SEE_MASK_UNICODE (0x4000) is rejected on ANSI ShellExecuteInfoA
assert.throws(
  () => projected.createShellExecuteInfoA({ mask: 0x4000 }),
  { name: 'RangeError', message: /unsupported flag bits/ },
)

// Unsupported fMask bits referencing unmodeled fields fail closed before dispatch!
for (const badMask of [
  0x00000001, // SEE_MASK_CLASSNAME
  0x00000003, // SEE_MASK_CLASSKEY
  0x00000004, // SEE_MASK_IDLIST
  0x0000000c, // SEE_MASK_INVOKEIDLIST
  0x00000010, // SEE_MASK_ICON
  0x00000020, // SEE_MASK_HOTKEY
  0x00200000, // SEE_MASK_HMONITOR
  0x08000000, // SEE_MASK_FLAG_HINST_IS_SITE
  0x80000000, // high unknown bit
  0x00000044, // SEE_MASK_NOCLOSEPROCESS | SEE_MASK_IDLIST
  -1,
  1.5,
  0x100000000,
]) {
  assert.throws(
    () => projected.createShellExecuteInfoW({ mask: badMask }),
    { name: 'RangeError', message: /unsupported flag bits|unsigned 32-bit integer/ },
    `Expected createShellExecuteInfoW({ mask: ${badMask} }) to reject unsupported flag bits`,
  )
}

// Stateful getters must be evaluated once per field (no validation-vs-write TOCTOU)
let maskReads = 0
let verbReads = 0
let showReads = 0
const toctouInit = {
  get mask() {
    maskReads += 1
    return maskReads === 1 ? 0 : 0x00000004 // SEE_MASK_IDLIST on 2nd read if TOCTOU existed
  },
  get verb() {
    verbReads += 1
    return verbReads === 1 ? 'open' : 'tampered'
  },
  get show() {
    showReads += 1
    return showReads === 1 ? 5 : 99
  },
}
const toctouStruct = projected.createShellExecuteInfoW(toctouInit)
assert.equal(maskReads, 1)
assert.equal(verbReads, 1)
assert.equal(showReads, 1)
assert.equal(toctouStruct.fields.fMask, 0)
assert.equal(toctouStruct.fields.lpVerb.value, 'open')
assert.equal(toctouStruct.fields.nShow, 5)
"#,
    );
}

#[test]
fn real_enum_files_preserve_values_and_frozen_runtime_objects_not_debug_fingerprints() {
    let Some(path) = metadata() else { return };
    let raw = metadata_function(&path, "Windows.Win32.System.Registry", "RegQueryValueExW");
    let projected = project_apis(&apis(vec![raw.clone()]));
    assert!(projected.omitted.is_empty());
    let definition = projected
        .projected
        .enums
        .iter()
        .find(|e| e.name == "REG_VALUE_TYPE")
        .unwrap();
    assert_eq!(definition.namespace, "Windows.Win32.System.Registry");
    assert_eq!(definition.underlying, EnumUnderlying::U32);
    for (name, value) in [
        ("REG_NONE", 0),
        ("REG_SZ", 1),
        ("REG_BINARY", 3),
        ("REG_DWORD", 4),
    ] {
        assert_eq!(
            definition
                .members
                .iter()
                .find(|m| m.name == name)
                .unwrap()
                .value,
            value
        );
    }
    let (generated, omitted) = generate_apis_files(&apis(vec![raw]), "@test/runtime/win32");
    assert!(omitted.is_empty());
    let javascript = &generated
        .extra_files
        .iter()
        .find(|(n, _)| n == "REG_VALUE_TYPE.js")
        .unwrap()
        .1;
    let declarations = &generated
        .extra_files
        .iter()
        .find(|(n, _)| n == "REG_VALUE_TYPE.d.ts")
        .unwrap()
        .1;
    assert!(javascript.starts_with("// Generated by dynwinrt-codegen"));
    assert!(declarations.starts_with("// Generated by dynwinrt-codegen"));
    run_js(
        &GeneratedOutput {
            js: javascript.clone(),
            dts: String::new(),
            extra_files: vec![],
        },
        "const assert=require('node:assert/strict'); const runtime={}",
        "assert(Object.isFrozen(projected.REG_VALUE_TYPE)); assert.equal(projected.REG_VALUE_TYPE.REG_NONE,0); assert.equal(projected.REG_VALUE_TYPE.REG_DWORD,4);",
    );
}

#[test]
fn borrowed_module_returns_keep_numeric_handles_and_do_not_acquire_cleanup() {
    let Some(path) = metadata() else { return };
    for name in ["GetModuleHandleA", "GetModuleHandleW"] {
        let raw = metadata_function(&path, "Windows.Win32.System.LibraryLoader", name);
        let native = semantic(&raw);
        assert_eq!(native.return_cleanup, Cleanup::None);
        let projected = project_one(raw);
        assert_eq!(projected.runtime.return_cleanup, Cleanup::None);
        assert_eq!(projected.runtime.return_abi, Some(AbiType::Handle));
        assert_eq!(projected.runtime.success_rule, SuccessRule::Always);
        assert!(matches!(&projected.return_shape,ReturnShape::Object {
            status:false,return_value:Some((SurfaceType::Handle(name),Conversion::BigInt)),outputs,last_error:true,return_may_be_unavailable:false,
        } if name == "HMODULE" && outputs.is_empty()));
    }
}

#[test]
fn nested_anonymous_metadata_layouts_match_windows_sdk_across_architectures() {
    let Some(path) = metadata() else { return };

    // INPUT (via SendInput): x86=(28,4) type@0 Anonymous@4; x64/arm64=(40,8) type@0 Anonymous@8.
    let send_input = metadata_function(
        &path,
        "Windows.Win32.UI.Input.KeyboardAndMouse",
        "SendInput",
    );
    let send_input_projected = project_one(send_input.clone());
    assert_eq!(send_input_projected.parameters[0].alignment, Some(8));
    assert_eq!(
        send_input_projected.inputs[0],
        InputExpression::BufferLength {
            parameter_index: 0,
            divisor: 40,
            abi: AbiType::U32,
        }
    );
    let RawBaseType::Named {
        namespace,
        name,
        kind: RawNamedKind::NativeStruct { layout: input_raw },
    } = &send_input.parameters[1]
        .buffer
        .as_ref()
        .unwrap()
        .element
        .base
    else {
        panic!("SendInput buffer element must be INPUT");
    };
    let mut input_fn = synthetic_function("CheckInput");
    input_fn.parameters.push(parameter(
        "input",
        RawType {
            base: RawBaseType::Named {
                namespace: namespace.clone(),
                name: name.clone(),
                kind: RawNamedKind::NativeStruct {
                    layout: input_raw.clone(),
                },
            },
            pointer_depth: 1,
            constness: RawConstness::Const,
        },
        RawDirection::In,
    ));
    let input_projected = project_one(input_fn);
    let InputExpression::NativeAggregate {
        layout: input_layout,
        ..
    } = &input_projected.inputs[0]
    else {
        panic!("expected INPUT NativeAggregate");
    };
    assert!(!input_layout.by_value_compatible);
    assert_eq!((input_layout.x86.size, input_layout.x86.alignment), (28, 4));
    assert_eq!((input_layout.x64.size, input_layout.x64.alignment), (40, 8));
    assert_eq!(
        (input_layout.arm64.size, input_layout.arm64.alignment),
        (40, 8)
    );
    assert_eq!(input_layout.x86.fields[1].offset, 4);
    assert_eq!(input_layout.x64.fields[1].offset, 8);
    assert_eq!(input_layout.arm64.fields[1].offset, 8);

    // DEVMODEW (via EnumDisplaySettingsW): x86/x64/arm64=(220,4).
    let enum_display =
        metadata_function(&path, "Windows.Win32.Graphics.Gdi", "EnumDisplaySettingsW");
    let enum_display_projected = project_one(enum_display);
    let InputExpression::NativeAggregate {
        layout: devmodew, ..
    } = &enum_display_projected.inputs[2]
    else {
        panic!("expected DEVMODEW NativeAggregate");
    };
    assert!(!devmodew.by_value_compatible);
    for arch in [&devmodew.x86, &devmodew.x64, &devmodew.arm64] {
        assert_eq!((arch.size, arch.alignment), (220, 4));
        let offset_of = |name: &str| {
            arch.fields
                .iter()
                .find(|field| field.name == name)
                .unwrap_or_else(|| panic!("missing DEVMODEW field {name}"))
                .offset
        };
        assert_eq!(offset_of("dmDeviceName"), 0);
        assert_eq!(offset_of("dmSpecVersion"), 64);
        assert_eq!(offset_of("dmFields"), 72);
        assert_eq!(offset_of("Anonymous1"), 76);
        assert_eq!(offset_of("dmColor"), 92);
        assert_eq!(offset_of("dmFormName"), 102);
        assert_eq!(offset_of("dmLogPixels"), 166);
        assert_eq!(offset_of("dmBitsPerPel"), 168);
        assert_eq!(offset_of("Anonymous2"), 180);
        assert_eq!(offset_of("dmDisplayFrequency"), 184);
        assert_eq!(offset_of("dmPanningHeight"), 216);
    }

    // IN_ADDR (via inet_ntoa's raw param): x86/x64/arm64=(4,4), union at offset 0.
    let inet_ntoa = metadata_function(&path, "Windows.Win32.Networking.WinSock", "inet_ntoa");
    let mut in_addr_fn = synthetic_function("CheckInAddr");
    let mut in_addr_param = inet_ntoa.parameters[0].typ.clone();
    in_addr_param.pointer_depth = 1;
    in_addr_fn
        .parameters
        .push(parameter("addr", in_addr_param, RawDirection::In));
    let in_addr_projected = project_one(in_addr_fn);
    let InputExpression::NativeAggregate {
        layout: in_addr, ..
    } = &in_addr_projected.inputs[0]
    else {
        panic!("expected IN_ADDR NativeAggregate");
    };
    assert!(!in_addr.by_value_compatible);
    for arch in [&in_addr.x86, &in_addr.x64, &in_addr.arm64] {
        assert_eq!((arch.size, arch.alignment), (4, 4));
        assert_eq!(arch.fields[0].offset, 0);
        assert!(matches!(
            &arch.fields[0].typ,
            NativeFieldType::Union {
                layout,
                by_value_compatible: false,
                ..
            } if layout.size == 4
                && layout.alignment == 4
                && layout.fields.iter().all(|f| f.offset == 0)
        ));
    }

    // OVERLAPPED and SYSTEM_INFO resolve nested anonymous unions cleanly and fail closed
    // strictly on pointer/handle field ownership (never on missing nested layout!).
    for (ns, name) in [
        ("Windows.Win32.System.IO", "CancelIoEx"),
        ("Windows.Win32.System.IO", "DeviceIoControl"),
        ("Windows.Win32.System.SystemInformation", "GetSystemInfo"),
    ] {
        let raw = metadata_function(&path, ns, name);
        let projection = project_apis(&apis(vec![raw]));
        assert!(projection.projected.functions.is_empty(), "{ns}::{name}");
        assert_eq!(projection.omitted.len(), 1, "{ns}::{name}");
        assert!(
            projection.omitted[0]
                .reason
                .contains("pointer-bearing native aggregate requires retained pointee ownership"),
            "{ns}::{name}: {:?}",
            projection.omitted[0]
        );
    }
}

#[test]
fn real_metadata_size_t_handle_array_and_nested_pod_by_value_regressions() {
    let Some(path) = metadata() else { return };

    // 1. SIZE_T buffer counts: VirtualQuery, HeapSetInformation (nullable void* + SIZE_T),
    //    and WSCGetProviderInfo (InOut SIZE_T*).
    let virtual_query = metadata_function(&path, "Windows.Win32.System.Memory", "VirtualQuery");
    let (vq_gen, vq_omitted) =
        generate_apis_files(&apis(vec![virtual_query]), "@test/runtime/win32");
    assert!(vq_omitted.is_empty(), "{vq_omitted:?}");
    assert!(vq_gen.js.contains("DynWin32.u64(BigInt(_bufferCount("));

    let heap_set = metadata_function(&path, "Windows.Win32.System.Memory", "HeapSetInformation");
    let (hs_gen, hs_omitted) = generate_apis_files(&apis(vec![heap_set]), "@test/runtime/win32");
    assert!(hs_omitted.is_empty(), "{hs_omitted:?}");
    assert!(
        hs_gen
            .js
            .contains("DynWin32.u64(BigInt(_bufferCount(heapInformation, 1)))")
    );
    assert!(
        hs_gen
            .dts
            .contains("heapInformation: Buffer | Uint8Array | null")
    );

    let wsc_get = metadata_function(
        &path,
        "Windows.Win32.Networking.WinSock",
        "WSCGetProviderInfo",
    );
    let wsc_projected = project_one(wsc_get);
    assert!(matches!(
        wsc_projected
            .inputs
            .iter()
            .find(|i| matches!(i, InputExpression::BufferLength { .. })),
        Some(InputExpression::BufferLength {
            divisor: 1,
            abi: AbiType::U64,
            ..
        })
    ));

    // 2. Borrowed HANDLE[] input: WaitForMultipleObjects (element size 8, alignment 8).
    let wait_multi = metadata_function(
        &path,
        "Windows.Win32.System.Threading",
        "WaitForMultipleObjects",
    );
    let (wm_gen, wm_omitted) = generate_apis_files(&apis(vec![wait_multi]), "@test/runtime/win32");
    assert!(wm_omitted.is_empty(), "{wm_omitted:?}");
    assert!(
        wm_gen
            .js
            .contains("DynWin32.alignedDataPointer(handles, 8, false)")
    );
    assert!(wm_gen.js.contains("DynWin32.u32(_bufferCount(handles, 8))"));

    // 3. Writable handle array outputs remain fail-closed (ExtractIconExW, GetProcessHeaps).
    for (ns, name) in [
        ("Windows.Win32.UI.Shell", "ExtractIconExW"),
        ("Windows.Win32.System.Memory", "GetProcessHeaps"),
    ] {
        let raw = metadata_function(&path, ns, name);
        let projection = project_apis(&apis(vec![raw]));
        assert!(projection.projected.functions.is_empty(), "{ns}::{name}");
        assert!(
            projection.omitted[0]
                .reason
                .contains("writable handle array"),
            "{ns}::{name}: {:?}",
            projection.omitted[0]
        );
    }

    // 4. Nested POD by-value struct: WlanSetProfileEapUserData (EAP_METHOD_TYPE containing EAP_TYPE).
    let wlan_eap = metadata_function(
        &path,
        "Windows.Win32.NetworkManagement.WiFi",
        "WlanSetProfileEapUserData",
    );
    let wlan_projected = project_one(wlan_eap);
    let eap_layout = wlan_projected
        .inputs
        .iter()
        .find_map(|input| match input {
            InputExpression::NativeAggregate {
                layout,
                by_value: true,
                ..
            } if layout.name == "EAP_METHOD_TYPE" => Some(layout),
            _ => None,
        })
        .expect("EAP_METHOD_TYPE must project by value");
    assert!(eap_layout.by_value_compatible);
    for arch in [&eap_layout.x86, &eap_layout.x64, &eap_layout.arm64] {
        assert_eq!((arch.size, arch.alignment), (16, 4));
        assert!(matches!(
            &arch.fields[0].typ,
            NativeFieldType::Struct {
                by_value_compatible: true,
                layout,
                ..
            } if layout.size == 12 && layout.alignment == 4
        ));
    }
}
