// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end codegen, strict TypeScript (`tsc --noEmit --strict`), and live
//! Windows runtime tests for Wave 4-2 JS/TS ergonomics:
//! - C07: Scoped zero-copy `IMemoryBuffer` / `IMemoryBufferReference` `withByteView()`
//!        with `IClosable::Close()` / `[Symbol.dispose]()` close-guard safety
//! - C06: Direct `Uint8Array` / Node `Buffer` (including subarrays & cross-realm)
//!        as `IBuffer` inputs with deterministic temporary handle cleanup
//! - A13: Pure-struct namespace (`Windows.Foundation.Numerics`) and standalone
//!        struct (`--class-name Vector3`, `--class-name Plane`) JS/TS generation

use crate::support;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use dynwinrt_codegen::codegen::javascript::JavaScriptProjectionContext;
use dynwinrt_codegen::codegen::{project, render_dts, render_js};
use dynwinrt_codegen::meta::{ClassMeta, InterfaceMeta, MethodMeta, ParamDirection, ParamMeta};
use dynwinrt_codegen::types::TypeMeta;

fn workspace_root() -> PathBuf {
    support::repo_root()
}

fn require_js_runtime() -> bool {
    std::env::var_os("DYNWINRT_REQUIRE_JS_RUNTIME")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn generate_wave4_sdk_slice(winmd: &Path, out_dir: &Path) {
    let classes = [
        "Windows.Foundation.MemoryBuffer",
        "Windows.Foundation.IMemoryBuffer",
        "Windows.Foundation.IMemoryBufferReference",
        "Windows.Storage.Streams.Buffer",
        "Windows.Storage.Streams.IBuffer",
        "Windows.Storage.Streams.DataWriter",
        "Windows.Storage.Streams.DataReader",
        "Windows.Storage.Streams.InMemoryRandomAccessStream",
        "Windows.Security.Cryptography.CryptographicBuffer",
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
fn c07_memory_buffer_projection_and_lookalike_rejection() {
    let imemory_buffer = InterfaceMeta {
        name: "IMemoryBuffer".into(),
        namespace: "Windows.Foundation".into(),
        iid: "fbc4dd2a-245b-11e4-af98-689423260cf8".into(),
        ..Default::default()
    };
    let imemory_buffer_ref = InterfaceMeta {
        name: "IMemoryBufferReference".into(),
        namespace: "Windows.Foundation".into(),
        iid: "fbc4dd29-245b-11e4-af98-689423260cf8".into(),
        ..Default::default()
    };
    let memory_buffer_class = ClassMeta {
        name: "MemoryBuffer".into(),
        namespace: "Windows.Foundation".into(),
        full_name: "Windows.Foundation.MemoryBuffer".into(),
        default_interface: Some(imemory_buffer.clone()),
        ..Default::default()
    };
    let bitmap_buffer_class = ClassMeta {
        name: "BitmapBuffer".into(),
        namespace: "Windows.Graphics.Imaging".into(),
        full_name: "Windows.Graphics.Imaging.BitmapBuffer".into(),
        default_interface: Some(InterfaceMeta {
            name: "IBitmapBuffer".into(),
            namespace: "Windows.Graphics.Imaging".into(),
            iid: "a53e04c4-399c-438c-b28f-a63a6b83d1a1".into(),
            ..Default::default()
        }),
        required_interfaces: vec![imemory_buffer.clone()],
        ..Default::default()
    };

    let ctx = JavaScriptProjectionContext::default();
    let known = HashSet::from([
        "MemoryBuffer".into(),
        "BitmapBuffer".into(),
        "IMemoryBuffer".into(),
        "IMemoryBufferReference".into(),
    ]);
    let empty_set = HashSet::new();
    let empty_sigs = HashMap::new();
    let empty_refs = HashMap::new();

    for class in [&memory_buffer_class, &bitmap_buffer_class] {
        let projected = project::project_class(
            &ctx,
            class,
            &known,
            &empty_set,
            &empty_set,
            &empty_sigs,
            &empty_refs,
        );
        let js = render_js::render(&projected);
        let dts = render_dts::render(&projected);
        assert!(
            js.contains("withByteView(callback) { return this._obj.withByteView(callback); }"),
            "class {} missing JS withByteView:\n{js}",
            class.name
        );
        assert!(
            dts.contains("Borrow this IMemoryBuffer's bytes"),
            "class {} missing IMemoryBuffer TSDoc:\n{dts}",
            class.name
        );
        assert!(
            dts.contains("withByteView<T>(callback: (view: Uint8Array) => T extends PromiseLike<unknown> ? never : T): T;"),
            "class {} missing strict withByteView declaration:\n{dts}",
            class.name
        );
    }

    for (iface, expected_doc) in [
        (&imemory_buffer, "Borrow this IMemoryBuffer's bytes"),
        (
            &imemory_buffer_ref,
            "Borrow this IMemoryBufferReference's bytes",
        ),
    ] {
        let projected =
            project::project_interface(&ctx, iface, &known, &empty_set, &empty_sigs, &empty_refs);
        let js = render_js::render(&projected);
        let dts = render_dts::render(&projected);
        assert!(
            js.contains("withByteView(callback) { return this._obj.withByteView(callback); }"),
            "interface {} missing JS withByteView:\n{js}",
            iface.name
        );
        assert!(
            dts.contains(expected_doc),
            "interface {} missing expected TSDoc:\n{dts}",
            iface.name
        );
    }

    // Lookalike interfaces/classes with wrong namespace or wrong IID must NOT get withByteView.
    let mut wrong_ns = imemory_buffer.clone();
    wrong_ns.namespace = "Contoso".into();
    let mut wrong_iid = imemory_buffer_ref.clone();
    wrong_iid.iid = "11111111-2222-3333-4444-555555555555".into();
    for lookalike in [&wrong_ns, &wrong_iid] {
        let projected = project::project_interface(
            &ctx,
            lookalike,
            &known,
            &empty_set,
            &empty_sigs,
            &empty_refs,
        );
        assert!(!render_js::render(&projected).contains("withByteView"));
        assert!(!render_dts::render(&projected).contains("withByteView"));
    }
    let lookalike_class = ClassMeta {
        name: "FakeMemoryBuffer".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.FakeMemoryBuffer".into(),
        default_interface: Some(wrong_ns),
        ..Default::default()
    };
    let projected = project::project_class(
        &ctx,
        &lookalike_class,
        &known,
        &empty_set,
        &empty_set,
        &empty_sigs,
        &empty_refs,
    );
    assert!(!render_js::render(&projected).contains("withByteView"));
    assert!(!render_dts::render(&projected).contains("withByteView"));
}

#[test]
fn wave4_c07_and_c06_declarations_pass_strict_tsc() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    };
    let Some(tsc) = support::resolve_tsc() else {
        eprintln!("Skipping: tsc not found");
        return;
    };

    let temp = support::TempDir::new("wave4-c07-c06-dts");
    let dir = temp.path();
    generate_wave4_sdk_slice(&winmd, dir);
    support::write_winrt_runtime_stub(dir);

    let mb_dts = fs::read_to_string(dir.join("windows/foundation/MemoryBuffer.d.ts"))
        .expect("MemoryBuffer.d.ts");
    assert!(mb_dts.contains("withByteView<T>("), "{mb_dts}");
    let imb_dts = fs::read_to_string(dir.join("windows/foundation/IMemoryBuffer.d.ts"))
        .expect("IMemoryBuffer.d.ts");
    assert!(imb_dts.contains("withByteView<T>("), "{imb_dts}");
    assert!(imb_dts.contains("close(): void;"), "{imb_dts}");
    let imb_ref_dts =
        fs::read_to_string(dir.join("windows/foundation/IMemoryBufferReference.d.ts"))
            .expect("IMemoryBufferReference.d.ts");
    assert!(imb_ref_dts.contains("withByteView<T>("), "{imb_ref_dts}");
    assert!(imb_ref_dts.contains("close(): void;"), "{imb_ref_dts}");

    let crypto_dts =
        fs::read_to_string(dir.join("windows/security/cryptography/CryptographicBuffer.d.ts"))
            .expect("CryptographicBuffer.d.ts");
    assert!(
        crypto_dts.contains("encodeToHexString(buffer: IBuffer | Uint8Array): string;"),
        "{crypto_dts}"
    );

    let consumer = r#"
import {
    CryptographicBuffer,
    DataReader,
    DataWriter,
    IBuffer,
    IMemoryBuffer,
    IMemoryBufferReference,
    InMemoryRandomAccessStream,
    MemoryBuffer,
} from './index.js';
import { Buffer as WinRTBuffer } from './windows/storage/streams/Buffer.js';

function checkC07(mb: MemoryBuffer, imb: IMemoryBuffer, ref: IMemoryBufferReference): void {
    const n1: number = mb.withByteView((view: Uint8Array) => view.byteLength);
    const n2: number = imb.withByteView((view: Uint8Array) => view[0] ?? 0);
    const n3: number = ref.withByteView((view: Uint8Array) => view.byteLength);
    mb.close();
    imb.close();
    ref.close();

    // @ts-expect-error C07: async callback rejected on MemoryBuffer.withByteView
    mb.withByteView(async (_v) => 1);
    // @ts-expect-error C07: Promise return rejected on IMemoryBuffer.withByteView
    imb.withByteView((_v) => Promise.resolve(1));
    // @ts-expect-error C07: Promise return rejected on IMemoryBufferReference.withByteView
    ref.withByteView((_v) => Promise.resolve('nope'));
    void [n1, n2, n3];
}

function checkC06(
    ibuf: IBuffer,
    wbuf: WinRTBuffer,
    writer: DataWriter,
    stream: InMemoryRandomAccessStream,
): void {
    const u8 = new Uint8Array([1, 2, 3, 4]);
    const sub = u8.subarray(1, 3);
    const nodeBuf = Buffer.from([5, 6, 7, 8]);

    const h1: string = CryptographicBuffer.encodeToHexString(ibuf);
    const h2: string = CryptographicBuffer.encodeToHexString(wbuf);
    const h3: string = CryptographicBuffer.encodeToHexString(u8);
    const h4: string = CryptographicBuffer.encodeToHexString(sub);
    const h5: string = CryptographicBuffer.encodeToHexString(nodeBuf);

    const eq: boolean = CryptographicBuffer.compare(u8, nodeBuf);
    const reader: DataReader = DataReader.fromBuffer(u8);
    writer.writeBuffer(u8);
    writer.writeBuffer(nodeBuf, 1, 2);
    const mb: MemoryBuffer = WinRTBuffer.createMemoryBufferOverIBuffer(u8);
    const op = stream.writeAsync(u8);

    // @ts-expect-error C06: plain number[] is not an IBuffer | Uint8Array
    CryptographicBuffer.encodeToHexString([1, 2, 3]);
    // @ts-expect-error C06: string is not an IBuffer | Uint8Array
    CryptographicBuffer.encodeToHexString('deadbeef');
    // @ts-expect-error C06: Int32Array is not a Uint8Array
    CryptographicBuffer.encodeToHexString(new Int32Array([1, 2]));
    // @ts-expect-error C06: Uint8ClampedArray is not a Uint8Array
    CryptographicBuffer.encodeToHexString(new Uint8ClampedArray([1, 2]));

    void [h1, h2, h3, h4, h5, eq, reader, mb, op];
}

void [checkC07, checkC06];
"#;
    fs::write(dir.join("consumer.ts"), consumer).expect("write consumer.ts");
    support::run_strict_tsc(&tsc, dir);
}

#[test]
fn wave4_c07_and_c06_execute_live_windows_apis_and_release_temps_deterministically() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    };
    let js_pkg = workspace_root().join("bindings").join("js");
    if !js_pkg.join("dist").join("winrt.js").is_file() {
        assert!(
            !require_js_runtime(),
            "DYNWINRT_REQUIRE_JS_RUNTIME=1 but bindings/js/dist/winrt.js is missing"
        );
        eprintln!("Skipping live Node execution: bindings/js/dist/winrt.js not built");
        return;
    }

    let temp = support::TempDir::new("wave4-c07-c06-live");
    let dir = temp.path();
    generate_wave4_sdk_slice(&winmd, dir);

    let scope_dir = dir.join("node_modules").join("@microsoft");
    fs::create_dir_all(&scope_dir).expect("create node_modules/@microsoft");
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&js_pkg, scope_dir.join("dynwinrt"))
        .expect("symlink @microsoft/dynwinrt");

    let script = r#"
'use strict';
const assert = require('node:assert/strict');
const vm = require('node:vm');
const { DynWinRtValue, roInitialize } = require('@microsoft/dynwinrt');
const {
    CryptographicBuffer,
    DataReader,
    DataWriter,
    IBuffer,
    IMemoryBuffer,
    IMemoryBufferReference,
    InMemoryRandomAccessStream,
    MemoryBuffer,
    createProjectedLifetimeScope,
    releaseProjected,
} = require('./index.js');
const { Buffer: WinRTBuffer } = require('./windows/storage/streams/Buffer.js');

roInitialize(1);

async function main() {
    // --- C07: MemoryBuffer, IMemoryBuffer, IMemoryBufferReference zero-copy + close/[Symbol.dispose] ---
    const mb = new MemoryBuffer(16);
    const ref = mb.createReference();
    const imb = IMemoryBuffer.from(mb);
    const iref = IMemoryBufferReference.from(ref);

    let leakedView;
    const sum = mb.withByteView((view) => {
        leakedView = view;
        assert.equal(view.byteLength, 16);
        view.set([10, 20, 30, 40], 0);
        assert.throws(() => mb.close(), /active|in use|memory buffer/i);
        assert.throws(() => mb[Symbol.dispose](), /active|in use|memory buffer/i);
        assert.throws(() => imb.close(), /active|in use|memory buffer/i);
        return view[0] + view[1] + view[2] + view[3];
    });
    assert.equal(sum, 100);
    assert.equal(leakedView.buffer.detached, true);

    // IMemoryBufferReference.withByteView sees writes and guards BOTH ref and parent mb against close/dispose!
    const seen = ref.withByteView((view) => {
        assert.deepEqual([...view.subarray(0, 4)], [10, 20, 30, 40]);
        view[4] = 99;
        assert.throws(() => ref.close(), /active|in use|memory buffer/i);
        assert.throws(() => ref[Symbol.dispose](), /active|in use|memory buffer/i);
        assert.throws(() => iref.close(), /active|in use|memory buffer/i);
        assert.throws(() => mb.close(), /active|in use|memory buffer/i);
        assert.throws(() => mb[Symbol.dispose](), /active|in use|memory buffer/i);
        return view[4];
    });
    assert.equal(seen, 99);
    assert.equal(imb.withByteView((v) => v[4]), 99);

    // After views exit, Symbol.dispose() / close() succeed cleanly.
    ref[Symbol.dispose]();
    mb[Symbol.dispose]();
    releaseProjected(iref);
    releaseProjected(imb);
    releaseProjected(ref);
    releaseProjected(mb);

    // --- C06: Direct Uint8Array / subarray / Node Buffer / cross-realm Uint8Array ---
    const u8 = new Uint8Array([0xde, 0xad, 0xbe, 0xef]);
    assert.equal(CryptographicBuffer.encodeToHexString(u8), 'deadbeef');

    const backing = new Uint8Array([0x00, 0x11, 0x22, 0x33, 0x44, 0x55]);
    const sub = backing.subarray(1, 5);
    assert.equal(CryptographicBuffer.encodeToHexString(sub), '11223344');

    const nodeBuf = Buffer.from([0xaa, 0xbb, 0xcc, 0xdd]).subarray(1, 3);
    assert.equal(CryptographicBuffer.encodeToHexString(nodeBuf), 'bbcc');

    const crossRealm = vm.runInNewContext('new Uint8Array([0xca, 0xfe])');
    assert.equal(CryptographicBuffer.encodeToHexString(crossRealm), 'cafe');
    const crossRealmSub = vm.runInNewContext(
        'new Uint8Array(new Uint8Array([0x01, 0x02, 0x03, 0x04]).buffer, 1, 2)',
    );
    assert.equal(CryptographicBuffer.encodeToHexString(crossRealmSub), '0203');

    // Empty Uint8Array
    assert.equal(CryptographicBuffer.encodeToHexString(new Uint8Array(0)), '');

    // C06 + C07 combined: Buffer.createMemoryBufferOverIBuffer(Uint8Array) -> MemoryBuffer.withByteView()!
    const mbFromU8 = WinRTBuffer.createMemoryBufferOverIBuffer(new Uint8Array([7, 8, 9, 10]));
    assert.deepEqual(
        mbFromU8.withByteView((v) => [...v]),
        [7, 8, 9, 10],
    );
    mbFromU8[Symbol.dispose]();
    releaseProjected(mbFromU8);

    // Multi-arg IBuffer + factory + overloaded DataWriter + async WithProgress stream
    assert.equal(CryptographicBuffer.compare(new Uint8Array([1, 2, 3]), Buffer.from([1, 2, 3])), true);
    assert.equal(CryptographicBuffer.compare(new Uint8Array([1, 2, 3]), Buffer.from([1, 2, 4])), false);

    const reader = DataReader.fromBuffer(new Uint8Array([0, 0, 0, 42]));
    assert.equal(reader.readInt32(), 42);
    reader[Symbol.dispose]();
    releaseProjected(reader);

    const writer = new DataWriter();
    writer.writeBuffer(new Uint8Array([1, 2, 3]));
    writer.writeBuffer(Buffer.from([10, 20, 30, 40]), 1, 2);
    const written = writer.detachBuffer();
    assert.deepEqual([...written.toBuffer()], [1, 2, 3, 20, 30]);
    releaseProjected(written);
    writer[Symbol.dispose]();
    releaseProjected(writer);

    const stream = new InMemoryRandomAccessStream();
    const bytesWritten = await stream.writeAsync(new Uint8Array([0x41, 0x42, 0x43]));
    assert.equal(bytesWritten, 3);
    stream[Symbol.dispose]();
    releaseProjected(stream);

    // --- Deterministic temporary IBuffer handle cleanup audit (normal, exception rollback, scope) ---
    // Clear generated module cache and intercept @microsoft/dynwinrt's DynWinRtValue with a
    // thin Proxy so every real native fromBuffer() + release() is counted deterministically.
    const origRt = require('@microsoft/dynwinrt');
    let created = 0;
    let released = 0;
    // A bound target has no fixed prototype or static methods to conflict with the proxy.
    const TrackedValue = new Proxy(origRt.DynWinRtValue.bind(null), {
        get(_target, prop) {
            if (prop === Symbol.hasInstance) {
                return (inst) => inst instanceof origRt.DynWinRtValue;
            }
            if (prop === 'fromBuffer') {
                return function spyFromBuffer(data) {
                    const handle = origRt.DynWinRtValue.fromBuffer(data);
                    created += 1;
                    const origRelease = origRt.DynWinRtValue.prototype.release;
                    let didRelease = false;
                    Object.defineProperty(handle, 'release', {
                        value: function spyRelease() {
                            if (!didRelease) {
                                didRelease = true;
                                released += 1;
                            }
                            return origRelease.call(handle);
                        },
                        configurable: true,
                        writable: true,
                    });
                    return handle;
                };
            }
            const val = origRt.DynWinRtValue[prop];
            return typeof val === 'function' ? val.bind(origRt.DynWinRtValue) : val;
        },
    });
    const rtId = require.resolve('@microsoft/dynwinrt');
    const savedRtExports = require.cache[rtId].exports;
    require.cache[rtId].exports = { ...savedRtExports, DynWinRtValue: TrackedValue };
    for (const key of Object.keys(require.cache)) {
        if (key !== rtId && key.startsWith(__dirname)) {
            delete require.cache[key];
        }
    }
    try {
        const {
            CryptographicBuffer: SpyCrypto,
            IBuffer: SpyIBuffer,
            InMemoryRandomAccessStream: SpyStream,
            createProjectedLifetimeScope: spyScope,
            releaseProjected: spyRelease,
        } = require('./index.js');

        // 1. Standalone call: temp created & released immediately
        assert.equal(SpyCrypto.encodeToHexString(new Uint8Array([0x0a, 0x0b])), '0a0b');
        assert.equal(created, 1);
        assert.equal(released, 1);

        // 2. Multi-arg rollback: arg 1 succeeds, arg 2 throws (detached ArrayBuffer) -> arg 1 MUST be released!
        const ab = new ArrayBuffer(4);
        const detached = new Uint8Array(ab);
        ab.transfer();
        assert.throws(() => SpyCrypto.compare(new Uint8Array([1, 2]), detached), /detached/);
        assert.equal(created, 2);
        assert.equal(released, 2);

        // 3. SharedArrayBuffer throws cleanly without leaking arg 1
        const sab = new Uint8Array(new SharedArrayBuffer(4));
        assert.throws(() => SpyCrypto.compare(new Uint8Array([1, 2]), sab), /SharedArrayBuffer/);
        assert.equal(created, 3);
        assert.equal(released, 3);

        // 4. Caller-owned IBuffer passed alongside Uint8Array: caller handle is NOT released!
        const callerOwned = SpyIBuffer.fromBuffer(Buffer.from([1, 2, 3]));
        const before = created;
        assert.equal(SpyCrypto.compare(callerOwned, new Uint8Array([1, 2, 3])), true);
        assert.equal(created, before + 1);
        assert.equal(released, created);
        // callerOwned must still be valid and readable!
        assert.deepEqual([...callerOwned.toBuffer()], [1, 2, 3]);
        spyRelease(callerOwned);

        // 5. Inside ProjectedLifetimeScope: temp IBuffer is released BEFORE scope.dispose() (never leaks to scope)
        const scope = spyScope();
        try {
            assert.equal(SpyCrypto.encodeToHexString(new Uint8Array([0xff])), 'ff');
            assert.equal(released, created);
        } finally {
            scope.dispose();
        }
        assert.equal(released, created);

        // 6. Async method releases temp IBuffer handle synchronously upon startOp return
        const asyncStream = new SpyStream();
        const op = asyncStream.writeAsync(new Uint8Array([1, 2, 3, 4]));
        assert.equal(released, created);
        assert.equal(await op, 4);
        asyncStream[Symbol.dispose]();
        spyRelease(asyncStream);
    } finally {
        require.cache[rtId].exports = savedRtExports;
    }

    console.log('WAVE4_C07_C06_OK');
}

main().catch((err) => {
    console.error(err);
    process.exit(1);
});
"#;
    fs::write(dir.join("run.cjs"), script).expect("write run.cjs");

    let output = Command::new("node")
        .args(["--trace-warnings", "run.cjs"])
        .current_dir(dir)
        .output()
        .expect("run node");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "live Wave 4 C07/C06 script failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("WAVE4_C07_C06_OK"), "stdout:\n{stdout}");
    assert!(
        !stderr.contains("Warning:"),
        "unexpected Node warning:\n{stderr}"
    );
}

#[test]
fn wave4_a13_pure_struct_namespace_and_single_struct_codegen_node_and_strict_tsc() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    };

    // 1. Full pure-struct namespace: --namespace Windows.Foundation.Numerics --lang js
    let temp = support::TempDir::new("wave4-a13-numerics");
    let full_dir = temp.path().join("full");
    let out = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.Foundation.Numerics",
            "--lang",
            "js",
            "--output",
        ])
        .arg(&full_dir)
        .output()
        .expect("run codegen on Windows.Foundation.Numerics");
    assert!(
        out.status.success(),
        "Numerics namespace codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    for name in [
        "Matrix3x2",
        "Matrix4x4",
        "Plane",
        "Quaternion",
        "Rational",
        "Vector2",
        "Vector3",
        "Vector4",
    ] {
        assert!(
            full_dir
                .join(format!("windows/foundation/numerics/{name}.js"))
                .is_file(),
            "missing {name}.js"
        );
        assert!(
            full_dir
                .join(format!("windows/foundation/numerics/{name}.d.ts"))
                .is_file(),
            "missing {name}.d.ts"
        );
    }
    let index_dts = fs::read_to_string(full_dir.join("index.d.ts")).expect("read index.d.ts");
    assert!(
        index_dts.contains(
            "export { packVector3, unpackVector3 } from './windows/foundation/numerics/Vector3.js';"
        ),
        "{index_dts}"
    );
    assert!(
        index_dts
            .contains("export type { Vector3 } from './windows/foundation/numerics/Vector3.js';"),
        "{index_dts}"
    );
    assert!(
        index_dts.contains("export type { Plane } from './windows/foundation/numerics/Plane.js';"),
        "{index_dts}"
    );
    // Vector3 must NOT be duplicated in index.d.ts even though Plane depends on Vector3.
    assert_eq!(
        index_dts.matches("export type { Vector3 }").count(),
        1,
        "duplicate Vector3 type export in index.d.ts:\n{index_dts}"
    );
    assert_eq!(
        index_dts.matches(" packVector3,").count(),
        1,
        "duplicate packVector3 export in index.d.ts:\n{index_dts}"
    );

    // 2. Single struct via --class-name Vector3, then incremental --class-name Plane
    let single_dir = temp.path().join("single");
    let out_v3 = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.Foundation.Numerics",
            "--class-name",
            "Vector3",
            "--lang",
            "js",
            "--output",
        ])
        .arg(&single_dir)
        .output()
        .expect("run codegen on Vector3");
    assert!(
        out_v3.status.success(),
        "Vector3 codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out_v3.stdout),
        String::from_utf8_lossy(&out_v3.stderr)
    );
    assert!(
        single_dir
            .join("windows/foundation/numerics/Vector3.js")
            .is_file()
    );
    assert!(
        single_dir
            .join("windows/foundation/numerics/Vector3.d.ts")
            .is_file()
    );
    assert!(
        !single_dir
            .join("windows/foundation/numerics/Plane.js")
            .is_file()
    );

    // Incremental addition of Plane into the same output directory
    let out_plane = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.Foundation.Numerics",
            "--class-name",
            "Plane",
            "--lang",
            "js",
            "--output",
        ])
        .arg(&single_dir)
        .output()
        .expect("run incremental codegen on Plane");
    assert!(
        out_plane.status.success(),
        "Incremental Plane codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out_plane.stdout),
        String::from_utf8_lossy(&out_plane.stderr)
    );
    assert!(
        single_dir
            .join("windows/foundation/numerics/Vector3.js")
            .is_file()
    );
    assert!(
        single_dir
            .join("windows/foundation/numerics/Plane.js")
            .is_file()
    );
    let single_index_dts =
        fs::read_to_string(single_dir.join("index.d.ts")).expect("read single index.d.ts");
    assert_eq!(
        single_index_dts.matches(" packVector3,").count(),
        1,
        "{single_index_dts}"
    );
    assert_eq!(
        single_index_dts.matches("export type { Vector3 }").count(),
        1,
        "{single_index_dts}"
    );
    assert!(single_index_dts.contains("packPlane"), "{single_index_dts}");
    assert!(
        single_index_dts.contains("export type { Plane }"),
        "{single_index_dts}"
    );

    // 3. Strict TypeScript check (`tsc --noEmit --strict --skipLibCheck false`) on both dirs
    if let Some(tsc) = support::resolve_tsc() {
        support::write_winrt_runtime_stub(&full_dir);
        fs::write(
            full_dir.join("consumer.ts"),
            r#"
import {
    packMatrix4x4,
    packPlane,
    packQuaternion,
    packVector2,
    packVector3,
    packVector4,
    unpackPlane,
    unpackVector3,
    type Matrix4x4,
    type Plane,
    type Quaternion,
    type Vector2,
    type Vector3,
    type Vector4,
} from './index.js';
import { Vector3_Type } from './windows/foundation/numerics/Vector3.js';

const v2: Vector2 = { x: 1, y: 2 };
const v3: Vector3 = { x: 1, y: 2, z: 3 };
const v4: Vector4 = { x: 1, y: 2, z: 3, w: 4 };
const q: Quaternion = { x: 0, y: 0, z: 0, w: 1 };
const p: Plane = { normal: v3, d: 4.5 };

const s3 = packVector3(v3);
const u3: Vector3 = unpackVector3(s3.toValue());
const sp = packPlane(p);
const up: Plane = unpackPlane(sp.toValue());

// @ts-expect-error Missing required z field on Vector3
packVector3({ x: 1, y: 2 });
// @ts-expect-error Wrong field type on Vector3
packVector3({ x: '1', y: 2, z: 3 });
// @ts-expect-error Wrong nested struct field on Plane
packPlane({ normal: { x: 1, y: 2 }, d: 4 });

void [v2, v4, q, u3, up, Vector3_Type, packMatrix4x4, packQuaternion, packVector2, packVector4];
const _m4Check: Matrix4x4 | null = null;
void _m4Check;
"#,
        )
        .expect("write full consumer.ts");
        support::run_strict_tsc(&tsc, &full_dir);

        support::write_winrt_runtime_stub(&single_dir);
        fs::write(
            single_dir.join("consumer.ts"),
            r#"
import { packPlane, packVector3, unpackPlane, unpackVector3, type Plane, type Vector3 } from './index.js';
const v: Vector3 = { x: 1, y: 2, z: 3 };
const p: Plane = { normal: v, d: 2 };
const sv = packVector3(v);
const sp = packPlane(p);
const uv: Vector3 = unpackVector3(sv.toValue());
const up: Plane = unpackPlane(sp.toValue());
// @ts-expect-error Missing d field on Plane
packPlane({ normal: v });
void [uv, up];
"#,
        )
        .expect("write single consumer.ts");
        support::run_strict_tsc(&tsc, &single_dir);
    }

    // 4. Live Node --trace-warnings CJS + ESM + subpath load and pack/unpack round-trips
    let js_pkg = workspace_root().join("bindings").join("js");
    if !js_pkg.join("dist").join("winrt.js").is_file() {
        assert!(
            !require_js_runtime(),
            "DYNWINRT_REQUIRE_JS_RUNTIME=1 but bindings/js/dist/winrt.js is missing"
        );
    } else {
        let scope_dir = full_dir.join("node_modules").join("@microsoft");
        let link_path = scope_dir.join("dynwinrt");
        if link_path.exists() {
            fs::remove_dir_all(&link_path).expect("remove runtime stub dir before symlink");
        }
        fs::create_dir_all(&scope_dir).expect("create node_modules/@microsoft");
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&js_pkg, &link_path)
            .expect("symlink @microsoft/dynwinrt");

        let cjs_test = r#"
'use strict';
const assert = require('node:assert/strict');
const { packVector3, unpackVector3, packPlane, unpackPlane } = require('./index.js');
const { Vector3_Type } = require('./windows/foundation/numerics/Vector3.js');

assert.ok(Vector3_Type);
const s3 = packVector3({ x: 1.5, y: -2.25, z: 3.75 });
const v3Val = s3.toValue();
assert.deepEqual(unpackVector3(v3Val), { x: 1.5, y: -2.25, z: 3.75 });
v3Val.release();
s3.release();

const sp = packPlane({ normal: { x: 0, y: 1, z: 0 }, d: 4.5 });
const pVal = sp.toValue();
assert.deepEqual(unpackPlane(pVal), { normal: { x: 0, y: 1, z: 0 }, d: 4.5 });
pVal.release();
sp.release();
console.log('A13_CJS_OK');
"#;
        fs::write(full_dir.join("test_cjs.cjs"), cjs_test).expect("write test_cjs.cjs");
        let cjs_out = Command::new("node")
            .args(["--trace-warnings", "test_cjs.cjs"])
            .current_dir(&full_dir)
            .output()
            .expect("run CJS test");
        assert!(
            cjs_out.status.success(),
            "A13 CJS failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&cjs_out.stdout),
            String::from_utf8_lossy(&cjs_out.stderr)
        );
        assert!(
            !String::from_utf8_lossy(&cjs_out.stderr).contains("Warning:"),
            "unexpected CJS warning:\n{}",
            String::from_utf8_lossy(&cjs_out.stderr)
        );

        let esm_test = r#"
import assert from 'node:assert/strict';
import { packVector3, unpackVector3, packPlane, unpackPlane } from './index.mjs';

const s3 = packVector3({ x: 2, y: 4, z: 6 });
const v3Val = s3.toValue();
assert.deepEqual(unpackVector3(v3Val), { x: 2, y: 4, z: 6 });
v3Val.release();
s3.release();

const sp = packPlane({ normal: { x: 1, y: 0, z: 0 }, d: -1.5 });
const pVal = sp.toValue();
assert.deepEqual(unpackPlane(pVal), { normal: { x: 1, y: 0, z: 0 }, d: -1.5 });
pVal.release();
sp.release();
console.log('A13_ESM_OK');
"#;
        fs::write(full_dir.join("test_esm.mjs"), esm_test).expect("write test_esm.mjs");
        let esm_out = Command::new("node")
            .args(["--trace-warnings", "test_esm.mjs"])
            .current_dir(&full_dir)
            .output()
            .expect("run ESM test");
        assert!(
            esm_out.status.success(),
            "A13 ESM failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&esm_out.stdout),
            String::from_utf8_lossy(&esm_out.stderr)
        );
        assert!(
            !String::from_utf8_lossy(&esm_out.stderr).contains("Warning:"),
            "unexpected ESM warning:\n{}",
            String::from_utf8_lossy(&esm_out.stderr)
        );
    }
}

fn ibuffer_type() -> TypeMeta {
    TypeMeta::Interface {
        namespace: "Windows.Storage.Streams".into(),
        name: "IBuffer".into(),
        iid: "905a0fe0-bc53-11df-8c49-001e4fc686da".into(),
    }
}

#[test]
fn c06_com_identity_lookup_positions_keep_ibuffer_strict() {
    let ibuf = ibuffer_type();
    let imap_piid = "3c2925fe-8519-45c1-aa79-197b6718c1c1";
    let imap_view_piid = "e480ce40-a338-4ada-adcf-272272e48cb9";
    let ivector_piid = "913337e9-11a1-4345-a3a2-4e7f956e222d";

    let imap_iface = InterfaceMeta {
        name: "IMap_IBuffer_IBuffer".into(),
        namespace: "Windows.Foundation.Collections".into(),
        iid: "11111111-1111-1111-1111-111111111111".into(),
        generic_piid: Some(imap_piid.into()),
        generic_args: vec![ibuf.clone(), ibuf.clone()],
        methods: vec![
            MethodMeta {
                name: "Lookup".into(),
                raw_name: "Lookup".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "key".into(),
                    typ: ibuf.clone(),
                    direction: ParamDirection::In,
                }],
                return_type: Some(ibuf.clone()),
                ..Default::default()
            },
            MethodMeta {
                name: "HasKey".into(),
                raw_name: "HasKey".into(),
                vtable_index: 8,
                params: vec![ParamMeta {
                    name: "key".into(),
                    typ: ibuf.clone(),
                    direction: ParamDirection::In,
                }],
                return_type: Some(TypeMeta::Bool),
                ..Default::default()
            },
            MethodMeta {
                name: "Insert".into(),
                raw_name: "Insert".into(),
                vtable_index: 10,
                params: vec![
                    ParamMeta {
                        name: "key".into(),
                        typ: ibuf.clone(),
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "value".into(),
                        typ: ibuf.clone(),
                        direction: ParamDirection::In,
                    },
                ],
                return_type: Some(TypeMeta::Bool),
                ..Default::default()
            },
            MethodMeta {
                name: "Remove".into(),
                raw_name: "Remove".into(),
                vtable_index: 11,
                params: vec![ParamMeta {
                    name: "key".into(),
                    typ: ibuf.clone(),
                    direction: ParamDirection::In,
                }],
                return_type: None,
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let imap_view_iface = InterfaceMeta {
        name: "IMapView_IBuffer_String".into(),
        namespace: "Windows.Foundation.Collections".into(),
        iid: "22222222-2222-2222-2222-222222222222".into(),
        generic_piid: Some(imap_view_piid.into()),
        generic_args: vec![ibuf.clone(), TypeMeta::String],
        methods: vec![
            MethodMeta {
                name: "Lookup".into(),
                raw_name: "Lookup".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "key".into(),
                    typ: ibuf.clone(),
                    direction: ParamDirection::In,
                }],
                return_type: Some(TypeMeta::String),
                ..Default::default()
            },
            MethodMeta {
                name: "HasKey".into(),
                raw_name: "HasKey".into(),
                vtable_index: 8,
                params: vec![ParamMeta {
                    name: "key".into(),
                    typ: ibuf.clone(),
                    direction: ParamDirection::In,
                }],
                return_type: Some(TypeMeta::Bool),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let ivector_iface = InterfaceMeta {
        name: "IVector_IBuffer".into(),
        namespace: "Windows.Foundation.Collections".into(),
        iid: "333337e9-11a1-4345-a3a2-4e7f956e222d".into(),
        generic_piid: Some(ivector_piid.into()),
        generic_args: vec![ibuf.clone()],
        methods: vec![
            MethodMeta {
                name: "GetAt".into(),
                raw_name: "GetAt".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "index".into(),
                    typ: TypeMeta::U32,
                    direction: ParamDirection::In,
                }],
                return_type: Some(ibuf.clone()),
                ..Default::default()
            },
            MethodMeta {
                name: "IndexOf".into(),
                raw_name: "IndexOf".into(),
                vtable_index: 9,
                params: vec![
                    ParamMeta {
                        name: "value".into(),
                        typ: ibuf.clone(),
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "index".into(),
                        typ: TypeMeta::U32,
                        direction: ParamDirection::Out,
                    },
                ],
                return_type: Some(TypeMeta::Bool),
                ..Default::default()
            },
            MethodMeta {
                name: "SetAt".into(),
                raw_name: "SetAt".into(),
                vtable_index: 10,
                params: vec![
                    ParamMeta {
                        name: "index".into(),
                        typ: TypeMeta::U32,
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "value".into(),
                        typ: ibuf.clone(),
                        direction: ParamDirection::In,
                    },
                ],
                return_type: None,
                ..Default::default()
            },
            MethodMeta {
                name: "Append".into(),
                raw_name: "Append".into(),
                vtable_index: 13,
                params: vec![ParamMeta {
                    name: "value".into(),
                    typ: ibuf.clone(),
                    direction: ParamDirection::In,
                }],
                return_type: None,
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let ctx = JavaScriptProjectionContext::default();
    let known = HashSet::from([
        "IBuffer".into(),
        "IMap_IBuffer_IBuffer".into(),
        "IMapView_IBuffer_String".into(),
        "IVector_IBuffer".into(),
    ]);
    let empty_set = HashSet::new();
    let empty_sigs = HashMap::new();
    let empty_refs = HashMap::new();

    // 1. IMap<IBuffer, IBuffer>: keys are strictly IBuffer, values accept IBuffer | Uint8Array.
    let map_proj = project::project_interface(
        &ctx,
        &imap_iface,
        &known,
        &empty_set,
        &empty_sigs,
        &empty_refs,
    );
    let map_dts = render_dts::render(&map_proj);
    let map_js = render_js::render(&map_proj);
    assert!(
        map_dts.contains("lookup(key: IBuffer): IBuffer;"),
        "{map_dts}"
    );
    assert!(
        map_dts.contains("hasKey(key: IBuffer): boolean;"),
        "{map_dts}"
    );
    assert!(
        map_dts.contains("insert(key: IBuffer, value: IBuffer | Uint8Array): boolean;"),
        "{map_dts}"
    );
    assert!(map_dts.contains("remove(key: IBuffer): void;"), "{map_dts}");
    assert!(
        map_dts.contains("get(key: IBuffer): IBuffer | undefined;"),
        "{map_dts}"
    );
    assert!(map_dts.contains("has(key: IBuffer): boolean;"), "{map_dts}");
    assert!(
        map_dts.contains("delete(key: IBuffer): boolean;"),
        "{map_dts}"
    );
    assert!(
        map_dts.contains("set(key: IBuffer, value: IBuffer | Uint8Array): this;"),
        "{map_dts}"
    );
    assert!(
        map_dts.contains("static create(entries: Map<IBuffer, IBuffer | Uint8Array>):"),
        "{map_dts}"
    );
    assert!(
        map_dts.contains("static create(keys: IBuffer[], values: (IBuffer | Uint8Array)[]):"),
        "{map_dts}"
    );
    // Runtime key conversions must never call fromBuffer(key) or fromBuffer(k).
    assert!(!map_js.contains("fromBuffer(key)"), "{map_js}");
    assert!(!map_js.contains("fromBuffer(k)"), "{map_js}");
    // Value conversions still accept Uint8Array with fromBuffer.
    assert!(map_js.contains("fromBuffer(value)"), "{map_js}");
    assert!(map_js.contains("fromBuffer(v)"), "{map_js}");

    // 2. IMapView<IBuffer, String>: keys are strictly IBuffer.
    let view_proj = project::project_interface(
        &ctx,
        &imap_view_iface,
        &known,
        &empty_set,
        &empty_sigs,
        &empty_refs,
    );
    let view_dts = render_dts::render(&view_proj);
    let view_js = render_js::render(&view_proj);
    assert!(
        view_dts.contains("lookup(key: IBuffer): string;"),
        "{view_dts}"
    );
    assert!(
        view_dts.contains("hasKey(key: IBuffer): boolean;"),
        "{view_dts}"
    );
    assert!(
        view_dts.contains("get(key: IBuffer): string | undefined;"),
        "{view_dts}"
    );
    assert!(
        view_dts.contains("has(key: IBuffer): boolean;"),
        "{view_dts}"
    );
    assert!(!view_js.contains("fromBuffer"), "{view_js}");

    // 3. IVector<IBuffer>: indexOf is strictly IBuffer; mutations/create accept IBuffer | Uint8Array.
    let vec_proj = project::project_interface(
        &ctx,
        &ivector_iface,
        &known,
        &empty_set,
        &empty_sigs,
        &empty_refs,
    );
    let vec_dts = render_dts::render(&vec_proj);
    let vec_js = render_js::render(&vec_proj);
    assert!(
        vec_dts.contains("indexOf(value: IBuffer): number;"),
        "{vec_dts}"
    );
    assert!(
        vec_dts.contains("append(value: IBuffer | Uint8Array): void;"),
        "{vec_dts}"
    );
    assert!(
        vec_dts.contains("setAt(index: number, value: IBuffer | Uint8Array): void;"),
        "{vec_dts}"
    );
    assert!(
        vec_dts.contains("static create(items: (IBuffer | Uint8Array)[]):"),
        "{vec_dts}"
    );
    // Extract indexOf body and assert it does NOT auto-wrap Uint8Array.
    let idx_start = vec_js.find("indexOf(value)").expect("indexOf in JS");
    let idx_end = vec_js[idx_start..].find("\n    }").unwrap() + idx_start;
    assert!(
        !vec_js[idx_start..idx_end].contains("fromBuffer"),
        "indexOf must not auto-wrap Uint8Array:\n{}",
        &vec_js[idx_start..idx_end]
    );

    // 4. Method taking IMap<IBuffer, IBuffer>: Map keys stay strictly IBuffer, values widen.
    let map_param_type = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IMap".into(),
        piid: imap_piid.into(),
        args: vec![ibuf.clone(), ibuf.clone()],
    };
    let consumer_iface = InterfaceMeta {
        name: "IBufferMapConsumer".into(),
        namespace: "Contoso".into(),
        iid: "44444444-4444-4444-4444-444444444444".into(),
        methods: vec![MethodMeta {
            name: "AcceptMap".into(),
            raw_name: "AcceptMap".into(),
            vtable_index: 6,
            params: vec![ParamMeta {
                name: "entries".into(),
                typ: map_param_type,
                direction: ParamDirection::In,
            }],
            return_type: None,
            ..Default::default()
        }],
        ..Default::default()
    };
    let consumer_proj = project::project_interface(
        &ctx,
        &consumer_iface,
        &known,
        &empty_set,
        &empty_sigs,
        &empty_refs,
    );
    let consumer_dts = render_dts::render(&consumer_proj);
    let consumer_js = render_js::render(&consumer_proj);
    assert!(
        consumer_dts.contains("Map<IBuffer, IBuffer | Uint8Array> | null"),
        "{consumer_dts}"
    );
    assert!(!consumer_js.contains("fromBuffer(_k)"), "{consumer_js}");
    assert!(consumer_js.contains("fromBuffer(_v)"), "{consumer_js}");

    // 5. Verify strict tsc rejects Uint8Array for COM-identity keys & indexOf.
    if let Some(tsc) = support::resolve_tsc() {
        let temp = support::TempDir::new("wave4-c06-identity-strict");
        let dir = temp.path();
        support::write_winrt_runtime_stub(dir);
        fs::write(
            dir.join("IBuffer.d.ts"),
            "import { DynWinRtValue } from '@microsoft/dynwinrt';\nexport declare class IBuffer { readonly _obj: DynWinRtValue; private constructor(); }\n",
        )
        .unwrap();
        fs::write(dir.join("IMap_IBuffer_IBuffer.d.ts"), &map_dts).unwrap();
        fs::write(dir.join("IVector_IBuffer.d.ts"), &vec_dts).unwrap();
        fs::write(
            dir.join("consumer.ts"),
            r#"
import { IBuffer } from './IBuffer.js';
import { IMap_IBuffer_IBuffer } from './IMap_IBuffer_IBuffer.js';
import { IVector_IBuffer } from './IVector_IBuffer.js';

function check(m: IMap_IBuffer_IBuffer, v: IVector_IBuffer, key: IBuffer, bytes: Uint8Array): void {
    m.set(key, bytes);
    m.insert(key, bytes);
    m.get(key);
    m.has(key);
    m.delete(key);
    m.lookup(key);
    m.hasKey(key);
    m.remove(key);
    IMap_IBuffer_IBuffer.create(new Map([[key, bytes]]));
    IMap_IBuffer_IBuffer.create([key], [bytes]);

    v.append(bytes);
    v.setAt(0, bytes);
    IVector_IBuffer.create([bytes, key]);
    v.indexOf(key);

    // @ts-expect-error IMap<IBuffer, _> key rejects Uint8Array (COM pointer identity lookup)
    m.set(bytes, key);
    // @ts-expect-error IMap<IBuffer, _> get key rejects Uint8Array
    m.get(bytes);
    // @ts-expect-error IMap<IBuffer, _> has key rejects Uint8Array
    m.has(bytes);
    // @ts-expect-error IMap<IBuffer, _> delete key rejects Uint8Array
    m.delete(bytes);
    // @ts-expect-error IMap<IBuffer, _> lookup key rejects Uint8Array
    m.lookup(bytes);
    // @ts-expect-error IMap<IBuffer, _> create(Map) key rejects Uint8Array
    IMap_IBuffer_IBuffer.create(new Map([[bytes, key]]));
    // @ts-expect-error IMap<IBuffer, _> create(keys, values) key rejects Uint8Array
    IMap_IBuffer_IBuffer.create([bytes], [key]);
    // @ts-expect-error IVector<IBuffer>.indexOf rejects Uint8Array (COM pointer identity)
    v.indexOf(bytes);
}
void check;
"#,
        )
        .unwrap();
        support::run_strict_tsc(&tsc, dir);
    }
}

#[test]
fn c06_overlapping_ibuffer_and_byte_array_overloads_align_dts_and_runtime() {
    let ibuf = ibuffer_type();
    let byte_arr = TypeMeta::Array(Box::new(TypeMeta::U8));

    // Deliberately declare the IBuffer overload FIRST and the byte[] overload SECOND
    // with DISTINCT return types (string vs number) to catch any DTS/runtime mismatch!
    let default_iface = InterfaceMeta {
        name: "IOverloadCodec".into(),
        namespace: "Contoso".into(),
        iid: "55555555-5555-5555-5555-555555555555".into(),
        methods: vec![
            MethodMeta {
                name: "ProcessBuffer".into(),
                raw_name: "Process".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "buffer".into(),
                    typ: ibuf.clone(),
                    direction: ParamDirection::In,
                }],
                return_type: Some(TypeMeta::String),
                ..Default::default()
            },
            MethodMeta {
                name: "ProcessBytes".into(),
                raw_name: "Process".into(),
                vtable_index: 7,
                params: vec![ParamMeta {
                    name: "bytes".into(),
                    typ: byte_arr.clone(),
                    direction: ParamDirection::In,
                }],
                return_type: Some(TypeMeta::I32),
                ..Default::default()
            },
            // Multi-param lossless distinction: slot 1 (string vs number) keeps
            // Uint8Array valid on the IBuffer overload!
            MethodMeta {
                name: "WriteBuffer".into(),
                raw_name: "Write".into(),
                vtable_index: 8,
                params: vec![
                    ParamMeta {
                        name: "data".into(),
                        typ: ibuf.clone(),
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "tag".into(),
                        typ: TypeMeta::String,
                        direction: ParamDirection::In,
                    },
                ],
                return_type: Some(TypeMeta::String),
                ..Default::default()
            },
            MethodMeta {
                name: "WriteBytes".into(),
                raw_name: "Write".into(),
                vtable_index: 9,
                params: vec![
                    ParamMeta {
                        name: "data".into(),
                        typ: byte_arr.clone(),
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "count".into(),
                        typ: TypeMeta::I32,
                        direction: ParamDirection::In,
                    },
                ],
                return_type: Some(TypeMeta::I32),
                ..Default::default()
            },
            // Same other-slot type `(string, IBuffer)` vs `(string, byte[])`:
            // peer completely covers slot 0, so slot 1 of IBuffer is shadowed.
            MethodMeta {
                name: "TaggedBuffer".into(),
                raw_name: "Tagged".into(),
                vtable_index: 10,
                params: vec![
                    ParamMeta {
                        name: "label".into(),
                        typ: TypeMeta::String,
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "buffer".into(),
                        typ: ibuf.clone(),
                        direction: ParamDirection::In,
                    },
                ],
                return_type: Some(TypeMeta::String),
                ..Default::default()
            },
            MethodMeta {
                name: "TaggedBytes".into(),
                raw_name: "Tagged".into(),
                vtable_index: 11,
                params: vec![
                    ParamMeta {
                        name: "label".into(),
                        typ: TypeMeta::String,
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "bytes".into(),
                        typ: byte_arr.clone(),
                        direction: ParamDirection::In,
                    },
                ],
                return_type: Some(TypeMeta::I32),
                ..Default::default()
            },
            // Cross-position `(IBuffer, byte[]) -> string` vs `(byte[], IBuffer) -> number`:
            // NEITHER completely covers the other, so Uint8Array MUST stay valid on both!
            MethodMeta {
                name: "CrossBufferFirst".into(),
                raw_name: "Cross".into(),
                vtable_index: 12,
                params: vec![
                    ParamMeta {
                        name: "first".into(),
                        typ: ibuf.clone(),
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "second".into(),
                        typ: byte_arr.clone(),
                        direction: ParamDirection::In,
                    },
                ],
                return_type: Some(TypeMeta::String),
                ..Default::default()
            },
            MethodMeta {
                name: "CrossBytesFirst".into(),
                raw_name: "Cross".into(),
                vtable_index: 13,
                params: vec![
                    ParamMeta {
                        name: "first".into(),
                        typ: byte_arr.clone(),
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "second".into(),
                        typ: ibuf.clone(),
                        direction: ParamDirection::In,
                    },
                ],
                return_type: Some(TypeMeta::I32),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let class = ClassMeta {
        name: "OverloadCodec".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.OverloadCodec".into(),
        default_interface: Some(default_iface),
        ..Default::default()
    };

    let ctx = JavaScriptProjectionContext::default();
    let known = HashSet::from(["OverloadCodec".into(), "IBuffer".into()]);
    let empty_set = HashSet::new();
    let empty_sigs = HashMap::new();
    let empty_refs = HashMap::new();

    let projected = project::project_class(
        &ctx,
        &class,
        &known,
        &empty_set,
        &empty_set,
        &empty_sigs,
        &empty_refs,
    );
    let dts = render_dts::render(&projected);
    let js = render_js::render(&projected);

    // 1. DTS must emit byte[] BEFORE narrowed IBuffer for `process`, and keep
    //    `IBuffer | Uint8Array` for losslessly distinguished `write`.
    let bytes_pos = dts
        .find("process(bytes: Uint8Array | number[]): number;")
        .expect("byte[] process overload in DTS");
    let buf_pos = dts
        .find("process(buffer: IBuffer): string;")
        .expect("narrowed IBuffer process overload in DTS");
    assert!(
        bytes_pos < buf_pos,
        "byte[] overload must precede IBuffer overload in DTS:\n{dts}"
    );
    assert!(
        !dts.contains("process(buffer: IBuffer | Uint8Array): string;"),
        "shadowed IBuffer overload must not claim Uint8Array in DTS:\n{dts}"
    );
    assert!(
        dts.contains("write(data: IBuffer | Uint8Array, tag: string): string;"),
        "losslessly distinguished IBuffer overload must keep Uint8Array:\n{dts}"
    );
    assert!(
        dts.contains("write(data: Uint8Array | number[], count: number): number;"),
        "byte[] write overload missing:\n{dts}"
    );
    // `(string, IBuffer)` vs `(string, byte[])`: peer completely covers slot 0 -> narrow slot 1.
    assert!(
        dts.contains("tagged(label: string, bytes: Uint8Array | number[]): number;"),
        "byte[] tagged overload missing:\n{dts}"
    );
    assert!(
        dts.contains("tagged(label: string, buffer: IBuffer): string;"),
        "shadowed tagged IBuffer overload must narrow:\n{dts}"
    );
    // Cross-position `(IBuffer, byte[])` vs `(byte[], IBuffer)`: MUST NOT strip Uint8Array!
    assert!(
        dts.contains("cross(first: Uint8Array | number[], second: IBuffer | Uint8Array): number;"),
        "cross byte[]-first overload must keep IBuffer | Uint8Array:\n{dts}"
    );
    assert!(
        dts.contains("cross(first: IBuffer | Uint8Array, second: Uint8Array | number[]): string;"),
        "cross IBuffer-first overload must keep IBuffer | Uint8Array:\n{dts}"
    );

    let temp = support::TempDir::new("wave4-c06-overload-alignment");
    let dir = temp.path();

    // 2. Strict TypeScript check proving inferred return types match runtime dispatch!
    if let Some(tsc) = support::resolve_tsc() {
        support::write_winrt_runtime_stub(dir);
        fs::write(
            dir.join("IBuffer.d.ts"),
            "import { DynWinRtValue } from '@microsoft/dynwinrt';\nexport declare class IBuffer { readonly _obj: DynWinRtValue; private constructor(); }\n",
        )
        .unwrap();
        fs::write(dir.join("OverloadCodec.d.ts"), &dts).unwrap();
        fs::write(
            dir.join("consumer.ts"),
            r#"
import { IBuffer } from './IBuffer.js';
import { OverloadCodec } from './OverloadCodec.js';

function check(codec: OverloadCodec, ibuf: IBuffer, either: IBuffer | Uint8Array): void {
    const rU8: number = codec.process(new Uint8Array([1, 2]));
    const rBuf: number = codec.process(Buffer.from([1, 2]));
    const rArr: number = codec.process([1, 2]);
    const rIbuf: string = codec.process(ibuf);

    // @ts-expect-error Uint8Array routes to byte[] overload (returns number, not string)
    const wrongU8: string = codec.process(new Uint8Array([1, 2]));
    // @ts-expect-error Union of IBuffer | Uint8Array has distinct return types and must be narrowed
    codec.process(either);

    // Multi-param lossless distinction preserves Uint8Array on IBuffer overload
    const wBuf: string = codec.write(new Uint8Array([1, 2]), 'tag');
    const wBytes: number = codec.write(new Uint8Array([1, 2]), 42);
    // @ts-expect-error write(Uint8Array, string) returns string, not number
    const wrongWrite: number = codec.write(new Uint8Array([1, 2]), 'tag');

    // Same other-slot `(string, IBuffer)` vs `(string, byte[])`: Uint8Array routes to byte[] (number)
    const tBytes: number = codec.tagged('k', new Uint8Array([1, 2]));
    const tBuf: string = codec.tagged('k', ibuf);
    // @ts-expect-error tagged(string, Uint8Array) returns number, not string
    const wrongTagged: string = codec.tagged('k', new Uint8Array([1, 2]));

    // Cross-position `(IBuffer, byte[]) -> string` vs `(byte[], IBuffer) -> number`:
    // both accept Uint8Array when the partner slot is number[] or IBuffer, and
    // `(Uint8Array, Uint8Array)` matches runtime tie-break (`number`).
    const cArrU8: number = codec.cross([1, 2], new Uint8Array([3, 4]));
    const cU8Arr: string = codec.cross(new Uint8Array([1, 2]), [3, 4]);
    const cIbufU8: string = codec.cross(ibuf, new Uint8Array([3, 4]));
    const cU8Ibuf: number = codec.cross(new Uint8Array([1, 2]), ibuf);
    const cIbufArr: string = codec.cross(ibuf, [3, 4]);
    const cArrIbuf: number = codec.cross([1, 2], ibuf);
    const cBothU8: number = codec.cross(new Uint8Array([1, 2]), new Uint8Array([3, 4]));
    // @ts-expect-error cross([1, 2], Uint8Array) returns number, not string
    const wrongCross1: string = codec.cross([1, 2], new Uint8Array([3, 4]));
    // @ts-expect-error cross(Uint8Array, [3, 4]) returns string, not number
    const wrongCross2: number = codec.cross(new Uint8Array([1, 2]), [3, 4]);

    void [
        rU8, rBuf, rArr, rIbuf, wrongU8, wBuf, wBytes, wrongWrite,
        tBytes, tBuf, wrongTagged,
        cArrU8, cU8Arr, cIbufU8, cU8Ibuf, cIbufArr, cArrIbuf, cBothU8,
        wrongCross1, wrongCross2,
    ];
}
void check;
"#,
        )
        .unwrap();
        support::run_strict_tsc(&tsc, dir);
    }

    // 3. Live Node verification against a mock runtime proving runtime dispatch
    //    matches the exact TypeScript-inferred return types!
    let mock_dir = temp.path().join("mock_run");
    fs::create_dir_all(mock_dir.join("node_modules/@microsoft/dynwinrt")).unwrap();
    fs::write(
        mock_dir.join("node_modules/@microsoft/dynwinrt/package.json"),
        r#"{"name":"@microsoft/dynwinrt","main":"index.js"}"#,
    )
    .unwrap();
    fs::write(
        mock_dir.join("node_modules/@microsoft/dynwinrt/index.js"),
        r#"
'use strict';
class MockVal {
  constructor(kind, val) { this.kind = kind; this.val = val; this.released = false; }
  cast() { return new MockVal(this.kind, this.val); }
  release() { this.released = true; }
  toString() { return String(this.val); }
  toNumber() { return Number(this.val); }
}
const DynWinRtValue = {
  fromBuffer: (b) => new MockVal('ibuf', b.length),
  hstring: (s) => new MockVal('str', s),
  i32: (n) => new MockVal('i32', n),
  nullValue: () => new MockVal('null', null),
};
class DynWinRtArray {
  constructor(vals) { this.vals = vals; }
  static fromUint8Array(u8) { return new DynWinRtArray([...u8]); }
  static fromU8Values(arr) { return new DynWinRtArray(arr); }
  toValue() { return new MockVal('u8arr', this.vals.length); }
}
class DynWinRtMethodSig {
  addIn() { return this; }
  addOut() { return this; }
}
const DynWinRtType = {
  registerInterface: () => ({
    addMethod() { return this; },
    method(slot) {
      return {
        invoke(_obj, args) {
          if (slot === 6) return new MockVal('str', `ibuf:${args[0].kind}:${args[0].val}`);
          if (slot === 7) return new MockVal('i32', 100 + args[0].val);
          if (slot === 8) return new MockVal('str', `write-ibuf:${args[0].kind}:${args[1].val}`);
          if (slot === 9) return new MockVal('i32', 200 + args[0].val + args[1].val);
          if (slot === 10) return new MockVal('str', `tagged-ibuf:${args[0].val}:${args[1].val}`);
          if (slot === 11) return new MockVal('i32', 300 + args[1].val);
          if (slot === 12) return new MockVal('str', `cross-ibuf-first:${args[0].kind}:${args[0].val}:${args[1].kind}:${args[1].val}`);
          if (slot === 13) return new MockVal('i32', 400 + args[0].val * 10 + args[1].val);
          throw new Error(`unexpected slot ${slot}`);
        },
      };
    },
  }),
  interface: () => ({}),
  arrayType: () => ({}),
  u8: () => ({}),
  i32: () => ({}),
  hstring: () => ({}),
};
module.exports = {
  DynWinRtType,
  DynWinRtMethodSig,
  DynWinRtValue,
  DynWinRtArray,
  DynWinRtDelegate: class {},
  WinGuid: { parse: (s) => s },
};
"#,
    )
    .unwrap();
    fs::write(
        mock_dir.join("lifetime.js"),
        dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_JS,
    )
    .unwrap();
    fs::write(
        mock_dir.join("IBuffer.js"),
        "class IBuffer { constructor(v) { this._obj = v; } } exports.IBuffer = IBuffer; exports.IID_IBuffer = '905a0fe0-bc53-11df-8c49-001e4fc686da';\n",
    )
    .unwrap();
    fs::write(mock_dir.join("OverloadCodec.js"), &js).unwrap();
    fs::write(
        mock_dir.join("run.cjs"),
        r#"
'use strict';
const assert = require('node:assert/strict');
const { OverloadCodec } = require('./OverloadCodec.js');
const { IBuffer } = require('./IBuffer.js');

const codec = OverloadCodec._fromNative({ cast: () => ({ release() {} }), release() {} });
const ibuf = new IBuffer({ kind: 'native-ibuf', val: 9, release() {} });

// process(Uint8Array | Buffer | number[]) -> slot 7 -> number (matches TS!)
assert.equal(codec.process(new Uint8Array([1, 2, 3])), 103);
assert.equal(codec.process(Buffer.from([1, 2])), 102);
assert.equal(codec.process([1, 2, 3, 4]), 104);
// process(IBuffer) -> slot 6 -> string (matches TS!)
assert.equal(codec.process(ibuf), 'ibuf:native-ibuf:9');

// write(Uint8Array, string) -> slot 8 (IBuffer) -> string (matches TS!)
assert.equal(codec.write(new Uint8Array([1, 2]), 'hello'), 'write-ibuf:ibuf:hello');
// write(Uint8Array, number) -> slot 9 (byte[]) -> number (matches TS!)
assert.equal(codec.write(new Uint8Array([1, 2]), 5), 207);

// tagged(string, Uint8Array) -> slot 11 (byte[]) -> number; tagged(string, IBuffer) -> slot 10 -> string
assert.equal(codec.tagged('k', new Uint8Array([1, 2, 3])), 303);
assert.equal(codec.tagged('k', ibuf), 'tagged-ibuf:k:9');

// Cross-position `(IBuffer, byte[]) -> string` vs `(byte[], IBuffer) -> number`:
// every single call shape matches TS's inferred return type!
assert.equal(codec.cross([1, 2], new Uint8Array([3, 4, 5])), 423);
assert.equal(codec.cross(new Uint8Array([1, 2]), [3, 4, 5]), 'cross-ibuf-first:ibuf:2:u8arr:3');
assert.equal(codec.cross(ibuf, new Uint8Array([3, 4])), 'cross-ibuf-first:native-ibuf:9:u8arr:2');
assert.equal(codec.cross(new Uint8Array([1, 2]), ibuf), 429);
assert.equal(codec.cross(ibuf, [3, 4]), 'cross-ibuf-first:native-ibuf:9:u8arr:2');
assert.equal(codec.cross([1, 2], ibuf), 429);
assert.equal(codec.cross(new Uint8Array([1, 2]), new Uint8Array([3, 4, 5])), 423);
// QI-only Buffer wrapper (not instanceof IBuffer) also dispatches cleanly across both slots!
const qiOnlyBuf = { _obj: { kind: 'qi-ibuf', val: 7, cast() { return { release() {} }; }, release() {} } };
assert.equal(codec.cross([1, 2], qiOnlyBuf), 427);
assert.equal(codec.cross(new Uint8Array([1, 2]), qiOnlyBuf), 427);
assert.equal(codec.cross(qiOnlyBuf, [3, 4]), 'cross-ibuf-first:qi-ibuf:7:u8arr:2');
assert.equal(codec.cross(qiOnlyBuf, new Uint8Array([3, 4])), 'cross-ibuf-first:qi-ibuf:7:u8arr:2');
"#,
    )
    .unwrap();
    let node_out = Command::new("node")
        .arg("run.cjs")
        .current_dir(&mock_dir)
        .output()
        .expect("run overload alignment node check");
    assert!(
        node_out.status.success(),
        "overload alignment runtime check failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&node_out.stdout),
        String::from_utf8_lossy(&node_out.stderr)
    );
}
