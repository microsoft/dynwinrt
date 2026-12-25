// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! E2E snapshot test: generate TypeScript for Windows.Foundation.Uri and compare
//! against committed snapshots.
//!
//! To update snapshots after an intentional output change, run:
//!   cargo run -p dynwinrt-codegen -- generate --namespace Windows.Foundation --class-name Uri --output tests/snapshots/uri

use crate::common;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use dynwinrt_codegen::codegen::common::to_snake_case_filename;
use dynwinrt_codegen::codegen::{javascript, project, python, python_stub, render_dts, render_js};
use dynwinrt_codegen::meta;
use dynwinrt_codegen::types::TypeMeta;

const WINDOWS_WINMD: &str =
    r"C:\Program Files (x86)\Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd";

/// Generate TypeScript for Uri and compare every file against the snapshot.
#[test]
fn snapshot_uri_class() {
    let winmd = WINDOWS_WINMD;
    let classes = match meta::parse_class(winmd, "Windows.Foundation", "Uri").unwrap() {
        Some(c) => vec![c],
        None => {
            eprintln!("Skipping snapshot test: Windows.winmd not found");
            return;
        }
    };

    let deps = meta::resolve_dependencies(winmd, &classes, &[], &[]).unwrap();
    let mut all_classes = classes;
    all_classes.extend(deps.classes);
    let mut all_interfaces = deps.interfaces;
    let mut all_enums = deps.enums;
    let identities = all_classes
        .iter()
        .map(|class| {
            javascript::JavaScriptTypeIdentity::new(
                &class.namespace,
                &class.name,
                javascript::JavaScriptTypeKind::Class,
            )
        })
        .chain(all_interfaces.iter().map(|interface| {
            let kind = if interface
                .methods
                .iter()
                .any(|method| method.name == ".ctor")
                && interface
                    .methods
                    .iter()
                    .any(|method| method.name == "Invoke")
            {
                javascript::JavaScriptTypeKind::Delegate
            } else {
                javascript::JavaScriptTypeKind::Interface
            };
            if let Some(piid) = &interface.generic_piid {
                javascript::JavaScriptTypeIdentity::with_variant(
                    &interface.namespace,
                    &javascript::parameterized_interface_name(
                        &interface.namespace,
                        &interface.name,
                        piid,
                        &interface.generic_args,
                    ),
                    kind,
                    &javascript::parameterized_reference_identity(piid, &interface.generic_args),
                )
            } else {
                javascript::JavaScriptTypeIdentity::new(&interface.namespace, &interface.name, kind)
            }
        }))
        .chain(all_enums.iter().filter_map(|typ| {
            let TypeMeta::Enum {
                namespace, name, ..
            } = typ
            else {
                return None;
            };
            Some(javascript::JavaScriptTypeIdentity::new(
                namespace,
                name,
                javascript::JavaScriptTypeKind::Enum,
            ))
        }))
        .collect::<Vec<_>>();
    let mut context = javascript::create_javascript_projection_context(identities).unwrap();
    let class_records = all_classes
        .iter()
        .map(|class| {
            let mut record = javascript::JavaScriptTypeLayoutRecord::new(
                javascript::JavaScriptTypeIdentity::new(
                    &class.namespace,
                    &class.name,
                    javascript::JavaScriptTypeKind::Class,
                ),
                &class.name,
                "type",
            );
            record.runtime_class = Some(javascript::JavaScriptRuntimeClassRecord {
                projectable: class
                    .default_interface
                    .as_ref()
                    .is_some_and(|di| !di.iid.is_empty()),
                is_sealed: class.is_sealed,
                ancestor_classes: Vec::new(),
            });
            record
        })
        .collect::<Vec<_>>();
    context.configure_runtime_classes(&class_records);
    javascript::apply_javascript_projected_names(
        &context,
        &mut all_classes,
        &mut all_interfaces,
        &mut all_enums,
    );

    let mut known_types: HashSet<String> = HashSet::new();
    for c in &all_classes {
        known_types.insert(c.name.clone());
    }
    for i in &all_interfaces {
        known_types.insert(i.name.clone());
    }
    for e in &all_enums {
        if let TypeMeta::Enum { name, .. } = e {
            known_types.insert(name.clone());
        }
    }

    let delegate_type_names: HashSet<String> = all_interfaces
        .iter()
        .filter(|i| {
            i.methods.iter().any(|m| m.name == ".ctor")
                && i.methods.iter().any(|m| m.name == "Invoke")
        })
        .map(|i| i.name.clone())
        .collect();

    let shared_iids = all_interfaces
        .iter()
        .filter(|interface| interface.generic_piid.is_none())
        .map(|interface| interface.iid.clone())
        .collect::<HashSet<_>>();
    let mut context = context;
    context.configure_shared_interface_registrations(&all_interfaces);
    context.configure_shared_enum_types(&all_enums);
    let (delegate_sigs, delegate_sig_refs) = project::build_delegate_signatures(
        &context,
        &all_interfaces,
        &delegate_type_names,
        &known_types,
    );

    // Generate all files into a map (.js + .d.ts pair per type)
    let mut generated: HashMap<String, String> = HashMap::new();
    for iface in &all_interfaces {
        let mut projected = project::project_interface(
            &context,
            iface,
            &known_types,
            &delegate_type_names,
            &delegate_sigs,
            &delegate_sig_refs,
        );
        let target = context.configure_projected_file(&mut projected).unwrap();
        let mut js = render_js::render(&projected);
        let lifetime = javascript::root_relative_module(&target.canonical_module, "lifetime");
        js = js.replace(
            "require('./lifetime.js')",
            &format!("require('{lifetime}.js')"),
        );
        let dts = render_dts::render(&projected);
        generated.insert(format!("{}.js", target.canonical_module), js);
        generated.insert(format!("{}.d.ts", target.canonical_module), dts);
    }
    for class in &all_classes {
        let mut projected = project::project_class(
            &context,
            class,
            &known_types,
            &delegate_type_names,
            &shared_iids,
            &delegate_sigs,
            &delegate_sig_refs,
        );
        let target = context.configure_projected_file(&mut projected).unwrap();
        let mut js = render_js::render(&projected);
        let lifetime = javascript::root_relative_module(&target.canonical_module, "lifetime");
        js = js.replace(
            "require('./lifetime.js')",
            &format!("require('{lifetime}.js')"),
        );
        let dts = render_dts::render(&projected);
        generated.insert(format!("{}.js", target.canonical_module), js);
        generated.insert(format!("{}.d.ts", target.canonical_module), dts);
    }
    let uri_js = generated
        .get("windows/foundation/Uri.js")
        .expect("generated Uri.js");
    assert!(!uri_js.contains("new Proxy("), "Uri.js must not use Proxy");
    assert!(
        !uri_js.contains("typeof _m."),
        "Uri.js must not emit per-call typeof _m. IIFEs"
    );
    assert!(uri_js.contains("_mIUriRuntimeClass(19).getI32(this._obj)"));
    assert!(uri_js.contains("_mIUriRuntimeClass(11).getString(this._obj)"));
    assert!(uri_js.contains("_mIUriRuntimeClassWithAbsoluteCanonicalUri(6).getStringOnIid(this._obj, IID_IUriRuntimeClassWithAbsoluteCanonicalUri)"));
    assert!(uri_js.contains("Uri._fromNativeExact(Uri.f_IUriRuntimeClassFactory(__factory => _mIUriRuntimeClassFactory(6).invokeHstring(__factory, uri)))"));
    assert!(uri_js.contains(
        "Uri.s_IUriEscapeStatics(__factory => _mIUriEscapeStatics(7).invokeHstringToString(__factory, toEscape))"
    ));
    assert!(uri_js.contains("_mIUriRuntimeClass(21).invokeObjToBool(this._obj, (pUri == null ? _own(DynWinRtValue.nullValue()) : pUri instanceof Uri ? pUri._obj :"));
    assert!(uri_js.contains("(__get_WwwFormUrlDecoder())._fromNativeExact(v)"));

    let mut capabilities = javascript::lifetime::SupportCapabilities::default();
    for (name, js) in &generated {
        if name.ends_with(".js") {
            capabilities.include_module(js);
        }
    }
    generated.insert(
        "lifetime.js".into(),
        capabilities.shim(javascript::JavaScriptModuleFormat::Cjs),
    );

    // Compare against snapshots
    let snapshot_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/uri");
    assert!(
        snapshot_dir.exists(),
        "Snapshot directory not found: {}",
        snapshot_dir.display()
    );
    if std::env::var_os("DYNWINRT_UPDATE_SNAPSHOTS").is_some() {
        for (filename, actual) in &generated {
            let path = snapshot_dir.join(filename);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, actual)
                .unwrap_or_else(|error| panic!("Failed to update {filename}: {error}"));
        }
    }

    let mut mismatches = Vec::new();
    for (filename, actual) in &generated {
        let snapshot_path = snapshot_dir.join(filename);
        if !snapshot_path.exists() {
            mismatches.push(format!("  missing snapshot: {}", filename));
            continue;
        }
        let expected = fs::read_to_string(&snapshot_path).unwrap_or_else(|e| {
            panic!("Failed to read snapshot {}: {}", snapshot_path.display(), e)
        });
        if *actual != expected {
            mismatches.push(format!("  differs: {}", filename));
        }
    }

    // Check for extra snapshot files not in generated output.
    let mut snapshot_files = Vec::new();
    let mut directories = vec![snapshot_dir.clone()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                directories.push(path);
            } else if path.extension().is_some_and(|extension| extension == "js")
                || path.to_string_lossy().ends_with(".d.ts")
            {
                snapshot_files.push(path);
            }
        }
    }
    for path in snapshot_files {
        let relative = path
            .strip_prefix(&snapshot_dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if !generated.contains_key(&relative) {
            mismatches.push(format!("  extra snapshot not generated: {relative}"));
        }
    }

    if !mismatches.is_empty() {
        panic!(
            "Snapshot mismatch for Windows.Foundation.Uri!\n{}\n\n\
             To update snapshots, run:\n  \
             cargo run -p dynwinrt-codegen -- generate --namespace Windows.Foundation --class-name Uri --output tests/snapshots/uri",
            mismatches.join("\n")
        );
    }
}

/// Generate .pyi stubs for Uri and compare against committed snapshots.
#[test]
fn snapshot_uri_pyi_class() {
    let winmd = WINDOWS_WINMD;
    let classes = match meta::parse_class(winmd, "Windows.Foundation", "Uri").unwrap() {
        Some(c) => vec![c],
        None => {
            eprintln!("Skipping snapshot test: Windows.winmd not found");
            return;
        }
    };

    let deps = meta::resolve_python_dependencies(winmd, &classes, &[], &[]).unwrap();
    let mut all_classes = classes;
    all_classes.extend(deps.classes);
    let all_interfaces = deps.interfaces;
    let all_enums = deps.enums;

    let mut known_types: HashSet<String> = HashSet::new();
    for c in &all_classes {
        known_types.insert(c.name.clone());
    }
    for i in &all_interfaces {
        known_types.insert(i.name.clone());
    }
    for e in &all_enums {
        if let TypeMeta::Enum { name, .. } = e {
            known_types.insert(name.clone());
        }
    }
    let delegate_type_names: HashSet<String> = all_interfaces
        .iter()
        .filter(|i| {
            i.methods.iter().any(|m| m.name == ".ctor")
                && i.methods.iter().any(|m| m.name == "Invoke")
        })
        .map(|i| i.name.clone())
        .collect();
    let shared_iids: HashSet<String> = HashSet::new();
    let context = common::projection_context(
        &all_classes,
        &all_interfaces,
        &known_types,
        &delegate_type_names,
    );

    let mut generated: HashMap<String, String> = HashMap::new();
    for iface in &all_interfaces {
        let code = python_stub::generate_interface_stub(&context, iface);
        generated.insert(format!("{}.pyi", to_snake_case_filename(&iface.name)), code);
    }
    for class in &all_classes {
        let code = python_stub::generate_class_stub(&context, class, &shared_iids);
        generated.insert(format!("{}.pyi", to_snake_case_filename(&class.name)), code);
    }
    let index_context = common::packaged_projection_context(
        &all_classes,
        &all_interfaces,
        &known_types,
        &delegate_type_names,
    );
    let index =
        python_stub::generate_index_stub(&index_context, &all_classes, &all_interfaces, &all_enums);
    generated.insert("__init__.pyi".to_string(), index);

    let snapshot_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/uri_pyi");
    assert!(
        snapshot_dir.exists(),
        "Snapshot directory not found: {}",
        snapshot_dir.display()
    );
    if std::env::var_os("DYNWINRT_UPDATE_PY_SNAPSHOTS").is_some() {
        for (filename, actual) in &generated {
            fs::write(snapshot_dir.join(filename), actual).expect("write Python stub snapshot");
        }
    }

    let mut mismatches = Vec::new();
    for (filename, actual) in &generated {
        let snapshot_path = snapshot_dir.join(filename);
        if !snapshot_path.exists() {
            mismatches.push(format!("  missing snapshot: {}", filename));
            continue;
        }
        let expected = fs::read_to_string(&snapshot_path).unwrap();
        if *actual != expected {
            mismatches.push(format!("  differs: {}", filename));
        }
    }
    if let Ok(entries) = fs::read_dir(&snapshot_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".pyi") && !generated.contains_key(&name) {
                mismatches.push(format!("  extra snapshot not generated: {}", name));
            }
        }
    }
    if !mismatches.is_empty() {
        panic!("Snapshot mismatch for Uri .pyi!\n{}", mismatches.join("\n"));
    }
}

/// Generate .py files for Uri and compare against committed snapshots.
/// Guards Phase 3 refactor (common.rs split + Lang trait) from drifting output.
#[test]
fn snapshot_uri_py_class() {
    let winmd = WINDOWS_WINMD;
    let classes = match meta::parse_class(winmd, "Windows.Foundation", "Uri").unwrap() {
        Some(c) => vec![c],
        None => {
            eprintln!("Skipping snapshot test: Windows.winmd not found");
            return;
        }
    };
    let deps = meta::resolve_python_dependencies(winmd, &classes, &[], &[]).unwrap();
    let mut all_classes = classes;
    all_classes.extend(deps.classes);
    let all_interfaces = deps.interfaces;
    let all_enums = deps.enums;

    let mut known_types: HashSet<String> = HashSet::new();
    for c in &all_classes {
        known_types.insert(c.name.clone());
    }
    for i in &all_interfaces {
        known_types.insert(i.name.clone());
    }
    for e in &all_enums {
        if let TypeMeta::Enum { name, .. } = e {
            known_types.insert(name.clone());
        }
    }
    let delegate_type_names: HashSet<String> = all_interfaces
        .iter()
        .filter(|i| {
            i.methods.iter().any(|m| m.name == ".ctor")
                && i.methods.iter().any(|m| m.name == "Invoke")
        })
        .map(|i| i.name.clone())
        .collect();
    let shared_iids: HashSet<String> = HashSet::new();
    let mut context = common::projection_context(
        &all_classes,
        &all_interfaces,
        &known_types,
        &delegate_type_names,
    );
    context.register_unsealed_classes(&all_classes);

    let mut generated: HashMap<String, String> = HashMap::new();
    for iface in &all_interfaces {
        let code = python::generate_interface(&context, iface);
        generated.insert(format!("{}.py", to_snake_case_filename(&iface.name)), code);
    }
    for class in &all_classes {
        let code = python::generate_class(&context, class, &shared_iids);
        generated.insert(format!("{}.py", to_snake_case_filename(&class.name)), code);
    }
    let index_context = common::packaged_projection_context(
        &all_classes,
        &all_interfaces,
        &known_types,
        &delegate_type_names,
    );
    let index = python::generate_index(&index_context, &all_classes, &all_interfaces, &all_enums);
    generated.insert("__init__.py".to_string(), index);

    let snapshot_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/uri_py");
    assert!(
        snapshot_dir.exists(),
        "Snapshot directory not found: {}",
        snapshot_dir.display()
    );
    if std::env::var_os("DYNWINRT_UPDATE_PY_SNAPSHOTS").is_some() {
        for (filename, actual) in &generated {
            fs::write(snapshot_dir.join(filename), actual).expect("write Python snapshot");
        }
    }

    let mut mismatches = Vec::new();
    for (filename, actual) in &generated {
        let snapshot_path = snapshot_dir.join(filename);
        if !snapshot_path.exists() {
            mismatches.push(format!("  missing snapshot: {}", filename));
            continue;
        }
        let expected = fs::read_to_string(&snapshot_path).unwrap();
        if *actual != expected {
            mismatches.push(format!("  differs: {}", filename));
        }
    }
    if let Ok(entries) = fs::read_dir(&snapshot_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".py") && !generated.contains_key(&name) {
                mismatches.push(format!("  extra snapshot not generated: {}", name));
            }
        }
    }
    if !mismatches.is_empty() {
        panic!(
            "Snapshot mismatch for Uri .py!\n{}\n\nTo update: cargo run -p dynwinrt-codegen -- generate --namespace Windows.Foundation --class-name Uri --lang py --output tools/dynwinrt-codegen/tests/snapshots/uri_py",
            mismatches.join("\n")
        );
    }
}

/// Snapshot a method-rich Python class outside Windows.Foundation.
#[test]
fn snapshot_data_writer_py_class() {
    let classes =
        match meta::parse_class(WINDOWS_WINMD, "Windows.Storage.Streams", "DataWriter").unwrap() {
            Some(class) => vec![class],
            None => {
                eprintln!("Skipping snapshot test: Windows.winmd not found");
                return;
            }
        };
    let deps = meta::resolve_python_dependencies(WINDOWS_WINMD, &classes, &[], &[]).unwrap();
    let mut all_classes = classes;
    all_classes.extend(deps.classes);
    let interfaces = deps.interfaces;
    let enums = deps.enums;

    let mut known_types = HashSet::new();
    known_types.extend(all_classes.iter().map(|class| class.name.clone()));
    known_types.extend(interfaces.iter().map(|interface| interface.name.clone()));
    known_types.extend(enums.iter().filter_map(|typ| match typ {
        TypeMeta::Enum { name, .. } => Some(name.clone()),
        _ => None,
    }));
    let delegate_type_names = interfaces
        .iter()
        .filter(|interface| {
            interface
                .methods
                .iter()
                .any(|method| method.name == ".ctor")
                && interface
                    .methods
                    .iter()
                    .any(|method| method.name == "Invoke")
        })
        .map(|interface| interface.name.clone())
        .collect::<HashSet<_>>();
    let class = all_classes
        .iter()
        .find(|class| class.name == "DataWriter")
        .expect("DataWriter class");
    let actual = common::generate_class(class, &known_types, &delegate_type_names, &HashSet::new());

    let snapshot_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/data_writer_py");
    let snapshot_path = snapshot_dir.join("data_writer.py");
    if std::env::var_os("DYNWINRT_UPDATE_PY_SNAPSHOTS").is_some() {
        fs::create_dir_all(&snapshot_dir).expect("create DataWriter snapshot directory");
        fs::write(&snapshot_path, &actual).expect("write DataWriter Python snapshot");
    }
    let expected = fs::read_to_string(&snapshot_path).unwrap_or_else(|error| {
        panic!(
            "Failed to read snapshot {}: {error}. Set DYNWINRT_UPDATE_PY_SNAPSHOTS=1 to create it.",
            snapshot_path.display()
        )
    });
    assert_eq!(actual, expected, "DataWriter Python snapshot changed");
}

/// Verify generated TypeScript for async (and async-with-progress) methods
/// includes AbortSignal scaffolding: the `signal?: AbortSignal` parameter,
/// `_op.cancel()` on abort, and `signal.reason` rethrow.
///
/// Targets `Windows.Storage.Streams.DataWriter` (`StoreAsync`/`FlushAsync` =
/// IAsyncOperation<UInt32>/<Boolean>) and `Windows.Web.Http.HttpClient`
/// (`GetStringAsync` etc. = IAsyncOperationWithProgress).
#[test]
fn ts_async_methods_emit_abort_signal_scaffolding() {
    let winmd = WINDOWS_WINMD;

    // ---- DataWriter: plain IAsyncOperation<T> ------------------------------
    let dw_classes =
        match meta::parse_class(winmd, "Windows.Storage.Streams", "DataWriter").unwrap() {
            Some(c) => vec![c],
            None => {
                eprintln!("Skipping: Windows.winmd not found");
                return;
            }
        };
    let dw_deps = meta::resolve_dependencies(winmd, &dw_classes, &[], &[]).unwrap();
    let mut dw_all_classes = dw_classes;
    dw_all_classes.extend(dw_deps.classes);
    let dw_ifaces = dw_deps.interfaces;
    let dw_enums = dw_deps.enums;

    let mut known: HashSet<String> = HashSet::new();
    for c in &dw_all_classes {
        known.insert(c.name.clone());
    }
    for i in &dw_ifaces {
        known.insert(i.name.clone());
    }
    for e in &dw_enums {
        if let TypeMeta::Enum { name, .. } = e {
            known.insert(name.clone());
        }
    }
    let delegates: HashSet<String> = dw_ifaces
        .iter()
        .filter(|i| {
            i.methods.iter().any(|m| m.name == ".ctor")
                && i.methods.iter().any(|m| m.name == "Invoke")
        })
        .map(|i| i.name.clone())
        .collect();
    let shared: HashSet<String> = HashSet::new();
    let (dw_delegate_sigs, dw_delegate_sig_refs) =
        project::build_delegate_signatures(&Default::default(), &dw_ifaces, &delegates, &known);

    let dw_class = dw_all_classes
        .iter()
        .find(|c| c.name == "DataWriter")
        .expect("DataWriter class");
    let dw_projected = project::project_class(
        &Default::default(),
        dw_class,
        &known,
        &delegates,
        &shared,
        &dw_delegate_sigs,
        &dw_delegate_sig_refs,
    );
    let dw_code = render_js::render(&dw_projected);

    // The generated method must accept signal and delegate to the shared abortable async helper.
    assert!(
        dw_code.contains("storeAsync(signal)"),
        "Expected `storeAsync(signal)` in DataWriter.js, got:\n{}",
        dw_code
    );
    assert!(
        dw_code.contains("__rt.awaitAbortableAsync"),
        "Expected `__rt.awaitAbortableAsync` helper call in DataWriter.js"
    );
    let lifetime_js = dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_JS;
    assert!(
        lifetime_js.contains("if (signal?.aborted) throw signal.reason;"),
        "Expected fast-path `if (signal?.aborted) throw signal.reason;` in lifetime.js"
    );
    assert!(
        lifetime_js.contains("op.cancel()"),
        "Expected `op.cancel()` invocation in lifetime.js"
    );
    assert!(
        lifetime_js.contains("addEventListener('abort'"),
        "Expected `addEventListener('abort'` listener registration in lifetime.js"
    );
    assert!(
        lifetime_js.contains("removeEventListener('abort'"),
        "Expected `removeEventListener('abort'` cleanup in lifetime.js"
    );

    // ---- HttpClient: IAsyncOperationWithProgress<T,P> ----------------------
    let hc_classes = match meta::parse_class(winmd, "Windows.Web.Http", "HttpClient").unwrap() {
        Some(c) => vec![c],
        None => {
            eprintln!("Skipping HttpClient portion: not found");
            return;
        }
    };
    let hc_deps = meta::resolve_dependencies(winmd, &hc_classes, &[], &[]).unwrap();
    let mut hc_all_classes = hc_classes;
    hc_all_classes.extend(hc_deps.classes);
    let hc_ifaces = hc_deps.interfaces;
    let hc_enums = hc_deps.enums;

    let mut hc_known: HashSet<String> = HashSet::new();
    for c in &hc_all_classes {
        hc_known.insert(c.name.clone());
    }
    for i in &hc_ifaces {
        hc_known.insert(i.name.clone());
    }
    for e in &hc_enums {
        if let TypeMeta::Enum { name, .. } = e {
            hc_known.insert(name.clone());
        }
    }
    let hc_delegates: HashSet<String> = hc_ifaces
        .iter()
        .filter(|i| {
            i.methods.iter().any(|m| m.name == ".ctor")
                && i.methods.iter().any(|m| m.name == "Invoke")
        })
        .map(|i| i.name.clone())
        .collect();
    let (hc_delegate_sigs, hc_delegate_sig_refs) = project::build_delegate_signatures(
        &Default::default(),
        &hc_ifaces,
        &hc_delegates,
        &hc_known,
    );

    let hc_class = hc_all_classes
        .iter()
        .find(|c| c.name == "HttpClient")
        .expect("HttpClient class");
    let hc_projected = project::project_class(
        &Default::default(),
        hc_class,
        &hc_known,
        &hc_delegates,
        &shared,
        &hc_delegate_sigs,
        &hc_delegate_sig_refs,
    );
    let hc_code = render_js::render(&hc_projected);

    // WithProgress methods must accept signal AND delegate to the shared progress-async helper.
    assert!(
        hc_code.contains("getStringAsync(uri, signal)"),
        "Expected `getStringAsync(uri, signal)` in HttpClient.js"
    );
    assert!(
        hc_code.contains("__rt.createProgressAsync"),
        "Expected `__rt.createProgressAsync` helper call in HttpClient.js"
    );
    assert!(
        lifetime_js.contains("cancel(options) {"),
        "Expected `cancel(options)` impl on returned WithProgress wrapper in lifetime.js"
    );
    assert!(
        lifetime_js.contains("if (signal?.aborted) throw signal.reason;"),
        "Expected `signal.reason` rethrow in lifetime.js WithProgress wrapper"
    );

    // WithProgress must also fast-fail BEFORE invoking the op when signal is
    // already aborted, returning a shaped rejected wrapper. Without this guard
    // the underlying op runs and may resolve successfully (cooperative cancel),
    // breaking the AbortSignal contract.
    assert!(
        lifetime_js.contains("if (signal?.aborted) {"),
        "Expected pre-invoke fast-fail `if (signal?.aborted) {{` block in lifetime.js WithProgress helper"
    );
    assert!(
        lifetime_js.contains("Promise.reject(signal.reason)"),
        "Expected `Promise.reject(signal.reason)` in lifetime.js WithProgress fast-fail"
    );
    assert!(
        lifetime_js
            .contains("progress(cb) { assertSyncCallback(cb, 'WinRT progress'); return this; }"),
        "Expected shaped fast-fail wrapper to expose `progress(cb)` with sync check in lifetime.js"
    );

    // ---- ESM extension rule: every relative import/export ends with .js ----
    for line in hc_code.lines().chain(dw_code.lines()) {
        let trimmed = line.trim_start();
        if !(trimmed.starts_with("import ") || trimmed.starts_with("export ")) {
            continue;
        }
        if !line.contains(" from './") {
            continue;
        }
        assert!(
            line.contains(".js';"),
            "Relative import/export missing `.js` extension:\n  {}",
            line
        );
    }

    // ---- Unwrap helper rule
    for code in [&hc_code, &dw_code] {
        assert!(
            !code.contains(" as any)._obj ?? "),
            "Found legacy `(x as any)._obj ?? x` pattern (should be `_unwrap(x)`)"
        );
    }
    assert!(
        hc_code.contains("_unwrap("),
        "Expected `_unwrap(` calls in HttpClient.js"
    );
    assert!(
        hc_code.contains("const _unwrap = (x) => x?._obj ?? x;"),
        "Expected `_unwrap` helper declaration in HttpClient.js"
    );

    // ---- Collection helpers: IVector/IVectorView/IIterator/IIterable get
    // JS-idiomatic methods so `for..of`, spread, Array.from, and `.at()` work.
    // HttpClient transitively pulls in IVector_String, IIterable_Certificate,
    // and IIterator_Certificate via TLS/cookie deps.
    if let Some(iv) = hc_ifaces.iter().find(|i| i.name == "IVector_String") {
        let projected = project::project_interface(
            &Default::default(),
            iv,
            &hc_known,
            &hc_delegates,
            &hc_delegate_sigs,
            &hc_delegate_sig_refs,
        );
        let code = render_js::render(&projected);
        assert!(
            code.contains("*[Symbol.iterator]()"),
            "Expected `*[Symbol.iterator]()` in IVector_String.js"
        );
        assert!(
            code.contains("get length() { return this.size; }"),
            "Expected `length` alias in IVector_String.js"
        );
        assert!(
            code.contains("at(index)"),
            "Expected `at(index)` in IVector_String.js"
        );
        assert!(
            code.contains("toArray()"),
            "Expected `toArray()` in IVector_String.js"
        );
    } else {
        panic!("IVector_String not in HttpClient deps — sample changed?");
    }

    if let Some(iv) = hc_ifaces
        .iter()
        .find(|i| i.name.starts_with("IVectorView_"))
    {
        let projected = project::project_interface(
            &Default::default(),
            iv,
            &hc_known,
            &hc_delegates,
            &hc_delegate_sigs,
            &hc_delegate_sig_refs,
        );
        let code = render_js::render(&projected);
        assert!(
            code.contains("*[Symbol.iterator]()"),
            "Expected `*[Symbol.iterator]()` in {}.js",
            iv.name
        );
        assert!(
            code.contains("at(index)"),
            "Expected `at(index)` in {}.js",
            iv.name
        );
    }

    if let Some(it) = hc_ifaces.iter().find(|i| i.name.starts_with("IIterator_")) {
        let projected = project::project_interface(
            &Default::default(),
            it,
            &hc_known,
            &hc_delegates,
            &hc_delegate_sigs,
            &hc_delegate_sig_refs,
        );
        let code = render_js::render(&projected);
        assert!(
            code.contains("next()"),
            "Expected JS iterator `next()` in {}.js",
            it.name
        );
        assert!(
            code.contains("[Symbol.iterator]()"),
            "Expected `[Symbol.iterator]()` in {}.js (returns this)",
            it.name
        );
    }

    if let Some(it) = hc_ifaces.iter().find(|i| i.name.starts_with("IIterable_")) {
        let projected = project::project_interface(
            &Default::default(),
            it,
            &hc_known,
            &hc_delegates,
            &hc_delegate_sigs,
            &hc_delegate_sig_refs,
        );
        let code = render_js::render(&projected);
        assert!(
            code.contains("[Symbol.iterator]()"),
            "Expected `[Symbol.iterator]()` delegating to first() in {}.js",
            it.name
        );
        assert!(
            code.contains("this.first()"),
            "Expected `this.first()` delegate in {}.js",
            it.name
        );
    }

    // ---- IStringable auto-generation: classes implementing IStringable get
    // toString / Symbol.toPrimitive / Symbol.toStringTag automatically so
    // template literals and console.log behave like a string. Verify on Uri,
    // a well-known IStringable implementor.
    let uri_classes = match meta::parse_class(winmd, "Windows.Foundation", "Uri").unwrap() {
        Some(c) => vec![c],
        None => {
            eprintln!("Skipping Uri portion: not found");
            return;
        }
    };
    let uri_deps = meta::resolve_dependencies(winmd, &uri_classes, &[], &[]).unwrap();
    let mut uri_all_classes = uri_classes;
    uri_all_classes.extend(uri_deps.classes);
    let mut uri_known: HashSet<String> = HashSet::new();
    for c in &uri_all_classes {
        uri_known.insert(c.name.clone());
    }
    for i in &uri_deps.interfaces {
        uri_known.insert(i.name.clone());
    }
    let uri_class = uri_all_classes
        .iter()
        .find(|c| c.name == "Uri")
        .expect("Uri class");
    let uri_projected = project::project_class(
        &Default::default(),
        uri_class,
        &uri_known,
        &HashSet::new(),
        &shared,
        &HashMap::new(),
        &HashMap::new(),
    );
    let uri_code = render_js::render(&uri_projected);
    assert!(
        uri_code.contains("toString() { const _v = IStringable.from(this._obj); try { return _v.toString(); } finally { __rt.releaseProjected(_v); } }"),
        "Expected auto-generated toString() with deterministic release in Uri.js:\n{uri_code}"
    );
    assert!(
        uri_code.contains("[Symbol.toPrimitive](_hint)"),
        "Expected [Symbol.toPrimitive] in Uri.js"
    );
    assert!(
        uri_code.contains("get [Symbol.toStringTag]() { return 'Uri'; }"),
        "Expected [Symbol.toStringTag] = 'Uri' in Uri.js"
    );
}

#[test]
fn data_package_view_projects_text_async_overloads_and_hstring_results() {
    let classes = match meta::parse_class(
        WINDOWS_WINMD,
        "Windows.ApplicationModel.DataTransfer",
        "DataPackageView",
    )
    .unwrap()
    {
        Some(class) => vec![class],
        None => {
            eprintln!("Skipping: Windows.winmd not found");
            return;
        }
    };
    let deps = meta::resolve_dependencies(WINDOWS_WINMD, &classes, &[], &[]).unwrap();
    let mut all_classes = classes;
    all_classes.extend(deps.classes);
    let interfaces = deps.interfaces;
    let enums = deps.enums;
    let mut known = HashSet::new();
    for class in &all_classes {
        known.insert(class.name.clone());
    }
    for interface in &interfaces {
        known.insert(interface.name.clone());
    }
    for enum_type in &enums {
        if let TypeMeta::Enum { name, .. } = enum_type {
            known.insert(name.clone());
        }
    }
    let delegates: HashSet<String> = interfaces
        .iter()
        .filter(|interface| {
            interface
                .methods
                .iter()
                .any(|method| method.name == ".ctor")
                && interface
                    .methods
                    .iter()
                    .any(|method| method.name == "Invoke")
        })
        .map(|interface| interface.name.clone())
        .collect();
    let shared = HashSet::new();
    let (delegate_sigs, delegate_sig_refs) =
        project::build_delegate_signatures(&Default::default(), &interfaces, &delegates, &known);
    let class = all_classes
        .iter()
        .find(|class| class.name == "DataPackageView")
        .expect("DataPackageView class");
    let projected = project::project_class(
        &Default::default(),
        class,
        &known,
        &delegates,
        &shared,
        &delegate_sigs,
        &delegate_sig_refs,
    );
    let code = render_js::render(&projected);
    let declarations = render_dts::render(&projected);

    assert!(code.contains("const _sig = () => new DynWinRtMethodSig();"));
    assert!(code.contains("const _T = DynWinRtType;"));
    assert!(
        code.contains(
            ".addMethod(\"GetTextAsync\", _sig().addOut(_T.iAsyncOperation(_T.hstring())))"
        )
    );
    assert!(code.contains(
        ".addMethod(\"GetCustomTextAsync\", _sig().addIn(_T.hstring()).addOut(_T.iAsyncOperation(_T.hstring())))"
    ));
    assert!(code.contains("async _getTextAsync_1(signal)"));
    assert!(code.contains("async _getTextAsync_2(formatId, signal)"));
    assert!(code.matches("_v => _v.toString()").count() >= 2);
    assert!(code.contains(
        "if (args.length >= 1 && args[0] !== undefined && !(args[0] instanceof AbortSignal))"
    ));
    assert!(declarations.contains("getTextAsync(signal?: AbortSignal): Promise<string>;"));
    assert!(
        declarations
            .contains("getTextAsync(formatId: string, signal?: AbortSignal): Promise<string>;")
    );
}
