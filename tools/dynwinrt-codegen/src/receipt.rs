// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! CLI receipts describe this invocation, not every file retained in the output.

use super::*;
use serde_json::json;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) static JSON_STDOUT: AtomicBool = AtomicBool::new(false);

#[derive(Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
struct Export {
    full_name: String,
    api_surface: &'static str,
    symbol: String,
    module: String,
    status: &'static str,
}

pub(crate) struct Receipt {
    pub output_dir: PathBuf,
    manifest: Option<PathBuf>,
    verbose: bool,
    preview: bool,
    python_package: Option<String>,
    runtime_package: String,
    format: javascript::JavaScriptModuleFormat,
    classes: javascript::JavaScriptRuntimeClassesMode,
    requested: BTreeSet<String>,
    namespaces: BTreeSet<String>,
    has_winrt: bool,
    subpaths: BTreeSet<String>,
    exports: BTreeSet<Export>,
    warnings: BTreeSet<String>,
}

fn runtime_package(import_name: &str) -> &str {
    let separator = usize::from(import_name.starts_with('@'));
    if let Some((end, _)) = import_name.match_indices('/').nth(separator)
        && winappsdk_output::is_npm_package_name(&import_name[..end])
    {
        return &import_name[..end];
    }
    import_name
}

impl Receipt {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        output: &Path,
        manifest: Option<PathBuf>,
        verbose: bool,
        preview: bool,
        lang: &str,
        runtime: &str,
        format: javascript::JavaScriptModuleFormat,
        classes: javascript::JavaScriptRuntimeClassesMode,
        deprecated: bool,
    ) -> Result<Self, String> {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        let output_dir = resolved_output_dir(output, &cwd)?;
        let manifest = manifest
            .map(|path| validate_manifest(&path, &output_dir))
            .transpose()?;
        let python_package = if lang == "py" {
            Some(PythonOutputLayout::new(&output_dir, output)?.import_name)
        } else {
            None
        };
        let mut warnings = BTreeSet::new();
        if deprecated {
            warnings.insert("--raw-object-returns is deprecated".into());
        }
        Ok(Self {
            output_dir,
            manifest,
            verbose,
            preview,
            python_package,
            runtime_package: if lang == "py" {
                "dynwinrt".into()
            } else {
                runtime_package(runtime).into()
            },
            format,
            classes,
            requested: Default::default(),
            namespaces: Default::default(),
            has_winrt: false,
            subpaths: Default::default(),
            exports: Default::default(),
            warnings,
        })
    }

    pub fn select(
        &mut self,
        namespaces: &[String],
        requests: &[(String, String)],
        winrt: bool,
        import_name: &str,
    ) {
        self.namespaces.extend(namespaces.iter().cloned());
        self.requested
            .extend(requests.iter().map(|(ns, name)| format!("{ns}.{name}")));
        self.has_winrt = winrt;
        if winrt && self.python_package.is_none() {
            self.runtime_import(import_name);
            self.subpaths
                .extend(javascript::lifetime::support_subpath(import_name));
        }
    }

    pub fn runtime_import(&mut self, import: &str) {
        if let Some(path) = import
            .strip_prefix(&self.runtime_package)
            .and_then(|s| s.strip_prefix('/'))
        {
            self.subpaths.insert(path.to_owned());
        }
    }

    fn selected(&self, ns: &str, name: &str) -> bool {
        self.namespaces.contains(ns) || self.requested.contains(&format!("{ns}.{name}"))
    }

    pub fn javascript(
        &mut self,
        context: &javascript::JavaScriptProjectionContext,
        plan: &dynwinrt_codegen::codegen::projected::GenerationPlan,
    ) {
        for target in context.output_targets() {
            let id = &target.identity;
            if !self.selected(&id.namespace, &id.name) {
                continue;
            }
            let Some(module) = plan.modules.get(&target.canonical_module) else {
                continue;
            };
            // Delegates and structs may expose factories rather than a value
            // named after the type. Never advertise a type-only export.
            let names = &module.public_exports;
            let Some(symbol) = names
                .get(&target.projected_name)
                .or_else(|| {
                    module
                        .primary_export
                        .as_ref()
                        .filter(|s| names.contains(*s))
                })
                .or_else(|| names.first())
            else {
                continue;
            };
            self.exports.insert(Export {
                full_name: format!("{}.{}", id.namespace, id.name),
                api_surface: "winrt",
                symbol: symbol.clone(),
                module: format!("{}.js", target.canonical_module),
                status: "safe_complete",
            });
        }
    }

    pub fn python(
        &mut self,
        context: &python::PythonProjectionContext,
        identities: &[TypeIdentity],
    ) {
        let package = self.python_package.as_ref().unwrap();
        for id in identities {
            let (Some(ns), Some(name)) = (id.namespace(), id.definition_name()) else {
                continue;
            };
            if !self.selected(ns, name) {
                continue;
            }
            self.exports.insert(Export {
                full_name: format!("{ns}.{name}"),
                api_surface: "winrt",
                symbol: context.projected_name(id),
                module: format!("{package}.{}", context.public_qualified_module(id)),
                status: "safe_complete",
            });
        }
    }

    pub fn com(
        &mut self,
        root: &str,
        name: &str,
        files: &[(String, String)],
        support: Option<&com::UnsafeInterfaceSupport>,
    ) {
        // Report-only roots fail closed in the CLI (even when the diagnostic
        // support.json is persisted). They never publish a successful receipt.
        let Some((path, content)) = files.first() else {
            return;
        };
        if self.python_package.is_none() {
            if support.is_some() {
                self.runtime_import(&com::unsafe_ir::javascript::com_unsafe_runtime_import_name());
            } else {
                let abi = com::com_runtime_import_name();
                self.runtime_import(&abi);
                self.runtime_import(&com::com_public_import_name());
                if files.iter().any(|(path, _)| path == "_com_runtime.js")
                    && let Some(import) = com::com_support_import(&abi)
                {
                    self.runtime_import(&import);
                }
            }
        }
        let (module, symbols) = if let Some(pkg) = &self.python_package {
            (
                format!(
                    "{pkg}.com.{}",
                    path.trim_end_matches(".py").replace('/', ".")
                ),
                com_output_py::parse_py_dunder_all(content),
            )
        } else {
            (format!("com/{path}"), collect_com_cjs_exports(content))
        };
        let (symbol, status) = if let Some(support) = support {
            (support.unsafe_class.clone(), "unsafe_companion_only")
        } else {
            let Some(symbol) = symbols.get(name).or_else(|| symbols.first()) else {
                return;
            };
            (symbol.clone(), "safe_complete")
        };
        self.exports.insert(Export {
            full_name: root.into(),
            api_surface: "com",
            symbol,
            module,
            status,
        });
    }

    pub fn win32(
        &mut self,
        ns: &str,
        directory: &str,
        symbols: &BTreeSet<String>,
        functions: &BTreeMap<String, String>,
        omissions: &[win32::OmittedExport],
    ) {
        if !omissions.is_empty() {
            self.warnings.insert(format!(
                "{ns}.Apis: {} unsupported exports omitted",
                omissions.len()
            ));
        }
        let module = match &self.python_package {
            Some(pkg) => format!("{pkg}.win32.{}.apis", directory.replace('/', ".")),
            None => format!("win32/{directory}/Apis.js"),
        };
        for symbol in symbols {
            let Some(name) = functions
                .get(symbol)
                .or_else(|| (symbol == "Apis").then_some(symbol))
            else {
                continue;
            };
            self.exports.insert(Export {
                full_name: format!("{ns}.{name}"),
                api_surface: "win32",
                symbol: symbol.clone(),
                module: module.clone(),
                status: "safe_complete",
            });
        }
    }

    fn examples(&self) -> serde_json::Value {
        let Some(export) = self.exports.first() else {
            return json!({});
        };
        let Export { module, symbol, .. } = export;
        if self.python_package.is_some() {
            return json!({"python": format!("from {module} import {symbol}")});
        }
        let source = json!(format!("./{module}"));
        let cjs = match self.format {
            javascript::JavaScriptModuleFormat::Cjs => {
                format!("const {{ {symbol} }} = require({source});")
            }
            javascript::JavaScriptModuleFormat::Esm => {
                format!("import({source}).then(({{ {symbol} }}) => console.log({symbol}));")
            }
        };
        json!({"esm": format!("import {{ {symbol} }} from {source};"), "cjs": cjs})
    }

    fn serialize(
        &mut self,
        tx: &OutputTransaction,
        wheel: Option<&Path>,
    ) -> Result<String, String> {
        let view = tx.view();
        let mut files = tx.generated_files.as_ref().unwrap().write().unwrap();
        files.retain(|name| view.is_file(name));
        let py = self.python_package.is_some();
        let mut namespaces = BTreeMap::<String, BTreeMap<&str, String>>::new();
        let mut python_exports = BTreeMap::<String, Vec<String>>::new();
        if py {
            // Python projections import additional helpers depending on the selected types.
            for path in files
                .iter()
                .filter(|p| p.ends_with(".py") || p.ends_with(".pyi"))
            {
                let source = view.read_to_string(path).map_err(|e| e.to_string())?;
                // Namespace indexes record public symbols, unlike the imports
                // inside a type implementation, which are its dependencies.
                if let Some(directory) = path.strip_suffix("/__init__.py") {
                    for (_, module, symbol) in source.lines().filter_map(parse_python_lazy_export) {
                        if let Some(stem) = module.strip_prefix('.').filter(|s| !s.contains('.')) {
                            python_exports
                                .entry(format!("{directory}/{stem}.py"))
                                .or_default()
                                .push(symbol);
                        }
                    }
                }
                for line in source.lines() {
                    let line = line.trim_start();
                    if let Some(module) = line
                        .strip_prefix("from dynwinrt.")
                        .or_else(|| line.strip_prefix("import dynwinrt."))
                        .and_then(|rest| rest.split_whitespace().next())
                    {
                        self.subpaths.insert(module.to_owned());
                    }
                }
            }
        }
        let mut verified = BTreeSet::new();
        for mut export in std::mem::take(&mut self.exports) {
            let (ns, _) = export.full_name.rsplit_once('.').unwrap();
            let entry = if py {
                if export.api_surface == "winrt" {
                    let path = format!("src/{}.py", export.module.replace('.', "/"));
                    if !files.contains(&path) {
                        continue;
                    }
                    let Some(symbols) = python_exports.get(&path) else {
                        continue;
                    };
                    if !symbols.contains(&export.symbol) {
                        let Some(first) = symbols
                            .iter()
                            .find(|name| name.ends_with("Create"))
                            .or_else(|| symbols.first())
                        else {
                            continue;
                        };
                        export.symbol = first.clone();
                    }
                }
                export.module.rsplit_once('.').unwrap().0.to_owned()
            } else {
                match export.api_surface {
                    "winrt" => "index.js".into(),
                    "win32" => export.module.replace("/Apis.js", "/index.js"),
                    _ if export.status == "unsafe_companion_only" => "com/unsafe/index.js".into(),
                    _ => "com/index.js".into(),
                }
            };
            let bucket = match (export.api_surface, export.status) {
                ("com", "unsafe_companion_only") => "comUnsafe",
                (surface, _) => surface,
            };
            namespaces
                .entry(ns.to_owned())
                .or_default()
                .insert(bucket, entry);
            verified.insert(export);
        }
        self.exports = verified;
        let base = if self.has_winrt {
            self.python_package
                .as_ref()
                .map_or_else(String::new, |pkg| format!("src/{pkg}/"))
        } else if self.exports.iter().any(|e| e.api_surface == "com") {
            if self
                .exports
                .iter()
                .any(|e| e.api_surface == "com" && e.status == "safe_complete")
            {
                "com/".into()
            } else {
                "com/unsafe/".into()
            }
        } else {
            "win32/".into()
        };
        let root = format!("{base}{}", if py { "__init__.py" } else { "index.js" });
        let types = format!("{base}{}", if py { "__init__.pyi" } else { "index.d.ts" });
        let contract = match &self.python_package {
            Some(_) => {
                json!({"package":self.runtime_package,"abiVersion":package::PYTHON_RUNTIME_ABI_VERSION,
                "requiredSubpaths":self.subpaths})
            }
            None => {
                json!({"package":self.runtime_package,"supportVersion":javascript::lifetime::WINRT_SUPPORT_VERSION,
                "requiredSubpaths":self.subpaths})
            }
        };
        let wheel = wheel
            .filter(|_| !self.preview)
            .and_then(Path::file_name)
            .map(|name| self.output_dir.join("dist").join(name));
        let mut value = json!({
            "schemaVersion":1, "command":"generate", "status":"ok", "dryRun":self.preview,
            "lang":if py {"py"} else {"js"}, "moduleFormat":(!py).then_some(self.format.as_str()),
            "runtimeClasses":(!py).then_some(self.classes.as_str()), "outputDir":self.output_dir,
            "runtimeContract":contract, "entrypoints":{"root":files.contains(&root).then_some(root),"types":files.contains(&types).then_some(types),"namespaces":namespaces},
            "exports":self.exports, "importExamples":self.examples(), "generatedFileCount":files.len(),
            "wheelPath":wheel, "warnings":self.warnings,
        });
        if self.verbose {
            value["generatedFiles"] = json!(&*files);
        }
        Ok(format!("{value}\n"))
    }
}

fn validate_manifest(path: &Path, output: &Path) -> Result<PathBuf, String> {
    let path = std::path::absolute(path).map_err(|e| format!("Invalid --manifest path: {e}"))?;
    let resolved = resolved_output_dir(&path, Path::new(""))?;
    if resolved
        .ancestors()
        .any(|ancestor| paths_match_for_host(ancestor, output))
    {
        return Err("--manifest must be outside the managed --output directory".into());
    }
    if let Ok(meta) = fs::symlink_metadata(&path)
        && (!meta.is_file() || is_link_or_reparse_point(&meta))
    {
        return Err("--manifest must refer to a regular file".into());
    }
    if !path.parent().is_some_and(Path::is_dir) {
        return Err("--manifest parent directory must exist".into());
    }
    Ok(path)
}

pub(crate) fn finish(
    receipt: Option<Receipt>,
    tx: Option<OutputTransaction>,
    wheel: Option<&Path>,
) -> Result<(), String> {
    let Some(tx) = tx else { return Ok(()) };
    let Some(mut receipt) = receipt else {
        return tx.commit();
    };
    let bytes = receipt.serialize(&tx, wheel)?;
    if let Some(path) = &receipt.manifest {
        let pending = path.with_file_name(format!(".dynwinrt-receipt-{}", tx.nonce));
        let mut file =
            fs::File::create_new(&pending).map_err(|e| format!("Cannot stage --manifest: {e}"))?;
        let result = (|| {
            file.write_all(bytes.as_bytes())
                .map_err(|e| format!("Cannot write --manifest: {e}"))?;
            drop(file);
            tx.commit()?;
            fs::rename(&pending, path).map_err(|e| format!("Cannot publish --manifest: {e}"))
        })();
        if result.is_err() {
            let _ = fs::remove_file(pending);
        }
        result?;
    } else if !receipt.preview {
        tx.commit()?;
    }
    if JSON_STDOUT.load(Ordering::Relaxed) {
        print!("{bytes}");
    }
    Ok(())
}
