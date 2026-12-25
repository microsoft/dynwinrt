// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Focused regression tests for JS/TS WinRT codegen P0 fixes:
//! - B03: `[Flags]` enum `.d.ts` bitwise usability & struct enum field typing
//! - B10: Static property setters & static events
//! - D02: `onceXxx` synchronous-trigger TDZ safety & `offXxx` dual compatibility
//! - B11: Overload dispatch shadowing, cross-interface arities/cleanup, `Uint8Array`/`BigInt`
//! - B20: Nullable `RuntimeClass` elements in `vector_item_wrap_expr`
//! - C09: `IMap` / `IMapView` iteration protocol, `delete(): boolean`, `set(): this`
//! - E13: Standalone interface `ProjectedLifetimeScope` tracking & temporary handle cleanup

use crate::support;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use dynwinrt_codegen::codegen::projected::{
    AsyncKind, JsArgumentKind, ProjectedClass, ProjectedFile, ProjectedIidConst, ProjectedImport,
    ProjectedMember, ProjectedMethod, ProjectedParam, ProjectedRequiredIface,
    RequiredIfaceDisposition,
};
use dynwinrt_codegen::codegen::{project, render_dts, render_js};
use dynwinrt_codegen::meta::{
    ClassMeta, InterfaceMeta, MethodMeta, PIID_IOBSERVABLE_VECTOR, PIID_IVECTOR, ParamDirection,
    ParamMeta,
};
use dynwinrt_codegen::types::{EnumMember, FieldMeta, TypeMeta};

const PIID_IMAP: &str = "3c2925fe-8519-45c1-aa79-197b6718c1c1";
const PIID_IITERABLE: &str = "faa585ea-6214-4217-afda-7f46de5869b3";
const PIID_IITERATOR: &str = "6a79e863-4300-459a-9966-cbb660963ee1";
const PIID_IKVP: &str = "02b51929-c1c4-4a7e-8940-0312b5c18500";
const ISTRINGABLE_IID: &str = "96369f54-8eb6-48f0-abce-c1b211e627c3";
const ICLOSABLE_IID: &str = "30d5a829-7fa4-4026-83bb-d75bae4ea99e";

fn run_node(source: &str) {
    let prelude = format!(
        "const __realLifetime = (() => {{ const exports = {{}}; new Function('exports', {})(exports); return exports; }})();\n",
        serde_json::to_string(
            dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_JS
        )
        .unwrap()
    );
    let mut child = Command::new("node")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("Node.js is required for JS codegen regression tests");
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(prelude.as_bytes()).unwrap();
    stdin.write_all(source.as_bytes()).unwrap();
    drop(stdin);
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "Node script failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr),
    );
}

#[test]
fn array_outputs_release_containers_unused_elements_and_partial_results() {
    run_node(
        r#"
const assert = require('node:assert/strict');
const { projectOwnedArrayValue, projectOwnedOutputs, consumeOwnedArrayValue } = __realLifetime;
const handle = () => ({ releases: 0, release() { this.releases++; } });
const elements = [handle(), handle(), handle()];
const raw = { ...handle(), arrayValues: () => elements.slice() };
const count = { ...handle(), toNumber: () => 1 };
const [item] = projectOwnedOutputs([raw, count], [
  (_, take, n) => projectOwnedArrayValue(take(), v => ({ _obj: v }), n),
], 1);
assert.equal(item._obj, elements[0]);
assert.deepEqual([raw, count, ...elements].map(v => v.releases), [1, 1, 0, 1, 1]);
__realLifetime.releaseProjected(item);

const sources = [handle(), handle(), handle(), handle()];
const cast = handle();
const outer = { ...handle(), arrayValues: () => sources.slice() };
const sibling = handle();
assert.throws(() => projectOwnedOutputs([outer, sibling], [
  (_, take) => projectOwnedArrayValue(take(), (v, i) => {
    if (i === 0) return v;
    if (i === 1) return { _obj: cast };
    throw Error('bad item');
  }),
  v => v,
]), /bad item/);
for (const v of [outer, sibling, cast, ...sources]) assert.equal(v.releases, 1);

const view = handle();
const typed = { ...handle(), asArray: () => view };
assert.throws(() => consumeOwnedArrayValue(typed, () => { throw Error('bad vector'); }), /bad vector/);
assert.equal(view.releases, 1);
assert.equal(typed.releases, 1);
"#,
    );
}

fn param(name: &str, typ: TypeMeta) -> ParamMeta {
    ParamMeta {
        name: name.into(),
        typ,
        direction: ParamDirection::In,
    }
}

fn event_handler_delegate(name: &str, iid: &str, arg_type: TypeMeta) -> InterfaceMeta {
    InterfaceMeta {
        namespace: "Tests".into(),
        name: name.into(),
        iid: iid.into(),
        methods: vec![
            MethodMeta {
                name: ".ctor".into(),
                raw_name: ".ctor".into(),
                ..Default::default()
            },
            MethodMeta {
                name: "Invoke".into(),
                raw_name: "Invoke".into(),
                vtable_index: 3,
                params: vec![param("sender", TypeMeta::Object), param("args", arg_type)],
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

// ============================================================================
// B03: [Flags] enum .d.ts bitwise usability & struct enum field types
// ============================================================================

#[test]
fn b03_flags_enums_allow_bitwise_ops_and_struct_fields_preserve_enum_types() {
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };

    let flags_enum = TypeMeta::Enum {
        namespace: "Tests".into(),
        name: "AccessFlags".into(),
        underlying: Box::new(TypeMeta::U32),
        members: vec![
            EnumMember {
                name: "None".into(),
                value: 0,
                doc: None,
            },
            EnumMember {
                name: "Read".into(),
                value: 1,
                doc: None,
            },
            EnumMember {
                name: "Write".into(),
                value: 2,
                doc: None,
            },
        ],
        is_flags: true,
        doc: None,
        deprecated: None,
    };
    let closed_enum = TypeMeta::Enum {
        namespace: "Tests".into(),
        name: "StatusKind".into(),
        underlying: Box::new(TypeMeta::I32),
        members: vec![
            EnumMember {
                name: "Idle".into(),
                value: 0,
                doc: None,
            },
            EnumMember {
                name: "Busy".into(),
                value: 1,
                doc: None,
            },
        ],
        is_flags: false,
        doc: None,
        deprecated: None,
    };
    let record = TypeMeta::Struct {
        namespace: "Tests".into(),
        name: "AuditRecord".into(),
        fields: vec![
            FieldMeta {
                name: "Flags".into(),
                typ: flags_enum.clone(),
            },
            FieldMeta {
                name: "Status".into(),
                typ: closed_enum.clone(),
            },
        ],
    };
    let probe = InterfaceMeta {
        namespace: "Tests".into(),
        name: "IAuditProbe".into(),
        iid: "11111111-2222-3333-4444-555555555551".into(),
        methods: vec![MethodMeta {
            name: "Submit".into(),
            raw_name: "Submit".into(),
            vtable_index: 6,
            params: vec![param("record", record.clone())],
            return_type: Some(record),
            ..Default::default()
        }],
        ..Default::default()
    };

    let known = HashSet::from([
        "AccessFlags".into(),
        "StatusKind".into(),
        "IAuditProbe".into(),
    ]);
    let flags_dts = render_dts::render(&project::project_enum(&flags_enum).unwrap());
    let closed_dts = render_dts::render(&project::project_enum(&closed_enum).unwrap());
    let probe_dts = render_dts::render(&project::project_interface(
        &Default::default(),
        &probe,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));

    assert!(
        flags_dts.contains(
            "export type AccessFlags = (typeof AccessFlags)[keyof typeof AccessFlags] | (number & {});"
        ),
        "{flags_dts}"
    );
    assert!(
        closed_dts.contains("export type StatusKind = 0 | 1;"),
        "{closed_dts}"
    );
    assert!(
        closed_dts.contains("readonly 0: 'Idle';") && closed_dts.contains("readonly 1: 'Busy';"),
        "{closed_dts}"
    );
    assert!(
        !closed_dts.contains("[value: number]: string"),
        "{closed_dts}"
    );
    assert!(probe_dts.contains("flags: AccessFlags;"), "{probe_dts}");
    assert!(probe_dts.contains("status: StatusKind;"), "{probe_dts}");

    // Unknown enum fallback in struct field must degrade cleanly to number instead of dangling ref.
    let partial_dts = render_dts::render(&project::project_interface(
        &Default::default(),
        &probe,
        &HashSet::from(["IAuditProbe".into()]),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    assert!(partial_dts.contains("flags: number;"), "{partial_dts}");
    assert!(partial_dts.contains("status: number;"), "{partial_dts}");

    let tmp = support::TempDir::new("b03-flags-struct-enums");
    fs::write(tmp.path().join("AccessFlags.d.ts"), &flags_dts).unwrap();
    fs::write(tmp.path().join("StatusKind.d.ts"), &closed_dts).unwrap();
    fs::write(tmp.path().join("IAuditProbe.d.ts"), &probe_dts).unwrap();
    fs::write(
        tmp.path().join("consumer.ts"),
        r#"import { AccessFlags } from './AccessFlags.js';
import { StatusKind } from './StatusKind.js';
import { IAuditProbe, AuditRecord } from './IAuditProbe.js';

declare const probe: IAuditProbe;
const combined: AccessFlags = AccessFlags.Read | AccessFlags.Write;
const masked: AccessFlags = combined & ~AccessFlags.Read;
const record: AuditRecord = { flags: combined, status: StatusKind.Busy };
const out: AuditRecord = probe.submit(record);
const status: StatusKind = out.status;
const flags: AccessFlags = out.flags;

// @ts-expect-error Flags enum rejects strings.
const badFlags: AccessFlags = 'Read';
// @ts-expect-error Flags enum rejects null.
const nullFlags: AccessFlags = null;
// @ts-expect-error Closed non-flags enum still rejects arbitrary numbers.
const badStatus: StatusKind = 999;
// @ts-expect-error Struct closed enum field rejects arbitrary numbers.
const badRecord: AuditRecord = { flags: masked, status: 999 };

void [status, flags, badFlags, nullFlags, badStatus, badRecord];
"#,
    )
    .unwrap();
    support::write_winrt_runtime_stub(tmp.path());
    support::run_strict_tsc(&tsc, tmp.path());
}

// ============================================================================
// B10 & D02: Static property setters/events, onceXxx TDZ safety, offXxx contract
// ============================================================================

#[test]
fn b10_d02_static_properties_events_once_sync_trigger_and_off_contract() {
    let delegate = event_handler_delegate(
        "NoticeHandler",
        "aaaa1111-2222-3333-4444-555555555555",
        TypeMeta::String,
    );
    let delegate_typ = TypeMeta::Delegate {
        namespace: "Tests".into(),
        name: "NoticeHandler".into(),
        iid: delegate.iid.clone(),
    };
    let class = ClassMeta {
        namespace: "Tests".into(),
        name: "GlobalHub".into(),
        full_name: "Tests.GlobalHub".into(),
        default_interface: Some(InterfaceMeta {
            namespace: "Tests".into(),
            name: "IGlobalHub".into(),
            iid: "bbbb1111-2222-3333-4444-555555555555".into(),
            methods: vec![
                MethodMeta {
                    name: "add_LocalNotice".into(),
                    raw_name: "add_LocalNotice".into(),
                    vtable_index: 6,
                    params: vec![param("handler", delegate_typ.clone())],
                    return_type: Some(TypeMeta::I64),
                    is_event_add: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "remove_LocalNotice".into(),
                    raw_name: "remove_LocalNotice".into(),
                    vtable_index: 7,
                    params: vec![param("token", TypeMeta::I64)],
                    is_event_remove: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        static_interfaces: vec![InterfaceMeta {
            namespace: "Tests".into(),
            name: "IGlobalHubStatics".into(),
            iid: "cccc1111-2222-3333-4444-555555555555".into(),
            methods: vec![
                MethodMeta {
                    name: "get_Mode".into(),
                    raw_name: "get_Mode".into(),
                    vtable_index: 6,
                    return_type: Some(TypeMeta::I32),
                    is_property_getter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "put_Mode".into(),
                    raw_name: "put_Mode".into(),
                    vtable_index: 7,
                    params: vec![param("value", TypeMeta::I32)],
                    is_property_setter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "put_Secret".into(),
                    raw_name: "put_Secret".into(),
                    vtable_index: 8,
                    params: vec![param("value", TypeMeta::String)],
                    is_property_setter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "add_Changed".into(),
                    raw_name: "add_Changed".into(),
                    vtable_index: 9,
                    params: vec![param("handler", delegate_typ)],
                    return_type: Some(TypeMeta::I64),
                    is_event_add: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "remove_Changed".into(),
                    raw_name: "remove_Changed".into(),
                    vtable_index: 10,
                    params: vec![param("token", TypeMeta::I64)],
                    is_event_remove: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        required_interfaces: vec![InterfaceMeta {
            namespace: "Tests".into(),
            name: "IGlobalHubMode".into(),
            iid: "dddd1111-2222-3333-4444-555555555555".into(),
            methods: vec![MethodMeta {
                name: "get_Mode".into(),
                raw_name: "get_Mode".into(),
                vtable_index: 6,
                return_type: Some(TypeMeta::String),
                is_property_getter: true,
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    let known = HashSet::from(["GlobalHub".into(), "NoticeHandler".into()]);
    let delegate_names = HashSet::from(["NoticeHandler".into()]);
    let (delegate_sigs, delegate_refs) = project::build_delegate_signatures(
        &Default::default(),
        std::slice::from_ref(&delegate),
        &delegate_names,
        &known,
    );
    let projected_class = project::project_class(
        &Default::default(),
        &class,
        &known,
        &delegate_names,
        &HashSet::new(),
        &delegate_sigs,
        &delegate_refs,
    );
    let projected_delegate = project::project_delegate(
        &Default::default(),
        &delegate,
        &known,
        &delegate_sigs,
        &delegate_refs,
    );
    let class_js = render_js::render(&projected_class);
    let class_dts = render_dts::render(&projected_class);
    let delegate_dts = render_dts::render(&projected_delegate);

    // No raw static putMode/addChanged/removeChanged methods, and no duplicate off* methods!
    assert!(!class_js.contains("static putMode("), "{class_js}");
    assert!(!class_js.contains("static putSecret("), "{class_js}");
    assert!(!class_js.contains("static addChanged("), "{class_js}");
    assert!(!class_js.contains("static removeChanged("), "{class_js}");
    assert_eq!(
        class_js.matches("static offChanged(").count(),
        1,
        "{class_js}"
    );
    assert_eq!(class_js.matches("offLocalNotice(").count(), 1, "{class_js}");
    assert!(
        class_dts.contains("static get mode(): number;"),
        "{class_dts}"
    );
    assert!(
        class_dts.contains("static set mode(value: number);"),
        "{class_dts}"
    );
    assert!(
        class_dts.contains("static set secret(value: string);"),
        "{class_dts}"
    );
    assert!(class_dts.contains("get mode(): string;"), "{class_dts}");
    assert!(class_dts.contains("static onChanged("), "{class_dts}");
    assert!(class_dts.contains("static onceChanged("), "{class_dts}");
    assert!(
        class_dts.contains("static offChanged(token: (() => void) | DynWinRtValue): void;"),
        "{class_dts}"
    );

    // Execute generated JS in Node to verify static setters, static/instance events,
    // synchronous-trigger TDZ safety in once*, and off* dual compatibility.
    run_node(&format!(
        r#"
const assert = require('node:assert/strict');
const vm = require('node:vm');

let staticMode = 1;
let staticSecret = '';
let nextToken = 100;
const removedTokens = [];
const activeHandlers = new Map();
let fireSyncCount = 0;

const sig = {{ addIn() {{ return this; }}, addOut() {{ return this; }} }};
const makeIface = (name) => ({{
  addMethod() {{ return this; }},
  method(slot) {{
    if (name === 'IGlobalHubStatics' && slot === 6) {{
      return {{ getI32() {{ return staticMode; }}, invoke() {{ return {{ toNumber: () => staticMode }}; }} }};
    }}
    if (name === 'IGlobalHubStatics' && slot === 7) {{
      return {{ setI32(_obj, v) {{ staticMode = v; }}, invoke(_obj, [v]) {{ staticMode = v; }} }};
    }}
    if (name === 'IGlobalHubStatics' && slot === 8) {{
      return {{ setHstring(_obj, v) {{ staticSecret = v; }}, invoke(_obj, [v]) {{ staticSecret = v; }} }};
    }}
    if ((name === 'IGlobalHubStatics' && slot === 9) || (name === 'IGlobalHub' && slot === 6)) {{
      return {{
        invoke(_obj, [handler]) {{
          const id = nextToken++;
          const tok = {{ id, released: 0, release() {{ this.released++; }} }};
          activeHandlers.set(id, handler.cb);
          for (let i = 0; i < fireSyncCount; i++) handler.cb(null, 'sync-' + i);
          return tok;
        }},
      }};
    }}
    if ((name === 'IGlobalHubStatics' && slot === 10) || (name === 'IGlobalHub' && slot === 7)) {{
      return {{
        invoke(_obj, [tok]) {{
          removedTokens.push(tok.id);
          activeHandlers.delete(tok.id);
        }},
      }};
    }}
    if (name === 'IGlobalHubMode' && slot === 6) {{
      return {{ getString() {{ return 'instance-mode'; }} }};
    }}
    throw new Error('unexpected ' + name + ':' + slot);
  }},
}});

const runtime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    i32() {{}}, i64() {{}}, hstring() {{}}, object() {{}}, delegate() {{}},
    registerInterface(name) {{ return makeIface(name); }},
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtValue: {{
    i32: v => v, i64: v => v, hstring: v => v,
    activationFactory: () => ({{ cast: () => ({{ release() {{}} }}), release() {{}} }}),
  }},
}};
const delegateMod = {{
  NoticeHandlerCreate(cb) {{
    return {{ cb, released: 0, release() {{ this.released++; }} }};
  }},
}};
const lifetime = __realLifetime;

const exports = {{}};
vm.runInNewContext({}, {{
  exports,
  require(id) {{
    if (id === '@microsoft/dynwinrt') return runtime;
    if (id === './NoticeHandler.js') return delegateMod;
    if (id === './lifetime.js') return lifetime;
    throw new Error('unexpected require: ' + id);
  }},
}});

const {{ GlobalHub }} = exports;

// Static property getter/setter & write-only setter
assert.equal(GlobalHub.mode, 1);
GlobalHub.mode = 42;
assert.equal(GlobalHub.mode, 42);
GlobalHub.secret = 'top-secret';
assert.equal(staticSecret, 'top-secret');

// Instance property with same name on required interface does not collide with static property
let castReleases = 0;
const hub = Object.assign(Object.create(GlobalHub.prototype), {{
  _obj: {{ cast: () => ({{ release() {{ castReleases++; }} }}) }},
}});
assert.equal(hub.mode, 'instance-mode');
assert.equal(castReleases, 1);

// D02: onceChanged firing synchronously TWICE inside add_Changed (no TDZ crash, fires once, unsubscribes immediately)
fireSyncCount = 2;
const seenSync = [];
const syncCancel = GlobalHub.onceChanged((_s, msg) => seenSync.push(msg));
assert.deepEqual(seenSync, ['sync-0'], 'once callback must fire exactly once even under synchronous re-entrancy');
assert.deepEqual(removedTokens, [100], 'once must unsubscribe immediately after add returns');
syncCancel();
assert.deepEqual(removedTokens, [100], 'repeated cancel must be idempotent');

// D02: onceLocalNotice cancelled before firing never invokes callback on late delivery
fireSyncCount = 0;
const lateCalls = [];
const cancelEarly = hub.onceLocalNotice((_s, msg) => lateCalls.push(msg));
const savedCb = activeHandlers.get(101);
hub.offLocalNotice(cancelEarly);
assert.deepEqual(removedTokens, [100, 101]);
savedCb(null, 'late');
assert.deepEqual(lateCalls, [], 'cancelled once handler must ignore late events');

// D02: offChanged accepts both onChanged handle AND raw token, and rejects raw listener callbacks
const unsub = GlobalHub.onChanged(() => assert.fail('listener must never be invoked by offChanged'));
GlobalHub.offChanged(unsub);
assert.deepEqual(removedTokens, [100, 101, 102]);
GlobalHub.offChanged(unsub); // idempotent
assert.deepEqual(removedTokens, [100, 101, 102]);

let listenerInvoked = false;
const rawListener = () => {{ listenerInvoked = true; }};
assert.throws(
  () => GlobalHub.offChanged(rawListener),
  {{ name: 'TypeError', message: /expects the unsubscribe function/ }},
);
assert.equal(listenerInvoked, false, 'offChanged must not invoke an arbitrary callback function');

// Raw token remains accepted
GlobalHub.offChanged({{ id: 999 }});
assert.deepEqual(removedTokens, [100, 101, 102, 999]);

// onceXxx validates callback synchronously BEFORE subscribing natively
const tokenBeforeBadOnce = nextToken;
for (const bad of [async () => {{}}, function* () {{}}, 42]) {{
  assert.throws(
    () => GlobalHub.onceChanged(bad),
    {{ name: 'TypeError' }},
  );
  assert.throws(
    () => hub.onceLocalNotice(bad),
    {{ name: 'TypeError' }},
  );
}}
assert.equal(nextToken, tokenBeforeBadOnce, 'rejected onceXxx callbacks must not subscribe natively');
assert.equal(activeHandlers.size, 0);
"#,
        serde_json::to_string(&class_js).unwrap(),
    ));

    // Verify strict TypeScript compilation
    if let Some(tsc) = support::resolve_tsc() {
        let tmp = support::TempDir::new("b10-d02-static-events");
        fs::write(tmp.path().join("GlobalHub.d.ts"), &class_dts).unwrap();
        fs::write(tmp.path().join("NoticeHandler.d.ts"), &delegate_dts).unwrap();
        fs::write(
            tmp.path().join("consumer.ts"),
            r#"import { DynWinRtValue } from '@microsoft/dynwinrt';
import { GlobalHub } from './GlobalHub.js';

declare const hub: GlobalHub;
declare const rawToken: DynWinRtValue;

const m: number = GlobalHub.mode;
GlobalHub.mode = 5;
GlobalHub.secret = 'abc';
const instMode: string = hub.mode;

const unsub1: () => void = GlobalHub.onChanged((_s, a) => { const s: string = a; void s; });
const unsub2: () => void = GlobalHub.onceChanged((_s, a) => { const s: string = a; void s; });
GlobalHub.offChanged(unsub1);
GlobalHub.offChanged(unsub2);
GlobalHub.offChanged(rawToken);

// @ts-expect-error Static mode setter rejects string.
GlobalHub.mode = 'bad';
// @ts-expect-error offChanged rejects numbers.
GlobalHub.offChanged(42);
// @ts-expect-error Write-only static secret setter rejects numbers.
GlobalHub.secret = 123;

void [m, instMode];
"#,
        )
        .unwrap();
        support::write_winrt_runtime_stub(tmp.path());
        support::run_strict_tsc(&tsc, tmp.path());
    }
}

// ============================================================================
// B11: Overload dispatch (no shadowing, cross-interface, Uint8Array, BigInt)
// ============================================================================

#[test]
fn b11_overload_dispatch_handles_classes_structs_uint8array_bigint_and_cross_interface() {
    let file_class = TypeMeta::RuntimeClass {
        namespace: "Tests".into(),
        name: "AlphaItem".into(),
        default_interface: None,
    };
    let folder_class = TypeMeta::RuntimeClass {
        namespace: "Tests".into(),
        name: "BetaItem".into(),
        default_interface: None,
    };
    let point_struct = TypeMeta::Struct {
        namespace: "Tests".into(),
        name: "Pt".into(),
        fields: vec![
            FieldMeta {
                name: "X".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Y".into(),
                typ: TypeMeta::F32,
            },
        ],
    };
    let size_struct = TypeMeta::Struct {
        namespace: "Tests".into(),
        name: "Sz".into(),
        fields: vec![
            FieldMeta {
                name: "Width".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Height".into(),
                typ: TypeMeta::F32,
            },
        ],
    };

    let dispatcher_class = ClassMeta {
        namespace: "Tests".into(),
        name: "Dispatcher".into(),
        full_name: "Tests.Dispatcher".into(),
        default_interface: Some(InterfaceMeta {
            namespace: "Tests".into(),
            name: "IDispatcher".into(),
            iid: "1111aaaa-2222-3333-4444-555555555555".into(),
            methods: vec![
                // Same-arity NamedObject vs NamedObject
                MethodMeta {
                    name: "Process".into(),
                    raw_name: "ProcessAlpha".into(),
                    vtable_index: 6,
                    params: vec![param("item", file_class.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Process".into(),
                    raw_name: "ProcessBeta".into(),
                    vtable_index: 7,
                    params: vec![param("item", folder_class.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // Same-arity ByteArray vs NamedObject
                MethodMeta {
                    name: "Send".into(),
                    raw_name: "SendItem".into(),
                    vtable_index: 8,
                    params: vec![param("item", file_class.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Send".into(),
                    raw_name: "SendBytes".into(),
                    vtable_index: 9,
                    params: vec![param("bytes", TypeMeta::Array(Box::new(TypeMeta::U8)))],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // Same-arity BigInt (u64) vs String (safe JS numbers must route to u64!)
                MethodMeta {
                    name: "Find".into(),
                    raw_name: "FindByName".into(),
                    vtable_index: 10,
                    params: vec![param("name", TypeMeta::String)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Find".into(),
                    raw_name: "FindById".into(),
                    vtable_index: 11,
                    params: vec![param("id", TypeMeta::U64)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // Same-arity Struct vs Struct
                MethodMeta {
                    name: "Measure".into(),
                    raw_name: "MeasurePt".into(),
                    vtable_index: 12,
                    params: vec![param("pt", point_struct)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Measure".into(),
                    raw_name: "MeasureSz".into(),
                    vtable_index: 13,
                    params: vec![param("sz", size_struct)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // Same-name instance vs static method must stay separate
                MethodMeta {
                    name: "Ping".into(),
                    raw_name: "Ping".into(),
                    vtable_index: 14,
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        static_interfaces: vec![InterfaceMeta {
            namespace: "Tests".into(),
            name: "IDispatcherStatics".into(),
            iid: "2222aaaa-2222-3333-4444-555555555555".into(),
            methods: vec![MethodMeta {
                name: "Ping".into(),
                raw_name: "Ping".into(),
                vtable_index: 6,
                return_type: Some(TypeMeta::I32),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    let known = HashSet::from(["Dispatcher".into(), "AlphaItem".into(), "BetaItem".into()]);
    let projected = project::project_class(
        &Default::default(),
        &dispatcher_class,
        &known,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);
    assert!(
        !js.contains("typeof args[0] !== 'string'"),
        "must not emit bogus fallback shadowing:\n{js}"
    );

    // Also test unflattened cross-interface overloads (<, ==, > arities) via ProjectedFile directly!
    let make_method =
        |name: &str, params: Vec<(&str, &str, JsArgumentKind)>, slot: usize| -> ProjectedMethod {
            ProjectedMethod {
                name: name.into(),
                doc: None,
                params: params
                    .iter()
                    .map(|(p, t, _)| ProjectedParam {
                        name: (*p).into(),
                        ts_type: (*t).into(),
                        optional: false,
                        delegate_wrap: None,
                    })
                    .collect(),
                argument_kinds: params.into_iter().map(|(_, _, k)| Some(k)).collect(),
                return_type: "number".into(),
                async_kind: AsyncKind::None,
                is_static: false,
                invoke_expr: String::new(),
                sync_return_expr: Some(format!("{slot}")),
                async_convert_v: None,
                progress_convert: None,
                is_void: false,
                array_return_expr: None,
                delegate_wraps: vec![],
                js_only: false,
                overload_of: None,
                target_cast_iid: None,
            }
        };

    let cross_file = ProjectedFile {
        name: "CrossHost".into(),
        flags_helper: String::new(),
        imports: vec![ProjectedImport {
            symbols: vec!["WinGuid".into()],
            from: "@microsoft/dynwinrt".into(),
            runtime_only: false,
            dts_only: false,
            is_runtime_package: true,
        }],
        iid_consts: vec![ProjectedIidConst {
            name: "IID_ICross2".into(),
            rhs_expr: "WinGuid.parse('3333aaaa-2222-3333-4444-555555555555')".into(),
            ts_type: "WinGuid".into(),
            exported: false,
        }],
        registrations: vec![],
        structs: vec![],
        classes: vec![ProjectedClass {
            name: "CrossHost".into(),
            doc: None,
            members: vec![ProjectedMember::Method(make_method(
                "run",
                vec![
                    ("a", "string", JsArgumentKind::String),
                    ("b", "number", JsArgumentKind::Number),
                ],
                200,
            ))],
            required_ifaces: vec![ProjectedRequiredIface {
                name: "ICross2".into(),
                iid: "3333aaaa-2222-3333-4444-555555555555".into(),
                disposition: RequiredIfaceDisposition::InlineWrapper,
                members: vec![
                    // Fewer args (< main_required)
                    ProjectedMember::Method(make_method(
                        "run",
                        vec![("a", "string", JsArgumentKind::String)],
                        100,
                    )),
                    // Same arity (== main_required), different type
                    ProjectedMember::Method(make_method(
                        "run",
                        vec![
                            ("a", "number", JsArgumentKind::Number),
                            ("b", "number", JsArgumentKind::Number),
                        ],
                        201,
                    )),
                    // More args (> main_required)
                    ProjectedMember::Method(make_method(
                        "run",
                        vec![
                            ("a", "string", JsArgumentKind::String),
                            ("b", "number", JsArgumentKind::Number),
                            ("c", "boolean", JsArgumentKind::Boolean),
                        ],
                        300,
                    )),
                ],
                registration: None,
                has_static_from: true,
                has_parameterized_cast: false,
                is_closable: false,
            }],
            static_accessors: vec![],
            factory_bindings: vec![],
            is_closable: false,
            composable: None,
            runtime_class_registration: None,
            writable_props: None,
            shared_mixins: vec![],
            mixin_delegated_members: Default::default(),
        }],
        enums: vec![],
        ifaces: vec![],
        delegates: vec![],
        needs_unwrap_helper: false,
        needs_activation_factory: false,
    };
    let cross_js = render_js::render(&cross_file);

    run_node(&format!(
        r#"
const assert = require('node:assert/strict');
const vm = require('node:vm');

class AlphaItem {{ constructor() {{ this._obj = {{ kind: 'alpha' }}; }} }}
class BetaItem {{ constructor() {{ this._obj = {{ kind: 'beta' }}; }} }}
class DynWinRtArray {{
  static fromUint8Array(b) {{ return {{ toValue: () => ({{ kind: 'u8arr', b }}) }}; }}
  static fromU8Values(a) {{ return {{ toValue: () => ({{ kind: 'u8vec', a }}) }}; }}
}}
const sig = {{ addIn() {{ return this; }}, addOut() {{ return this; }} }};
const runtime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    i32() {{}}, u8() {{}}, u64() {{}}, f32() {{}}, hstring() {{}}, object() {{}}, arrayType() {{}},
    structType() {{}}, runtimeClass() {{}},
    registerInterface(name) {{
      return {{
        addMethod() {{ return this; }},
        method(slot) {{
          return {{
            invoke() {{ return {{ toNumber: () => (name === 'IDispatcherStatics' ? 1000 + slot : slot) }}; }},
          }};
        }},
      }};
    }},
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtArray,
  DynWinRtStruct: {{
    create() {{
      return {{ setF32() {{}}, toValue: () => ({{}}), release() {{}} }};
    }},
  }},
  DynWinRtValue: {{
    hstring: v => v, u64: v => v, nullValue: () => null,
    activationFactory: () => ({{ cast: () => ({{ release() {{}} }}), release() {{}} }}),
  }},
}};
let viewReleases = 0;
const lifetime = __realLifetime;

const mod = {{}};
vm.runInNewContext({}, {{
  exports: mod,
  Uint8Array,
  Buffer,
  require(id) {{
    if (id === '@microsoft/dynwinrt') return runtime;
    if (id === './AlphaItem.js') return {{ AlphaItem }};
    if (id === './BetaItem.js') return {{ BetaItem }};
    if (id === './lifetime.js') return lifetime;
    throw new Error('unexpected require: ' + id);
  }},
}});

const d = Object.assign(Object.create(mod.Dispatcher.prototype), {{ _obj: {{}} }});
assert.equal(d.process(new AlphaItem()), 6);
assert.equal(d.process(new BetaItem()), 7);
assert.equal(d.send(new AlphaItem()), 8);
assert.equal(d.send(new Uint8Array([1, 2, 3])), 9);
assert.equal(d.send(Buffer.from([4, 5])), 9);
assert.equal(d.send([6, 7]), 9);
assert.equal(d.find('hello'), 10);
assert.equal(d.find(42n), 11);
assert.equal(d.find(42), 11, 'safe JS integer must route to u64 overload when no number peer competes');
assert.equal(d.measure({{ x: 1, y: 2 }}), 12);
assert.equal(d.measure({{ width: 3, height: 4 }}), 13);
assert.equal(d.ping(), 14);
assert.equal(mod.Dispatcher.ping(), 1006);

const crossMod = {{}};
vm.runInNewContext({}, {{
  exports: crossMod,
  AbortSignal,
  require(id) {{
    if (id === '@microsoft/dynwinrt') return runtime;
    if (id === './lifetime.js') return lifetime;
    throw new Error('unexpected require: ' + id);
  }},
}});
let crossCasts = 0;
const host = Object.assign(Object.create(crossMod.CrossHost.prototype), {{
  _obj: {{
    cast() {{
      crossCasts++;
      return {{ release() {{ viewReleases++; }} }};
    }},
  }},
}});
// Cross-interface overloads with <, ==, and > arities all dispatch and release their temporary views
assert.equal(host.run('only-one'), 100);
assert.equal(host.run('two', 2), 200);
assert.equal(host.run(1, 2), 201);
assert.equal(host.run('three', 2, true), 300);
assert.equal(crossCasts, 3);
assert.equal(viewReleases, 3, 'every temporary cross-interface view must be released');
"#,
        serde_json::to_string(&js).unwrap(),
        serde_json::to_string(&cross_js).unwrap(),
    ));
}

// ============================================================================
// B20: Nullable RuntimeClass elements in vector_item_wrap_expr
// ============================================================================

#[test]
fn b20_nullable_runtime_class_elements_in_vectors_maps_and_pass_arrays() {
    let uri_type = TypeMeta::RuntimeClass {
        namespace: "Windows.Foundation".into(),
        name: "Uri".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Windows.Foundation".into(),
            name: "IUriRuntimeClass".into(),
            iid: "9e365e57-48b2-4160-956f-c7385120bbfc".into(),
        })),
    };
    let vec_type = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IVector`1".into(),
        piid: PIID_IVECTOR.into(),
        args: vec![uri_type.clone()],
    };
    let map_type = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IMap`2".into(),
        piid: PIID_IMAP.into(),
        args: vec![TypeMeta::String, uri_type.clone()],
    };
    let arr_type = TypeMeta::Array(Box::new(uri_type.clone()));

    let probe = InterfaceMeta {
        namespace: "Tests".into(),
        name: "INullableUriConsumer".into(),
        iid: "55551111-2222-3333-4444-555555555555".into(),
        methods: vec![
            MethodMeta {
                name: "TakeVector".into(),
                raw_name: "TakeVector".into(),
                vtable_index: 6,
                params: vec![param("items", vec_type)],
                ..Default::default()
            },
            MethodMeta {
                name: "TakeMap".into(),
                raw_name: "TakeMap".into(),
                vtable_index: 7,
                params: vec![param("items", map_type)],
                ..Default::default()
            },
            MethodMeta {
                name: "TakeArray".into(),
                raw_name: "TakeArray".into(),
                vtable_index: 8,
                params: vec![param("items", arr_type)],
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let js = render_js::render(&project::project_interface(
        &Default::default(),
        &probe,
        &HashSet::from(["Uri".into(), "INullableUriConsumer".into()]),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));

    run_node(&format!(
        r#"
const assert = require('node:assert/strict');
const vm = require('node:vm');

let intermediateVecReleases = 0;
let intermediateMapReleases = 0;
let castVecReleases = 0;
let castMapReleases = 0;
class DynWinRtValue {{
  constructor(tag) {{ this.tag = tag; this.released = 0; }}
  isNull() {{ return this.tag === 'null'; }}
  cast(iid) {{ return new DynWinRtValue('cast:' + this.tag + ':' + iid); }}
  release() {{ this.released++; }}
  static nullValue() {{ return new DynWinRtValue('null'); }}
  static hstring(s) {{ return new DynWinRtValue('str:' + s); }}
  static createVector(items) {{
    return {{
      cast: () => ({{ kind: 'vec', items, release() {{ castVecReleases++; }} }}),
      release() {{ intermediateVecReleases++; }},
    }};
  }}
  static createMap(keys, values) {{
    return {{
      cast: () => ({{ kind: 'map', keys, values, release() {{ castMapReleases++; }} }}),
      release() {{ intermediateMapReleases++; }},
    }};
  }}
}}
const DynWinRtArray = {{
  fromObjectValues(items) {{ return {{ toValue: () => ({{ kind: 'arr', items }}) }}; }},
}};
const seen = [];
const sig = {{ addIn() {{ return this; }}, addOut() {{ return this; }} }};
const runtime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    hstring() {{}}, interface() {{}}, runtimeClass() {{}}, arrayType() {{}},
    parameterized() {{ return {{ iid: () => 'piid' }}; }},
    registerInterface() {{
      return {{
        addMethod() {{ return this; }},
        method(slot) {{ return {{ invoke(_obj, [arg]) {{ seen.push([slot, arg]); }} }}; }},
      }};
    }},
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtValue,
  DynWinRtArray,
}};
const lifetime = __realLifetime;
const mod = {{}};
vm.runInNewContext({}, {{
  exports: mod,
  Map,
  require(id) {{
    if (id === '@microsoft/dynwinrt') return runtime;
    if (id === './lifetime.js') return lifetime;
    return {{}};
  }},
}});

const consumer = new mod.INullableUriConsumer({{}});
const uri = {{ _obj: new DynWinRtValue('uri') }};
consumer.takeVector([uri, null]);
consumer.takeMap(new Map([['a', uri], ['b', null]]));
consumer.takeArray([uri, null]);

assert.equal(seen[0][1].items[0].tag, 'cast:uri:9e365e57-48b2-4160-956f-c7385120bbfc');
assert.equal(seen[0][1].items[1].tag, 'null');
assert.equal(seen[1][1].values[0].tag, 'cast:uri:9e365e57-48b2-4160-956f-c7385120bbfc');
assert.equal(seen[1][1].values[1].tag, 'null');
assert.equal(seen[2][1].items[0].tag, 'cast:uri:9e365e57-48b2-4160-956f-c7385120bbfc');
assert.equal(seen[2][1].items[1].tag, 'null');
assert.equal(intermediateVecReleases, 1, 'intermediate createVector handle must be released');
assert.equal(castVecReleases, 1, 'cast vector handle must be released after invocation');
assert.equal(intermediateMapReleases, 1, 'intermediate createMap handle must be released');
assert.equal(castMapReleases, 1, 'cast map handle must be released after invocation');
assert.equal(uri._obj.released, 0, 'caller-provided uri handle must remain live');
"#,
        serde_json::to_string(&js).unwrap(),
    ));
}

// ============================================================================
// C09: IMap / IMapView iteration protocol, delete(): boolean, set(): this
// ============================================================================

#[test]
fn c09_map_iteration_protocol_handle_cleanup_delete_and_set() {
    let map_iface = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IMap_String_Int32".into(),
        iid: PIID_IMAP.into(),
        generic_piid: Some(PIID_IMAP.into()),
        generic_args: vec![TypeMeta::String, TypeMeta::I32],
        methods: vec![
            MethodMeta {
                name: "Lookup".into(),
                raw_name: "Lookup".into(),
                vtable_index: 6,
                params: vec![param("key", TypeMeta::String)],
                return_type: Some(TypeMeta::I32),
                ..Default::default()
            },
            MethodMeta {
                name: "get_Size".into(),
                raw_name: "get_Size".into(),
                vtable_index: 7,
                return_type: Some(TypeMeta::U32),
                is_property_getter: true,
                ..Default::default()
            },
            MethodMeta {
                name: "HasKey".into(),
                raw_name: "HasKey".into(),
                vtable_index: 8,
                params: vec![param("key", TypeMeta::String)],
                return_type: Some(TypeMeta::Bool),
                ..Default::default()
            },
            MethodMeta {
                name: "Insert".into(),
                raw_name: "Insert".into(),
                vtable_index: 10,
                params: vec![
                    param("key", TypeMeta::String),
                    param("value", TypeMeta::I32),
                ],
                return_type: Some(TypeMeta::Bool),
                ..Default::default()
            },
            MethodMeta {
                name: "Remove".into(),
                raw_name: "Remove".into(),
                vtable_index: 11,
                params: vec![param("key", TypeMeta::String)],
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    // Also test a class where IIterable appears BEFORE IMap in required_interfaces!
    let kvp_type = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IKeyValuePair`2".into(),
        piid: PIID_IKVP.into(),
        args: vec![TypeMeta::String, TypeMeta::I32],
    };
    let iterable_iface = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IIterable_Kvp".into(),
        iid: PIID_IITERABLE.into(),
        generic_piid: Some(PIID_IITERABLE.into()),
        generic_args: vec![kvp_type.clone()],
        methods: vec![MethodMeta {
            name: "First".into(),
            raw_name: "First".into(),
            vtable_index: 6,
            return_type: Some(TypeMeta::Parameterized {
                namespace: "Windows.Foundation.Collections".into(),
                name: "IIterator`1".into(),
                piid: PIID_IITERATOR.into(),
                args: vec![kvp_type],
            }),
            ..Default::default()
        }],
        ..Default::default()
    };
    let map_class = ClassMeta {
        namespace: "Tests".into(),
        name: "ScoreMap".into(),
        full_name: "Tests.ScoreMap".into(),
        default_interface: Some(InterfaceMeta {
            namespace: "Tests".into(),
            name: "IScoreMap".into(),
            iid: "66661111-2222-3333-4444-555555555555".into(),
            ..Default::default()
        }),
        required_interfaces: vec![iterable_iface, map_iface.clone()],
        ..Default::default()
    };

    let map_proj = project::project_interface(
        &Default::default(),
        &map_iface,
        &HashSet::from(["IMap_String_Int32".into()]),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let map_js = render_js::render(&map_proj);
    let map_dts = render_dts::render(&map_proj);

    let class_proj = project::project_class(
        &Default::default(),
        &map_class,
        &HashSet::from(["ScoreMap".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let class_js = render_js::render(&class_proj);
    let class_dts = render_dts::render(&class_proj);

    assert!(
        map_dts.contains("delete(key: string): boolean;"),
        "{map_dts}"
    );
    assert!(
        map_dts.contains("set(key: string, value: number): this;"),
        "{map_dts}"
    );
    assert!(
        map_dts.contains("[Symbol.iterator](): IterableIterator<[string, number]>;"),
        "{map_dts}"
    );
    assert!(
        class_dts.contains("[Symbol.iterator](): IterableIterator<[string, number]>;"),
        "Map [Symbol.iterator] must supersede IIterable even when IIterable comes first:\n{class_dts}"
    );

    run_node(&format!(
        r#"
const assert = require('node:assert/strict');
const vm = require('node:vm');

function makeRuntime() {{
  const data = new Map([['a', 1], ['b', 2], ['c', 3]]);
  const stats = {{ srcCasts: 0, srcReleases: 0, itCreated: 0, itReleases: 0, pairCreated: 0, pairReleases: 0, keyReads: 0, valReads: 0, removes: 0 }};
  const sig = {{ addIn() {{ return this; }}, addOut() {{ return this; }}, addOutFill() {{ return this; }} }};
  const runtime = {{
    WinGuid: {{ parse: v => v }},
    DynWinRtType: {{
      hstring() {{ return 'hstring'; }},
      i32() {{ return 'i32'; }},
      u32() {{ return 'u32'; }},
      boolType() {{ return 'bool'; }},
      arrayType(t) {{ return ['arr', t]; }},
      parameterized(piid, args) {{ return {{ piid, args, iid: () => piid }}; }},
      registerInterface(name) {{
        return {{
          addMethod() {{ return this; }},
          method(slot) {{
            if (name === 'IIterable' && slot === 6) {{
              return {{
                invoke() {{
                  stats.itCreated++;
                  const entries = [...data.entries()];
                  return {{
                    entries,
                    idx: 0,
                    isNull: () => false,
                    release() {{ stats.itReleases++; }},
                  }};
                }},
              }};
            }}
            if (name === 'IIterator') {{
              if (slot === 7) return {{ invoke(it) {{ return {{ toBool: () => it.idx < it.entries.length }}; }} }};
              if (slot === 6) return {{
                invoke(it) {{
                  stats.pairCreated++;
                  const [k, v] = it.entries[it.idx];
                  return {{ k, v, isNull: () => false, release() {{ stats.pairReleases++; }} }};
                }},
              }};
              if (slot === 8) return {{ invoke(it) {{ it.idx++; return {{ toBool: () => it.idx < it.entries.length }}; }} }};
            }}
            if (name === 'IKeyValuePair') {{
              if (slot === 6) return {{ invoke(pair) {{ stats.keyReads++; return {{ toString: () => pair.k }}; }} }};
              if (slot === 7) return {{ invoke(pair) {{ stats.valReads++; return {{ toNumber: () => pair.v }}; }} }};
            }}
            if (name === 'IMap_String_Int32') {{
              if (slot === 6) return {{ invoke(_obj, [k]) {{ return {{ toNumber: () => data.get(k) }}; }} }};
              if (slot === 7) return {{ invoke() {{ return {{ toNumber: () => data.size }}; }} }};
              if (slot === 8) return {{ invoke(_obj, [k]) {{ return {{ toBool: () => data.has(k) }}; }} }};
              if (slot === 10) return {{ invoke(_obj, [k, v]) {{ const existed = data.has(k); data.set(k, v); return {{ toBool: () => existed }}; }} }};
              if (slot === 11) return {{
                invoke(_obj, [k]) {{
                  stats.removes++;
                  if (!data.has(k)) throw new Error('E_BOUNDS');
                  data.delete(k);
                }},
              }};
            }}
            throw new Error('unexpected ' + name + ':' + slot);
          }},
        }};
      }},
    }},
    DynWinRtMethodSig: function() {{ return sig; }},
    DynWinRtValue: {{ hstring: s => s, i32: n => n }},
  }};
  const lifetime = __realLifetime;
  const makeObj = () => ({{
    cast() {{
      stats.srcCasts++;
      return {{
        cast() {{
          stats.srcCasts++;
          return {{ release() {{ stats.srcReleases++; }} }};
        }},
        release() {{ stats.srcReleases++; }},
      }};
    }},
    release() {{}},
  }});
  return {{ runtime, lifetime, stats, makeObj }};
}}

for (const [label, source, exportName, isClass] of [
  ['IMap', {}, 'IMap_String_Int32', false],
  ['ScoreMap', {}, 'ScoreMap', true],
]) {{
  const {{ runtime, lifetime, stats, makeObj }} = makeRuntime();
  const mod = {{}};
  new Function('exports', 'require', source)(mod, (id) => {{
    if (id === '@microsoft/dynwinrt') return runtime;
    if (id === './lifetime.js') return lifetime;
    return {{}};
  }});
  const map = isClass
    ? Object.assign(Object.create(mod[exportName].prototype), {{ _obj: makeObj() }})
    : new mod[exportName](makeObj());

  // Full iteration: Symbol.iterator, entries, keys, values, forEach
  assert.deepEqual([...map], [['a', 1], ['b', 2], ['c', 3]], label);
  assert.deepEqual([...map.entries()], [['a', 1], ['b', 2], ['c', 3]], label);

  const valReadsBeforeKeys = stats.valReads;
  assert.deepEqual([...map.keys()], ['a', 'b', 'c'], label);
  assert.equal(stats.valReads, valReadsBeforeKeys, label + ': keys() must not read values');

  const keyReadsBeforeVals = stats.keyReads;
  assert.deepEqual([...map.values()], [1, 2, 3], label);
  assert.equal(stats.keyReads, keyReadsBeforeVals, label + ': values() must not read keys');

  const seen = [];
  const ctx = {{ tag: 'ctx' }};
  map.forEach(function(value, key, m) {{
    assert.equal(this, ctx);
    assert.equal(m, map);
    seen.push([key, value]);
  }}, ctx);
  assert.deepEqual(seen, [['a', 1], ['b', 2], ['c', 3]], label);

  // Early break releases every handle deterministically
  for (const [k] of map) {{
    assert.equal(k, 'a');
    break;
  }}

  // delete() returns boolean without throwing on missing key
  assert.equal(map.delete('missing'), false, label);
  assert.equal(stats.removes, 0, label + ': delete(missing) must not call Remove');
  assert.equal(map.delete('b'), true, label);
  assert.equal(map.delete('b'), false, label);

  // set() returns this for chaining
  assert.equal(map.set('d', 4).set('e', 5), map, label);
  assert.equal(map.get('d'), 4, label);
  assert.equal(map.get('e'), 5, label);

  // Release the wrapper itself before checking zero leaked handles
  if (!isClass) map._obj.release();
  assert.equal(stats.srcReleases, stats.srcCasts, label + ': leaked cast handle');
  assert.equal(stats.itReleases, stats.itCreated, label + ': leaked iterator handle');
  assert.equal(stats.pairReleases, stats.pairCreated, label + ': leaked pair handle');
}}
"#,
        serde_json::to_string(&map_js).unwrap(),
        serde_json::to_string(&class_js).unwrap(),
    ));

    if let Some(tsc) = support::resolve_tsc() {
        let tmp = support::TempDir::new("c09-map-types");
        fs::write(tmp.path().join("IMap_String_Int32.d.ts"), &map_dts).unwrap();
        fs::write(tmp.path().join("ScoreMap.d.ts"), &class_dts).unwrap();
        fs::write(
            tmp.path().join("IKeyValuePair_String_Int32.d.ts"),
            "export declare class IKeyValuePair_String_Int32 { readonly key: string; readonly value: number; }\n",
        )
        .unwrap();
        fs::write(
            tmp.path().join("IIterator_WindowsFoundationCollectionsIKeyValuePair_String_Int32_g18a7653b50bac168.d.ts"),
            "import { IKeyValuePair_String_Int32 } from './IKeyValuePair_String_Int32.js';\n\
             export declare class IIterator_WindowsFoundationCollectionsIKeyValuePair_String_Int32_g18a7653b50bac168 {\n\
             [Symbol.iterator](): IterableIterator<IKeyValuePair_String_Int32>;\n\
             }\n",
        )
        .unwrap();
        fs::write(
            tmp.path().join("consumer.ts"),
            r#"import { IMap_String_Int32 } from './IMap_String_Int32.js';
import { ScoreMap } from './ScoreMap.js';

declare const map: IMap_String_Int32;
declare const scoreMap: ScoreMap;

for (const [k, v] of map) {
    const key: string = k;
    const val: number = v;
    void [key, val];
}
for (const [k, v] of scoreMap) {
    const key: string = k;
    const val: number = v;
    void [key, val];
}
const keys: IterableIterator<string> = map.keys();
const vals: IterableIterator<number> = map.values();
const entries: IterableIterator<[string, number]> = map.entries();
map.forEach((v: number, k: string, m: IMap_String_Int32) => { void [v, k, m]; });
const deleted: boolean = map.delete('a');
const chained: IMap_String_Int32 = map.set('x', 1).set('y', 2);

// @ts-expect-error delete() returns boolean, not void-only / string.
const wrongDeleted: string = map.delete('a');
// @ts-expect-error forEach passes (value, key), not (key, value).
map.forEach((k: string, v: number) => { void [k, v]; });

void [keys, vals, entries, deleted, chained, wrongDeleted];
"#,
        )
        .unwrap();
        support::write_winrt_runtime_stub(tmp.path());
        support::run_strict_tsc(&tsc, tmp.path());
    }
}

// ============================================================================
// E13: Standalone interface scope tracking & temporary handle cleanup
// ============================================================================

#[test]
fn e13_standalone_interfaces_async_op_structs_and_collections_release_handles() {
    let inner_struct = TypeMeta::Struct {
        namespace: "Tests".into(),
        name: "Inner".into(),
        fields: vec![FieldMeta {
            name: "N".into(),
            typ: TypeMeta::I32,
        }],
    };
    let outer_struct = TypeMeta::Struct {
        namespace: "Tests".into(),
        name: "Outer".into(),
        fields: vec![FieldMeta {
            name: "Child".into(),
            typ: inner_struct,
        }],
    };

    let stringable = InterfaceMeta {
        namespace: "Windows.Foundation".into(),
        name: "IStringable".into(),
        iid: ISTRINGABLE_IID.into(),
        methods: vec![MethodMeta {
            name: "ToString".into(),
            raw_name: "ToString".into(),
            vtable_index: 6,
            return_type: Some(TypeMeta::String),
            ..Default::default()
        }],
        ..Default::default()
    };
    let closable = InterfaceMeta {
        namespace: "Windows.Foundation".into(),
        name: "IClosable".into(),
        iid: ICLOSABLE_IID.into(),
        methods: vec![MethodMeta {
            name: "Close".into(),
            raw_name: "Close".into(),
            vtable_index: 6,
            ..Default::default()
        }],
        ..Default::default()
    };
    let iterator_iface = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IIterator_String".into(),
        iid: PIID_IITERATOR.into(),
        generic_piid: Some(PIID_IITERATOR.into()),
        generic_args: vec![TypeMeta::String],
        methods: vec![MethodMeta {
            name: "get_HasCurrent".into(),
            raw_name: "get_HasCurrent".into(),
            vtable_index: 7,
            return_type: Some(TypeMeta::Bool),
            is_property_getter: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    let obs_vec_iface = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IObservableVector_String".into(),
        iid: PIID_IOBSERVABLE_VECTOR.into(),
        generic_piid: Some(PIID_IOBSERVABLE_VECTOR.into()),
        generic_args: vec![TypeMeta::String],
        methods: vec![
            MethodMeta {
                name: "add_VectorChanged".into(),
                raw_name: "add_VectorChanged".into(),
                vtable_index: 6,
                params: vec![param("handler", TypeMeta::Object)],
                return_type: Some(TypeMeta::I64),
                is_event_add: true,
                ..Default::default()
            },
            MethodMeta {
                name: "remove_VectorChanged".into(),
                raw_name: "remove_VectorChanged".into(),
                vtable_index: 7,
                params: vec![param("token", TypeMeta::I64)],
                is_event_remove: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let vec_iface = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IVector_String".into(),
        iid: PIID_IVECTOR.into(),
        generic_piid: Some(PIID_IVECTOR.into()),
        generic_args: vec![TypeMeta::String],
        methods: vec![],
        ..Default::default()
    };
    let host_class = ClassMeta {
        namespace: "Tests".into(),
        name: "ResourceHost".into(),
        full_name: "Tests.ResourceHost".into(),
        default_interface: Some(InterfaceMeta {
            namespace: "Tests".into(),
            name: "IResourceHost".into(),
            iid: "77771111-2222-3333-4444-555555555555".into(),
            methods: vec![
                MethodMeta {
                    name: "RunAsync".into(),
                    raw_name: "RunAsync".into(),
                    vtable_index: 6,
                    return_type: Some(TypeMeta::AsyncOperation(Box::new(TypeMeta::I32))),
                    ..Default::default()
                },
                MethodMeta {
                    name: "EchoOuter".into(),
                    raw_name: "EchoOuter".into(),
                    vtable_index: 7,
                    params: vec![param("value", outer_struct.clone())],
                    return_type: Some(outer_struct),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        required_interfaces: vec![stringable.clone(), closable.clone()],
        ..Default::default()
    };

    let known = HashSet::from([
        "ResourceHost".into(),
        "IStringable".into(),
        "IClosable".into(),
        "IIterator_String".into(),
        "IObservableVector_String".into(),
        "IVector_String".into(),
    ]);
    let shared = HashSet::from([ISTRINGABLE_IID.into(), ICLOSABLE_IID.into()]);

    let stringable_js = render_js::render(&project::project_interface(
        &Default::default(),
        &stringable,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let closable_js = render_js::render(&project::project_interface(
        &Default::default(),
        &closable,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let iter_js = render_js::render(&project::project_interface(
        &Default::default(),
        &iterator_iface,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let vec_js = render_js::render(&project::project_interface(
        &Default::default(),
        &vec_iface,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let obs_vec_js = render_js::render(&project::project_interface(
        &Default::default(),
        &obs_vec_iface,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let host_js = render_js::render(&project::project_class(
        &Default::default(),
        &host_class,
        &known,
        &HashSet::new(),
        &shared,
        &HashMap::new(),
        &HashMap::new(),
    ));

    // Generate the real lifetime.js using dynwinrt-codegen if Windows.winmd exists,
    // otherwise construct an equivalent scope test harness.
    let tmp = support::TempDir::new("e13-lifetime");
    fs::write(tmp.path().join("IStringable.js"), &stringable_js).unwrap();
    fs::write(tmp.path().join("IClosable.js"), &closable_js).unwrap();
    fs::write(tmp.path().join("IIterator_String.js"), &iter_js).unwrap();
    fs::write(tmp.path().join("IVector_String.js"), &vec_js).unwrap();
    fs::write(tmp.path().join("IObservableVector_String.js"), &obs_vec_js).unwrap();
    fs::write(tmp.path().join("ResourceHost.js"), &host_js).unwrap();

    // Generate real lifetime.js from a real codegen run when Windows.winmd is present;
    // keep this test self-contained by writing the canonical lifetime helper if needed.
    if let Some(winmd) = support::resolve_windows_winmd() {
        let lifetime_dir = support::TempDir::new("e13-lifetime-src");
        let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args([
                "generate",
                "--namespace",
                "Windows.Foundation",
                "--class-name",
                "Uri",
                "--import-name",
                "./runtime.js",
                "--output",
            ])
            .arg(lifetime_dir.path())
            .arg("--winmd")
            .arg(winmd)
            .status()
            .expect("spawn dynwinrt-codegen");
        assert!(status.success());
        fs::copy(
            lifetime_dir.path().join("lifetime.js"),
            tmp.path().join("lifetime.js"),
        )
        .unwrap();
    } else {
        return;
    }

    let runtime_dir = tmp
        .path()
        .join("node_modules")
        .join("@microsoft")
        .join("dynwinrt");
    fs::create_dir_all(&runtime_dir).unwrap();
    fs::write(
        runtime_dir.join("index.js"),
        r#"
const stats = {
  valueCreated: 0,
  valueReleased: 0,
  structCreated: 0,
  structReleased: 0,
  opReleased: 0,
  opShouldReject: false,
};
class Handle {
  constructor(tag) {
    this.tag = tag;
    this.released = 0;
    stats.valueCreated++;
  }
  cast(iid) { return new Handle('cast:' + iid); }
  release() {
    if (this.released === 0) stats.valueReleased++;
    this.released++;
  }
  toString() { return 'host-string'; }
  toNumber() { return 77; }
  toStructFields() { return [[12]]; }
}
class StructHandle {
  constructor(tag) {
    this.tag = tag;
    this.released = 0;
    stats.structCreated++;
  }
  release() {
    if (this.released === 0) stats.structReleased++;
    this.released++;
  }
}
const sig = { addIn() { return this; }, addOut() { return this; } };
module.exports = {
  stats,
  Handle,
  StructHandle,
  WinGuid: { parse: v => v },
  DynWinRtType: {
    i32() {}, boolType() {}, hstring() {}, iAsyncOperation() {},
    structType() {}, parameterized(piid) { return { iid: () => piid }; },
    registerInterface(name) {
      return {
        addMethod() { return this; },
        method(slot) {
          if (name === 'IResourceHost' && slot === 6) {
            return {
              invoke() {
                return {
                  cancel() {},
                  toPromise() {
                    return stats.opShouldReject
                      ? Promise.reject(new Error('async failed'))
                      : Promise.resolve({ toNumber: () => 99 });
                  },
                  release() { stats.opReleased++; },
                };
              },
            };
          }
          if (name === 'IStringable' && slot === 6) {
            return { invoke() { return { toString: () => 'ok-str' }; } };
          }
          if (name === 'IClosable' && slot === 6) {
            return { invoke() {} };
          }
          return { invoke() { return new Handle('ret'); } };
        },
      };
    },
  },
  DynWinRtMethodSig: function() { return sig; },
  DynWinRtStruct: {
    fromFields(_type, fields) {
      if (fields[0][0] === -999) throw new RangeError('boom');
      require('node:assert/strict').deepEqual(fields, [[5]]);
      return new StructHandle('created');
    },
  },
  DynWinRtValue: {
    hstring: s => new Handle('str:' + s),
    createVector: () => new Handle('raw-vec'),
  },
};
"#,
    )
    .unwrap();

    let script = r#"
const assert = require('node:assert/strict');
const { stats, Handle } = require('@microsoft/dynwinrt');
const { createProjectedLifetimeScope } = require('./lifetime.js');
const { IStringable } = require('./IStringable.js');
const { IIterator_String } = require('./IIterator_String.js');
const { IVector_String } = require('./IVector_String.js');
const { IObservableVector_String } = require('./IObservableVector_String.js');
const { ResourceHost, unpackOuter, packOuter } = require('./ResourceHost.js');

(async () => {
  // 1. Standalone non-parameterized & parameterized interfaces tracked by ProjectedLifetimeScope
  const scope = createProjectedLifetimeScope();
  const borrowedSource = new Handle('borrowed');
  const ownedSource = new Handle('owned');
  const ownedIterSource = new Handle('owned-iter');

  const s1 = IStringable.from(borrowedSource);
  const s2 = new IStringable(ownedSource);
  const itFrom = IIterator_String.from(borrowedSource);
  const itNew = new IIterator_String(borrowedSource);
  const itOwned = IIterator_String._fromOwned(ownedIterSource);
  assert.equal(borrowedSource.released, 0, 'from() and new ParameterizedInterface() must borrow caller handle');
  assert.equal(ownedIterSource.released, 1, 'parameterized _fromOwned must consume pre-cast owned handle');

  // wrapper.as(IStringable) tracked by scope
  const host = Object.assign(Object.create(ResourceHost.prototype), { _obj: borrowedSource });
  const asStringable = host.as(IStringable);

  // toString() and close() release their temporary views immediately
  assert.equal(host.toString(), 'ok-str');
  host.close();

  // IVector.create and IObservableVector.create release temporary items and intermediate handles
  const vec = IVector_String.create(['a', 'b']);
  const obsVec = IObservableVector_String.create(['c']);
  const asVec = obsVec.asVector();
  assert.equal(obsVec._obj.released, 0, 'asVector() must borrow, not release observable handle');

  scope.dispose();
  assert.equal(s1._obj.released, 1, 'IStringable.from view released on scope.dispose');
  assert.equal(s2._obj.released, 1, 'new IStringable view released on scope.dispose');
  assert.equal(itFrom._obj.released, 1, 'IIterator.from view released on scope.dispose');
  assert.equal(itNew._obj.released, 1, 'new IIterator view released on scope.dispose');
  assert.equal(itOwned._obj.released, 1, 'IIterator._fromOwned view released on scope.dispose');
  assert.equal(asStringable._obj.released, 1, 'wrapper.as() view released on scope.dispose');
  assert.equal(vec._obj.released, 1, 'IVector.create released on scope.dispose');
  assert.equal(obsVec._obj.released, 1, 'IObservableVector.create vector released on scope.dispose');
  assert.equal(asVec._obj.released, 1, 'asVector() released on scope.dispose');
  assert.equal(borrowedSource.released, 0, 'borrowed source remains unconsumed');
  borrowedSource.release();
  assert.equal(stats.valueReleased, stats.valueCreated, 'every native handle accounted for');

  // 2. emit_abortable_async_body releases _op on both resolve and reject
  assert.equal(await host.runAsync(), 99);
  assert.equal(stats.opReleased, 1);
  stats.opShouldReject = true;
  await assert.rejects(() => host.runAsync(), /async failed/);
  assert.equal(stats.opReleased, 2);

  // 3. Nested POD conversion only allocates the explicitly requested outer struct.
  const rawOuter = new Handle('outer');
  const unpacked = unpackOuter(rawOuter);
  assert.deepEqual(unpacked, { child: { n: 12 } });
  rawOuter.release();
  let childReads = 0;
  const packed = packOuter({ get child() { childReads++; return { n: 5 }; } });
  assert.equal(childReads, 1);
  assert.equal(stats.structCreated, 1);
  packed.release();
  assert.throws(() => packOuter({ child: { n: -999 } }), /boom/);
  assert.equal(stats.structReleased, stats.structCreated, 'every temporary and failed DynWinRtStruct must be released');
  assert.equal(stats.valueReleased, stats.valueCreated, 'every temporary nested struct value must be released');
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

    let output = Command::new("node")
        .args(["-e", script])
        .current_dir(tmp.path())
        .output()
        .expect("run e13 node script");
    assert!(
        output.status.success(),
        "E13 node script failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn review_regressions_handle_scope_isolation_qi_overloads_and_multi_param_struct_guards() {
    // 1. DynWinRtImplementationHandle.value must NOT be prematurely released by an inner ProjectedLifetimeScope,
    //    while explicit IFoo.fromImplementation(handle) MUST be tracked and released by the scope.
    let stringable = InterfaceMeta {
        namespace: "Windows.Foundation".into(),
        name: "IStringable".into(),
        iid: ISTRINGABLE_IID.into(),
        methods: vec![MethodMeta {
            name: "ToString".into(),
            raw_name: "ToString".into(),
            vtable_index: 6,
            return_type: Some(TypeMeta::String),
            ..Default::default()
        }],
        ..Default::default()
    };
    let stringable_js = render_js::render(&project::project_interface(
        &Default::default(),
        &stringable,
        &HashSet::from(["IStringable".into()]),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    assert!(
        stringable_js.contains(
            "__rt.impl.implement(DynWinRtImplementationHandle, this, handlers, additional)"
        ),
        "{stringable_js}"
    );
    assert!(
        dynwinrt_codegen::codegen::javascript::lifetime::LIFETIME_MODULE_JS
            .contains("withoutProjectedLifetimeScope(() => iface.fromImplementation(owner))")
    );

    // 2. Two-pass QI probe for implementing WinRT objects, 3-way multi-param overload dispatch,
    //    current==None multi-peer negation, and Struct vs Struct + Wrapper _obj exclusion.
    let ifile = TypeMeta::Interface {
        namespace: "Tests".into(),
        name: "IFile".into(),
        iid: "11110000-0000-0000-0000-000000000001".into(),
    };
    let istream = TypeMeta::Interface {
        namespace: "Tests".into(),
        name: "IStream".into(),
        iid: "11110000-0000-0000-0000-000000000002".into(),
    };
    let pt = TypeMeta::Struct {
        namespace: "Tests".into(),
        name: "Pt".into(),
        fields: vec![
            FieldMeta {
                name: "X".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Y".into(),
                typ: TypeMeta::F32,
            },
        ],
    };
    let sz = TypeMeta::Struct {
        namespace: "Tests".into(),
        name: "Sz".into(),
        fields: vec![
            FieldMeta {
                name: "Width".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Height".into(),
                typ: TypeMeta::F32,
            },
        ],
    };
    let class = ClassMeta {
        namespace: "Tests".into(),
        name: "Router".into(),
        full_name: "Tests.Router".into(),
        default_interface: Some(InterfaceMeta {
            namespace: "Tests".into(),
            name: "IRouter".into(),
            iid: "22220000-0000-0000-0000-000000000001".into(),
            methods: vec![
                // QI two-pass: IFile vs IStream vs Object
                MethodMeta {
                    name: "Open".into(),
                    raw_name: "OpenObject".into(),
                    vtable_index: 6,
                    params: vec![param("target", TypeMeta::Object)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Open".into(),
                    raw_name: "OpenFile".into(),
                    vtable_index: 7,
                    params: vec![param("target", ifile.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Open".into(),
                    raw_name: "OpenStream".into(),
                    vtable_index: 8,
                    params: vec![param("target", istream.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // 3-way multi-param: (Number, Array) vs (IFile, Number) vs (Object, Array)
                MethodMeta {
                    name: "Combine".into(),
                    raw_name: "CombineNumArr".into(),
                    vtable_index: 9,
                    params: vec![
                        param("a", TypeMeta::I32),
                        param("b", TypeMeta::Array(Box::new(TypeMeta::I32))),
                    ],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Combine".into(),
                    raw_name: "CombineFileNum".into(),
                    vtable_index: 10,
                    params: vec![param("a", ifile.clone()), param("b", TypeMeta::I32)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Combine".into(),
                    raw_name: "CombineObjArr".into(),
                    vtable_index: 11,
                    params: vec![
                        param("a", TypeMeta::Object),
                        param("b", TypeMeta::Array(Box::new(TypeMeta::I32))),
                    ],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // Struct vs Struct + Object wrapper with matching width/height getters
                MethodMeta {
                    name: "Layout".into(),
                    raw_name: "LayoutObj".into(),
                    vtable_index: 12,
                    params: vec![param("target", TypeMeta::Object)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Layout".into(),
                    raw_name: "LayoutPt".into(),
                    vtable_index: 13,
                    params: vec![param("target", pt)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Layout".into(),
                    raw_name: "LayoutSz".into(),
                    vtable_index: 14,
                    params: vec![param("target", sz)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // current == None (AsyncAction) + ByteArray vs (String, Number) vs (Number, Number)
                MethodMeta {
                    name: "Pipe".into(),
                    raw_name: "PipeNum".into(),
                    vtable_index: 15,
                    params: vec![param("a", TypeMeta::I32), param("b", TypeMeta::I32)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Pipe".into(),
                    raw_name: "PipeStr".into(),
                    vtable_index: 16,
                    params: vec![param("a", TypeMeta::String), param("b", TypeMeta::I32)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Pipe".into(),
                    raw_name: "PipeAsync".into(),
                    vtable_index: 17,
                    params: vec![
                        param("a", TypeMeta::AsyncAction),
                        param("b", TypeMeta::Array(Box::new(TypeMeta::U8))),
                    ],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    };

    let router_js = render_js::render(&project::project_class(
        &Default::default(),
        &class,
        &HashSet::from(["Router".into(), "IFile".into(), "IStream".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));

    run_node(&format!(
        r#"
const assert = require('node:assert/strict');
class IFile {{ constructor(o) {{ this._obj = o; }} }}
class IStream {{ constructor(o) {{ this._obj = o; }} }}
class DynWinRtArray {{
  static fromI32Values(v) {{ return {{ toValue: () => v }}; }}
  static fromUint8Array(v) {{ return {{ toValue: () => v }}; }}
  static fromU8Values(v) {{ return {{ toValue: () => v }}; }}
}}
let probeCasts = 0, probeReleases = 0;
function makeNative(iids) {{
  return {{
    isNull: () => false,
    cast(iid) {{
      if (!iids.includes(iid)) throw new Error('E_NOINTERFACE');
      probeCasts++;
      return {{ release() {{ probeReleases++; }} }};
    }},
  }};
}}
const sig = {{ addIn() {{ return this; }}, addOut() {{ return this; }} }};
const runtime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    i32() {{}}, u8() {{}}, f32() {{}}, hstring() {{}}, object() {{}}, interface() {{}},
    arrayType() {{}}, structType() {{}}, iAsyncAction() {{}},
    registerInterface() {{
      return {{
        addMethod() {{ return this; }},
        method(slot) {{ return {{ invoke() {{ return {{ toNumber: () => slot }}; }} }}; }},
      }};
    }},
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtArray,
  DynWinRtStruct: {{ create: () => ({{ setF32() {{}}, toValue: () => ({{}}), release() {{}} }}) }},
  DynWinRtValue: {{ i32: v => v, hstring: v => v, nullValue: () => null }},
}};
const lifetime = __realLifetime;
const mod = {{}};
new Function('exports', 'require', {})(mod, (id) => {{
  if (id === '@microsoft/dynwinrt') return runtime;
  if (id === './IFile.js') return {{ IFile }};
  if (id === './IStream.js') return {{ IStream }};
  if (id === './lifetime.js') return lifetime;
  throw new Error('unexpected require: ' + id);
}});

const r = Object.assign(Object.create(mod.Router.prototype), {{ _obj: {{}} }});

// Two-pass QI dispatch: StorageFile (does NOT instanceof IFile) still routes to OpenFile via _canCast!
const storageFile = {{ _obj: makeNative(['11110000-0000-0000-0000-000000000001']) }};
const memStream = {{ _obj: makeNative(['11110000-0000-0000-0000-000000000002']) }};
const plainObj = {{ _obj: makeNative([]) }};
assert.equal(r.open(new IFile(makeNative([]))), 7, 'exact instanceof IFile hits Pass 1');
assert.equal(r.open(new IStream(makeNative([]))), 8, 'exact instanceof IStream hits Pass 1');
assert.equal(probeCasts, 0, 'exact instanceof must not invoke QI');
assert.equal(r.open(storageFile), 7, 'implementing class must route to IFile via Pass 2 QI');
assert.equal(r.open(memStream), 8, 'implementing class must route to IStream via Pass 2 QI');
assert.equal(r.open(plainObj), 6, 'non-implementing object falls through to Object');
assert.equal(probeReleases, probeCasts, 'every QI probe handle must be released immediately');

// 3-way multi-param: Combine(Object, Array) is NOT dropped!
assert.equal(r.combine(1, [2, 3]), 9);
assert.equal(r.combine(storageFile, 5), 10);
assert.equal(r.combine(plainObj, [2, 3]), 11);

// Struct vs Struct + WinRT wrapper with width/height getters on prototype
class FrameworkElement {{
  constructor() {{ this._obj = makeNative([]); }}
  get width() {{ return 100; }}
  get height() {{ return 50; }}
}}
assert.equal(r.layout(new FrameworkElement()), 12, 'wrapper with width/height getters must NOT match Sz struct');
assert.equal(r.layout({{ x: 1, y: 2 }}), 13);
assert.equal(r.layout({{ width: 10, height: 20 }}), 14);

// current==None multi-peer negation: Pipe(42, 99) must NOT be stolen by PipeAsync(None, ByteArray)!
assert.equal(r.pipe(42, 99), 15);
assert.equal(r.pipe('hi', 99), 16);
assert.equal(r.pipe({{ asyncOp: true }}, new Uint8Array([1, 2])), 17);
"#,
        serde_json::to_string(&router_js).unwrap(),
    ));
}

#[test]
fn review_round2_byte_array_multi_param_create_rollback_and_remove_retry() {
    // 1. Multi-param ByteArray overload: pick(Byte[], number) vs pick(Int32[], string)
    let picker_class = ClassMeta {
        namespace: "Tests".into(),
        name: "Picker".into(),
        full_name: "Tests.Picker".into(),
        default_interface: Some(InterfaceMeta {
            namespace: "Tests".into(),
            name: "IPicker".into(),
            iid: "33330000-0000-0000-0000-000000000001".into(),
            methods: vec![
                MethodMeta {
                    name: "Pick".into(),
                    raw_name: "PickInts".into(),
                    vtable_index: 6,
                    params: vec![
                        param("items", TypeMeta::Array(Box::new(TypeMeta::I32))),
                        param("label", TypeMeta::String),
                    ],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Pick".into(),
                    raw_name: "PickBytes".into(),
                    vtable_index: 7,
                    params: vec![
                        param("items", TypeMeta::Array(Box::new(TypeMeta::U8))),
                        param("count", TypeMeta::I32),
                    ],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    };
    let picker_js = render_js::render(&project::project_class(
        &Default::default(),
        &picker_class,
        &HashSet::from(["Picker".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));

    // 2. Partial failure during IVector.create / IObservableVector.create / IMap.create
    let uri_type = TypeMeta::RuntimeClass {
        namespace: "Windows.Foundation".into(),
        name: "Uri".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Windows.Foundation".into(),
            name: "IUriRuntimeClass".into(),
            iid: "9e365e57-48b2-4160-956f-c7385120bbfc".into(),
        })),
    };
    let vec_uri = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IVector_Uri".into(),
        iid: PIID_IVECTOR.into(),
        generic_piid: Some(PIID_IVECTOR.into()),
        generic_args: vec![uri_type.clone()],
        methods: vec![MethodMeta {
            name: "Append".into(),
            raw_name: "Append".into(),
            vtable_index: 6,
            params: vec![param("value", uri_type.clone())],
            ..Default::default()
        }],
        ..Default::default()
    };
    let obs_vec_uri = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IObservableVector_Uri".into(),
        iid: PIID_IOBSERVABLE_VECTOR.into(),
        generic_piid: Some(PIID_IOBSERVABLE_VECTOR.into()),
        generic_args: vec![uri_type.clone()],
        methods: vec![
            MethodMeta {
                name: "Append".into(),
                raw_name: "Append".into(),
                vtable_index: 6,
                params: vec![param("value", uri_type.clone())],
                ..Default::default()
            },
            MethodMeta {
                name: "add_VectorChanged".into(),
                raw_name: "add_VectorChanged".into(),
                vtable_index: 7,
                params: vec![param("handler", TypeMeta::Object)],
                return_type: Some(TypeMeta::I64),
                is_event_add: true,
                ..Default::default()
            },
            MethodMeta {
                name: "remove_VectorChanged".into(),
                raw_name: "remove_VectorChanged".into(),
                vtable_index: 8,
                params: vec![param("token", TypeMeta::I64)],
                is_event_remove: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let map_str_uri = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IMap_String_Uri".into(),
        iid: PIID_IMAP.into(),
        generic_piid: Some(PIID_IMAP.into()),
        generic_args: vec![TypeMeta::String, uri_type.clone()],
        methods: vec![MethodMeta {
            name: "Insert".into(),
            raw_name: "Insert".into(),
            vtable_index: 6,
            params: vec![param("key", TypeMeta::String), param("value", uri_type)],
            return_type: Some(TypeMeta::Bool),
            ..Default::default()
        }],
        ..Default::default()
    };
    let known = HashSet::from([
        "Uri".into(),
        "IVector_Uri".into(),
        "IObservableVector_Uri".into(),
        "IMap_String_Uri".into(),
    ]);
    let vec_uri_js = render_js::render(&project::project_interface(
        &Default::default(),
        &vec_uri,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let obs_vec_uri_js = render_js::render(&project::project_interface(
        &Default::default(),
        &obs_vec_uri,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let map_str_uri_js = render_js::render(&project::project_interface(
        &Default::default(),
        &map_str_uri,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));

    // 3. Failing first remove must not mark __unsubscribed or release __token
    let delegate = event_handler_delegate(
        "RetryHandler",
        "44440000-0000-0000-0000-000000000001",
        TypeMeta::I32,
    );
    let delegate_typ = TypeMeta::Delegate {
        namespace: "Tests".into(),
        name: "RetryHandler".into(),
        iid: delegate.iid.clone(),
    };
    let retry_iface = InterfaceMeta {
        namespace: "Tests".into(),
        name: "IRetrySource".into(),
        iid: "44440000-0000-0000-0000-000000000002".into(),
        methods: vec![
            MethodMeta {
                name: "add_Tick".into(),
                raw_name: "add_Tick".into(),
                vtable_index: 6,
                params: vec![param("handler", delegate_typ)],
                return_type: Some(TypeMeta::I64),
                is_event_add: true,
                ..Default::default()
            },
            MethodMeta {
                name: "remove_Tick".into(),
                raw_name: "remove_Tick".into(),
                vtable_index: 7,
                params: vec![param("token", TypeMeta::I64)],
                is_event_remove: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let del_names = HashSet::from(["RetryHandler".into()]);
    let del_known = HashSet::from(["IRetrySource".into(), "RetryHandler".into()]);
    let (del_sigs, del_refs) = project::build_delegate_signatures(
        &Default::default(),
        std::slice::from_ref(&delegate),
        &del_names,
        &del_known,
    );
    let retry_js = render_js::render(&project::project_interface(
        &Default::default(),
        &retry_iface,
        &del_known,
        &del_names,
        &del_sigs,
        &del_refs,
    ));

    run_node(&format!(
        r#"
const assert = require('node:assert/strict');

// --- 1. Multi-param ByteArray overload matching ---
class DynWinRtArray {{
  static fromU8Values(v) {{ return {{ toValue: () => ({{ kind: 'u8', v }}) }}; }}
  static fromUint8Array(v) {{ return {{ toValue: () => ({{ kind: 'u8', v }}) }}; }}
  static fromI32Values(v) {{ return {{ toValue: () => ({{ kind: 'i32', v }}) }}; }}
}}
const sig = {{ addIn() {{ return this; }}, addOut() {{ return this; }} }};
const pickerRuntime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    u8() {{}}, i32() {{}}, hstring() {{}}, arrayType() {{}},
    registerInterface() {{
      return {{
        addMethod() {{ return this; }},
        method(slot) {{ return {{ invoke() {{ return {{ toNumber: () => slot }}; }} }}; }},
      }};
    }},
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtArray,
  DynWinRtValue: {{ i32: v => v, hstring: v => v }},
}};
const lifetime = __realLifetime;
const pickerMod = {{}};
new Function('exports', 'require', {})(pickerMod, (id) =>
  id === '@microsoft/dynwinrt' ? pickerRuntime : lifetime
);
const picker = Object.assign(Object.create(pickerMod.Picker.prototype), {{ _obj: {{}} }});
assert.equal(picker.pick([1], 2), 7, 'pick([1], 2) must route to Byte[] overload');
assert.equal(picker.pick(new Uint8Array([1]), 2), 7, 'pick(Uint8Array, 2) must route to Byte[] overload');
assert.equal(picker.pick([1], 'label'), 6, 'pick([1], string) must route to Int32[] overload');

// --- 2. Partial failure during .create() releases already-wrapped owned handles ---
let ownedCreated = 0, ownedReleased = 0;
class MockValue {{
  constructor(tag, owned = false) {{
    this.tag = tag;
    this.owned = owned;
    this.released = 0;
    if (owned) ownedCreated++;
  }}
  isNull() {{ return false; }}
  cast(iid) {{
    if (this.tag === 'bad') throw new Error('E_NOINTERFACE');
    return new MockValue('cast:' + this.tag + ':' + iid, true);
  }}
  release() {{
    this.released++;
    if (this.owned && this.released === 1) ownedReleased++;
  }}
  static hstring(s) {{ return new MockValue('str:' + s, true); }}
  static nullValue() {{ return new MockValue('null', true); }}
  static createVector() {{ throw new Error('should not reach createVector on item wrap failure'); }}
  static createMap() {{ throw new Error('should not reach createMap on item wrap failure'); }}
}}
const collRuntime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    hstring() {{}}, interface() {{}}, runtimeClass() {{}}, boolType() {{}}, object() {{}}, i64() {{}},
    parameterized(piid) {{ return {{ iid: () => piid }}; }},
    registerInterface() {{ return {{ addMethod() {{ return this; }}, method() {{ return {{ invoke() {{}} }}; }} }}; }},
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtValue: MockValue,
}};
const vecMod = {{}}, obsVecMod = {{}}, mapMod = {{}};
new Function('exports', 'require', {})(vecMod, (id) =>
  id === '@microsoft/dynwinrt' ? collRuntime : lifetime
);
new Function('exports', 'require', {})(obsVecMod, (id) =>
  id === '@microsoft/dynwinrt' ? collRuntime : id === './IVector_Uri.js' ? vecMod : lifetime
);
new Function('exports', 'require', {})(mapMod, (id) =>
  id === '@microsoft/dynwinrt' ? collRuntime : lifetime
);

const goodObj = new MockValue('good', false);
const badObj = new MockValue('bad', false);
const goodUri = {{ _obj: goodObj }};
const badUri = {{ _obj: badObj }};

assert.throws(() => vecMod.IVector_Uri.create([goodUri, badUri]), /E_NOINTERFACE/);
assert.equal(ownedCreated, 1);
assert.equal(ownedReleased, 1, 'IVector.create must release element 0 cast handle when element 1 throws');
assert.equal(goodObj.released, 0, 'borrowed caller handle must not be released');

assert.throws(() => obsVecMod.IObservableVector_Uri.create([goodUri, badUri]), /E_NOINTERFACE/);
assert.equal(ownedCreated, 2);
assert.equal(ownedReleased, 2, 'IObservableVector.create must release element 0 cast handle when element 1 throws');
assert.equal(goodObj.released, 0);

assert.throws(() => mapMod.IMap_String_Uri.create(['k0', 'k1'], [goodUri, badUri]), /E_NOINTERFACE/);
assert.equal(ownedCreated, 5, '2 key hstrings + 1 value cast handle created before failure');
assert.equal(ownedReleased, 5, 'IMap.create must release all wrapped keys and prior values on partial failure');
assert.equal(goodObj.released, 0);

// Getter _obj must be read at most once even on successful .create() (no second read in finally)
let getterReads = 0;
const nilVal = new MockValue('nil', false);
nilVal.isNull = () => true;
const wrappedNull = {{ get _obj() {{ getterReads++; return nilVal; }} }};
MockValue.createVector = () => new MockValue('vec', true);
const createdVec = vecMod.IVector_Uri.create([wrappedNull, goodUri]);
assert.equal(getterReads, 1, 'IVector.create must read _obj getter exactly once');
assert.equal(nilVal.released, 0, 'borrowed managed null must not be released');
assert.equal(goodObj.released, 0, 'borrowed caller handle must not be released');
createdVec._obj.release();
assert.equal(ownedReleased, ownedCreated, 'all owned temporaries and vector view released');

// --- 3. Failing first remove must allow retry and retain __token until remove succeeds ---
let removeCalls = 0;
let failNextRemove = true;
let tokenObj;
const retryRuntime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    i64() {{}}, delegate() {{}},
    registerInterface() {{
      return {{
        addMethod() {{ return this; }},
        method(slot) {{
          if (slot === 6) {{
            return {{
              invoke() {{
                tokenObj = {{ released: 0, release() {{ this.released++; }} }};
                return tokenObj;
              }},
            }};
          }}
          if (slot === 7) {{
            return {{
              invoke(_obj, [tok]) {{
                removeCalls++;
                assert.equal(tok, tokenObj);
                assert.equal(tok.released, 0, 'token must still be alive when remove is retried');
                if (failNextRemove) {{
                  failNextRemove = false;
                  throw new Error('RPC_E_WRONG_THREAD');
                }}
              }},
            }};
          }}
          throw new Error('unexpected slot ' + slot);
        }},
      }};
    }},
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtValue: {{}},
}};
const retryMod = {{}};
new Function('exports', 'require', {})(retryMod, (id) => {{
  if (id === '@microsoft/dynwinrt') return retryRuntime;
  if (id === './RetryHandler.js') return {{ RetryHandlerCreate: () => ({{ release() {{}} }}) }};
  return lifetime;
}});
const src = new retryMod.IRetrySource({{}});
const unsub = src.onTick(() => {{}});
assert.throws(() => unsub(), /RPC_E_WRONG_THREAD/);
assert.equal(removeCalls, 1);
assert.equal(tokenObj.released, 0, 'failed remove must not release __token');
unsub();
assert.equal(removeCalls, 2, 'retry after failed remove must invoke native remove again');
assert.equal(tokenObj.released, 1, 'successful remove must release __token once');
unsub();
assert.equal(removeCalls, 2, 'subsequent calls after successful remove must be idempotent');
assert.equal(tokenObj.released, 1);
"#,
        serde_json::to_string(&picker_js).unwrap(),
        serde_json::to_string(&vec_uri_js).unwrap(),
        serde_json::to_string(&obs_vec_uri_js).unwrap(),
        serde_json::to_string(&map_str_uri_js).unwrap(),
        serde_json::to_string(&retry_js).unwrap(),
    ));
}

#[test]
fn review_round3_symmetric_lossy_overloads_and_intermediate_box_struct_release() {
    // 1. Symmetric lossy distinction: pick(Int32[], Byte[]) (spec 70) sorts ahead of pick(Byte[], Int32) (spec 60)
    let sym_class = ClassMeta {
        namespace: "Tests".into(),
        name: "SymPicker".into(),
        full_name: "Tests.SymPicker".into(),
        default_interface: Some(InterfaceMeta {
            namespace: "Tests".into(),
            name: "ISymPicker".into(),
            iid: "55550000-0000-0000-0000-000000000001".into(),
            methods: vec![
                MethodMeta {
                    name: "Pick".into(),
                    raw_name: "PickBytesAndInt".into(),
                    vtable_index: 6,
                    params: vec![
                        param("bytes", TypeMeta::Array(Box::new(TypeMeta::U8))),
                        param("count", TypeMeta::I32),
                    ],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Pick".into(),
                    raw_name: "PickIntsAndBytes".into(),
                    vtable_index: 7,
                    params: vec![
                        param("ints", TypeMeta::Array(Box::new(TypeMeta::I32))),
                        param("bytes", TypeMeta::Array(Box::new(TypeMeta::U8))),
                    ],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    };
    let sym_js = render_js::render(&project::project_class(
        &Default::default(),
        &sym_class,
        &HashSet::from(["SymPicker".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));

    // 2. Intermediate handle release inside boxReference(...) and _packX(...).toValue()
    let iref_u32 = TypeMeta::Parameterized {
        namespace: "Windows.Foundation".into(),
        name: "IReference`1".into(),
        piid: "61c17706-2d65-11e0-9ae8-d48564015472".into(),
        args: vec![TypeMeta::U32],
    };
    let vec_iref = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IVector_IReference_UInt32".into(),
        iid: PIID_IVECTOR.into(),
        generic_piid: Some(PIID_IVECTOR.into()),
        generic_args: vec![iref_u32.clone()],
        methods: vec![MethodMeta {
            name: "Append".into(),
            raw_name: "Append".into(),
            vtable_index: 6,
            params: vec![param("value", iref_u32)],
            ..Default::default()
        }],
        ..Default::default()
    };
    let named_record = TypeMeta::Struct {
        namespace: "Tests".into(),
        name: "NamedRecord".into(),
        fields: vec![FieldMeta {
            name: "Label".into(),
            typ: TypeMeta::String,
        }],
    };
    let vec_struct = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IVector_NamedRecord".into(),
        iid: PIID_IVECTOR.into(),
        generic_piid: Some(PIID_IVECTOR.into()),
        generic_args: vec![named_record.clone()],
        methods: vec![MethodMeta {
            name: "Append".into(),
            raw_name: "Append".into(),
            vtable_index: 6,
            params: vec![param("value", named_record)],
            ..Default::default()
        }],
        ..Default::default()
    };
    let vec_iref_js = render_js::render(&project::project_interface(
        &Default::default(),
        &vec_iref,
        &HashSet::from(["IVector_IReference_UInt32".into()]),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let vec_struct_js = render_js::render(&project::project_interface(
        &Default::default(),
        &vec_struct,
        &HashSet::from(["IVector_NamedRecord".into()]),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));

    run_node(&format!(
        r#"
const assert = require('node:assert/strict');

// --- 1. Symmetric lossy overload matching ---
class DynWinRtArray {{
  static fromU8Values(v) {{ return {{ toValue: () => v }}; }}
  static fromUint8Array(v) {{ return {{ toValue: () => v }}; }}
  static fromI32Values(v) {{ return {{ toValue: () => v }}; }}
}}
const sig = {{ addIn() {{ return this; }}, addOut() {{ return this; }} }};
const symRuntime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    u8() {{}}, i32() {{}}, arrayType() {{}},
    registerInterface() {{
      return {{
        addMethod() {{ return this; }},
        method(slot) {{ return {{ invoke() {{ return {{ toNumber: () => slot }}; }} }}; }},
      }};
    }},
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtArray,
  DynWinRtValue: {{ i32: v => v }},
}};
const lifetime = __realLifetime;
const symMod = {{}};
new Function('exports', 'require', {})(symMod, (id) =>
  id === '@microsoft/dynwinrt' ? symRuntime : lifetime
);
const picker = Object.assign(Object.create(symMod.SymPicker.prototype), {{ _obj: {{}} }});
assert.equal(picker.pick([1], 2), 6, 'pick([1], 2) must NOT be hijacked by pick(Int32[], Byte[])');
assert.equal(picker.pick(new Uint8Array([1]), 2), 6);
assert.equal(picker.pick([1], [2]), 7);
assert.equal(picker.pick([1], new Uint8Array([2])), 7);

// --- 2. Intermediate boxReference payload & _packX struct release ---
let valsCreated = 0, valsReleased = 0;
let structsCreated = 0, structsReleased = 0;
class TrackedValue {{
  constructor(tag) {{ this.tag = tag; this.released = 0; valsCreated++; }}
  cast(iid) {{ return new TrackedValue('cast:' + this.tag + ':' + iid); }}
  release() {{ if (this.released === 0) valsReleased++; this.released++; }}
  static u32(n) {{ return new TrackedValue('u32:' + n); }}
  static nullValue() {{ return new TrackedValue('null'); }}
  static boxReference(payload) {{
    assert.equal(payload.released, 0, 'payload must still be live during boxReference');
    return new TrackedValue('boxed:' + payload.tag);
  }}
  static createVector(items) {{
    for (const item of items) assert.equal(item.released, 0);
    return new TrackedValue('vec');
  }}
}}
class TrackedStruct {{
  constructor() {{ this.released = 0; structsCreated++; }}
  static fromFields(_type, [label]) {{ return Object.assign(new TrackedStruct(), {{ label }}); }}
  toValue() {{
    assert.equal(this.released, 0, 'struct must still be live during toValue');
    return new TrackedValue('struct:' + this.label);
  }}
  release() {{ if (this.released === 0) structsReleased++; this.released++; }}
}}
const collRuntime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    u32() {{}}, hstring() {{}}, structType() {{}},
    parameterized(piid) {{ return {{ iid: () => piid }}; }},
    registerInterface() {{ return {{ addMethod() {{ return this; }}, method() {{ return {{ invoke() {{}} }}; }} }}; }},
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtValue: TrackedValue,
  DynWinRtStruct: TrackedStruct,
}};
const irefMod = {{}}, structMod = {{}};
new Function('exports', 'require', {})(irefMod, (id) =>
  id === '@microsoft/dynwinrt' ? collRuntime : lifetime
);
new Function('exports', 'require', {})(structMod, (id) =>
  id === '@microsoft/dynwinrt' ? collRuntime : lifetime
);

const v1 = irefMod.IVector_IReference_UInt32.create([42, null]);
v1._obj.release();
assert.equal(valsCreated, 5, 'u32 payload + boxed ref + null + raw vec + cast view');
assert.equal(valsReleased, valsCreated, 'boxReference intermediate payload and boxed values must all be released');

const v2 = structMod.IVector_NamedRecord.create([{{ label: 'alpha' }}, {{ label: 'beta' }}]);
v2._obj.release();
assert.equal(structsCreated, 2, 'two _packNamedRecord structs created');
assert.equal(structsReleased, 2, 'every intermediate _packNamedRecord DynWinRtStruct must be released');
assert.equal(valsReleased, valsCreated, 'every struct value, raw vec, and view must be released');
"#,
        serde_json::to_string(&sym_js).unwrap(),
        serde_json::to_string(&vec_iref_js).unwrap(),
        serde_json::to_string(&vec_struct_js).unwrap(),
    ));
}

#[test]
fn external_review_fixes_three_pass_overloads_ireference_mapview_scope_events_and_progress() {
    let storage_file_iid = "fa3f6186-4214-428c-a64c-14c9ac7315ea";
    let storage_item_iid = "4207a996-ca2f-42f7-bde8-8b10457a7f30";
    let stream_iid = "905a0fe1-bc53-11df-8c49-001e4fc686da";
    let alpha_iid = "33330000-0000-0000-0000-000000000001";
    let iref_piid = "61c17706-2d65-11e0-9ae8-d48564015472";
    let map_view_piid = "e480ce40-a338-4ada-adcf-272272e48cb9";

    let storage_file_ty = TypeMeta::RuntimeClass {
        namespace: "Test.Review4".into(),
        name: "StorageFile".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Test.Review4".into(),
            name: "IStorageFile".into(),
            iid: storage_file_iid.into(),
        })),
    };
    let istorage_file_ty = TypeMeta::Interface {
        namespace: "Test.Review4".into(),
        name: "IStorageFile".into(),
        iid: storage_file_iid.into(),
    };
    let istorage_item_ty = TypeMeta::Interface {
        namespace: "Test.Review4".into(),
        name: "IStorageItem".into(),
        iid: storage_item_iid.into(),
    };
    let istream_ty = TypeMeta::Interface {
        namespace: "Test.Review4".into(),
        name: "IRandomAccessStream".into(),
        iid: stream_iid.into(),
    };
    let alpha_ty = TypeMeta::RuntimeClass {
        namespace: "Test.Review4".into(),
        name: "AlphaItem".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Test.Review4".into(),
            name: "IAlphaItem".into(),
            iid: alpha_iid.into(),
        })),
    };
    let iref_i32_ty = TypeMeta::Parameterized {
        namespace: "Windows.Foundation".into(),
        name: "IReference`1".into(),
        piid: iref_piid.into(),
        args: vec![TypeMeta::I32],
    };
    let event_handler_ty = TypeMeta::Interface {
        namespace: "Test.Review4".into(),
        name: "PingHandler".into(),
        iid: "44440000-0000-0000-0000-000000000001".into(),
    };

    // 1 + 2 + 4 + 5: Class combining:
    // - (1a) foo(StorageFile) (original_index=0 -> last_idx) vs foo(IStorageItem) (original_index=1)
    // - (1b) load(IStorageFile) vs load(IRandomAccessStream) vs load(string)
    // - (2a) pickStr(string) (original_index=0 -> last_idx) vs pickStr(IReference<Int32>) (original_index=1)
    // - (2b) pickObj(IReference<Int32>) vs pickObj(AlphaItem)
    // - (4)  dedup(value: string) on default iface vs dedup(item: string) on required iface
    // - (5)  onAlpha/onceAlpha/offAlpha and onBeta/onceBeta/offBeta events
    let class = ClassMeta {
        namespace: "Test.Review4".into(),
        name: "OverloadAndEventHost".into(),
        full_name: "Test.Review4.OverloadAndEventHost".into(),
        default_interface: Some(InterfaceMeta {
            namespace: "Test.Review4".into(),
            name: "IOverloadAndEventHost".into(),
            iid: "44440000-0000-0000-0000-000000000002".into(),
            methods: vec![
                // (1a) StorageFile is original_index 0 (sorted to last_idx), IStorageItem is index 1
                MethodMeta {
                    name: "Foo".into(),
                    raw_name: "FooFile".into(),
                    vtable_index: 6,
                    params: vec![param("file", storage_file_ty.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Foo".into(),
                    raw_name: "FooItem".into(),
                    vtable_index: 7,
                    params: vec![param("item", istorage_item_ty.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // (1b) load(IStorageFile) vs load(IRandomAccessStream) vs load(string)
                MethodMeta {
                    name: "Load".into(),
                    raw_name: "LoadString".into(),
                    vtable_index: 8,
                    params: vec![param("path", TypeMeta::String)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Load".into(),
                    raw_name: "LoadStream".into(),
                    vtable_index: 9,
                    params: vec![param("stream", istream_ty.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Load".into(),
                    raw_name: "LoadFile".into(),
                    vtable_index: 10,
                    params: vec![param("file", istorage_file_ty.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // (2a) pickStr(string) (primary/fallthrough) vs pickStr(IReference<Int32>)
                MethodMeta {
                    name: "PickStr".into(),
                    raw_name: "PickStrString".into(),
                    vtable_index: 11,
                    params: vec![param("text", TypeMeta::String)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "PickStr".into(),
                    raw_name: "PickStrRef".into(),
                    vtable_index: 12,
                    params: vec![param("count", iref_i32_ty.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // (2b) pickObj(IReference<Int32>) vs pickObj(AlphaItem)
                MethodMeta {
                    name: "PickObj".into(),
                    raw_name: "PickObjRef".into(),
                    vtable_index: 13,
                    params: vec![param("count", iref_i32_ty.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "PickObj".into(),
                    raw_name: "PickObjAlpha".into(),
                    vtable_index: 14,
                    params: vec![param("alpha", alpha_ty.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // (2c) pickTri(string) vs pickTri(IReference<Int32>) vs pickTri(AlphaItem)
                MethodMeta {
                    name: "PickTri".into(),
                    raw_name: "PickTriStr".into(),
                    vtable_index: 20,
                    params: vec![param("text", TypeMeta::String)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "PickTri".into(),
                    raw_name: "PickTriRef".into(),
                    vtable_index: 21,
                    params: vec![param("count", iref_i32_ty.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "PickTri".into(),
                    raw_name: "PickTriAlpha".into(),
                    vtable_index: 22,
                    params: vec![param("alpha", alpha_ty.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // (4) Dedup check: same type signature with different param name on required iface
                MethodMeta {
                    name: "Dedup".into(),
                    raw_name: "Dedup".into(),
                    vtable_index: 15,
                    params: vec![param("value", TypeMeta::String)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // (5) Two distinct events on same class to test cross-event & cross-instance guards
                MethodMeta {
                    name: "add_Alpha".into(),
                    raw_name: "add_Alpha".into(),
                    vtable_index: 16,
                    params: vec![param("handler", event_handler_ty.clone())],
                    return_type: Some(TypeMeta::I64),
                    is_event_add: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "remove_Alpha".into(),
                    raw_name: "remove_Alpha".into(),
                    vtable_index: 17,
                    params: vec![param("token", TypeMeta::I64)],
                    is_event_remove: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "add_Beta".into(),
                    raw_name: "add_Beta".into(),
                    vtable_index: 18,
                    params: vec![param("handler", event_handler_ty.clone())],
                    return_type: Some(TypeMeta::I64),
                    is_event_add: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "remove_Beta".into(),
                    raw_name: "remove_Beta".into(),
                    vtable_index: 19,
                    params: vec![param("token", TypeMeta::I64)],
                    is_event_remove: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        required_interfaces: vec![InterfaceMeta {
            namespace: "Test.Review4".into(),
            name: "IOverloadAndEventHost2".into(),
            iid: "44440000-0000-0000-0000-000000000003".into(),
            methods: vec![MethodMeta {
                name: "Dedup".into(),
                raw_name: "Dedup".into(),
                vtable_index: 6,
                params: vec![param("item", TypeMeta::String)],
                return_type: Some(TypeMeta::I32),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    let known: HashSet<String> = [
        "StorageFile",
        "IStorageFile",
        "IStorageItem",
        "IRandomAccessStream",
        "AlphaItem",
        "IReference_Int32",
        "PingHandler",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let delegates: HashSet<String> = ["PingHandler"].into_iter().map(String::from).collect();
    let delegate_sigs: HashMap<String, String> = [("PingHandler".into(), "() => void".into())]
        .into_iter()
        .collect();

    let host_proj = project::project_class(
        &Default::default(),
        &class,
        &known,
        &delegates,
        &HashSet::new(),
        &delegate_sigs,
        &HashMap::new(),
    );
    let host_js = render_js::render(&host_proj);
    let host_dts = render_dts::render(&host_proj);

    // (4) Identical signature differing only in param name must NOT emit duplicate overloads on the class
    let class_dts_section = host_dts
        .split("export declare class IOverloadAndEventHost2")
        .next()
        .unwrap();
    assert_eq!(
        class_dts_section.matches("dedup(").count(),
        1,
        "dedup(value: string) and dedup(item: string) must deduplicate in .d.ts:\n{class_dts_section}"
    );
    assert!(
        !host_js.contains("_dedup_"),
        "dedup(value: string) and dedup(item: string) must not generate an overload dispatcher:\n{host_js}"
    );

    // (3) IVector<IMapView<String, Int32>>.create([new Map(...)]) inside createProjectedLifetimeScope()
    let map_view_ty = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IMapView`2".into(),
        piid: map_view_piid.into(),
        args: vec![TypeMeta::String, TypeMeta::I32],
    };
    let vec_map_view_iface = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IVector_IMapView_String_Int32".into(),
        iid: PIID_IVECTOR.into(),
        methods: vec![MethodMeta {
            name: "get_Size".into(),
            raw_name: "get_Size".into(),
            vtable_index: 7,
            params: vec![],
            return_type: Some(TypeMeta::U32),
            is_property_getter: true,
            ..Default::default()
        }],
        generic_piid: Some(PIID_IVECTOR.into()),
        generic_args: vec![map_view_ty],
        ..Default::default()
    };
    let vec_map_view_known: HashSet<String> = ["IMap_String_Int32", "IMapView_String_Int32"]
        .into_iter()
        .map(String::from)
        .collect();
    let vec_map_view_proj = project::project_interface(
        &Default::default(),
        &vec_map_view_iface,
        &vec_map_view_known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let vec_map_view_js = render_js::render(&vec_map_view_proj);

    run_node(&format!(
        r#"
const assert = require('node:assert/strict');
const lifetime = __realLifetime;

// --- Fixtures for (1a), (1b), (2a), (2b), (5) ---
class DynWinRtValue {{
  constructor(iids = []) {{ this.iids = new Set(iids); this.released = 0; }}
  isNull() {{ return false; }}
  cast(iid) {{
    if (!this.iids.has(iid)) throw new Error('E_NOINTERFACE:' + iid);
    return new DynWinRtValue([iid]);
  }}
  release() {{ this.released++; }}
  static hstring(v) {{ return new DynWinRtValue([]); }}
  static i32(v) {{ return new DynWinRtValue([]); }}
  static nullValue() {{ return new DynWinRtValue([]); }}
  static boxReference(p) {{ return p; }}
}}
class StorageFile {{ constructor(obj) {{ this._obj = obj; }} }}
class IStorageFile {{ constructor(obj) {{ this._obj = obj; }} }}
class IStorageItem {{ constructor(obj) {{ this._obj = obj; }} }}
class IRandomAccessStream {{ constructor(obj) {{ this._obj = obj; }} }}
class AlphaItem {{ constructor(obj) {{ this._obj = obj; }} }}
class IReference_Int32 {{ constructor(obj) {{ this._obj = obj; }} }}

const STORAGE_FILE_IID = '{storage_file_iid}';
const STORAGE_ITEM_IID = '{storage_item_iid}';
const STREAM_IID = '{stream_iid}';
const ALPHA_IID = '{alpha_iid}';
const IREF_I32_IID = 'param:{iref_piid}:i32';

const removedAlpha = [];
const removedBeta = [];
let nextToken = 500;
const sig = {{ addIn() {{ return this; }}, addOut() {{ return this; }} }};
const hostRuntime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    i32: () => 'i32', i64: () => 'i64', hstring: () => 'hstring',
    interface: iid => iid,
    runtimeClass: (_n, d) => d,
    parameterized: (piid, args) => ({{ iid: () => 'param:' + piid + ':' + args.join(',') }}),
    registerInterface() {{
      return {{
        addMethod() {{ return this; }},
        method(slot) {{
          if (slot === 16 || slot === 18) {{
            return {{ invoke() {{ const id = nextToken++; return {{ id, released: 0, release() {{ this.released++; }} }}; }} }};
          }}
          if (slot === 17) return {{ invoke(_o, [t]) {{ removedAlpha.push(t.id ?? t); }} }};
          if (slot === 19) return {{ invoke(_o, [t]) {{ removedBeta.push(t.id ?? t); }} }};
          return {{ invoke() {{ return {{ toNumber: () => slot }}; }} }};
        }},
      }};
    }},
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtValue,
}};

const hostMod = {{}};
new Function('exports', 'require', {})(hostMod, (id) => {{
  if (id === '@microsoft/dynwinrt') return hostRuntime;
  if (id === './lifetime.js') return lifetime;
  if (id === './StorageFile.js') return {{ StorageFile }};
  if (id === './IStorageFile.js') return {{ IStorageFile, IID_IStorageFile: STORAGE_FILE_IID }};
  if (id === './IStorageItem.js') return {{ IStorageItem, IID_IStorageItem: STORAGE_ITEM_IID }};
  if (id === './IRandomAccessStream.js') return {{ IRandomAccessStream, IID_IRandomAccessStream: STREAM_IID }};
  if (id === './AlphaItem.js') return {{ AlphaItem }};
  if (id === './IReference_Int32.js') return {{ IReference_Int32 }};
  if (id === './PingHandler.js') return {{ PingHandlerCreate: () => ({{ release() {{}} }}) }};
  throw new Error('unexpected require: ' + id);
}});

const host1 = Object.assign(Object.create(hostMod.OverloadAndEventHost.prototype), {{ _obj: {{}} }});
const host2 = Object.assign(Object.create(hostMod.OverloadAndEventHost.prototype), {{ _obj: {{}} }});

// (1a) foo(StorageFile) vs foo(IStorageItem) — exact StorageFile must NOT be hijacked by Pass 2 IStorageItem QI!
const realFile = new StorageFile(new DynWinRtValue([STORAGE_FILE_IID, STORAGE_ITEM_IID]));
const itemOnlyImpl = {{ _obj: new DynWinRtValue([STORAGE_ITEM_IID]) }};
assert.equal(host1.foo(realFile), 6, 'exact StorageFile must hit Pass 1 StorageFile overload (slot 6)');
assert.equal(host1.foo(new IStorageItem(new DynWinRtValue([STORAGE_ITEM_IID]))), 7, 'exact IStorageItem must hit slot 7');
assert.equal(host1.foo(itemOnlyImpl), 7, 'IStorageItem-only impl must hit Pass 2 QI slot 7');

// (1b) load(IStorageFile) vs load(IRandomAccessStream) vs load(string)
const fileImpl = {{ _obj: new DynWinRtValue([STORAGE_FILE_IID]) }};
const streamImpl = {{ _obj: new DynWinRtValue([STREAM_IID]) }};
assert.equal(host1.load(new IStorageFile(new DynWinRtValue([STORAGE_FILE_IID]))), 10, 'exact IStorageFile');
assert.equal(host1.load(new IRandomAccessStream(new DynWinRtValue([STREAM_IID]))), 9, 'exact IRandomAccessStream');
assert.equal(host1.load('hello.txt'), 8, 'string hits Pass 1 slot 8');
assert.equal(host1.load(fileImpl), 10, 'IStorageFile impl must reach Pass 2 QI slot 10 instead of broad stream fallback');
assert.equal(host1.load(streamImpl), 9, 'IRandomAccessStream impl must reach Pass 2 QI slot 9');

// (2a) pickStr(string) vs pickStr(IReference<Int32>)
assert.equal(host1.pickStr('hello'), 11, 'string hits slot 11');
assert.equal(host1.pickStr(42), 12, 'number hits IReference<Int32> slot 12');
assert.equal(host1.pickStr(null), 12, 'null hits IReference<Int32> slot 12');
assert.equal(host1.pickStr(new IReference_Int32(new DynWinRtValue([IREF_I32_IID]))), 12, 'IReference wrapper hits slot 12');
assert.equal(host1.pickStr(new DynWinRtValue([IREF_I32_IID])), 12, 'raw DynWinRtValue hits slot 12');

// (2b) pickObj(IReference<Int32>) vs pickObj(AlphaItem)
assert.equal(host1.pickObj(42), 13, 'number hits IReference<Int32> slot 13');
assert.equal(host1.pickObj(null), 13, 'null hits IReference<Int32> slot 13');
assert.equal(host1.pickObj(new IReference_Int32(new DynWinRtValue([IREF_I32_IID]))), 13, 'IReference wrapper hits slot 13');
assert.equal(host1.pickObj(new AlphaItem(new DynWinRtValue([ALPHA_IID]))), 14, 'AlphaItem hits slot 14');
assert.equal(host1.pickObj({{ _obj: new DynWinRtValue([ALPHA_IID]) }}), 14, 'AlphaItem QI impl hits slot 14');

// (2c) pickTri(string) vs pickTri(IReference<Int32>) vs pickTri(AlphaItem) — verifies IReference Pass 2 QI + Pass 3 null
assert.equal(host1.pickTri('text'), 20, 'string hits Pass 1 slot 20');
assert.equal(host1.pickTri(42), 21, 'number hits Pass 1 IReference<Int32> slot 21');
assert.equal(host1.pickTri(new IReference_Int32(new DynWinRtValue([IREF_I32_IID]))), 21, 'wrapper hits Pass 1 slot 21');
assert.equal(host1.pickTri(new DynWinRtValue([IREF_I32_IID])), 21, 'raw DynWinRtValue hits Pass 2 IReference<Int32> QI slot 21');
assert.equal(host1.pickTri(null), 21, 'null hits Pass 3 IReference<Int32> slot 21 instead of string');
assert.equal(host1.pickTri(new AlphaItem(new DynWinRtValue([ALPHA_IID]))), 22, 'AlphaItem hits Pass 1 slot 22');
assert.equal(host1.pickTri({{ _obj: new DynWinRtValue([ALPHA_IID]) }}), 22, 'AlphaItem QI impl hits Pass 2 slot 22');

// (5) Event handle mismatch guard: wrong event or wrong instance must throw TypeError without unsubscribing
const unsubAlpha1 = host1.onAlpha(() => {{}});
const onceAlpha1 = host1.onceAlpha(() => {{}});
assert.throws(() => host1.offBeta(unsubAlpha1), TypeError, 'offBeta must reject onAlpha handle');
assert.throws(() => host1.offBeta(onceAlpha1), TypeError, 'offBeta must reject onceAlpha handle');
assert.throws(() => host2.offAlpha(unsubAlpha1), TypeError, 'host2.offAlpha must reject host1.onAlpha handle');
assert.deepEqual(removedAlpha, [], 'mismatched off calls must not remove Alpha');
assert.deepEqual(removedBeta, [], 'mismatched off calls must not remove Beta');
host1.offAlpha(unsubAlpha1);
host1.offAlpha(onceAlpha1);
host1.offBeta(999);
assert.deepEqual(removedAlpha, [500, 501]);
assert.deepEqual(removedBeta, [999]);

// (3) MapView auto-wrap inside ProjectedLifetimeScope must not leave stale tracked handles
let mapViewObjs = [];
class ScopeTrackedValue {{
  constructor(tag) {{ this.tag = tag; this.releases = 0; }}
  isNull() {{ return false; }}
  cast(iid) {{ return new ScopeTrackedValue('cast:' + this.tag + ':' + iid); }}
  release() {{ this.releases++; }}
  static hstring(v) {{ return new ScopeTrackedValue('str:' + v); }}
  static i32(v) {{ return new ScopeTrackedValue('i32:' + v); }}
  static nullValue() {{ return new ScopeTrackedValue('null'); }}
  static createMap() {{ return new ScopeTrackedValue('rawMap'); }}
  static createVector() {{ return new ScopeTrackedValue('rawVec'); }}
}}
const IMap_String_Int32 = {{
  from(raw) {{
    return {{
      _obj: lifetime.castProjectedValueBorrowed(raw, 'IID_IMap', 'IMap_String_Int32'),
      getView() {{
        const viewObj = lifetime.trackProjectedValue(new ScopeTrackedValue('mapView'), 'IMapView_String_Int32');
        mapViewObjs.push(viewObj);
        return {{ _obj: viewObj }};
      }},
    }};
  }},
}};
const vecRuntime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    hstring: () => 'hstring', i32: () => 'i32', u32: () => 'u32',
    parameterized: (piid, args) => ({{ iid: () => 'param:' + piid + ':' + args.join(',') }}),
    registerInterface: () => ({{ addMethod() {{ return this; }}, method: () => ({{ invoke: () => ({{ toNumber: () => 0 }}) }}) }}),
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtValue: ScopeTrackedValue,
}};
const vecMod = {{}};
new Function('exports', 'require', {})(vecMod, (id) => {{
  if (id === '@microsoft/dynwinrt') return vecRuntime;
  if (id === './lifetime.js') return lifetime;
  if (id === './IMap_String_Int32.js') return {{ IMap_String_Int32 }};
  throw new Error('unexpected require: ' + id);
}});

const scope = lifetime.createProjectedLifetimeScope();
const vec = vecMod.IVector_IMapView_String_Int32.create([new Map([['a', 1]])]);
assert.equal(mapViewObjs.length, 1);
assert.equal(mapViewObjs[0].releases, 1, 'temporary MapView snapshot released in create() finally');
scope.dispose();
assert.equal(mapViewObjs[0].releases, 1, 'MapView snapshot must NOT be tracked or double-released by scope.dispose()');
assert.equal(vec._obj.releases, 1, 'returned vector view is released once by scope.dispose()');

// (6) createProgressAsync setup error must remove abort listener and release op
(async () => {{
  let listenerAdded = 0, listenerRemoved = 0, opReleased = 0;
  const fakeSignal = {{
    aborted: false,
    addEventListener(_e, _fn) {{ listenerAdded++; }},
    removeEventListener(_e, _fn) {{ listenerRemoved++; }},
  }};
  await assert.rejects(lifetime.createProgressAsync(
    fakeSignal,
    () => ({{
      cancel() {{}},
      release() {{ opReleased++; }},
      toPromise() {{ throw new Error('sync setup failure'); }},
    }}),
  ), /sync setup failure/);
  assert.equal(listenerAdded, 1);
  assert.equal(listenerRemoved, 1, 'abort listener must be removed on toPromise throw');
  assert.equal(opReleased, 1, 'op must be released on toPromise throw');
}})().catch((error) => {{ console.error(error); process.exitCode = 1; }});
"#,
        serde_json::to_string(&host_js).unwrap(),
        serde_json::to_string(&vec_map_view_js).unwrap(),
    ));
}

#[test]
fn review_round5_mapview_scope_gating_broad_reference_constraints_and_iref_same_scalar_overloads() {
    let iref_piid = "61c17706-2d65-11e0-9ae8-d48564015472";
    let map_view_piid = "e480ce40-a338-4ada-adcf-272272e48cb9";

    let iref_i32 = TypeMeta::Parameterized {
        namespace: "Windows.Foundation".into(),
        name: "IReference`1".into(),
        piid: iref_piid.into(),
        args: vec![TypeMeta::I32],
    };
    let iref_u32 = TypeMeta::Parameterized {
        namespace: "Windows.Foundation".into(),
        name: "IReference`1".into(),
        piid: iref_piid.into(),
        args: vec![TypeMeta::U32],
    };
    let iref_bool = TypeMeta::Parameterized {
        namespace: "Windows.Foundation".into(),
        name: "IReference`1".into(),
        piid: iref_piid.into(),
        args: vec![TypeMeta::Bool],
    };
    let iref_str = TypeMeta::Parameterized {
        namespace: "Windows.Foundation".into(),
        name: "IReference`1".into(),
        piid: iref_piid.into(),
        args: vec![TypeMeta::String],
    };
    let vec_i32 = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IVector`1".into(),
        piid: PIID_IVECTOR.into(),
        args: vec![TypeMeta::I32],
    };
    let map_view_str_i32 = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IMapView`2".into(),
        piid: map_view_piid.into(),
        args: vec![TypeMeta::String, TypeMeta::I32],
    };

    let class = ClassMeta {
        namespace: "Test.Review5".into(),
        name: "EdgeDispatcher".into(),
        full_name: "Test.Review5.EdgeDispatcher".into(),
        default_interface: Some(InterfaceMeta {
            namespace: "Test.Review5".into(),
            name: "IEdgeDispatcher".into(),
            iid: "55550000-0000-0000-0000-000000000010".into(),
            methods: vec![
                // (1) Normal method taking IMapView<String, Int32> (own_fn == None)
                MethodMeta {
                    name: "TakeMapView".into(),
                    raw_name: "TakeMapView".into(),
                    vtable_index: 6,
                    params: vec![param("view", map_view_str_i32.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // (2) 3-overload bucket: (string, number) / (IVector<Int32>, IReference<Boolean>) / (IReference<Int32>, IReference<String>)
                MethodMeta {
                    name: "Mixed".into(),
                    raw_name: "MixedStrNum".into(),
                    vtable_index: 7,
                    params: vec![param("a", TypeMeta::String), param("b", TypeMeta::I32)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Mixed".into(),
                    raw_name: "MixedVecBool".into(),
                    vtable_index: 8,
                    params: vec![param("a", vec_i32), param("b", iref_bool)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Mixed".into(),
                    raw_name: "MixedRefRef".into(),
                    vtable_index: 9,
                    params: vec![param("a", iref_i32.clone()), param("b", iref_str)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // (3) Same scalar inner: IReference<Int32> vs IReference<UInt32>
                MethodMeta {
                    name: "PickRef".into(),
                    raw_name: "PickRefI32".into(),
                    vtable_index: 10,
                    params: vec![param("value", iref_i32.clone())],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "PickRef".into(),
                    raw_name: "PickRefU32".into(),
                    vtable_index: 11,
                    params: vec![param("value", iref_u32)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                // (4) One-sided Reference overlap: (number, string) vs (IReference<Int32>, boolean)
                MethodMeta {
                    name: "PairNum".into(),
                    raw_name: "PairNumStr".into(),
                    vtable_index: 12,
                    params: vec![
                        param("count", TypeMeta::I32),
                        param("label", TypeMeta::String),
                    ],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "PairNum".into(),
                    raw_name: "PairRefBool".into(),
                    vtable_index: 13,
                    params: vec![param("count", iref_i32), param("enabled", TypeMeta::Bool)],
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    };

    let known: HashSet<String> = [
        "IMap_String_Int32",
        "IMapView_String_Int32",
        "IVector_Int32",
        "IReference_Int32",
        "IReference_UInt32",
        "IReference_Boolean",
        "IReference_String",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    let class_js = render_js::render(&project::project_class(
        &Default::default(),
        &class,
        &known,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));

    let vec_map_view_iface = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IVector_IMapView_String_Int32".into(),
        iid: PIID_IVECTOR.into(),
        methods: vec![MethodMeta {
            name: "get_Size".into(),
            raw_name: "get_Size".into(),
            vtable_index: 7,
            params: vec![],
            return_type: Some(TypeMeta::U32),
            is_property_getter: true,
            ..Default::default()
        }],
        generic_piid: Some(PIID_IVECTOR.into()),
        generic_args: vec![map_view_str_i32],
        ..Default::default()
    };
    let vec_map_view_js = render_js::render(&project::project_interface(
        &Default::default(),
        &vec_map_view_iface,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));

    run_node(&format!(
        r#"
const assert = require('node:assert/strict');
const lifetime = __realLifetime;

const mapViews = [];
class MockVal {{
  constructor(tag, iids = []) {{ this.tag = tag; this.iids = new Set(iids); this.releases = 0; }}
  isNull() {{ return false; }}
  cast(iid) {{
    if (this.iids.size > 0 && !this.iids.has(iid)) throw new Error('E_NOINTERFACE:' + iid);
    return new MockVal('cast:' + this.tag + ':' + iid, [iid]);
  }}
  release() {{ this.releases++; }}
  static hstring(v) {{
    if (typeof v !== 'string') throw new TypeError('hstring requires string, got ' + typeof v);
    return new MockVal('str:' + v);
  }}
  static i32(v) {{ return new MockVal('i32:' + v); }}
  static u32(v) {{ return new MockVal('u32:' + v); }}
  static boolValue(v) {{ return new MockVal('bool:' + v); }}
  static nullValue() {{ return new MockVal('null'); }}
  static boxReference(p) {{ return new MockVal('box:' + p.tag); }}
  static createMap() {{ return new MockVal('rawMap'); }}
  static createVector() {{ return new MockVal('rawVec'); }}
}}
class IVector_Int32 {{ constructor(obj) {{ this._obj = obj; }} }}
class IReference_Int32 {{ constructor(obj) {{ this._obj = obj; }} }}
class IReference_UInt32 {{ constructor(obj) {{ this._obj = obj; }} }}
class IReference_Boolean {{ constructor(obj) {{ this._obj = obj; }} }}
class IReference_String {{ constructor(obj) {{ this._obj = obj; }} }}
const IMap_String_Int32 = {{
  from(raw) {{
    return {{
      _obj: lifetime.castProjectedValueBorrowed(raw, 'IID_IMap', 'IMap_String_Int32'),
      getView() {{
        const viewObj = lifetime.trackProjectedValue(new MockVal('mapView'), 'IMapView_String_Int32');
        mapViews.push(viewObj);
        return {{ _obj: viewObj }};
      }},
    }};
  }},
}};

const IREF_I32_IID = 'param:{iref_piid}:i32';
const IREF_U32_IID = 'param:{iref_piid}:u32';
const sig = {{ addIn() {{ return this; }}, addOut() {{ return this; }} }};
const runtime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    i32: () => 'i32', u32: () => 'u32', boolType: () => 'bool', hstring: () => 'hstring',
    parameterized: (piid, args) => ({{ iid: () => 'param:' + piid + ':' + args.join(',') }}),
    registerInterface: () => ({{
      addMethod() {{ return this; }},
      method: slot => ({{ invoke: () => ({{ toNumber: () => slot }}) }}),
    }}),
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtValue: MockVal,
}};

const req = (id) => {{
  if (id === '@microsoft/dynwinrt') return runtime;
  if (id === './lifetime.js') return lifetime;
  if (id === './IMap_String_Int32.js') return {{ IMap_String_Int32 }};
  if (id === './IVector_Int32.js') return {{ IVector_Int32 }};
  if (id === './IReference_Int32.js') return {{ IReference_Int32 }};
  if (id === './IReference_UInt32.js') return {{ IReference_UInt32 }};
  if (id === './IReference_Boolean.js') return {{ IReference_Boolean }};
  if (id === './IReference_String.js') return {{ IReference_String }};
  return {{}};
}};

const classMod = {{}};
const vecMod = {{}};
new Function('exports', 'require', {})(classMod, req);
new Function('exports', 'require', {})(vecMod, req);

const disp = Object.assign(Object.create(classMod.EdgeDispatcher.prototype), {{ _obj: {{}} }});

// (1a) Ordinary method call with MapView input routes through withOwnedInputs:
// releases the temporary MapView snapshot immediately after invocation without
// registering it in ProjectedLifetimeScope (no double-release on scope.dispose()).
const scopeMethod = lifetime.createProjectedLifetimeScope();
assert.equal(disp.takeMapView(new Map([['k', 1]])), 6);
assert.equal(mapViews.length, 1);
assert.equal(mapViews[0].releases, 1, 'ordinary method call releases temporary MapView immediately via withOwnedInputs');
scopeMethod.dispose();
assert.equal(mapViews[0].releases, 1, 'scope.dispose() must NOT double-release owned MapView snapshot');

// Also releases deterministically outside any ProjectedLifetimeScope.
assert.equal(disp.takeMapView(new Map([['k', 2]])), 6);
assert.equal(mapViews.length, 2);
assert.equal(mapViews[1].releases, 1, 'ordinary method call outside scope releases temporary MapView immediately');

// (1b) collection .create() inside ProjectedLifetimeScope MUST NOT track/double-release MapView snapshot
const scopeCreate = lifetime.createProjectedLifetimeScope();
const vec = vecMod.IVector_IMapView_String_Int32.create([new Map([['k', 1]])]);
assert.equal(mapViews.length, 3);
assert.equal(mapViews[2].releases, 1, 'collection create() releases temporary MapView in finally');
scopeCreate.dispose();
assert.equal(mapViews[2].releases, 1, 'scope.dispose() must NOT double-release create() MapView snapshot');
assert.equal(vec._obj.releases, 1);

// (2) 3-overload bucket: (string, number) / (IVector<Int32>, IReference<Boolean>) / (IReference<Int32>, IReference<String>)
assert.equal(disp.mixed('a', 1), 7, 'mixed(string, number) hits slot 7');
assert.equal(disp.mixed([1, 2], true), 8, 'mixed(array, boolean) hits slot 8');
assert.equal(disp.mixed([1, 2], null), 8, 'mixed(array, null) hits slot 8');
assert.equal(disp.mixed(null, true), 8, 'mixed(null, true) must route to (IVector<Int32>, IReference<Boolean>) slot 8');
assert.equal(disp.mixed(42, 'hi'), 9, 'mixed(number, string) hits slot 9');
assert.equal(disp.mixed(42, null), 9, 'mixed(number, null) hits slot 9');
assert.equal(disp.mixed(null, 'hi'), 9, 'mixed(null, string) must route to (IReference<Int32>, IReference<String>) slot 9');

// (3) Same scalar inner: IReference<Int32> vs IReference<UInt32>
assert.equal(disp.pickRef(new IReference_UInt32(new MockVal('u32', [IREF_U32_IID]))), 11, 'IReference_UInt32 wrapper hits slot 11');
assert.equal(disp.pickRef(new IReference_Int32(new MockVal('i32', [IREF_I32_IID]))), 10, 'IReference_Int32 wrapper hits slot 10');
assert.equal(disp.pickRef(new MockVal('rawU32', [IREF_U32_IID])), 11, 'raw DynWinRtValue with IReference<UInt32> IID hits Pass 2 slot 11');
assert.equal(disp.pickRef(42), 10, 'raw scalar falls through cleanly to primary slot 10');

// (4) One-sided Reference overlap: (number, string) vs (IReference<Int32>, boolean)
assert.equal(disp.pairNum(42, 'hi'), 12, 'pairNum(42, string) must hit (number, string) slot 12');
assert.equal(disp.pairNum(42, true), 13, 'pairNum(42, true) must hit (IReference<Int32>, boolean) slot 13');
assert.equal(disp.pairNum(null, true), 13, 'pairNum(null, true) must hit (IReference<Int32>, boolean) slot 13');
"#,
        serde_json::to_string(&class_js).unwrap(),
        serde_json::to_string(&vec_map_view_js).unwrap(),
    ));
}

#[test]
fn wave3_4_iclosable_symbol_dispose_and_void_delegate_async_rejection() {
    let closable_iface = InterfaceMeta {
        namespace: "Windows.Foundation".into(),
        name: "IClosable".into(),
        iid: ICLOSABLE_IID.into(),
        methods: vec![MethodMeta {
            name: "Close".into(),
            raw_name: "Close".into(),
            vtable_index: 6,
            ..Default::default()
        }],
        ..Default::default()
    };
    let host_class = ClassMeta {
        namespace: "Tests".into(),
        name: "ClosableHost".into(),
        full_name: "Tests.ClosableHost".into(),
        default_interface: Some(InterfaceMeta {
            namespace: "Tests".into(),
            name: "IClosableHost".into(),
            iid: "aa112233-4455-6677-8899-aabbccddeeff".into(),
            ..Default::default()
        }),
        required_interfaces: vec![closable_iface.clone()],
        ..Default::default()
    };
    let void_delegate = InterfaceMeta {
        namespace: "Tests".into(),
        name: "VoidNotifyHandler".into(),
        iid: "bb112233-4455-6677-8899-aabbccddeeff".into(),
        methods: vec![
            MethodMeta {
                name: ".ctor".into(),
                raw_name: ".ctor".into(),
                vtable_index: 0,
                ..Default::default()
            },
            MethodMeta {
                name: "Invoke".into(),
                raw_name: "Invoke".into(),
                vtable_index: 3,
                params: vec![ParamMeta {
                    name: "code".into(),
                    typ: TypeMeta::I32,
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let flattened_closable_iface = InterfaceMeta {
        namespace: "Tests".into(),
        name: "IClosableStream".into(),
        iid: "cc112233-4455-6677-8899-aabbccddeeff".into(),
        methods: vec![MethodMeta {
            name: "Flush".into(),
            raw_name: "Flush".into(),
            vtable_index: 6,
            ..Default::default()
        }],
        implementation_metadata: dynwinrt_codegen::meta::InterfaceImplementationMetadata {
            required_interfaces: vec![TypeMeta::Interface {
                namespace: "Windows.Foundation".into(),
                name: "IClosable".into(),
                iid: ICLOSABLE_IID.into(),
            }],
            ..Default::default()
        },
        ..Default::default()
    };

    let custom_close_iface = InterfaceMeta {
        namespace: "Tests".into(),
        name: "ICustomCloseStream".into(),
        iid: "dd112233-4455-6677-8899-aabbccddeeff".into(),
        methods: vec![MethodMeta {
            name: "Close".into(),
            raw_name: "Close".into(),
            vtable_index: 6,
            return_type: Some(TypeMeta::I32),
            ..Default::default()
        }],
        implementation_metadata: dynwinrt_codegen::meta::InterfaceImplementationMetadata {
            required_interfaces: vec![TypeMeta::Interface {
                namespace: "Windows.Foundation".into(),
                name: "IClosable".into(),
                iid: ICLOSABLE_IID.into(),
            }],
            ..Default::default()
        },
        ..Default::default()
    };

    let known = HashSet::from([
        "IClosable".into(),
        "ClosableHost".into(),
        "IClosableStream".into(),
        "ICustomCloseStream".into(),
        "VoidNotifyHandler".into(),
    ]);
    let delegate_names = HashSet::from(["VoidNotifyHandler".into()]);
    let shared = HashSet::from([ICLOSABLE_IID.into()]);
    let mut iface_lookup = HashMap::new();
    iface_lookup.insert(closable_iface.type_identity(), &closable_iface);

    let closable_file = project::project_interface(
        &Default::default(),
        &closable_iface,
        &known,
        &delegate_names,
        &HashMap::new(),
        &HashMap::new(),
    );
    let host_file = project::project_class(
        &Default::default(),
        &host_class,
        &known,
        &delegate_names,
        &shared,
        &HashMap::new(),
        &HashMap::new(),
    );
    let flattened_iface_file = project::project_interface_with_required(
        &Default::default(),
        &flattened_closable_iface,
        &known,
        &delegate_names,
        &HashMap::new(),
        &HashMap::new(),
        &iface_lookup,
    );
    let custom_close_file = project::project_interface_with_required(
        &Default::default(),
        &custom_close_iface,
        &known,
        &delegate_names,
        &HashMap::new(),
        &HashMap::new(),
        &iface_lookup,
    );
    let delegate_file = project::project_interface(
        &Default::default(),
        &void_delegate,
        &known,
        &delegate_names,
        &HashMap::new(),
        &HashMap::new(),
    );

    let closable_js = render_js::render(&closable_file);
    let host_js = render_js::render(&host_file);
    let flattened_iface_js = render_js::render(&flattened_iface_file);
    let flattened_iface_dts = render_dts::render(&flattened_iface_file);
    let custom_close_js = render_js::render(&custom_close_file);
    let custom_close_dts = render_dts::render(&custom_close_file);
    let delegate_js = render_js::render(&delegate_file);

    assert!(
        flattened_iface_dts
            .contains("export declare class IClosableStream extends _WinRtDisposableBase {"),
        "Flattened standalone IClosable interface must extend _WinRtDisposableBase in .d.ts:\n{flattened_iface_dts}"
    );
    assert!(
        flattened_iface_dts.contains("close(): void;"),
        "Flattened standalone IClosable interface must declare close(): void:\n{flattened_iface_dts}"
    );
    assert!(
        custom_close_dts
            .contains("export declare class ICustomCloseStream extends _WinRtDisposableBase {"),
        "Standalone interface with own Close() + required IClosable must extend _WinRtDisposableBase:\n{custom_close_dts}"
    );
    assert!(
        custom_close_dts.contains("close(): number;"),
        "Standalone interface must preserve its own public close() signature:\n{custom_close_dts}"
    );

    if let Some(tsc) = support::resolve_tsc() {
        let tmp = support::TempDir::new("custom-close-iclosable");
        fs::write(
            tmp.path().join("ICustomCloseStream.d.ts"),
            &custom_close_dts,
        )
        .unwrap();
        fs::write(
            tmp.path().join("consumer.ts"),
            r#"import { DynWinRtValue } from '@microsoft/dynwinrt';
import { ICustomCloseStream } from './ICustomCloseStream.js';

declare const raw: DynWinRtValue;
const s = ICustomCloseStream.from(raw);
const code: number = s.close();
void code;
"#,
        )
        .unwrap();
        support::write_winrt_runtime_stub(tmp.path());
        support::run_strict_tsc(&tsc, tmp.path());

        fs::write(
            tmp.path().join("using-consumer.ts"),
            r#"import { DynWinRtValue } from '@microsoft/dynwinrt';
import { ICustomCloseStream } from './ICustomCloseStream.js';

function check(raw: DynWinRtValue) {
  using s = ICustomCloseStream.from(raw);
  const code: number = s.close();
  void code;
}
void check;
"#,
        )
        .unwrap();
        let esnext_tsconfig = tmp.path().join("tsconfig.esnext.json");
        fs::write(
            &esnext_tsconfig,
            r#"{
  "compilerOptions": {
    "target": "ESNext",
    "lib": ["ESNext", "ESNext.Disposable", "DOM"],
    "module": "Node16",
    "moduleResolution": "Node16",
    "strict": true,
    "noEmit": true,
    "skipLibCheck": false,
    "types": []
  },
  "include": ["globals.d.ts", "ICustomCloseStream.d.ts", "using-consumer.ts"]
}"#,
        )
        .unwrap();
        let esnext_output = support::tsc_command(&tsc)
            .args(["--noEmit", "-p"])
            .arg(&esnext_tsconfig)
            .current_dir(tmp.path())
            .output()
            .expect("spawn esnext tsc");
        assert!(
            esnext_output.status.success(),
            "ESNext.Disposable tsc check failed on ICustomCloseStream:\n{}{}",
            String::from_utf8_lossy(&esnext_output.stdout),
            String::from_utf8_lossy(&esnext_output.stderr)
        );
    }

    run_node(&format!(
        r#"
const assert = require('node:assert/strict');
const lifetime = {{}};
new Function('exports', {})(lifetime);

let closeInvocations = 0;
let customCloseInvocations = 0;
let throwOnClosableClose = false;
const fakeSig = {{ addIn() {{ return this; }}, addOut() {{ return this; }} }};
const runtime = {{
  WinGuid: {{ parse: (v) => v }},
  DynWinRtType: {{
    i32: () => 'i32',
    registerInterface: (name) => ({{
      addMethod() {{ return this; }},
      method(slot) {{
        return {{
          invoke() {{
            if (name === 'IClosable' && slot === 6) {{
              closeInvocations++;
              if (throwOnClosableClose) throw new Error('closable-boom');
            }}
            if (name === 'ICustomCloseStream' && slot === 6) {{
              customCloseInvocations++;
              return {{ toNumber: () => 77 }};
            }}
          }},
          getI32() {{
            if (name === 'ICustomCloseStream' && slot === 6) {{
              customCloseInvocations++;
              return 77;
            }}
            return 0;
          }},
        }};
      }},
    }}),
  }},
  DynWinRtMethodSig: function () {{ return fakeSig; }},
  DynWinRtValue: class DynWinRtValue {{}},
  DynWinRtDelegate: class DynWinRtDelegate {{
    static create() {{ return {{ toValue: () => ({{}}), release() {{}} }}; }}
  }},
  DynWinRtDelegateMethod: {{ create: () => ({{ invoke() {{ return []; }} }}) }},
}};

const closableMod = {{}};
const hostMod = {{}};
const flattenedMod = {{}};
const customCloseMod = {{}};
const delegateMod = {{}};
const req = (id) => {{
  if (id === '@microsoft/dynwinrt') return runtime;
  if (id === './lifetime.js') return lifetime;
  if (id === './IClosable.js') return closableMod;
  return {{}};
}};

new Function('exports', 'require', {})(closableMod, req);
new Function('exports', 'require', {})(hostMod, req);
new Function('exports', 'require', {})(flattenedMod, req);
new Function('exports', 'require', {})(customCloseMod, req);
new Function('exports', 'require', {})(delegateMod, req);

if (typeof Symbol.dispose === 'symbol') {{
  const castIids = [];
  let qiAllocated = 0;
  let qiReleased = 0;
  const makeHandle = () => ({{
    cast(iid) {{
      castIids.push(iid);
      qiAllocated++;
      let released = false;
      return {{
        cast(innerIid) {{ return makeHandle().cast(innerIid); }},
        isNull() {{ return released; }},
        release() {{ assert.ok(!released); released = true; qiReleased++; }},
      }};
    }},
    isNull() {{ return false; }},
    release() {{}},
  }});
  const ic = closableMod.IClosable.from(makeHandle());
  assert.equal(typeof ic[Symbol.dispose], 'function');
  ic[Symbol.dispose]();
  assert.equal(closeInvocations, 1);

  const host = Object.assign(Object.create(hostMod.ClosableHost.prototype), {{ _obj: makeHandle() }});
  assert.equal(typeof host[Symbol.dispose], 'function');
  host[Symbol.dispose]();
  assert.equal(closeInvocations, 2);

  const stream = flattenedMod.IClosableStream.from(makeHandle());
  assert.equal(typeof stream[Symbol.dispose], 'function');
  stream[Symbol.dispose]();
  assert.equal(closeInvocations, 3);
  assert.equal(castIids[castIids.length - 1], '30d5a829-7fa4-4026-83bb-d75bae4ea99e');

  // Standalone interface with BOTH its own 0-arg Close() and required IClosable:
  // obj.close() must hit custom Close(), while obj[Symbol.dispose]() must QI to
  // IID_IClosable, hit IClosable::Close (slot 6), and always release the QI handle.
  const custom = customCloseMod.ICustomCloseStream.from(makeHandle());
  const castsBeforeCustomClose = castIids.length;
  const allocBeforeCustom = qiAllocated;
  const relBeforeCustom = qiReleased;
  assert.equal(custom.close(), 77);
  assert.equal(customCloseInvocations, 1);
  assert.equal(closeInvocations, 3, 'custom.close() must not dispatch IClosable::Close');
  assert.equal(castIids.length, castsBeforeCustomClose, 'custom.close() must not QI to IClosable');

  assert.equal(typeof custom[Symbol.dispose], 'function');
  custom[Symbol.dispose]();
  assert.equal(customCloseInvocations, 1, '[Symbol.dispose]() must not dispatch custom Close()');
  assert.equal(closeInvocations, 4, '[Symbol.dispose]() must dispatch canonical IClosable::Close');
  assert.equal(castIids[castIids.length - 1], '30d5a829-7fa4-4026-83bb-d75bae4ea99e');
  assert.equal(qiAllocated - allocBeforeCustom, 1);
  assert.equal(qiReleased - relBeforeCustom, 2, 'release the temporary QI and receiver');
  custom[Symbol.dispose]();
  assert.equal(closeInvocations, 4);

  const broken = customCloseMod.ICustomCloseStream.from(makeHandle());
  throwOnClosableClose = true;
  try {{
    assert.throws(() => broken[Symbol.dispose](), /closable-boom/);
    assert.equal(qiAllocated - allocBeforeCustom, 3);
    assert.equal(qiReleased - relBeforeCustom, 4, 'release both handles even when close throws');
  }} finally {{
    throwOnClosableClose = false;
  }}
}}

// Generated void delegate NameCreate must reject async/generator handlers synchronously.
assert.throws(() => delegateMod.VoidNotifyHandlerCreate(async () => {{}}), TypeError);
assert.throws(() => delegateMod.VoidNotifyHandlerCreate(function* () {{}}), TypeError);
assert.doesNotThrow(() => delegateMod.VoidNotifyHandlerCreate(() => {{}}));
"#,
        serde_json::to_string(
            dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_JS
        )
        .unwrap(),
        serde_json::to_string(&closable_js).unwrap(),
        serde_json::to_string(&host_js).unwrap(),
        serde_json::to_string(&flattened_iface_js).unwrap(),
        serde_json::to_string(&custom_close_js).unwrap(),
        serde_json::to_string(&delegate_js).unwrap(),
    ));
}

#[test]
fn w5_3_object_and_array_property_setters_emit_input_types_and_unwrap_at_runtime() {
    let widget = ClassMeta {
        namespace: "Tests.W53".into(),
        name: "Widget".into(),
        full_name: "Tests.W53.Widget".into(),
        default_interface: Some(InterfaceMeta {
            namespace: "Tests.W53".into(),
            name: "IWidget".into(),
            iid: "77770000-0000-0000-0000-000000000001".into(),
            methods: vec![],
            ..Default::default()
        }),
        ..Default::default()
    };
    let host = ClassMeta {
        namespace: "Tests.W53".into(),
        name: "ContentHost".into(),
        full_name: "Tests.W53.ContentHost".into(),
        default_interface: Some(InterfaceMeta {
            namespace: "Tests.W53".into(),
            name: "IContentHost".into(),
            iid: "77770000-0000-0000-0000-000000000002".into(),
            methods: vec![
                MethodMeta {
                    name: "get_Content".into(),
                    raw_name: "get_Content".into(),
                    vtable_index: 6,
                    return_type: Some(TypeMeta::Object),
                    is_property_getter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "put_Content".into(),
                    raw_name: "put_Content".into(),
                    vtable_index: 7,
                    params: vec![param("value", TypeMeta::Object)],
                    is_property_setter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "get_Items".into(),
                    raw_name: "get_Items".into(),
                    vtable_index: 8,
                    return_type: Some(TypeMeta::Array(Box::new(TypeMeta::Object))),
                    is_property_getter: true,
                    ..Default::default()
                },
                MethodMeta {
                    name: "put_Items".into(),
                    raw_name: "put_Items".into(),
                    vtable_index: 9,
                    params: vec![param("value", TypeMeta::Array(Box::new(TypeMeta::Object)))],
                    is_property_setter: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    };

    let known = HashSet::from(["Widget".into(), "ContentHost".into()]);
    let widget_proj = project::project_class(
        &Default::default(),
        &widget,
        &known,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let host_proj = project::project_class(
        &Default::default(),
        &host,
        &known,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let host_js = render_js::render(&host_proj);
    let host_dts = render_dts::render(&host_proj);
    let widget_dts = render_dts::render(&widget_proj);

    assert!(
        host_dts.contains("get content(): WinRtObject | DynWinRtValue | null;"),
        "{host_dts}"
    );
    assert!(
        host_dts.contains("set content(value: WinRtAutoBoxable);"),
        "{host_dts}"
    );
    assert!(
        host_dts.contains("get items(): Array<WinRtObject | DynWinRtValue | null>;"),
        "{host_dts}"
    );
    assert!(
        host_dts.contains("set items(value: WinRtAutoBoxable[]);"),
        "{host_dts}"
    );

    // Runtime check: setting projected wrapper, raw DynWinRtValue, auto-boxed string/boolean, and null all work cleanly.
    run_node(&format!(
        r#"
const assert = require('node:assert/strict');
let boxedReleased = 0;
class MockVal {{
  constructor(tag, isBoxed = false) {{ this.tag = tag; this.isBoxed = isBoxed; this.released = 0; }}
  isNull() {{ return this.tag === 'null'; }}
  release() {{ this.released += 1; if (this.isBoxed) boxedReleased += 1; }}
  static nullValue() {{ return new MockVal('null'); }}
}}
let storedContent = new MockVal('null');
let storedItems = [];
let releasedArrays = 0, releasedViews = 0;
const sig = {{ addIn() {{ return this; }}, addOut() {{ return this; }} }};
const mockToWinrtObject = Object.assign(
  function toWinrtObject(v) {{
    if (v instanceof MockVal) return v;
    if (v && (typeof v === 'object' || typeof v === 'function') && v._obj instanceof MockVal) return v._obj;
    if (typeof v === 'string' || typeof v === 'boolean') return new MockVal('boxed:' + String(v), true);
    throw new TypeError('unsupported box input: ' + typeof v);
  }},
  {{
    [Symbol.for('dynwinrt.toWinrtObjectWithOwnership')](v) {{
      if (v instanceof MockVal) return [v, false];
      if (v && (typeof v === 'object' || typeof v === 'function') && v._obj instanceof MockVal) return [v._obj, false];
      if (typeof v === 'string' || typeof v === 'boolean') return [new MockVal('boxed:' + String(v), true), true];
      throw new TypeError('unsupported box input: ' + typeof v);
    }},
  }},
);
const runtime = {{
  WinGuid: {{ parse: v => v }},
  toWinrtObject: mockToWinrtObject,
  DynWinRtType: {{
    object() {{ return 'obj'; }},
    arrayType() {{ return 'arr'; }},
    registerInterface() {{
      return {{
        addMethod() {{ return this; }},
        method(slot) {{
          if (slot === 6) return {{ getObj() {{ return storedContent; }}, invoke() {{ return storedContent; }} }};
          if (slot === 7) return {{ invoke(_o, [v]) {{ storedContent = v; }} }};
          if (slot === 8) return {{ invoke() {{ return {{
            asArray: () => ({{ toValues: () => storedItems.slice(), release() {{ releasedViews++; }} }}),
            release() {{ releasedArrays++; }},
          }}; }} }};
          if (slot === 9) return {{ invoke(_o, [v]) {{ storedItems = v.items; }} }};
          throw new Error('unexpected slot ' + slot);
        }},
      }};
    }},
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtValue: MockVal,
  DynWinRtArray: {{
    fromObjectValues(items) {{ return {{ toValue: () => ({{ items }}) }}; }},
  }},
}};
const runtimeClasses = {{
  projectOwnedObject: (v) => (v == null || v.isNull() ? null : v),
  projectBorrowedObject: (v) => (v == null || v.isNull() ? null : v),
}};
const mod = {{}};
new Function('exports', 'require', {})(mod, (id) =>
  id === '@microsoft/dynwinrt' ? runtime : id === './_runtime_classes.js' ? runtimeClasses : __realLifetime
);
const host = Object.assign(Object.create(mod.ContentHost.prototype), {{ _obj: {{}} }});
const raw = new MockVal('raw-child');
const projected = {{ _obj: new MockVal('projected-widget') }};

assert.equal(host.content, null);
host.content = projected;
assert.equal(host.content, projected._obj);
assert.equal(projected._obj.released, 0);
host.content = raw;
assert.equal(host.content, raw);
assert.equal(raw.released, 0);
host.content = 'auto-boxed';
assert.equal(host.content.tag, 'boxed:auto-boxed');
assert.equal(boxedReleased, 1);
host.content = null;
assert.equal(host.content, null);

host.items = [projected, raw, 'item-str', null];
assert.equal(host.items[0], projected._obj);
assert.equal(host.items[1], raw);
assert.equal(host.items[2].tag, 'boxed:item-str');
assert.equal(host.items[3], null);
assert.equal(releasedArrays, 4);
assert.equal(releasedViews, 4);
assert.equal(projected._obj.released, 0);
assert.equal(raw.released, 0);
assert.equal(boxedReleased, 2);
"#,
        serde_json::to_string(&host_js).unwrap(),
    ));

    if let Some(tsc) = support::resolve_tsc() {
        let tmp = support::TempDir::new("w5-3-object-setters");
        fs::write(tmp.path().join("Widget.d.ts"), &widget_dts).unwrap();
        fs::write(tmp.path().join("ContentHost.d.ts"), &host_dts).unwrap();
        fs::write(
            tmp.path().join("consumer.ts"),
            r#"import type { DynWinRtObjectInput, DynWinRtValue, WinRtAutoBoxable, WinRtObject } from '@microsoft/dynwinrt';
import { ContentHost } from './ContentHost.js';
import { Widget } from './Widget.js';

declare const host: ContentHost;
declare const widget: Widget;
declare const raw: DynWinRtValue;

const gotContent: WinRtObject | DynWinRtValue | null = host.content;
const castWidget: Widget = host.content as Widget;
host.content = widget;
host.content = raw;
host.content = null;
host.content = 'auto-boxed-string';
host.content = true;
const inputVal: DynWinRtObjectInput = widget;
host.content = inputVal;
const boxable: WinRtAutoBoxable = 'ok';
host.content = boxable;

const gotItems: Array<WinRtObject | DynWinRtValue | null> = host.items;
host.items = [widget, raw, 'hello', true, null];
host.items = gotItems;

// @ts-expect-error Object getter is nullable and cannot be assigned directly to DynWinRtValue.
const nonNullContent: DynWinRtValue = host.content;
// @ts-expect-error Object setter rejects plain numbers (never guess numeric PropertyType).
host.content = 42;
// @ts-expect-error Object setter rejects plain bigints.
host.content = 42n;
// @ts-expect-error Object setter rejects plain objects without _obj.
host.content = { notAWinRtObject: true };
// @ts-expect-error Object[] setter rejects plain numbers.
host.items = [42];

void [gotContent, castWidget, nonNullContent];
"#,
        )
        .unwrap();
        support::write_winrt_runtime_stub(tmp.path());
        support::run_strict_tsc(&tsc, tmp.path());
    }
}

#[test]
fn w5_3_standalone_structs_in_geolocation_pass_strict_tsc_without_ts2440_or_dead_loaders() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    };

    let tmp = support::TempDir::new("w5-3-geolocation-ts2440");
    let out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.Devices.Geolocation",
            "--lang",
            "js",
            "--output",
        ])
        .arg(tmp.path())
        .output()
        .expect("run dynwinrt-codegen on Windows.Devices.Geolocation");
    assert!(
        out.status.success(),
        "Windows.Devices.Geolocation codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    assert!(
        tmp.path()
            .join("windows/devices/geolocation/BasicGeoposition.d.ts")
            .is_file(),
        "expected standalone BasicGeoposition.d.ts"
    );

    // Every generated file referencing BasicGeoposition outside BasicGeoposition.* must NOT
    // redeclare `export interface BasicGeoposition` inline or emit dead `__get_BasicGeoposition` loaders.
    let mut checked_parameterized = 0usize;
    for dir in [
        tmp.path().join("windows/foundation"),
        tmp.path().join("windows/foundation/collections"),
        tmp.path().join("windows/devices/geolocation"),
    ] {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == "BasicGeoposition.d.ts" || name == "BasicGeoposition.js" {
                continue;
            }
            if name.ends_with(".d.ts") {
                let dts = fs::read_to_string(&path).expect("read generated d.ts");
                assert!(
                    !dts.contains("export interface BasicGeoposition {"),
                    "standalone struct BasicGeoposition must not be redeclared inline in {}:\n{dts}",
                    path.display()
                );
                if name.contains("BasicGeoposition") {
                    checked_parameterized += 1;
                    assert!(
                        dts.contains("BasicGeoposition.js';"),
                        "parameterized interface {} must import BasicGeoposition from its standalone module:\n{dts}",
                        path.display()
                    );
                }
            } else if name.ends_with(".js") {
                let js = fs::read_to_string(&path).expect("read generated js");
                assert!(
                    !js.contains("__get_BasicGeoposition"),
                    "dead __get_BasicGeoposition loader found in {}:\n{js}",
                    path.display()
                );
            }
        }
    }
    assert!(
        checked_parameterized >= 4,
        "expected at least 4 parameterized BasicGeoposition interfaces, found {checked_parameterized}"
    );

    if let Some(tsc) = support::resolve_tsc() {
        support::write_winrt_runtime_stub(tmp.path());
        fs::write(
            tmp.path().join("consumer.ts"),
            r#"import {
    GeoboundingBox,
    Geopath,
    Geopoint,
    packBasicGeoposition,
    unpackBasicGeoposition,
    type BasicGeoposition,
} from './index.js';

const pos: BasicGeoposition = { latitude: 47.6, longitude: -122.3, altitude: 10 };
const pt: Geopoint = new Geopoint(pos);
const readPos: BasicGeoposition = pt.position;
const path: Geopath = new Geopath([pos]);
const bbox: GeoboundingBox = new GeoboundingBox(pos, pos);
const packed = packBasicGeoposition(pos);
const unpacked: BasicGeoposition = unpackBasicGeoposition(packed.toValue());

// @ts-expect-error BasicGeoposition requires altitude.
const badPos: BasicGeoposition = { latitude: 1, longitude: 2 };

void [readPos, path, bbox, unpacked, badPos];
"#,
        )
        .unwrap();
        support::run_strict_tsc(&tsc, tmp.path());
    }
}

#[test]
fn collection_at_matches_ecma262_array_prototype_at() {
    let vec_iface = InterfaceMeta {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IVector_String".into(),
        iid: PIID_IVECTOR.into(),
        generic_piid: Some(PIID_IVECTOR.into()),
        generic_args: vec![TypeMeta::String],
        methods: vec![
            MethodMeta {
                name: "GetAt".into(),
                raw_name: "GetAt".into(),
                vtable_index: 6,
                params: vec![param("index", TypeMeta::U32)],
                return_type: Some(TypeMeta::String),
                ..Default::default()
            },
            MethodMeta {
                name: "get_Size".into(),
                raw_name: "get_Size".into(),
                vtable_index: 7,
                return_type: Some(TypeMeta::U32),
                is_property_getter: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let vec_js = render_js::render(&project::project_interface(
        &Default::default(),
        &vec_iface,
        &HashSet::from(["IVector_String".into()]),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));

    run_node(&format!(
        r#"
const assert = require('node:assert/strict');
const sig = {{ addIn() {{ return this; }}, addOut() {{ return this; }} }};
const getAtCalls = [];
const runtime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    u32: () => 'u32',
    hstring: () => 'hstring',
    parameterized: (piid) => ({{ iid: () => piid }}),
    registerInterface: () => ({{
      addMethod() {{ return this; }},
      method(slot) {{
        if (slot === 6) {{
          return {{
            invokeU32(obj, idx) {{
              getAtCalls.push(idx);
              assert.ok(Number.isInteger(idx) && idx >= 0 && idx < obj.items.length, 'invalid getAt index: ' + String(idx));
              assert.ok(!Object.is(idx, -0), 'getAt index must be normalized to +0, not -0');
              return {{ toString: () => obj.items[idx] }};
            }},
          }};
        }}
        if (slot === 7) {{
          return {{ getU32: (obj) => obj.items.length }};
        }}
        throw new Error('unexpected slot ' + slot);
      }},
    }}),
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtValue: {{}},
}};

const mod = {{}};
new Function('exports', 'require', {})(mod, (id) => {{
  if (id === '@microsoft/dynwinrt') return runtime;
  if (id === './lifetime.js') return __realLifetime;
  return {{}};
}});

const items = ['zero', 'one', 'two'];
const makeObj = (xs) => ({{ items: xs, cast() {{ return this; }}, release() {{}} }});
const vec = new mod.IVector_String(makeObj(items));
const inputs = [0, -1, 1.9, -0.5, -1.9, NaN, undefined, Infinity, -Infinity, 99, -99, -0, null, '1.9', {{ valueOf: () => -1.5 }}];
for (const idx of inputs) {{
  assert.equal(vec.at(idx), items.at(idx), 'mismatch for at(' + String(idx) + ')');
}}
assert.throws(() => vec.at(0n), TypeError);
assert.throws(() => vec.at(Symbol('idx')), TypeError);

const callsBeforeEmpty = getAtCalls.length;
const empty = new mod.IVector_String(makeObj([]));
for (const idx of [0, -1, NaN, undefined, -0.5, Infinity, -Infinity]) {{
  assert.equal(empty.at(idx), undefined, 'empty at(' + String(idx) + ')');
}}
assert.equal(getAtCalls.length, callsBeforeEmpty, 'empty collection .at() must not invoke getAt');
"#,
        serde_json::to_string(&vec_js).unwrap(),
    ));
}

#[test]
fn vector_input_and_struct_ireference_release_temporary_handles() {
    const PIID_IREFERENCE: &str = "61c17706-2d65-11e0-9ae8-d48564015472";
    const PIID_IVECTOR_VIEW: &str = "bbe1fa4c-b0e3-4583-baef-1f1b2e483e56";

    let vec_str = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IVector`1".into(),
        piid: PIID_IVECTOR.into(),
        args: vec![TypeMeta::String],
    };
    let view_u32 = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IVectorView`1".into(),
        piid: PIID_IVECTOR_VIEW.into(),
        args: vec![TypeMeta::U32],
    };
    let iter_str = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IIterable`1".into(),
        piid: PIID_IITERABLE.into(),
        args: vec![TypeMeta::String],
    };

    let mut consumer_iface = InterfaceMeta {
        namespace: "Tests".into(),
        name: "IVectorInputReleaseProbe".into(),
        iid: "a1b2c3d4-1111-2222-3333-444455556666".into(),
        methods: vec![
            MethodMeta {
                name: "TakeVector".into(),
                raw_name: "TakeVector".into(),
                vtable_index: 6,
                params: vec![param("items", vec_str.clone())],
                ..Default::default()
            },
            MethodMeta {
                name: "TakeView".into(),
                raw_name: "TakeView".into(),
                vtable_index: 7,
                params: vec![param("items", view_u32)],
                ..Default::default()
            },
            MethodMeta {
                name: "TakeIterable".into(),
                raw_name: "TakeIterable".into(),
                vtable_index: 8,
                params: vec![param("items", iter_str.clone())],
                ..Default::default()
            },
            MethodMeta {
                name: "TakeVectorWithTag".into(),
                raw_name: "TakeVectorWithTag".into(),
                vtable_index: 9,
                params: vec![param("items", vec_str.clone()), param("tag", TypeMeta::U32)],
                ..Default::default()
            },
            MethodMeta {
                name: "get_Items".into(),
                raw_name: "get_Items".into(),
                vtable_index: 10,
                return_type: Some(vec_str.clone()),
                is_property_getter: true,
                ..Default::default()
            },
            MethodMeta {
                name: "put_Items".into(),
                raw_name: "put_Items".into(),
                vtable_index: 11,
                params: vec![param("value", vec_str.clone())],
                is_property_setter: true,
                ..Default::default()
            },
            MethodMeta {
                name: "put_WriteOnlyItems".into(),
                raw_name: "put_WriteOnlyItems".into(),
                vtable_index: 12,
                params: vec![param("value", vec_str)],
                is_property_setter: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let factory_class = ClassMeta {
        namespace: "Tests".into(),
        name: "PathLike".into(),
        full_name: "Tests.PathLike".into(),
        is_sealed: true,
        default_interface: Some(InterfaceMeta {
            namespace: "Tests".into(),
            name: "IPathLike".into(),
            iid: "b1b2c3d4-1111-2222-3333-444455556667".into(),
            ..Default::default()
        }),
        factory_interfaces: vec![InterfaceMeta {
            namespace: "Tests".into(),
            name: "IPathLikeFactory".into(),
            iid: "b1b2c3d4-1111-2222-3333-444455556668".into(),
            methods: vec![
                MethodMeta {
                    name: "Create".into(),
                    raw_name: "Create".into(),
                    vtable_index: 6,
                    params: vec![param("items", iter_str.clone())],
                    return_type: Some(TypeMeta::RuntimeClass {
                        namespace: "Tests".into(),
                        name: "PathLike".into(),
                        default_interface: Some(Box::new(TypeMeta::Interface {
                            namespace: "Tests".into(),
                            name: "IPathLike".into(),
                            iid: "b1b2c3d4-1111-2222-3333-444455556667".into(),
                        })),
                    }),
                    ..Default::default()
                },
                MethodMeta {
                    name: "CreateWithTag".into(),
                    raw_name: "CreateWithTag".into(),
                    vtable_index: 7,
                    params: vec![param("items", iter_str), param("tag", TypeMeta::U32)],
                    return_type: Some(TypeMeta::RuntimeClass {
                        namespace: "Tests".into(),
                        name: "PathLike".into(),
                        default_interface: Some(Box::new(TypeMeta::Interface {
                            namespace: "Tests".into(),
                            name: "IPathLike".into(),
                            iid: "b1b2c3d4-1111-2222-3333-444455556667".into(),
                        })),
                    }),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };

    let point_struct = TypeMeta::Struct {
        namespace: "Windows.Foundation".into(),
        name: "Point".into(),
        fields: vec![
            FieldMeta {
                name: "X".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Y".into(),
                typ: TypeMeta::F32,
            },
        ],
    };
    let iref = |inner: TypeMeta| TypeMeta::Parameterized {
        namespace: "Windows.Foundation".into(),
        name: "IReference`1".into(),
        piid: PIID_IREFERENCE.into(),
        args: vec![inner],
    };
    let progress_struct = TypeMeta::Struct {
        namespace: "Tests".into(),
        name: "ProgressSnapshot".into(),
        fields: vec![
            FieldMeta {
                name: "TotalBytesToSend".into(),
                typ: iref(TypeMeta::U64),
            },
            FieldMeta {
                name: "TotalBytesToReceive".into(),
                typ: iref(TypeMeta::U64),
            },
            FieldMeta {
                name: "Anchor".into(),
                typ: iref(point_struct),
            },
        ],
    };

    consumer_iface.methods.push(MethodMeta {
        name: "TakeProgress".into(),
        raw_name: "TakeProgress".into(),
        vtable_index: 13,
        params: vec![param("progress", progress_struct.clone())],
        ..Default::default()
    });
    let consumer_js = render_js::render(&project::project_interface(
        &Default::default(),
        &consumer_iface,
        &HashSet::from(["IVectorInputReleaseProbe".into()]),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let factory_js = render_js::render(&project::project_class(
        &Default::default(),
        &factory_class,
        &HashSet::from(["PathLike".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let standalone_struct_file = project::project_struct(
        &Default::default(),
        &progress_struct,
        &HashSet::from(["ProgressSnapshot".into(), "Point".into()]),
    )
    .expect("standalone ProgressSnapshot struct projection");
    let struct_js = render_js::render(&standalone_struct_file);

    // Standalone struct file must require only standard runtime imports, not extra helpers.
    assert!(!struct_js.contains("boxOwnedObject"), "{struct_js}");
    assert!(
        struct_js.contains("const _owned = []; const _own = (w) => (_owned.push(w), w);"),
        "{struct_js}"
    );
    assert!(
        factory_js.contains("withOwnedInputs") && consumer_js.contains("withOwnedInputs"),
        "methods, factories, and setters with vector inputs must use withOwnedInputs:\n{factory_js}\n{consumer_js}"
    );

    run_node(&format!(
        r#"
const assert = require('node:assert/strict');
const vm = require('node:vm');

let throwOnCast = false;
let throwOnInvoke = false;
let throwOnSetObjectIndex = -1;
const createdVectors = [];
const createdCasts = [];
const createdItems = [];
const createdValues = [];
const createdStructs = [];
let nativeInvocations = 0;

class DynWinRtValue {{
  constructor(tag, bucket = 'value') {{
    this.tag = tag;
    this.released = 0;
    if (bucket === 'value') createdValues.push(this);
    else if (bucket === 'vector') createdVectors.push(this);
    else if (bucket === 'cast') createdCasts.push(this);
    else if (bucket === 'item') createdItems.push(this);
  }}
  isNull() {{ return this.tag === 'null' || this.tag === 'caller-null'; }}
  cast(iid) {{
    if (throwOnCast) throw new Error('cast-boom');
    assert.equal(this.released, 0, 'source handle must be live during cast');
    return new DynWinRtValue('cast:' + this.tag + ':' + iid, 'cast');
  }}
  release() {{ this.released++; }}
  static nullValue() {{ return new DynWinRtValue('null', 'value'); }}
  static hstring(s) {{ return new DynWinRtValue('str:' + s, 'item'); }}
  static u32(n) {{
    if (typeof n !== 'number') throw new TypeError('u32-bad:' + typeof n);
    return new DynWinRtValue('u32:' + n, 'item');
  }}
  static u64(n) {{ return new DynWinRtValue('u64:' + n, 'value'); }}
  static boxReference(payload, type) {{
    assert.equal(payload.released, 0, 'payload must stay live during boxReference');
    return new DynWinRtValue('box:' + payload.tag + ':' + type, 'value');
  }}
  static createVector(items) {{
    for (const item of items) {{
      assert.equal(item.released, 0, 'element handle must stay live during createVector');
    }}
    return new DynWinRtValue('rawVec:' + items.length, 'vector');
  }}
  static activationFactory() {{
    return {{ cast: () => new DynWinRtValue('factory', 'none'), release() {{}} }};
  }}
}}

class FakeStruct {{
  constructor(type) {{
    this.type = type;
    this.released = 0;
    this.fields = new Map();
    createdStructs.push(this);
  }}
  setF32(i, v) {{ this.fields.set(i, v); }}
  setObject(i, v) {{
    assert.equal(v.released, 0, 'value must stay live during setObject');
    if (i === throwOnSetObjectIndex) throw new Error('setObject-boom-' + i);
    this.fields.set(i, v);
  }}
  toValue() {{ return new DynWinRtValue('structVal:' + this.type, 'value'); }}
  release() {{ this.released++; }}
}}

function verifyLiveDuringCall(args, ret) {{
  nativeInvocations++;
  for (const arg of args) {{
    assert.equal(arg.released, 0, 'argument ' + arg.tag + ' must stay live during native call');
  }}
  for (const vec of createdVectors) {{
    assert.equal(vec.released, 1, 'intermediate createVector handle must already be released before native call');
  }}
  if (throwOnInvoke) throw new Error('invoke-boom');
  return ret;
}}

const sig = {{ addIn() {{ return this; }}, addOut() {{ return this; }} }};
const runtime = {{
  WinGuid: {{ parse: v => v }},
  DynWinRtType: {{
    f32: () => 'f32',
    u32: () => 'u32',
    u64: () => 'u64',
    hstring: () => 'hstring',
    interface: () => 'iface',
    runtimeClass: () => 'rtclass',
    structType: (name) => 'struct:' + name,
    parameterized: (piid) => ({{ iid: () => 'iid:' + piid }}),
    registerInterface: (name) => ({{
      addMethod() {{ return this; }},
      method: () => ({{
        invoke(_obj, args) {{
          const ret = name === 'IPathLikeFactory' ? new DynWinRtValue('path-inst', 'none') : undefined;
          return verifyLiveDuringCall(args, ret);
        }},
        invokeObj(_obj, arg) {{
          const ret = name === 'IPathLikeFactory' ? new DynWinRtValue('path-inst', 'none') : undefined;
          return verifyLiveDuringCall([arg], ret);
        }},
        setObj(_obj, arg) {{
          return verifyLiveDuringCall([arg], undefined);
        }},
      }}),
    }}),
  }},
  DynWinRtMethodSig: function() {{ return sig; }},
  DynWinRtValue,
  DynWinRtStruct: {{
    create: (type) => new FakeStruct(type),
    fromFields(type, fields) {{
      const result = new FakeStruct(type);
      fields.forEach((field, i) => result.setF32(i, field));
      return result;
    }},
  }},
}};

const consumerMod = {{}};
vm.runInNewContext({}, {{
  exports: consumerMod,
  require(id) {{
    if (id === '@microsoft/dynwinrt') return runtime;
    if (id === './lifetime.js') return __realLifetime;
    throw new Error('unexpected consumer require: ' + id);
  }},
}});

const factoryMod = {{}};
vm.runInNewContext({}, {{
  exports: factoryMod,
  require(id) {{
    if (id === '@microsoft/dynwinrt') return runtime;
    if (id === './lifetime.js') return __realLifetime;
    throw new Error('unexpected factory require: ' + id);
  }},
}});

const structMod = {{}};
vm.runInNewContext({}, {{
  exports: structMod,
  require(id) {{
    if (id === '@microsoft/dynwinrt') return runtime;
    if (id === './lifetime.js') return __realLifetime;
    throw new Error('unexpected standalone struct require: ' + id);
  }},
}});

function assertAllReleased(label) {{
  for (const v of createdVectors) assert.equal(v.released, 1, label + ': intermediate vector ' + v.tag);
  for (const c of createdCasts) assert.equal(c.released, 1, label + ': cast handle ' + c.tag);
  for (const item of createdItems) assert.equal(item.released, 1, label + ': item handle ' + item.tag);
  for (const val of createdValues) assert.equal(val.released, 1, label + ': temp value ' + val.tag);
}}

function resetCounters() {{
  createdVectors.length = 0;
  createdCasts.length = 0;
  createdItems.length = 0;
  createdValues.length = 0;
  nativeInvocations = 0;
}}

// --- 1. CollectionInput::Vector releases BOTH intermediate AND cast-result handles ---
// Covers methods, factories (invokeObj & multi-arg), paired setter, write-only setter,
// error paths (cast throw, later-arg throw, native invoke throw), and caller-provided handles.
const probe = new consumerMod.IVectorInputReleaseProbe({{}});

resetCounters();
probe.takeVector(['a', 'b']);
probe.takeView([1, 2, 3]);
probe.takeIterable(['x']);
probe.items = ['paired'];
probe.writeOnlyItems = ['write-only'];
const path1 = factoryMod.PathLike.create(['p1', 'p2']);
const path2 = factoryMod.PathLike.createWithTag(['p3'], 7);
assert.equal(nativeInvocations, 7);
assert.equal(createdVectors.length, 7);
assert.equal(createdCasts.length, 7);
assert.equal(createdItems.length, 12); // 2 + 3 + 1 + 1 + 1 + 2 + 1 + u32(7)
assertAllReleased('success calls');
assert.equal(path1._obj.released, 0, 'returned PathLike instance must stay live');
assert.equal(path2._obj.released, 0, 'returned PathLike instance must stay live');

// Caller-provided raw DynWinRtValue, wrapper._obj, and managed null must NEVER be released;
// QI cast results on non-null caller inputs MUST be live during call and released after.
resetCounters();
const callerVecRaw = new DynWinRtValue('caller-vec-raw', 'none');
const callerVecInner = new DynWinRtValue('caller-vec-wrapped', 'none');
let vecGetterReads = 0;
const callerVecWrapper = {{ get _obj() {{ vecGetterReads++; return callerVecInner; }} }};
const callerManagedNull = new DynWinRtValue('caller-null', 'none');
probe.takeVector(callerVecRaw);
probe.items = callerVecWrapper;
probe.writeOnlyItems = callerManagedNull;
probe.takeVector(null);
const pathFromCaller = factoryMod.PathLike.create(callerVecRaw);
assert.equal(nativeInvocations, 5);
assert.equal(vecGetterReads, 1);
assert.equal(createdVectors.length, 0);
assert.equal(createdCasts.length, 3, 'callerVecRaw (x2) + callerVecWrapper QI casts');
assert.equal(createdValues.length, 1, 'explicit null allocates one nullValue temp');
assertAllReleased('caller-provided handles');
assert.equal(callerVecRaw.released, 0, 'caller raw handle must remain live');
assert.equal(callerVecInner.released, 0, 'caller wrapped._obj must remain live');
assert.equal(callerManagedNull.released, 0, 'caller managed null must remain live');
assert.equal(pathFromCaller._obj.released, 0, 'returned PathLike instance must stay live');

// Error path A: cast() throws -> intermediate createVector handle and item temps released.
resetCounters();
throwOnCast = true;
try {{
  assert.throws(() => probe.takeVector(['boom']), /cast-boom/);
  assert.equal(nativeInvocations, 0);
  assert.equal(createdVectors.length, 1);
  assert.equal(createdCasts.length, 0);
  assert.equal(createdItems.length, 1);
  assertAllReleased('cast throw');
}} finally {{
  throwOnCast = false;
}}

// Error path B: later argument throws BEFORE native invocation -> BOTH intermediate AND cast-result released!
resetCounters();
assert.throws(() => probe.takeVectorWithTag(['a', 'b'], 'bad-u32'), /u32-bad/);
assert.throws(() => factoryMod.PathLike.createWithTag(['c'], 'bad-u32'), /u32-bad/);
assert.throws(() => probe.takeVectorWithTag(callerVecRaw, 'bad-u32'), /u32-bad/);
assert.equal(nativeInvocations, 0, 'later argument failure must abort before native invoke');
assert.equal(createdVectors.length, 2);
assert.equal(createdCasts.length, 3);
assert.equal(createdItems.length, 3);
assertAllReleased('later-arg throw');
assert.equal(callerVecRaw.released, 0, 'caller handle must remain live on later-arg throw');

// Error path C: native invoke throws -> BOTH intermediate AND cast-result released, caller handle live!
resetCounters();
throwOnInvoke = true;
try {{
  assert.throws(() => probe.takeVector(['err']), /invoke-boom/);
  assert.throws(() => factoryMod.PathLike.create(['err']), /invoke-boom/);
  assert.throws(() => {{ probe.items = callerVecRaw; }}, /invoke-boom/);
  assert.equal(nativeInvocations, 3);
  assert.equal(createdVectors.length, 2);
  assert.equal(createdCasts.length, 3);
  assertAllReleased('native invoke throw');
  assert.equal(callerVecRaw.released, 0, 'caller handle must remain live on native invoke throw');
}} finally {{
  throwOnInvoke = false;
}}

for (const fail of [false, true]) {{
  resetCounters();
  createdStructs.length = 0;
  throwOnInvoke = fail;
  const take = () => probe.takeProgress({{ totalBytesToSend: 100n, totalBytesToReceive: null, anchor: null }});
  if (fail) assert.throws(take, /invoke-boom/);
  else take();
  assert.equal(nativeInvocations, 1);
  assert.equal(createdStructs.length, 1);
  assert.equal(createdStructs[0].released, 1);
  assert.ok(createdValues.some(v => v.tag.startsWith('structVal:')));
  assertAllReleased('packed progress input');
}}
throwOnInvoke = false;

// --- 2. struct_field_setter for IReference<T> releases newly allocated temporaries only ---
createdValues.length = 0;
createdStructs.length = 0;
const packedNative = structMod.packProgressSnapshot({{
  totalBytesToSend: 100n,
  totalBytesToReceive: null,
  anchor: {{ x: 1.5, y: 2.5 }},
}});
// Inner Point struct was released; outer ProgressSnapshot struct is returned live.
assert.equal(createdStructs.length, 2);
assert.equal(createdStructs[0].released, 0, 'outer returned struct must stay live');
assert.equal(createdStructs[1].released, 1, 'temporary nested Point struct must be released');
// Every temporary value (u64 payload, boxed u64, nullValue, Point structVal, boxed Point) released once!
assert.equal(createdValues.length, 5);
for (const v of createdValues) {{
  assert.equal(v.released, 1, 'temporary handle ' + v.tag + ' must be released once');
}}
packedNative.release();

// Caller-owned DynWinRtValue and IReference_* wrapper (._obj) must NEVER be released.
createdValues.length = 0;
createdStructs.length = 0;
const callerRaw = new DynWinRtValue('caller-raw', 'none');
const callerWrappedInner = new DynWinRtValue('caller-wrapped', 'none');
let objGetterReads = 0;
const callerWrapper = {{
  get _obj() {{
    objGetterReads++;
    return callerWrappedInner;
  }},
}};
const packedBorrowed = structMod.packProgressSnapshot({{
  totalBytesToSend: callerRaw,
  totalBytesToReceive: callerWrapper,
  anchor: undefined,
}});
assert.equal(packedBorrowed.fields.get(0), callerRaw);
assert.equal(packedBorrowed.fields.get(1), callerWrappedInner);
assert.equal(objGetterReads, 1, '_obj getter must be read exactly once');
assert.equal(callerRaw.released, 0, 'caller-owned DynWinRtValue must not be released');
assert.equal(callerWrappedInner.released, 0, 'caller-owned wrapper._obj must not be released');
assert.equal(createdValues.length, 1, 'only undefined -> nullValue() allocates a temporary');
assert.equal(createdValues[0].released, 1, 'temporary nullValue() must be released');
packedBorrowed.release();

// When setObject throws, newly boxed temporary AND outer struct are both released,
// while an already-set caller-owned DynWinRtValue remains untouched.
createdValues.length = 0;
createdStructs.length = 0;
throwOnSetObjectIndex = 1;
try {{
  assert.throws(
    () => structMod.packProgressSnapshot({{
      totalBytesToSend: callerRaw,
      totalBytesToReceive: 200n,
      anchor: null,
    }}),
    /setObject-boom-1/,
  );
  assert.equal(callerRaw.released, 0, 'caller-owned value must stay untouched on later field error');
  assert.equal(createdStructs.length, 1);
  assert.equal(createdStructs[0].released, 1, 'outer struct must be released on setObject throw');
  assert.equal(createdValues.length, 2, 'u64 payload + boxed ref allocated before throw');
  for (const v of createdValues) {{
    assert.equal(v.released, 1, 'temporary handle ' + v.tag + ' must be released on setObject throw');
  }}
}} finally {{
  throwOnSetObjectIndex = -1;
}}
"#,
        serde_json::to_string(&consumer_js).unwrap(),
        serde_json::to_string(&factory_js).unwrap(),
        serde_json::to_string(&struct_js).unwrap(),
    ));
}
