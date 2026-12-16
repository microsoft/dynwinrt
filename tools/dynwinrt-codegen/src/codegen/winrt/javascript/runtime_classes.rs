// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Emit `_runtime_classes.js` (and `_runtime_classes.d.ts` in on-demand mode):
//! WinRT runtime-class projection registry.
//!
//! Kept separate from `lifetime.js` so sealed/primitive modules without `Object`
//! or unsealed base-class returns never pull in runtime-class thunks in eager mode.
//!
//! - In `eager` mode (default for `--module-format cjs`), `_runtime_classes.js`
//!   contains one static `require('./...')` thunk (or static `import` in ESM) per
//!   generated projectable class so every class in the package auto-projects
//!   without manual registration.
//! - In `on-demand` mode (default for `--module-format esm`), `_runtime_classes.js`
//!   has zero static edges to generated class modules. Instead, each imported
//!   projectable class self-registers via `registerRuntimeClass(...)`, and
//!   consumers can also call `registerRuntimeClasses([Button, Grid, ...])` to
//!   pre-register dynamic concrete subclasses while keeping unused classes
//!   tree-shakable by `esbuild` / Rollup / Vite.

use super::{
    JavaScriptModuleFormat, JavaScriptProjectionContext, JavaScriptRuntimeClassesMode,
    JavaScriptTypeKind, JavaScriptTypeLayoutRecord,
};

const RUNTIME_CLASSES_CORE_JS: &str = "\
function __tryProjectEntry(value, entry, releaseSource) {\n\
    let Ctor;\n\
    try { Ctor = entry.load(); }\n\
    catch { return null; }\n\
    if (!Ctor || typeof Ctor._fromNativeBorrowed !== 'function') return null;\n\
    let projected;\n\
    try { projected = Ctor._fromNativeBorrowed(value); }\n\
    catch { return null; }\n\
    if (releaseSource && projected && projected._obj !== value) {\n\
        try { value.release(); }\n\
        catch (error) {\n\
            try { releaseProjected(projected); } catch {}\n\
            throw error;\n\
        }\n\
    }\n\
    return projected;\n\
}\n\
function __projectObject(value, releaseSource) {\n\
    if (value == null || value.isNull()) return null;\n\
    if (typeof value.getRuntimeClassName === 'function') {\n\
        let name;\n\
        try { name = value.getRuntimeClassName(); } catch { name = null; }\n\
        if (name) {\n\
            const entry = __classes[name];\n\
            if (entry) {\n\
                const projected = __tryProjectEntry(value, entry, releaseSource);\n\
                if (projected !== null) return projected;\n\
            }\n\
        }\n\
    }\n\
    return releaseSource ? trackProjectedValue(value, 'Object') : value;\n\
}\n\
function __projectClass(value, declaredFullName, DeclaredCtor, releaseSource) {\n\
    if (value == null || value.isNull()) return null;\n\
    if (typeof value.getRuntimeClassName === 'function') {\n\
        let name;\n\
        try { name = value.getRuntimeClassName(); } catch { name = null; }\n\
        if (name && name !== declaredFullName) {\n\
            const entry = __classes[name];\n\
            if (entry && entry.ancestors !== null && entry.ancestors.includes(declaredFullName)) {\n\
                const projected = __tryProjectEntry(value, entry, releaseSource);\n\
                if (projected !== null) return projected;\n\
            }\n\
        }\n\
    }\n\
    return releaseSource ? DeclaredCtor._fromNative(value) : DeclaredCtor._fromNativeBorrowed(value);\n\
}\n\
function projectOwnedObject(value) {\n\
    return __projectObject(value, true);\n\
}\n\
function projectBorrowedObject(value) {\n\
    return __projectObject(value, false);\n\
}\n\
function projectOwnedClass(value, declaredFullName, DeclaredCtor) {\n\
    return __projectClass(value, declaredFullName, DeclaredCtor, true);\n\
}\n\
function projectBorrowedClass(value, declaredFullName, DeclaredCtor) {\n\
    return __projectClass(value, declaredFullName, DeclaredCtor, false);\n\
}\n";

const REGISTER_HELPERS_JS: &str = "\
const __ctorMeta = new WeakMap();\n\
function registerRuntimeClass(fullName, ctorOrLoader, ancestors) {\n\
    if (typeof fullName !== 'string' || fullName.length === 0) {\n\
        throw new TypeError('registerRuntimeClass: fullName must be a non-empty string');\n\
    }\n\
    if (typeof ctorOrLoader !== 'function') {\n\
        throw new TypeError('registerRuntimeClass: ctorOrLoader must be a generated class constructor or loader function');\n\
    }\n\
    const isCtor = typeof ctorOrLoader._fromNativeBorrowed === 'function';\n\
    const load = isCtor ? () => ctorOrLoader : ctorOrLoader;\n\
    const existingMeta = isCtor ? __ctorMeta.get(ctorOrLoader) : undefined;\n\
    let resolvedAncestors = null;\n\
    if (ancestors !== undefined && ancestors !== null) {\n\
        if (!Array.isArray(ancestors)) {\n\
            throw new TypeError('registerRuntimeClass: ancestors must be an array of runtime class names');\n\
        }\n\
        if (ancestors.length > 0) {\n\
            resolvedAncestors = [];\n\
            for (const ancestor of ancestors) {\n\
                if (typeof ancestor !== 'string' || ancestor.length === 0) {\n\
                    throw new TypeError('registerRuntimeClass: each ancestor must be a non-empty string');\n\
                }\n\
                resolvedAncestors.push(ancestor);\n\
            }\n\
        }\n\
    } else if (existingMeta && existingMeta.ancestors !== null) {\n\
        resolvedAncestors = [...existingMeta.ancestors];\n\
    }\n\
    if (isCtor && !existingMeta) {\n\
        __ctorMeta.set(ctorOrLoader, { fullName, ancestors: resolvedAncestors });\n\
    }\n\
    __classes[fullName] = { load, ancestors: resolvedAncestors };\n\
}\n\
function registerRuntimeClasses(ctorsOrEntries) {\n\
    if (ctorsOrEntries == null || typeof ctorsOrEntries[Symbol.iterator] !== 'function') {\n\
        throw new TypeError('registerRuntimeClasses: expected an iterable of generated runtime classes or entries');\n\
    }\n\
    for (const entry of ctorsOrEntries) {\n\
        if (typeof entry === 'function') {\n\
            const meta = __ctorMeta.get(entry);\n\
            if (!meta) {\n\
                throw new TypeError('registerRuntimeClasses: constructor must be a generated projectable runtime class');\n\
            }\n\
            registerRuntimeClass(meta.fullName, entry, meta.ancestors);\n\
        } else if (Array.isArray(entry)) {\n\
            if (entry.length < 2 || entry.length > 3) {\n\
                throw new TypeError('registerRuntimeClasses: tuple entry must be [fullName, ctorOrLoader, ancestors?]');\n\
            }\n\
            registerRuntimeClass(entry[0], entry[1], entry[2]);\n\
        } else if (entry !== null && typeof entry === 'object') {\n\
            const target = entry.ctor !== undefined ? entry.ctor : entry.load;\n\
            registerRuntimeClass(entry.fullName, target, entry.ancestors);\n\
        } else {\n\
            throw new TypeError('registerRuntimeClasses: expected a generated runtime class constructor, [fullName, ctorOrLoader, ancestors?] tuple, or { fullName, ctor | load, ancestors? } object');\n\
        }\n\
    }\n\
}\n";

fn collect_projectable_entries(
    context: &JavaScriptProjectionContext,
    records: &[JavaScriptTypeLayoutRecord],
) -> Vec<(String, String, String, Vec<String>)> {
    let mut entries: Vec<(String, String, String, Vec<String>)> = records
        .iter()
        .filter_map(|record| {
            if record.identity.kind != JavaScriptTypeKind::Class {
                return None;
            }
            let rc = record.runtime_class.as_ref()?;
            if !rc.projectable {
                return None;
            }
            let target = context.target_for_identity(&record.identity)?;
            let full_name = format!("{}.{}", record.identity.namespace, record.identity.name);
            Some((
                full_name,
                target.canonical_module.clone(),
                record.projected_name.clone(),
                rc.ancestor_classes.clone(),
            ))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.dedup_by(|a, b| a.0 == b.0);
    entries
}

/// Preserve the default CJS + eager `_runtime_classes.js` emitter byte-for-byte.
pub fn render_runtime_classes_module(
    context: &JavaScriptProjectionContext,
    records: &[JavaScriptTypeLayoutRecord],
) -> String {
    render_runtime_classes_module_with_options(
        context,
        records,
        JavaScriptModuleFormat::Cjs,
        JavaScriptRuntimeClassesMode::Eager,
    )
}

pub fn render_runtime_classes_module_with_options(
    context: &JavaScriptProjectionContext,
    records: &[JavaScriptTypeLayoutRecord],
    module_format: JavaScriptModuleFormat,
    mode: JavaScriptRuntimeClassesMode,
) -> String {
    let mut out = String::new();
    out.push_str("// Generated by dynwinrt-codegen \u{2014} do not edit\n");

    match (module_format, mode) {
        (JavaScriptModuleFormat::Cjs, JavaScriptRuntimeClassesMode::Eager) => {
            let entries = collect_projectable_entries(context, records);
            out.push_str("'use strict';\n");
            out.push_str(
                "const { releaseProjected, trackProjectedValue } = require('./lifetime.js');\n",
            );
            out.push_str("const __classes = Object.create(null);\n");
            out.push_str("const __register = (fullName, load, ancestors) => {\n");
            out.push_str("    __classes[fullName] = { load, ancestors: ancestors || null };\n");
            out.push_str("};\n");
            for (full_name, canonical_module, export_name, ancestors) in &entries {
                let full_lit = serde_json::to_string(full_name).expect("fullName string");
                let path_lit = serde_json::to_string(&format!("./{canonical_module}.js"))
                    .expect("module path string");
                if ancestors.is_empty() {
                    out.push_str(&format!(
                        "__register({full_lit}, () => require({path_lit}).{export_name});\n"
                    ));
                } else {
                    let ancestors_lit = serde_json::to_string(ancestors).expect("ancestors array");
                    out.push_str(&format!(
                        "__register({full_lit}, () => require({path_lit}).{export_name}, {ancestors_lit});\n"
                    ));
                }
            }
            out.push_str(RUNTIME_CLASSES_CORE_JS);
            out.push_str(
                "exports.projectOwnedObject = projectOwnedObject;\n\
exports.projectBorrowedObject = projectBorrowedObject;\n\
exports.projectOwnedClass = projectOwnedClass;\n\
exports.projectBorrowedClass = projectBorrowedClass;\n",
            );
        }
        (JavaScriptModuleFormat::Cjs, JavaScriptRuntimeClassesMode::OnDemand) => {
            out.push_str("'use strict';\n");
            out.push_str(
                "const { releaseProjected, trackProjectedValue } = require('./lifetime.js');\n",
            );
            out.push_str("const __classes = Object.create(null);\n");
            out.push_str(REGISTER_HELPERS_JS);
            out.push_str(RUNTIME_CLASSES_CORE_JS);
            out.push_str(
                "exports.registerRuntimeClass = registerRuntimeClass;\n\
exports.registerRuntimeClasses = registerRuntimeClasses;\n\
exports.projectOwnedObject = projectOwnedObject;\n\
exports.projectBorrowedObject = projectBorrowedObject;\n\
exports.projectOwnedClass = projectOwnedClass;\n\
exports.projectBorrowedClass = projectBorrowedClass;\n",
            );
        }
        (JavaScriptModuleFormat::Esm, JavaScriptRuntimeClassesMode::OnDemand) => {
            out.push_str(
                "import { releaseProjected, trackProjectedValue } from './lifetime.js';\n",
            );
            out.push_str("const __classes = Object.create(null);\n");
            out.push_str(REGISTER_HELPERS_JS);
            out.push_str(RUNTIME_CLASSES_CORE_JS);
            out.push_str(
                "export {\n\
    registerRuntimeClass,\n\
    registerRuntimeClasses,\n\
    projectOwnedObject,\n\
    projectBorrowedObject,\n\
    projectOwnedClass,\n\
    projectBorrowedClass,\n\
};\n",
            );
        }
        (JavaScriptModuleFormat::Esm, JavaScriptRuntimeClassesMode::Eager) => {
            let entries = collect_projectable_entries(context, records);
            out.push_str(
                "import { releaseProjected, trackProjectedValue } from './lifetime.js';\n",
            );
            for (idx, (_, canonical_module, export_name, _)) in entries.iter().enumerate() {
                let path_lit = serde_json::to_string(&format!("./{canonical_module}.js"))
                    .expect("module path string");
                out.push_str(&format!(
                    "import {{ {export_name} as __rc_{idx} }} from {path_lit};\n"
                ));
            }
            out.push_str("const __classes = Object.create(null);\n");
            out.push_str("const __register = (fullName, load, ancestors) => {\n");
            out.push_str("    __classes[fullName] = { load, ancestors: ancestors || null };\n");
            out.push_str("};\n");
            for (idx, (full_name, _, _, ancestors)) in entries.iter().enumerate() {
                let full_lit = serde_json::to_string(full_name).expect("fullName string");
                if ancestors.is_empty() {
                    out.push_str(&format!("__register({full_lit}, () => __rc_{idx});\n"));
                } else {
                    let ancestors_lit = serde_json::to_string(ancestors).expect("ancestors array");
                    out.push_str(&format!(
                        "__register({full_lit}, () => __rc_{idx}, {ancestors_lit});\n"
                    ));
                }
            }
            out.push_str(RUNTIME_CLASSES_CORE_JS);
            out.push_str(
                "export {\n\
    projectOwnedObject,\n\
    projectBorrowedObject,\n\
    projectOwnedClass,\n\
    projectBorrowedClass,\n\
};\n",
            );
        }
    }

    out
}

pub fn runtime_classes_module_dts(runtime_import: &str) -> String {
    format!(
        "// Generated by dynwinrt-codegen \u{2014} do not edit\n\
import type {{ DynWinRtValue, WinRtObject }} from '{runtime_import}';\n\
declare const _dynwinrtProjectableRuntimeClass: unique symbol;\n\
/** @internal */\n\
export type _DynWinRtProjectableRuntimeClassKey = typeof _dynwinrtProjectableRuntimeClass;\n\
export interface ProjectableRuntimeClass<T extends WinRtObject = WinRtObject> {{\n\
  readonly prototype: T;\n\
  /** @internal */\n\
  readonly [_dynwinrtProjectableRuntimeClass]: true;\n\
}}\n\
export type RuntimeClassLoader<T extends WinRtObject = WinRtObject> =\n\
  | ProjectableRuntimeClass<T>\n\
  | (() => ProjectableRuntimeClass<T>);\n\
export type RuntimeClassEntry<T extends WinRtObject = WinRtObject> =\n\
  | ProjectableRuntimeClass<T>\n\
  | readonly [fullName: string, ctorOrLoader: RuntimeClassLoader<T>, ancestors?: readonly string[]]\n\
  | {{\n\
      readonly fullName: string;\n\
      readonly ctor: ProjectableRuntimeClass<T>;\n\
      readonly ancestors?: readonly string[];\n\
    }}\n\
  | {{\n\
      readonly fullName: string;\n\
      readonly load: () => ProjectableRuntimeClass<T>;\n\
      readonly ancestors?: readonly string[];\n\
    }};\n\
/**\n\
 * Register a generated WinRT runtime class constructor (or lazy loader) for\n\
 * dynamic `IInspectable::GetRuntimeClassName()` projection on `Object` and\n\
 * unsealed base-class returns.\n\
 */\n\
export declare function registerRuntimeClass<C extends ProjectableRuntimeClass>(\n\
  fullName: string,\n\
  loader: () => (C extends (...args: never[]) => unknown ? never : C),\n\
  ancestors?: readonly string[],\n\
): void;\n\
export declare function registerRuntimeClass<C extends ProjectableRuntimeClass>(\n\
  fullName: string,\n\
  ctor: C extends (...args: never[]) => unknown ? never : C,\n\
  ancestors?: readonly string[],\n\
): void;\n\
/**\n\
 * Register one or more generated projectable WinRT runtime class constructors\n\
 * or explicit registration entries in a single call. Bare constructor entries\n\
 * require exact generated projectable constructors; explicit\n\
 * `[fullName, ctorOrLoader, ancestors?]` or `{{ fullName, load, ancestors? }}`\n\
 * entries register custom loaders or factories.\n\
 */\n\
export declare function registerRuntimeClasses(\n\
  ctorsOrEntries: Iterable<RuntimeClassEntry>,\n\
): void;\n\
export declare function projectOwnedObject(value: DynWinRtValue): WinRtObject | DynWinRtValue | null;\n\
export declare function projectBorrowedObject(value: DynWinRtValue): WinRtObject | DynWinRtValue | null;\n\
export declare function projectOwnedClass<T extends WinRtObject>(\n\
  value: DynWinRtValue,\n\
  declaredFullName: string,\n\
  DeclaredCtor: ProjectableRuntimeClass<T>,\n\
): T | null;\n\
export declare function projectBorrowedClass<T extends WinRtObject>(\n\
  value: DynWinRtValue,\n\
  declaredFullName: string,\n\
  DeclaredCtor: ProjectableRuntimeClass<T>,\n\
): T | null;\n\
export {{}};\n"
    )
}
