// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

pub const DEFAULT_WINDOWS_WINMD: &str =
    r"C:\Program Files (x86)\Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd";
const LEGACY_WIN32_WINMD: &str = r"C:\s\win32metadata\Windows.Win32.winmd";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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
        assert!(
            !explicitly_configured,
            "Configured DYNWINRT_TSC does not exist: {}",
            tsc.display()
        );
        assert!(
            !required,
            "{reason} requires a TypeScript compiler, but it is missing at {}",
            tsc.display()
        );
        eprintln!(
            "Skipping: TypeScript compiler is missing at {}",
            tsc.display()
        );
        return None;
    }
    match tsc_command(&tsc).arg("--version").output() {
        Ok(output) if output.status.success() => Some(tsc),
        result => {
            assert!(
                !explicitly_configured,
                "Configured DYNWINRT_TSC could not run {}: {result:?}",
                tsc.display()
            );
            assert!(
                !required,
                "{reason} requires a runnable TypeScript compiler at {}, but execution failed: {result:?}",
                tsc.display()
            );
            eprintln!("Skipping: could not run {}", tsc.display());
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
}
export type DynWinRTMethodSig = DynWinRtMethodSig;

export declare class DynWinRtMethodHandle {
  private constructor();
  private readonly __dynWinRtMethodHandleBrand: never;
  invoke(obj: DynWinRtValue, args: Array<DynWinRtValue>): DynWinRtValue;
  invokeScheduled(obj: DynWinRtValue, args: Array<DynWinRtValue>): Promise<undefined>;
  invokeAll(obj: DynWinRtValue, args: Array<DynWinRtValue>): Array<DynWinRtValue>;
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

export declare class DynWinRtImplementation {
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

export declare class DynWinRtImplementationHandle<T> {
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
  len(): number;
  get(index: number): DynWinRtValue;
  toValues(): Array<DynWinRtValue>;
  toI8Vec(): Array<number>;
  toU8Vec(): Array<number>;
  toBuffer(): Buffer;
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
  static fromUint8Array(values: Uint8Array): DynWinRtArray;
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
type _DisposableWinRtResource = SymbolConstructor extends {
  readonly dispose: infer DisposeSymbol extends symbol;
}
  ? { [K in DisposeSymbol]: () => void }
  : {};
declare const _DisposableWinRtResourceBase: abstract new () => _DisposableWinRtResource;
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

export declare class DynWinRtValue {
  private constructor();
  private readonly __dynWinRtValueBrand: never;
  release(): void;
  static activationFactory(name: string): DynWinRtValue;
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
  cancel(options?: DynWinRtCancelOptions | undefined | null): void;
  isTerminal(): boolean;
  waitTerminal(timeoutMs?: number | undefined | null): Promise<boolean>;
  onProgress(callback: (progress: DynWinRtValue) => void): void;
  toString(): string;
  cast(iid: WinGuid): DynWinRtValue;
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
  isNull(): boolean;
  asRaw(): number;
  identityRaw(): number;
  isArray(): boolean;
  arrayValues(): Array<DynWinRtValue>;
  asArray(): DynWinRtArray;
  isStruct(): boolean;
  asStruct(): DynWinRtStruct;
}
export type DynWinRTValue = DynWinRtValue;

export declare function unboxObject(
  value: unknown,
):
  | boolean
  | number
  | bigint
  | string
  | Uint8Array
  | number[]
  | bigint[]
  | boolean[]
  | string[]
  | DynWinRtValue
  | null;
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

export declare class WinGuid {
  private constructor();
  private readonly __winGuidBrand: never;
}
export interface DynComImplementation {
  readonly [dynComImplementationBrand]: never;
}
export declare class DynWinRtValue {
  private constructor();
  private readonly __dynWinRtValueBrand: never;
  isNull(): boolean;
}
export declare class DynComNativeStruct {
  private constructor();
  private readonly __dynComNativeStructBrand: never;
}
export declare class DynComNativeStructArray {
  private constructor();
  private readonly __dynComNativeStructArrayBrand: never;
}
"#,
    )
    .expect("write COM runtime declarations");
}
