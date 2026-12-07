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

mod support;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use dynwinrt_codegen::codegen::javascript::JavaScriptProjectionContext;
use dynwinrt_codegen::codegen::{project, render_dts, render_js};
use dynwinrt_codegen::meta::{ClassMeta, InterfaceMeta};

fn workspace_root() -> PathBuf {
    support::repo_root()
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
    const TrackedValue = new Proxy(class {}, {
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
    if js_pkg.join("dist").join("winrt.js").is_file() {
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
