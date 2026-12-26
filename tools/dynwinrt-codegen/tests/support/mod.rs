// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

pub const DEFAULT_WINDOWS_WINMD: &str =
    r"C:\Program Files (x86)\Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd";
const LEGACY_WIN32_WINMD: &str = r"C:\s\win32metadata\Windows.Win32.winmd";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Run positive and negative consumers together, but never let an error in a
/// generated module or a positive consumer satisfy a negative assertion.
pub fn mypy_negative_errors(command: &mut Command, negative: &Path) -> Vec<String> {
    let output = command
        .arg(negative)
        .arg("--no-pretty")
        .output()
        .expect("run mypy");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(
        stderr.trim().is_empty(),
        "unexpected mypy stderr: {stderr}\n{stdout}"
    );
    let mut errors = Vec::new();
    for line in stdout.lines() {
        if let Some((location, _)) = line.split_once(": error:") {
            let (file, _) = location.rsplit_once(':').expect("mypy file:line");
            assert!(
                Path::new(file) == negative || Path::new(file) == negative.file_name().unwrap(),
                "unexpected mypy error: {line}\n{stdout}\n{stderr}"
            );
            errors.push(line.to_owned());
        }
    }
    assert!(!errors.is_empty(), "{stdout}\n{stderr}");
    errors
}

pub fn pyright_negative_errors(command: &mut Command, negative: &Path) -> Vec<String> {
    let output = command.arg("--outputjson").output().expect("run pyright");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(
        stderr.trim().is_empty(),
        "unexpected pyright stderr: {stderr}\n{stdout}"
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("invalid pyright report: {e}\n{stdout}\n{stderr}"));
    let mut errors = Vec::new();
    for diag in report["generalDiagnostics"].as_array().unwrap() {
        if diag["severity"] == "error" {
            let file = diag["file"].as_str().unwrap();
            assert_eq!(
                Path::new(file),
                negative,
                "unexpected pyright error: {diag}"
            );
            let line = diag["range"]["start"]["line"].as_u64().unwrap() + 1;
            errors.push(format!(
                "{file}:{line}: {} {}",
                diag["message"], diag["rule"]
            ));
        }
    }
    assert!(!errors.is_empty(), "{stdout}\n{stderr}");
    assert_eq!(report["summary"]["errorCount"], errors.len(), "{stdout}");
    errors
}

/// Self-cleaning temporary directory for declaration tests.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(prefix: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "dynwinrt-codegen-{prefix}-{}-{id}-{nonce}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test temp dir");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

pub fn require_tsc() -> bool {
    std::env::var("DYNWINRT_REQUIRE_TSC").as_deref() == Ok("1")
}

pub fn require_any_typechecker() -> bool {
    require_tsc()
        || std::env::var("DYNWINRT_REQUIRE_MYPY").as_deref() == Ok("1")
        || std::env::var("DYNWINRT_REQUIRE_PYRIGHT").as_deref() == Ok("1")
}

pub fn require_win32_metadata() -> bool {
    std::env::var("DYNWINRT_REQUIRE_WIN32_METADATA").as_deref() == Ok("1")
}

pub fn resolve_windows_winmd() -> Option<PathBuf> {
    if let Some(configured) = std::env::var_os("DYNWINRT_WINDOWS_WINMD") {
        let path = PathBuf::from(configured);
        assert!(
            path.is_file(),
            "Configured DYNWINRT_WINDOWS_WINMD does not exist: {}",
            path.display()
        );
        return Some(path);
    }
    let default = PathBuf::from(DEFAULT_WINDOWS_WINMD);
    if default.is_file() {
        return Some(default);
    }
    assert!(
        !require_any_typechecker(),
        "Strict declaration checking (DYNWINRT_REQUIRE_TSC / DYNWINRT_REQUIRE_MYPY / DYNWINRT_REQUIRE_PYRIGHT) requires Windows.winmd, but it is missing at {}",
        default.display()
    );
    eprintln!("Skipping: Windows.winmd not found at {}", default.display());
    None
}

pub fn resolve_win32_winmd() -> Option<PathBuf> {
    if let Some(configured) = std::env::var_os("DYNWINRT_WIN32_WINMD") {
        let path = PathBuf::from(configured);
        assert!(
            path.is_file(),
            "Configured DYNWINRT_WIN32_WINMD does not exist: {}",
            path.display()
        );
        return Some(path);
    }
    let legacy = PathBuf::from(LEGACY_WIN32_WINMD);
    if legacy.is_file() {
        return Some(legacy);
    }
    assert!(
        !require_win32_metadata(),
        "DYNWINRT_REQUIRE_WIN32_METADATA=1 requires DYNWINRT_WIN32_WINMD to point to Windows.Win32.winmd"
    );
    eprintln!("Skipping: Windows.Win32.winmd not found");
    None
}

pub fn tsc_command(tsc: &Path) -> Command {
    match tsc
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("cmd" | "bat") => {
            let mut cmd = Command::new("cmd");
            cmd.arg("/c").arg(tsc);
            cmd
        }
        Some("exe") => Command::new(tsc),
        _ => {
            let mut cmd = Command::new("node");
            cmd.arg(tsc);
            cmd
        }
    }
}

pub fn resolve_tsc() -> Option<PathBuf> {
    resolve_tsc_with_requirement(require_tsc(), "DYNWINRT_REQUIRE_TSC=1")
}

pub fn resolve_tsc_with_requirement(required: bool, reason: &str) -> Option<PathBuf> {
    static TSC_PROBE: OnceLock<Result<PathBuf, (bool, String)>> = OnceLock::new();
    let probe = TSC_PROBE.get_or_init(|| {
        let (tsc, explicitly_configured) = match std::env::var_os("DYNWINRT_TSC") {
            Some(configured) => (PathBuf::from(configured), true),
            None => (
                repo_root()
                    .join("bindings")
                    .join("js")
                    .join("node_modules")
                    .join("typescript")
                    .join("bin")
                    .join("tsc"),
                false,
            ),
        };
        if !tsc.is_file() {
            return Err((
                explicitly_configured,
                format!("TypeScript compiler is missing at {}", tsc.display()),
            ));
        }
        match tsc_command(&tsc).arg("--version").output() {
            Ok(output) if output.status.success() => Ok(tsc),
            result => Err((
                explicitly_configured,
                format!("could not run {}: {result:?}", tsc.display()),
            )),
        }
    });
    match probe {
        Ok(tsc) => Some(tsc.clone()),
        Err((explicitly_configured, detail)) => {
            assert!(!explicitly_configured, "Configured DYNWINRT_TSC: {detail}");
            assert!(
                !required,
                "{reason} requires a TypeScript compiler: {detail}"
            );
            eprintln!("Skipping: {detail}");
            None
        }
    }
}

pub struct StrictTscOptions<'a> {
    pub module: &'a str,
    pub module_resolution: &'a str,
    pub include: Vec<&'a str>,
    pub exclude: Vec<&'a str>,
    pub types: Vec<&'a str>,
    pub type_roots: Option<PathBuf>,
}

impl Default for StrictTscOptions<'_> {
    fn default() -> Self {
        Self {
            module: "Node16",
            module_resolution: "Node16",
            include: vec!["**/*.d.ts", "**/*.ts"],
            exclude: vec!["node_modules"],
            types: vec![],
            type_roots: None,
        }
    }
}

pub fn write_strict_tsconfig(dir: &Path, options: &StrictTscOptions<'_>) -> PathBuf {
    let mut compiler_options = serde_json::Map::new();
    compiler_options.insert("target".into(), serde_json::json!("ES2022"));
    compiler_options.insert("module".into(), serde_json::json!(options.module));
    compiler_options.insert(
        "moduleResolution".into(),
        serde_json::json!(options.module_resolution),
    );
    compiler_options.insert("strict".into(), serde_json::json!(true));
    compiler_options.insert("noEmit".into(), serde_json::json!(true));
    compiler_options.insert("skipLibCheck".into(), serde_json::json!(false));
    compiler_options.insert("types".into(), serde_json::json!(options.types));
    if let Some(type_roots) = &options.type_roots {
        let normalized = type_roots.to_string_lossy().replace('\\', "/");
        compiler_options.insert("typeRoots".into(), serde_json::json!([normalized]));
    }
    let config = serde_json::json!({
        "compilerOptions": compiler_options,
        "include": options.include,
        "exclude": options.exclude,
    });
    let tsconfig = dir.join("tsconfig.json");
    fs::write(&tsconfig, serde_json::to_vec_pretty(&config).unwrap())
        .expect("write strict tsconfig.json");
    tsconfig
}

pub fn run_strict_tsc_output(
    tsc: &Path,
    dir: &Path,
    options: &StrictTscOptions<'_>,
) -> std::process::Output {
    let tsconfig = write_strict_tsconfig(dir, options);
    tsc_command(tsc)
        .args(["--noEmit", "-p"])
        .arg(&tsconfig)
        .current_dir(dir)
        .output()
        .expect("spawn tsc")
}

pub fn run_strict_tsc(tsc: &Path, dir: &Path) {
    run_strict_tsc_with_options(tsc, dir, &StrictTscOptions::default());
}

pub fn run_strict_tsc_with_options(tsc: &Path, dir: &Path, options: &StrictTscOptions<'_>) {
    let output = run_strict_tsc_output(tsc, dir, options);
    assert!(
        output.status.success(),
        "tsc --noEmit --strict failed in {}!\nstdout:\n{}\nstderr:\n{}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Configure Node type declarations for a built JS runtime package, falling
/// back to a local `globals.d.ts` stub when `node_modules/@types` is absent.
pub fn configure_node_types(
    options: &mut StrictTscOptions<'_>,
    dir: &Path,
    runtime_root: &Path,
) -> bool {
    let types_dir = runtime_root.join("node_modules").join("@types");
    if types_dir.is_dir() {
        options.types = vec!["node"];
        options.type_roots = Some(types_dir);
        true
    } else {
        write_node_globals_stub(dir);
        false
    }
}

pub fn write_node_globals_stub(output: &Path) {
    fs::write(
        output.join("globals.d.ts"),
        r#"declare class Buffer extends Uint8Array {
  readUInt8(offset?: number): number;
}
declare module 'node:buffer' {
  type NodeBuffer = globalThis.Buffer;
  export { NodeBuffer as Buffer };
}
"#,
    )
    .expect("write Node globals stub");
}

// Strict, index-signature-free WinRT runtime declarations matching
// bindings/js/dist/{index,winrt}.d.ts for tests that run before the native
// addon is built (e.g. test-rust and coverage CI).
pub fn write_winrt_runtime_stub(output: &Path) {
    write_node_globals_stub(output);
    let package = output
        .join("node_modules")
        .join("@microsoft")
        .join("dynwinrt");
    fs::create_dir_all(&package).expect("create WinRT runtime stub");
    fs::write(
        package.join("package.json"),
        r#"{
  "name": "@microsoft/dynwinrt",
  "version": "0.0.0",
  "types": "./index.d.ts",
  "exports": {
    ".": {
      "types": "./index.d.ts"
    }
  }
}"#,
    )
    .expect("write WinRT runtime package stub");
    fs::write(
        package.join("index.d.ts"),
        r#"export declare class WinGuid {
  private constructor();
  private readonly __winGuidBrand: never;
  static parse(guidStr: string): WinGuid;
  toString(): string;
}
export type WinGUID = WinGuid;

export declare class DynWinRtType {
  private constructor();
  private readonly __dynWinRtTypeBrand: never;
  static i32(): DynWinRtType;
  static i64(): DynWinRtType;
  static hstring(): DynWinRtType;
  static object(): DynWinRtType;
  static f64(): DynWinRtType;
  static f32(): DynWinRtType;
  static u8(): DynWinRtType;
  static u32(): DynWinRtType;
  static u64(): DynWinRtType;
  static i8Type(): DynWinRtType;
  static i16(): DynWinRtType;
  static u16(): DynWinRtType;
  static boolType(): DynWinRtType;
  static runtimeClass(name: string, defaultInterfaceType: DynWinRtType): DynWinRtType;
  static guidType(): DynWinRtType;
  static char16(): DynWinRtType;
  static hresult(): DynWinRtType;
  static interface(iid: WinGuid): DynWinRtType;
  static delegate(iid: WinGuid): DynWinRtType;
  static iAsyncAction(): DynWinRtType;
  static iAsyncActionWithProgress(progressType: DynWinRtType): DynWinRtType;
  static iAsyncOperation(resultType: DynWinRtType): DynWinRtType;
  static iAsyncOperationWithProgress(resultType: DynWinRtType, progressType: DynWinRtType): DynWinRtType;
  static structType(name: string, fields: Array<DynWinRtType>): DynWinRtType;
  static enumType(
    name: string,
    memberNames?: Array<string> | undefined | null,
    memberValues?: Array<number> | undefined | null,
    underlyingType?: DynWinRtType | undefined | null,
  ): DynWinRtType;
  static getEnumValue(enumName: string, memberName: string): number | null;
  static parameterized(genericIid: WinGuid, args: Array<DynWinRtType>): DynWinRtType;
  static arrayType(elementType: DynWinRtType): DynWinRtType;
  static registerInterface(name: string, iid: WinGuid): DynWinRtType;
  addMethod(name: string, sig: DynWinRtMethodSig): DynWinRtType;
  method(vtableIndex: number): DynWinRtMethodHandle;
  methodByName(name: string): DynWinRtMethodHandle;
  iid(): WinGuid;
}
export type DynWinRTType = DynWinRtType;

export declare class DynWinRtMethodSig {
  private readonly __dynWinRtMethodSigBrand: never;
  constructor();
  addIn(typ: DynWinRtType): DynWinRtMethodSig;
  addOut(typ: DynWinRtType): DynWinRtMethodSig;
  addOutFill(typ: DynWinRtType): DynWinRtMethodSig;
  withoutFillCount(): DynWinRtMethodSig;
  bindSlot(vtableIndex: number): DynWinRtMethodHandle;
}
export type DynWinRTMethodSig = DynWinRtMethodSig;

export interface DynWinRtOverrideInterfaceSpec {
  plan: DynWinRtInterfacePlan;
  overriddenSlots: Array<number>;
}

export interface DynWinRtCompositionResult {
  value: DynWinRtValue;
  owner: DynWinRtCompositionOwner | null;
}

export declare class DynWinRtMethodHandle {
  private constructor();
  private readonly __dynWinRtMethodHandleBrand: never;
  invoke(obj: DynWinRtValue, args: Array<DynWinRtValue>): DynWinRtValue;
  invokeScheduled(obj: DynWinRtValue, args: Array<DynWinRtValue>): Promise<undefined>;
  invokeAll(obj: DynWinRtValue, args: Array<DynWinRtValue>): Array<DynWinRtValue>;
  invokeComposed(
    factory: DynWinRtValue,
    args: Array<DynWinRtValue>,
    outerIndex: number,
    innerOutputIndex: number,
    instanceOutputIndex: number,
    agile?: boolean | undefined | null,
    overrides?: Array<DynWinRtOverrideInterfaceSpec> | undefined | null,
    callback?: ((interfaceIndex: number, vtableIndex: number, args: DynWinRtValue[]) => DynWinRtValue[]) | undefined | null,
  ): DynWinRtCompositionResult;
  getString(obj: DynWinRtValue): string;
  getI32(obj: DynWinRtValue): number;
  getBool(obj: DynWinRtValue): boolean;
  getObj(obj: DynWinRtValue): DynWinRtValue;
  setHstring(obj: DynWinRtValue, value: string): void;
  setBool(obj: DynWinRtValue, value: boolean): void;
  setI32(obj: DynWinRtValue, value: number): void;
  setU32(obj: DynWinRtValue, value: number): void;
  setF32(obj: DynWinRtValue, value: number): void;
  setF64(obj: DynWinRtValue, value: number): void;
  invokeHstring(obj: DynWinRtValue, arg: string): DynWinRtValue;
  invokeI32(obj: DynWinRtValue, arg: number): DynWinRtValue;
}
export type DynWinRTMethodHandle = DynWinRtMethodHandle;

export interface DynWinRtImplementationMethod {
  name: string;
  vtableIndex: number;
  signature: DynWinRtMethodSig;
}

export declare class DynWinRtInterfacePlan {
  private constructor();
  private readonly __dynWinRtInterfacePlanBrand: never;
  static create(
    name: string,
    interfaceType: DynWinRtType,
    methods: Array<DynWinRtImplementationMethod>,
    requiredIids?: WinGuid[],
  ): DynWinRtInterfacePlan;
}

export interface DynWinRtImplementationDescriptor {
  readonly plan: DynWinRtInterfacePlan;
  readonly dispatch: (vtableIndex: number, args: DynWinRtValue[]) => DynWinRtValue[];
}

export interface DynWinRtImplementationType {
  implementation(handlers: never): DynWinRtImplementationDescriptor;
}

type ImplementationHandlers<T> = T extends {
  implementation(handlers: infer H): DynWinRtImplementationDescriptor;
}
  ? H
  : never;

export type DynWinRtImplementationOptions<T extends readonly DynWinRtImplementationType[]> = {
  readonly interfaces: {
    readonly [K in keyof T]: readonly [T[K], NoInfer<ImplementationHandlers<T[K]>>];
  };
};

type _DisposableWinRtResource = SymbolConstructor extends {
  readonly dispose: infer DisposeSymbol extends symbol;
}
  ? { [K in DisposeSymbol]: () => void }
  : {};
declare const _DisposableWinRtResourceBase: abstract new () => _DisposableWinRtResource;

export declare class DynWinRtImplementation extends _DisposableWinRtResourceBase {
  private constructor();
  private readonly __dynWinRtImplementationBrand: never;
  static create(
    interfaces: DynWinRtInterfacePlan[],
    callback: (interfaceIndex: number, vtableIndex: number, args: DynWinRtValue[]) => DynWinRtValue[],
    runtimeClassName?: string | undefined | null,
  ): DynWinRtImplementation;
  toValue(): DynWinRtValue;
  release(): void;
  disconnect(): void;
  dispose(): void;
  readonly isClosed: boolean;
  takeError(): string | null;
}

export declare class DynWinRtImplementationHandle<T> extends _DisposableWinRtResourceBase {
  private constructor();
  private readonly __dynWinRtImplementationHandleBrand: never;
  readonly value: T;
  toValue(): DynWinRtValue;
  release(): void;
  disconnect(): void;
  dispose(): void;
  readonly isClosed: boolean;
  takeError(): string | null;
}

export declare class DynWinRtArray {
  private constructor();
  private readonly __dynWinRtArrayBrand: never;
  release(): void;
  len(): number;
  get(index: number): DynWinRtValue;
  toValues(): Array<DynWinRtValue>;
  toI8Vec(): Array<number>;
  toU8Vec(): Array<number>;
  toBuffer(): Buffer;
  toInt8Array(): Int8Array;
  toUint8Array(): Uint8Array;
  toInt16Array(): Int16Array;
  toUint16Array(): Uint16Array;
  toInt32Array(): Int32Array;
  toUint32Array(): Uint32Array;
  toFloat32Array(): Float32Array;
  toFloat64Array(): Float64Array;
  toBigInt64Array(): BigInt64Array;
  toBigUint64Array(): BigUint64Array;
  toI16Vec(): Array<number>;
  toU16Vec(): Array<number>;
  toI32Vec(): Array<number>;
  toU32Vec(): Array<number>;
  toF32Vec(): Array<number>;
  toF64Vec(): Array<number>;
  toI64Vec(): Array<bigint>;
  toU64Vec(): Array<bigint>;
  toStringVec(): Array<string>;
  static fromI8Values(values: Array<number>): DynWinRtArray;
  static fromU8Values(values: Array<number>): DynWinRtArray;
  static fromInt8Array(values: Int8Array): DynWinRtArray;
  static fromUint8Array(values: Uint8Array): DynWinRtArray;
  static fromInt16Array(values: Int16Array): DynWinRtArray;
  static fromUint16Array(values: Uint16Array): DynWinRtArray;
  static fromInt32Array(values: Int32Array): DynWinRtArray;
  static fromUint32Array(values: Uint32Array): DynWinRtArray;
  static fromFloat32Array(values: Float32Array): DynWinRtArray;
  static fromFloat64Array(values: Float64Array): DynWinRtArray;
  static fromBigInt64Array(values: BigInt64Array): DynWinRtArray;
  static fromBigUint64Array(values: BigUint64Array): DynWinRtArray;
  static fromI16Values(values: Array<number>): DynWinRtArray;
  static fromU16Values(values: Array<number>): DynWinRtArray;
  static fromI32Values(values: Array<number>): DynWinRtArray;
  static fromHresultValues(values: Array<number>): DynWinRtArray;
  static fromU32Values(values: Array<number>): DynWinRtArray;
  static fromF32Values(values: Array<number>): DynWinRtArray;
  static fromF64Values(values: Array<number>): DynWinRtArray;
  static fromI64Values(values: Array<bigint | number>): DynWinRtArray;
  static fromU64Values(values: Array<bigint | number>): DynWinRtArray;
  static fromStringValues(values: Array<string>): DynWinRtArray;
  static fromObjectValues(values: Array<DynWinRtValue>, elementType: DynWinRtType): DynWinRtArray;
  toValue(): DynWinRtValue;
}
export type DynWinRTArray = DynWinRtArray;

export declare class DynWinRtStruct {
  private constructor();
  private readonly __dynWinRtStructBrand: never;
  static create(typ: DynWinRtType): DynWinRtStruct;
  isReleased(): boolean;
  release(): void;
  getI8(index: number): number;
  setI8(index: number, value: number): void;
  getU8(index: number): number;
  setU8(index: number, value: number): void;
  getI16(index: number): number;
  setI16(index: number, value: number): void;
  getU16(index: number): number;
  setU16(index: number, value: number): void;
  getI32(index: number): number;
  setI32(index: number, value: number): void;
  getU32(index: number): number;
  setU32(index: number, value: number): void;
  getF32(index: number): number;
  setF32(index: number, value: number): void;
  getF64(index: number): number;
  setF64(index: number, value: number): void;
  getI64(index: number): bigint;
  setI64(index: number, value: bigint): void;
  getU64(index: number): bigint;
  setU64(index: number, value: bigint | number): void;
  getHstring(index: number): string;
  setHstring(index: number, value: string): void;
  getGuid(index: number): WinGuid;
  setGuid(index: number, value: WinGuid): void;
  getStruct(index: number): DynWinRtStruct;
  setStruct(index: number, value: DynWinRtStruct): void;
  getObject(index: number): DynWinRtValue;
  setObject(index: number, value: DynWinRtValue): void;
  toValue(): DynWinRtValue;
}
export type DynWinRTStruct = DynWinRtStruct;

export declare class DynWinRtDelegate {
  private constructor();
  private readonly __dynWinRtDelegateBrand: never;
  static createWithSignature(
    iid: WinGuid,
    signature: DynWinRtMethodSig,
    callback: (...args: DynWinRtValue[]) => (DynWinRtValue | readonly DynWinRtValue[])[],
  ): DynWinRtDelegate;
  static create(
    iid: WinGuid,
    paramTypes: Array<DynWinRtType>,
    callback: (...args: DynWinRtValue[]) => void,
  ): DynWinRtDelegate;
  release(): void;
  toValue(): DynWinRtValue;
}

export declare class DynWinRtDelegateMethod {
  private constructor();
  private readonly __dynWinRtDelegateMethodBrand: never;
  static create(iid: WinGuid, signature: DynWinRtMethodSig): DynWinRtDelegateMethod;
  invoke(
    value: DynWinRtValue,
    args: (DynWinRtValue | readonly DynWinRtValue[])[],
  ): Array<DynWinRtValue>;
}

export declare const AsyncStatus: {
  readonly Started: 0;
  readonly Completed: 1;
  readonly Canceled: 2;
  readonly Error: 3;
};
export type AsyncStatus = (typeof AsyncStatus)[keyof typeof AsyncStatus];

export interface DynWinRtCancelOptions {
  force?: boolean;
}

export interface DynWinRtError extends Error {
  readonly hresult?: number;
  readonly code?: string;
}

export declare const RO_INIT_SINGLETHREADED: number;
export declare const RO_INIT_MULTITHREADED: number;
export declare function roInitialize(apartmentType?: number | undefined | null): void;
export declare function roUninitialize(): void;
export declare class DynWinRtApartment extends _DisposableWinRtResourceBase {
  private constructor();
  private readonly __dynWinRtApartmentBrand: never;
  readonly apartmentType: number;
  readonly disposed: boolean;
  dispose(): void;
}
export declare function enterRoApartment(
  apartmentType?: number | undefined | null,
): DynWinRtApartment;
export declare class DynWinRtCompositionOwner extends _DisposableWinRtResourceBase {
  private constructor();
  private readonly __dynWinRtCompositionOwnerBrand: never;
  disconnect(): void;
  dispose(): void;
  readonly isClosed: boolean;
  readonly isAlive: boolean;
  takeError(): string | null;
}

export declare class DynWinRtValue {
  private constructor();
  private readonly __dynWinRtValueBrand: never;
  release(): void;
  static activationFactory(name: string): DynWinRtValue;
  static _cachedActivationFactory(className: string, targetIid?: WinGuid | null): DynWinRtValue;
  static fromBuffer(data: Buffer | Uint8Array): DynWinRtValue;
  static createXamlApplication(
    metadataProvider: DynWinRtValue,
    launchedCallback?: DynWinRtValue | undefined | null,
  ): DynWinRtValue;
  static boolValue(value: boolean): DynWinRtValue;
  static i8Value(value: number): DynWinRtValue;
  static u8Value(value: number): DynWinRtValue;
  static i16(value: number): DynWinRtValue;
  static u16(value: number): DynWinRtValue;
  static i32(value: number): DynWinRtValue;
  static hresult(value: number): DynWinRtValue;
  static fromHResult(value: number): DynWinRtValue;
  static u32(value: number): DynWinRtValue;
  static i64(value: bigint | number): DynWinRtValue;
  static u64(value: bigint | number): DynWinRtValue;
  static f32(value: number): DynWinRtValue;
  static f64(value: number): DynWinRtValue;
  static enumValue(enumType: DynWinRtType, value: number): DynWinRtValue;
  static boxReference(value: DynWinRtValue, valueType: DynWinRtType): DynWinRtValue;
  getEnumInt(): number | null;
  getEnumName(): string | null;
  static hstring(value: string): DynWinRtValue;
  static guid(value: WinGuid): DynWinRtValue;
  static nullValue(): DynWinRtValue;
  static createVector(items: Array<DynWinRtValue>, elementType: DynWinRtType): DynWinRtValue;
  static createMap(
    keys: Array<DynWinRtValue>,
    values: Array<DynWinRtValue>,
    keyType: DynWinRtType,
    valueType: DynWinRtType,
  ): DynWinRtValue;
  toPromise(): Promise<DynWinRtValue>;
  asyncId(): number;
  asyncStatus(): AsyncStatus;
  asyncErrorCode(): number;
  cancel(options?: DynWinRtCancelOptions | undefined | null): void;
  isTerminal(): boolean;
  waitTerminal(timeoutMs?: number | undefined | null): Promise<boolean>;
  onProgress(callback: (progress: DynWinRtValue) => void): void;
  toString(): string;
  cast(iid: WinGuid): DynWinRtValue;
  castBase(iid: WinGuid): DynWinRtValue;
  invokeDelegate(
    iid: WinGuid,
    signature: DynWinRtMethodSig,
    args: (DynWinRtValue | readonly DynWinRtValue[])[],
  ): Array<DynWinRtValue>;
  toNumber(): number;
  toBool(): boolean;
  toI64(): number;
  toI64Bigint(): bigint;
  toU64Bigint(): bigint;
  toF64(): number;
  toGuid(): WinGuid;
  toBuffer(): Buffer;
  withByteView<T>(callback: (view: Uint8Array) => T extends PromiseLike<unknown> ? never : T): T;
  unbox(options?: UnboxObjectOptions): WinRtUnboxedObject;
  isNull(): boolean;
  getRuntimeClassName(): string | null;
  asRaw(): number;
  identityRaw(): number;
  isArray(): boolean;
  arrayValues(): Array<DynWinRtValue>;
  asArray(): DynWinRtArray;
  isStruct(): boolean;
  asStruct(): DynWinRtStruct;
}
export type DynWinRTValue = DynWinRtValue;

export interface WinRtObject {
  /** @internal */
  readonly _obj: DynWinRtValue;
}
export type WinRtObjectInput = DynWinRtValue | WinRtObject | null;
/** @deprecated Use `WinRtObject` instead. */
export type DynWinRtObject = WinRtObject;
/** @deprecated Use `WinRtObjectInput` or `WinRtAutoBoxable` instead. */
export type DynWinRtObjectInput = WinRtObjectInput;
export declare function sameWinrtObject(
  a: DynWinRtValue | WinRtObject | null | undefined,
  b: DynWinRtValue | WinRtObject | null | undefined,
): boolean;

export interface WinRtDateTime { universalTime: bigint; }
export interface WinRtTimeSpan { duration: bigint; }
export interface WinRtPoint { x: number; y: number; }
export interface WinRtSize { width: number; height: number; }
export interface WinRtRect { x: number; y: number; width: number; height: number; }
export declare const WINRT_TICKS_PER_MILLISECOND: 10000n;
export declare const WINRT_TICKS_PER_SECOND: 10000000n;
export declare const WINRT_EPOCH_OFFSET_TICKS: 116444736000000000n;
export declare function dateToWinrtDateTime(value: Date | number): WinRtDateTime;
export declare function winrtDateTimeToDate(value: WinRtDateTime | bigint): Date;
export declare function winrtDateTimeToEpochMs(value: WinRtDateTime | bigint): number;
export declare function msToWinrtTimeSpan(milliseconds: number): WinRtTimeSpan;
export declare function winrtTimeSpanToMs(value: WinRtTimeSpan | bigint): number;

export declare const PropertyType: {
  readonly Empty: 0;
  readonly UInt8: 1;
  readonly Int16: 2;
  readonly UInt16: 3;
  readonly Int32: 4;
  readonly UInt32: 5;
  readonly Int64: 6;
  readonly UInt64: 7;
  readonly Single: 8;
  readonly Double: 9;
  readonly Char16: 10;
  readonly Boolean: 11;
  readonly String: 12;
  readonly Inspectable: 13;
  readonly DateTime: 14;
  readonly TimeSpan: 15;
  readonly Guid: 16;
  readonly Point: 17;
  readonly Size: 18;
  readonly Rect: 19;
  readonly OtherType: 20;
  readonly UInt8Array: 1025;
  readonly Int16Array: 1026;
  readonly UInt16Array: 1027;
  readonly Int32Array: 1028;
  readonly UInt32Array: 1029;
  readonly Int64Array: 1030;
  readonly UInt64Array: 1031;
  readonly SingleArray: 1032;
  readonly DoubleArray: 1033;
  readonly Char16Array: 1034;
  readonly BooleanArray: 1035;
  readonly StringArray: 1036;
  readonly InspectableArray: 1037;
  readonly DateTimeArray: 1038;
  readonly TimeSpanArray: 1039;
  readonly GuidArray: 1040;
  readonly PointArray: 1041;
  readonly SizeArray: 1042;
  readonly RectArray: 1043;
  readonly OtherTypeArray: 1044;
};
export type PropertyType = (typeof PropertyType)[keyof typeof PropertyType];
export declare class WinRtPropertyValue<T = unknown> {
  readonly propertyType: PropertyType;
  readonly value: T;
  constructor(propertyType: PropertyType, value: T);
}
export declare function typedPropertyValue<T>(propertyType: PropertyType, value: T): WinRtPropertyValue<T>;
export declare function isTypedPropertyValue(value: unknown): value is WinRtPropertyValue;
export type WinRtTypedArray =
  | Uint8Array
  | Int16Array
  | Uint16Array
  | Int32Array
  | Uint32Array
  | BigInt64Array
  | BigUint64Array
  | Float32Array
  | Float64Array;
export type WinRtAutoBoxable =
  | WinRtObjectInput
  | boolean
  | string
  | WinGuid
  | Date
  | WinRtTypedArray
  | WinRtPropertyValue
  | readonly boolean[]
  | readonly string[]
  | readonly WinGuid[]
  | readonly Date[];
export type WinRtUnboxedObject =
  | boolean
  | number
  | bigint
  | string
  | WinRtDateTime
  | WinRtTimeSpan
  | WinRtPoint
  | WinRtSize
  | WinRtRect
  | WinRtTypedArray
  | WinRtPropertyValue
  | number[]
  | bigint[]
  | boolean[]
  | string[]
  | WinRtDateTime[]
  | WinRtTimeSpan[]
  | WinRtPoint[]
  | WinRtSize[]
  | WinRtRect[]
  | WinRtUnboxedObject[]
  | WinRtObject
  | DynWinRtValue
  | null;
export interface UnboxObjectOptions {
  readonly preserveType?: boolean;
}
export declare function unboxObject(value: unknown, options?: UnboxObjectOptions): WinRtUnboxedObject;
export declare function toWinrtObject(value: WinRtAutoBoxable): DynWinRtValue;
export declare function toWinrtObject(value: unknown, propertyType: PropertyType): DynWinRtValue;
export declare function toWinrtObject(value: WinRtAutoBoxable, propertyType?: PropertyType): DynWinRtValue;
export interface WinRtReadOnlyObjectMap<K extends string = string> extends WinRtObject {
  readonly size: number;
  has(key: K): boolean;
  get(key: K): WinRtObject | DynWinRtValue | null | undefined;
  lookup(key: K): WinRtObject | DynWinRtValue | null;
  keys(): IterableIterator<K>;
  values(): IterableIterator<WinRtObject | DynWinRtValue | null>;
  entries(): IterableIterator<[K, WinRtObject | DynWinRtValue | null]>;
  [Symbol.iterator](): IterableIterator<[K, WinRtObject | DynWinRtValue | null]>;
}
export interface WinRtMutableObjectMap<K extends string = string> extends WinRtReadOnlyObjectMap<K> {
  set(key: K, value: WinRtObjectInput): this;
  insert(key: K, value: WinRtObjectInput): boolean;
  delete(key: K): boolean;
  remove(key: K): void;
  clear(): void;
}
export declare class ObjectValueView<K extends string = string, TRaw extends WinRtReadOnlyObjectMap<K> = WinRtReadOnlyObjectMap<K>> {
  constructor(mapping: TRaw, options?: UnboxObjectOptions);
  readonly raw: TRaw;
  readonly preserveType: boolean;
  readonly size: number;
  readonly length: number;
  has(key: K): boolean;
  hasKey(key: K): boolean;
  get(key: K): WinRtUnboxedObject | undefined;
  lookup(key: K): WinRtUnboxedObject;
  keys(): IterableIterator<K>;
  values(): IterableIterator<WinRtUnboxedObject>;
  entries(): IterableIterator<[K, WinRtUnboxedObject]>;
  [Symbol.iterator](): IterableIterator<[K, WinRtUnboxedObject]>;
  forEach(callbackfn: (value: WinRtUnboxedObject, key: K, map: this) => void, thisArg?: unknown): void;
}
export declare class MutableObjectValueView<K extends string = string, TRaw extends WinRtMutableObjectMap<K> = WinRtMutableObjectMap<K>> extends ObjectValueView<K, TRaw> {
  constructor(mapping: TRaw, options?: UnboxObjectOptions);
  readonly raw: TRaw;
  set(key: K, value: WinRtAutoBoxable): this;
  set(key: K, value: unknown, propertyType: PropertyType): this;
  insert(key: K, value: WinRtAutoBoxable): boolean;
  insert(key: K, value: unknown, propertyType: PropertyType): boolean;
  delete(key: K): boolean;
  remove(key: K): void;
  clear(): void;
}
export declare function objectValueView<K extends string, TRaw extends WinRtMutableObjectMap<K>>(mapping: TRaw, options?: UnboxObjectOptions): MutableObjectValueView<K, TRaw>;
export declare function objectValueView<K extends string, TRaw extends WinRtReadOnlyObjectMap<K>>(mapping: TRaw, options?: UnboxObjectOptions): ObjectValueView<K, TRaw>;
"#,
    )
    .expect("write WinRT runtime declarations");
}

// Declaration tests run before the native addon is built in coverage CI.
pub fn write_com_runtime_stub(output: &Path) {
    write_node_globals_stub(output);
    let package = output
        .join("node_modules")
        .join("@microsoft")
        .join("dynwinrt");
    fs::create_dir_all(&package).expect("create COM runtime stub");
    fs::write(
        package.join("package.json"),
        r#"{
  "name": "@microsoft/dynwinrt",
  "version": "0.0.0",
  "exports": {
    "./com": {
      "types": "./com.d.ts"
    }
  }
}"#,
    )
    .expect("write COM runtime package stub");
    fs::write(
        package.join("com.d.ts"),
        r#"declare const dynComImplementationBrand: unique symbol;
declare const dynComHandleBrand: unique symbol;

export type DynComHandle<Tag extends string> = bigint & {
  readonly [dynComHandleBrand]: Tag;
};
export type DynComHandleInput<Tag extends string> =
  | DynComHandle<Tag>
  | (bigint & { readonly [dynComHandleBrand]?: never })
  | (number & { readonly [dynComHandleBrand]?: never });
export type HANDLE = DynComHandle<'HANDLE'>;
export type HWND = DynComHandle<'HWND'>;
export type HACCEL = DynComHandle<'HACCEL'>;
export type HBITMAP = DynComHandle<'HBITMAP'>;
export type HBRUSH = DynComHandle<'HBRUSH'>;
export type HCURSOR = DynComHandle<'HCURSOR'>;
export type HDC = DynComHandle<'HDC'>;
export type HDESK = DynComHandle<'HDESK'>;
export type HDWP = DynComHandle<'HDWP'>;
export type HENHMETAFILE = DynComHandle<'HENHMETAFILE'>;
export type HFILE = DynComHandle<'HFILE'>;
export type HFONT = DynComHandle<'HFONT'>;
export type HGDIOBJ = DynComHandle<'HGDIOBJ'>;
export type HGLOBAL = DynComHandle<'HGLOBAL'>;
export type HHOOK = DynComHandle<'HHOOK'>;
export type HICON = DynComHandle<'HICON'>;
export type HIMAGELIST = DynComHandle<'HIMAGELIST'>;
export type HINSTANCE = DynComHandle<'HINSTANCE'>;
export type HKEY = DynComHandle<'HKEY'>;
export type HKL = DynComHandle<'HKL'>;
export type HLOCAL = DynComHandle<'HLOCAL'>;
export type HMENU = DynComHandle<'HMENU'>;
export type HMETAFILE = DynComHandle<'HMETAFILE'>;
export type HMODULE = DynComHandle<'HMODULE'>;
export type HMONITOR = DynComHandle<'HMONITOR'>;
export type HPALETTE = DynComHandle<'HPALETTE'>;
export type HPEN = DynComHandle<'HPEN'>;
export type HRAWINPUT = DynComHandle<'HRAWINPUT'>;
export type HRGN = DynComHandle<'HRGN'>;
export type HRSRC = DynComHandle<'HRSRC'>;
export type HTHEME = DynComHandle<'HTHEME'>;
export type HWINSTA = DynComHandle<'HWINSTA'>;
export type SC_HANDLE = DynComHandle<'SC_HANDLE'>;
export type SERVICE_STATUS_HANDLE = DynComHandle<'SERVICE_STATUS_HANDLE'>;
export type DPI_AWARENESS_CONTEXT = DynComHandle<'DPI_AWARENESS_CONTEXT'>;
export type HwndInput = DynComHandleInput<'HWND'> | Buffer | Uint8Array;
export type HgdiobjInput = DynComHandleInput<'HGDIOBJ' | 'HBITMAP' | 'HBRUSH' | 'HFONT' | 'HPEN' | 'HRGN' | 'HPALETTE'>;
export type HmoduleInput = DynComHandleInput<'HMODULE' | 'HINSTANCE'>;
export declare function asHwnd(value: HwndInput): HWND;
export declare function asHandle<Tag extends string>(value: bigint | number): DynComHandle<Tag>;

export declare class WinGuid {
  private constructor();
  private readonly __winGuidBrand: never;
}
export interface DynComImplementation {
  readonly [dynComImplementationBrand]: never;
}
export declare class DynComDispatchParams {
  private constructor();
  private readonly __dynComDispatchParamsBrand: never;
}
export declare class DynComExcepInfo {
  private constructor();
  private readonly __dynComExcepInfoBrand: never;
}
export declare class DynComVariant {
  private constructor();
  private readonly __dynComVariantBrand: never;
  release(): void;
}
export declare class DynComPropVariant {
  private constructor();
  private readonly __dynComPropVariantBrand: never;
  release(): void;
}
export declare class DynComSafeArray {
  private constructor();
  private readonly __dynComSafeArrayBrand: never;
  release(): void;
}
export declare class DynWinRtValue {
  private constructor();
  private readonly __dynWinRtValueBrand: never;
  isNull(): boolean;
}
export declare class DynComOwnedHandle<Tag extends string = string> {
  private constructor();
  private readonly __dynComOwnedHandleBrand: never;
  readonly value: DynComHandle<Tag>;
  release(): void;
}
export declare class DynComNativeStruct {
  private constructor();
  private readonly __dynComNativeStructBrand: never;
  readonly byteSize: number;
  readonly isReleased: boolean;
  toBytes(): Buffer;
  clone(): DynComNativeStruct;
  release(): void;
}
export declare class DynComNativeStructArray {
  private constructor();
  private readonly __dynComNativeStructArrayBrand: never;
  readonly length: number;
  readonly byteSize: number;
  readonly isReleased: boolean;
  at(index: number): DynComNativeStruct;
  toBytes(): Buffer;
  release(): void;
}
export declare class DynComNativeUnion {
  private constructor();
  private readonly __dynComNativeUnionBrand: never;
  readonly byteSize: number;
  readonly isReleased: boolean;
  readonly activeField: string | null;
  toBytes(): Buffer;
  clone(): DynComNativeUnion;
  release(): void;
}
"#,
    )
    .expect("write COM runtime declarations");
}

pub fn write_com_unsafe_raw_runtime_stub(output: &Path) {
    write_node_globals_stub(output);
    let package = output
        .join("node_modules")
        .join("@microsoft")
        .join("dynwinrt");
    fs::create_dir_all(&package).expect("create COM unsafe runtime stub");
    fs::write(
        package.join("package.json"),
        r#"{
  "name": "@microsoft/dynwinrt",
  "version": "0.0.0",
  "exports": {
    "./com/unsafe": {
      "types": "./com-unsafe.d.ts"
    },
    "./com/unsafe/raw": {
      "types": "./com-unsafe.d.ts"
    }
  }
}"#,
    )
    .expect("write COM unsafe package stub");
    fs::write(
        package.join("com-unsafe.d.ts"),
        r#"export declare class WinGuid {
  private constructor();
  private readonly __winGuidBrand: never;
  static parse(guid: string): WinGuid;
}
export interface DynComError extends Error {
  readonly hresult?: number;
  readonly code?: string;
  readonly stage?: string;
}
export interface ComInterfaceType<T> {
  readonly IID: WinGuid;
  _fromNative(value: unknown): T;
}
export declare class DynWinRtValue {
  private constructor();
  private readonly __dynWinRtValueBrand: never;
  release(): void;
}
export declare class DynComRawPointer {
  private constructor();
  private readonly __dynComRawPointerBrand: never;
  readonly address: bigint;
  readonly isNull: boolean;
}
export declare class DynComRawMemory {
  private constructor();
  private readonly __dynComRawMemoryBrand: never;
  readonly size: bigint;
  readonly alignment: bigint;
  readonly released: boolean;
  release(): void;
}
export declare class DynComRawOwnedComPointer {
  private constructor();
  private readonly __dynComRawOwnedComPointerBrand: never;
  readonly address: bigint;
  readonly released: boolean;
  release(): void;
}
"#,
    )
    .expect("write COM unsafe runtime declarations");
}
