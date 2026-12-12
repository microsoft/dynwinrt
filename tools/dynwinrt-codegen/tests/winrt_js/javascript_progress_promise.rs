// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use dynwinrt_codegen::codegen::{project, projected::ProjectedFile, render_dts, render_js};
use dynwinrt_codegen::meta::{ClassMeta, InterfaceMeta, MethodMeta, ParamDirection, ParamMeta};
use dynwinrt_codegen::types::TypeMeta;

use crate::support;

fn method(name: &str, slot: usize, action: bool, parameter: bool) -> MethodMeta {
    MethodMeta {
        name: name.into(),
        raw_name: name.into(),
        vtable_index: slot,
        params: if parameter {
            vec![ParamMeta {
                name: "value".into(),
                typ: TypeMeta::U32,
                direction: ParamDirection::In,
            }]
        } else {
            Vec::new()
        },
        return_type: Some(if action {
            TypeMeta::AsyncActionWithProgress(Box::new(TypeMeta::U32))
        } else {
            TypeMeta::AsyncOperationWithProgress(Box::new(TypeMeta::U32), Box::new(TypeMeta::U32))
        }),
        ..Default::default()
    }
}

fn progress_probe() -> ProjectedFile {
    let class = ClassMeta {
        name: "ProgressProbe".into(),
        namespace: "Tests".into(),
        full_name: "Tests.ProgressProbe".into(),
        default_interface: Some(InterfaceMeta {
            name: "IProgressProbe".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
            methods: vec![
                method("RunOperation", 6, false, false),
                method("RunAction", 7, true, false),
                method("RunOverloadedOperation", 8, false, false),
                method("RunOverloadedOperation", 9, false, true),
                method("RunOverloadedAction", 10, true, false),
                method("RunOverloadedAction", 11, true, true),
                method("RunCrossOperation", 12, false, false),
                method("RunCrossAction", 13, true, false),
            ],
            ..Default::default()
        }),
        required_interfaces: vec![InterfaceMeta {
            name: "IProgressProbe2".into(),
            iid: "22222222-2222-2222-2222-222222222222".into(),
            methods: vec![
                method("RunCrossOperation", 6, false, true),
                method("RunCrossAction", 7, true, true),
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    project::project_class(
        &Default::default(),
        &class,
        &HashSet::from(["ProgressProbe".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    )
}

#[test]
fn generated_progress_promises_register_native_completion_once() {
    let projected = progress_probe();
    let source = format!(
        "const generatedSource = {};\nconst lifetimeSource = {};\n{}",
        serde_json::to_string(&render_js::render(&projected)).unwrap(),
        serde_json::to_string(
            dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_JS
        )
        .unwrap(),
        include_str!("../fixtures/javascript_progress_promise.cjs"),
    );
    let mut child = Command::new("node")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("Node is required for generated progress Promise execution tests");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(source.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn generated_progress_promise_declarations_pass_strict_tsc() {
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };
    let directory = support::TempDir::new("progress-promise-types");
    fs::write(
        directory.path().join("ProgressProbe.d.ts"),
        render_dts::render(&progress_probe()),
    )
    .unwrap();
    support::write_winrt_runtime_stub(directory.path());
    fs::write(
        directory.path().join("consumer.ts"),
        r#"import type { AsyncStatus } from '@microsoft/dynwinrt';
import { ProgressProbe } from './ProgressProbe.js';
declare const probe: ProgressProbe;
declare const signal: AbortSignal;

async function consume() {
    const operation = probe.runOperation(signal);
    const id: number = operation.id;
    const status: AsyncStatus = operation.status;
    const errorCode: number = operation.errorCode;
    const number: number = await operation;
    const promise: Promise<number> = operation.toPromise();
    const chained: typeof operation = operation.progress(value => { const n: number = value; void n; });
    const together: number[] = await Promise.all([operation, promise, chained.toPromise()]);
    const action: Promise<void> = probe.runAction(signal).progress(value => { const n: number = value; void n; }).toPromise();
    const nothing: void = await action;
    const short: Promise<number> = probe.runOverloadedOperation(signal).toPromise();
    const long: Promise<number> = probe.runOverloadedOperation(7, signal).toPromise();
    const shortAction: Promise<void> = probe.runOverloadedAction(signal).toPromise();
    const longAction: Promise<void> = probe.runOverloadedAction(7, signal).toPromise();
    const cross: Promise<number> = probe.runCrossOperation(7, signal).toPromise();
    const crossAction: Promise<void> = probe.runCrossAction(7, signal).toPromise();
    operation.cancel();
    // @ts-expect-error IAsyncInfo.id is read-only.
    operation.id = 1;
    // @ts-expect-error IAsyncInfo.status is read-only.
    operation.status = 0;
    // @ts-expect-error IAsyncInfo.errorCode is read-only.
    operation.errorCode = 0;
    // @ts-expect-error Progress is projected to a number, not a raw native value.
    operation.progress((value: string) => { void value; });
    // @ts-expect-error Action-with-progress resolves to void.
    const invalid: Promise<number> = probe.runAction().toPromise();
    void [id, status, errorCode, number, together, nothing, short, long, shortAction, longAction, cross, crossAction, invalid];
}
void consume;
"#,
    )
    .unwrap();
    support::run_strict_tsc(&tsc, directory.path());
}
