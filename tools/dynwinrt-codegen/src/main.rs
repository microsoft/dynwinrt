// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

mod native_dll_output;
mod python_output_paths;
mod python_wheel;
mod win32_census;
mod win32_output;
mod winappsdk_output;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::hash::{BuildHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};

use dynwinrt_codegen::codegen::com;
use dynwinrt_codegen::codegen::javascript;
use dynwinrt_codegen::codegen::package;
use dynwinrt_codegen::codegen::python;
use dynwinrt_codegen::codegen::typescript;
use dynwinrt_codegen::codegen::win32;
use dynwinrt_codegen::codegen::winrt::extensions::winui;
use dynwinrt_codegen::codegen::{project, render_dts, render_js};
use dynwinrt_codegen::com_metadata;
use dynwinrt_codegen::meta;
use dynwinrt_codegen::types::{TypeIdentity, TypeIdentityKind, TypeMeta};
use dynwinrt_codegen::xml_doc::DocTable;

#[derive(Parser)]
#[command(name = "dynwinrt-codegen")]
#[command(about = "Generate typed language bindings from Windows metadata (.winmd) files")]
#[command(
    long_about = "dynwinrt-codegen reads .winmd metadata and generates typed bindings\n\
    for dynamic Windows API invocation. JavaScript and TypeScript output uses\n\
    @microsoft/dynwinrt; Python output uses dynwinrt. Supported Classic COM APIs\n\
    from Windows.Win32 metadata are available for JavaScript and TypeScript.\n\
    An initial contract-audited flat Win32 slice emits isolated JavaScript bindings.\n\n\
    It auto-detects Windows SDK metadata and discovers sibling .winmd files\n\
    in the same directory, so you typically only need to point at one file."
)]
#[command(after_help = "\x1b[1mExamples:\x1b[0m\n\
    # Generate all namespaces from a WinAppSDK metadata folder\n\
    dynwinrt-codegen generate --folder C:\\Users\\you\\.winapp\\packages\\Microsoft.WindowsAppSDK.AI.1.8.39\\metadata\n\n\
    # Generate a single namespace (siblings auto-discovered)\n\
    dynwinrt-codegen generate --winmd path\\to\\Microsoft.Windows.AI.Imaging.winmd --namespace Microsoft.Windows.AI.Imaging\n\n\
    # Generate a single class\n\
    dynwinrt-codegen generate --namespace Windows.Foundation --class-name Uri\n\n\
    # Custom output directory\n\
    dynwinrt-codegen generate --folder path\\to\\metadata --output ./src/generated")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

fn worker_count(task_count: usize) -> usize {
    if task_count <= 1 {
        return 1;
    }
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    cpus.min(task_count)
}

fn parallel_map_indexed_with_init<T: Sync, R: Send, I, F>(
    items: &[T],
    init_thread: I,
    f: F,
) -> Vec<R>
where
    I: Fn() + Sync,
    F: Fn(&T) -> R + Sync,
{
    let workers = worker_count(items.len());
    if workers <= 1 {
        init_thread();
        return items.iter().map(&f).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let batches: Vec<Vec<(usize, R)>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let next = &next;
            let init_thread = &init_thread;
            let f = &f;
            handles.push(scope.spawn(move || {
                init_thread();
                let mut local = Vec::new();
                loop {
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    if idx >= items.len() {
                        break;
                    }
                    local.push((idx, f(&items[idx])));
                }
                local
            }));
        }
        handles
            .into_iter()
            .map(|handle| handle.join().expect("codegen worker thread panicked"))
            .collect()
    });
    let mut ordered: Vec<Option<R>> = (0..items.len()).map(|_| None).collect();
    for batch in batches {
        for (idx, value) in batch {
            ordered[idx] = Some(value);
        }
    }
    ordered
        .into_iter()
        .map(|item| item.expect("every parallel work item must produce a result"))
        .collect()
}

fn parallel_map_indexed<T: Sync, R: Send, F>(items: &[T], f: F) -> Vec<R>
where
    F: Fn(&T) -> R + Sync,
{
    parallel_map_indexed_with_init(items, || {}, f)
}

fn resolve_dependencies_for_lang_with_session(
    session: Option<&meta::MetadataSession>,
    winmd: &str,
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
    structs: &[TypeMeta],
    lang: &str,
) -> meta::ResolvedDeps {
    if let Some(session) = session {
        if lang == "py" {
            session.resolve_python_dependencies_with_structs(classes, interfaces, enums, structs)
        } else {
            javascript::resolve_dependencies_with_structs_session(
                session, classes, interfaces, enums, structs,
            )
        }
    } else if lang == "py" {
        meta::resolve_python_dependencies_with_structs(winmd, classes, interfaces, enums, structs)
    } else {
        javascript::resolve_dependencies_with_structs(winmd, classes, interfaces, enums, structs)
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Print supported machine-readable capabilities, one per line.
    Capabilities,

    /// Measure complete safe Classic COM interface generation.
    ComCensus {
        /// Path(s) to Windows.Win32.winmd metadata, separated by ';'.
        #[arg(long, value_name = "PATH")]
        winmd: String,

        /// Emit one machine-readable JSON object.
        #[arg(long)]
        json: bool,
    },

    /// Measure complete flat Win32 generation from native metadata and contracts.
    Win32Census {
        #[arg(long, value_name = "PATH")]
        winmd: String,

        #[arg(long)]
        json: bool,
    },

    /// Generate exact per-target Classic COM raw/type capability reports.
    ComCapabilityCensus {
        /// Path to Microsoft Windows.Win32.winmd 71.0.14-preview.
        #[arg(long, value_name = "PATH")]
        winmd: String,

        /// Directory receiving deterministic JSON, CSV, and Markdown reports.
        #[arg(long, value_name = "DIR")]
        output_dir: String,

        /// Also emit large JSON duplicates of interface/type/shape CSV datasets.
        #[arg(long)]
        large_json: bool,
    },

    /// Generate bindings from .winmd files
    #[command(
        long_about = "Parse .winmd metadata and generate typed binding files.\n\n\
        By default (`--lang js`) the tool emits CommonJS JavaScript (`.js`), ESM\n\
        facades (`.mjs`), and matching ambient TypeScript declarations (`.d.ts`) —\n\
        no TypeScript compiler or SWC step is involved.\n\n\
        The tool automatically:\n\
        - Detects Windows.winmd from the Windows SDK install path\n\
        - Discovers sibling .winmd files in the same directory as --winmd\n\
        - Resolves transitive type dependencies across namespaces\n\
        - Filters out Windows.* system namespaces when --namespace is omitted"
    )]
    Generate {
        /// Path(s) to .winmd metadata files, separated by ';'.
        /// Sibling .winmd files in the same directory are auto-discovered.
        /// If omitted, auto-detects Windows.winmd from Windows SDK.
        #[arg(long, value_name = "PATH")]
        winmd: Option<String>,

        /// File containing newline-separated .winmd paths to emit (one path per line).
        /// Equivalent to --winmd but read from a file, avoiding command-line length
        /// limits when many winmds are involved. Blank lines and '#' comments are ignored.
        #[arg(long = "winmd-list", value_name = "FILE")]
        winmd_list: Option<String>,

        /// Directory containing .winmd files.
        /// All .winmd files in this directory will be loaded.
        /// When --namespace is omitted, generates all non-Windows namespaces.
        #[arg(long, value_name = "DIR")]
        folder: Option<String>,

        /// Generate only this namespace (e.g. "Microsoft.Windows.AI.Imaging").
        /// If omitted, generates all non-Windows namespaces found in the winmd files.
        #[arg(long, value_name = "NS")]
        namespace: Option<String>,

        /// Generate specific classes, public interfaces, or non-generic WinRT delegates,
        /// comma-separated.
        /// Names may be qualified, or unqualified when --namespace is supplied.
        /// E.g. --class-name Uri or --class-name Windows.Foundation.Uri
        #[arg(long, name = "class", value_name = "NAME")]
        class_name: Option<String>,

        /// Additional .winmd files for type resolution only (no code generated).
        /// Paths separated by ';'. Sibling .winmd files are NOT auto-discovered.
        #[arg(long = "ref", value_name = "PATH")]
        ref_winmd: Option<String>,

        /// File containing newline-separated .winmd paths for type resolution only
        /// (no code generated). Equivalent to --ref but read from a file. Merged with
        /// --ref when both are given. Blank lines and '#' comments are ignored.
        #[arg(long = "ref-list", value_name = "FILE")]
        ref_list: Option<String>,

        /// Target language. `js` emits .js + .d.ts (recommended for Node consumers).
        /// `py` emits .py + .pyi and a py.typed marker.
        #[arg(long, default_value = "js", value_parser = ["js", "py"])]
        lang: String,

        /// Dedicated codegen-owned output directory.
        /// For Python, this is the installable project root; package sources are in src/<import_name>.
        /// Existing contents may be replaced or removed; do not store handwritten files here.
        #[arg(long, default_value = "./generated", value_name = "DIR")]
        output: String,

        /// Custom import name for the dynwinrt runtime package in generated JS/TS files.
        /// Defaults to "@microsoft/dynwinrt".
        /// Bootstrap bundling requires an npm package name, not a file path or package subpath.
        #[arg(long, default_value = "@microsoft/dynwinrt", value_name = "NAME")]
        import_name: String,

        /// Validate metadata and resolve dependencies without writing files
        #[arg(long)]
        dry_run: bool,

        /// Emit Python type stubs (the default for --lang py; retained for compatibility).
        #[arg(long, conflicts_with = "no_pyi")]
        pyi: bool,

        /// Skip .pyi type stubs and the py.typed marker (requires --lang py).
        #[arg(long, conflicts_with = "pyi")]
        no_pyi: bool,

        /// Emit a ready-to-install PEP 427 .whl archive under <output>/dist/ (requires --lang py).
        #[arg(long)]
        emit_wheel: bool,

        /// Stable Windows App SDK product MAJOR.MINOR for an explicit initializer configuration.
        /// For example, 2.5, not a full NuGet servicing version.
        #[arg(
            long,
            value_name = "MAJOR.MINOR",
            requires = "winappsdk_bootstrap_path"
        )]
        winappsdk_version: Option<String>,

        /// Bootstrap DLL file or directory to search recursively; repeat for multiple inputs.
        /// Directories match Microsoft.WindowsAppRuntime.Bootstrap.dll; architecture comes from PE.
        #[arg(
            long,
            value_name = "PATH",
            num_args = 1,
            requires = "winappsdk_version"
        )]
        winappsdk_bootstrap_path: Vec<String>,

        /// Third-party WinRT component DLL file or directory to bundle in generated
        /// JavaScript or Python packages; repeat for multiple inputs. Architecture
        /// (x64/arm64) comes from each PE.
        #[arg(long = "native-dll-path", value_name = "PATH", num_args = 1)]
        native_dll_path: Vec<String>,
    },
}

const COM_MANIFEST_FILE: &str = ".dynwinrt-com-manifest.json";
const COM_MANIFEST_VERSION: u32 = 5;

#[derive(Debug, Default, Deserialize, Serialize)]
struct ComGenerationManifest {
    version: u32,
    roots: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Debug)]
struct ComManifestUpdate {
    manifest: ComGenerationManifest,
    stale_files: BTreeSet<String>,
}

struct PlannedComRoot {
    root: String,
    name: String,
    files: Vec<(String, String)>,
    unsafe_support: Option<com::UnsafeInterfaceSupport>,
    summary: Option<(usize, usize, usize)>,
    no_callable_error: Option<String>,
}

fn collect_planned_com_files(
    generated: &[PlannedComRoot],
) -> Result<(BTreeMap<String, String>, BTreeMap<String, BTreeSet<String>>), String> {
    let mut planned_files = BTreeMap::new();
    let mut root_files = BTreeMap::new();
    for output in generated {
        root_files.entry(output.root.clone()).or_default();
        for (file_name, content) in &output.files {
            root_files
                .entry(output.root.clone())
                .or_insert_with(BTreeSet::new)
                .insert(file_name.clone());
            insert_planned_com_file(&mut planned_files, file_name.clone(), content.clone())?;
        }
    }
    Ok((planned_files, root_files))
}

fn insert_planned_com_file(
    planned_files: &mut BTreeMap<String, String>,
    file_name: String,
    content: String,
) -> Result<(), String> {
    let key = com::windows_relative_path_key(&file_name)?;
    for (existing_path, existing_content) in planned_files.iter() {
        if com::windows_relative_path_key(existing_path)? != key {
            continue;
        }
        if existing_path != &file_name {
            return Err(format!(
                "Classic-COM paths `{existing_path}` and `{file_name}` collide on \
                 case-insensitive Windows path key `{key}`"
            ));
        }
        if existing_content != &content {
            return Err(format!(
                "Classic-COM generation produced conflicting `{file_name}` outputs across roots; \
                 only byte-identical shared files may have multiple owners"
            ));
        }
        return Ok(());
    }
    planned_files.insert(file_name, content);
    Ok(())
}

#[derive(Debug, Serialize)]
struct ComCensusResult {
    metadata: String,
    eligible_interfaces: usize,
    complete_interfaces: usize,
    incomplete_interfaces: usize,
    coverage_percent: f64,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {}", e);
        std::process::exit(1);
    }
}

fn run_com_census(winmd: &str, json: bool) -> Result<(), String> {
    let interfaces = com_metadata::parse_all_com_interfaces(winmd)
        .ok_or_else(|| format!("Failed to load Classic COM metadata from {winmd}"))?;
    let eligible = interfaces
        .into_iter()
        .filter(|interface| {
            (interface.is_iunknown_rooted || interface.interface.name.ends_with("Interop"))
                && !(interface.interface.namespace == "Windows.Win32.UI.Controls.RichEdit"
                    && interface.interface.name == "ITextHost2")
        })
        .collect::<Vec<_>>();
    let complete = eligible
        .iter()
        .filter(|interface| com::generate_complete_com_interface_files(interface, winmd).is_ok())
        .count();
    let result = ComCensusResult {
        metadata: winmd.to_string(),
        eligible_interfaces: eligible.len(),
        complete_interfaces: complete,
        incomplete_interfaces: eligible.len() - complete,
        coverage_percent: if eligible.is_empty() {
            0.0
        } else {
            complete as f64 * 100.0 / eligible.len() as f64
        },
    };
    if json {
        println!(
            "{}",
            serde_json::to_string(&result)
                .map_err(|error| format!("Failed to serialize COM census: {error}"))?
        );
    } else {
        println!(
            "Classic COM complete interfaces: {}/{} ({:.6}%)",
            result.complete_interfaces, result.eligible_interfaces, result.coverage_percent
        );
    }
    Ok(())
}

fn parse_class_requests(
    class_names: &str,
    default_namespace: Option<&str>,
) -> Result<Vec<(String, String)>, String> {
    class_names
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| {
            if let Some((namespace, class_name)) = name.rsplit_once('.') {
                if namespace.is_empty() || class_name.is_empty() {
                    return Err(format!("Invalid qualified class name: {name}"));
                }
                return Ok((namespace.to_string(), class_name.to_string()));
            }

            let namespace = default_namespace.ok_or_else(|| {
                format!(
                    "--namespace is required for unqualified class name `{name}`; \
                     alternatively pass its fully qualified metadata name"
                )
            })?;
            Ok((namespace.to_string(), name.to_string()))
        })
        .collect()
}

fn run() -> Result<(), String> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Capabilities => {
            print_capabilities();
        }
        Commands::ComCensus { winmd, json } => {
            run_com_census(&winmd, json)?;
        }
        Commands::Win32Census { winmd, json } => {
            win32_census::run(&winmd, json)?;
        }
        Commands::ComCapabilityCensus {
            winmd,
            output_dir,
            large_json,
        } => {
            let report = com::capability::generate_capability_report(
                Path::new(&winmd),
                Path::new(&output_dir),
                large_json,
            )?;
            println!(
                "{}",
                serde_json::to_string(&report.summary).map_err(|error| format!(
                    "Failed to serialize COM capability summary: {error}"
                ))?
            );
        }
        Commands::Generate {
            winmd,
            winmd_list,
            folder,
            namespace,
            class_name,
            ref_winmd,
            ref_list,
            lang,
            output,
            import_name,
            dry_run,
            pyi,
            no_pyi,
            emit_wheel,
            winappsdk_version,
            winappsdk_bootstrap_path,
            native_dll_path,
        } => {
            if lang != "py" && (pyi || no_pyi) {
                return Err("--pyi and --no-pyi require --lang py".into());
            }
            if lang != "py" && emit_wheel {
                return Err("--emit-wheel requires --lang py".into());
            }
            let pyi = lang == "py" && !no_pyi;
            let bootstrap_inputs = winappsdk_output::parse_inputs(
                winappsdk_version.as_deref(),
                &winappsdk_bootstrap_path,
            )?;
            let native_dll_inputs = native_dll_output::parse_inputs(&native_dll_path)?;
            // Collect winmd paths from --folder and/or --winmd
            let mut winmd_parts: Vec<String> = Vec::new();

            if let Some(ref dir) = folder {
                let dir_path = Path::new(dir);
                if !dir_path.is_dir() {
                    return Err(format!("--folder path is not a directory: {}", dir));
                }
                let entries = fs::read_dir(dir_path)
                    .map_err(|error| format!("Failed to read --folder '{}': {error}", dir))?;
                let mut folder_paths = entries
                    .map(|entry| {
                        entry
                            .map(|entry| entry.path())
                            .map_err(|error| format!("Failed to read --folder entry: {error}"))
                    })
                    .collect::<Result<Vec<_>, String>>()?
                    .into_iter()
                    .filter(|path| {
                        path.extension()
                            .map_or(false, |ext| ext.eq_ignore_ascii_case("winmd"))
                    })
                    .collect::<Vec<_>>();
                folder_paths.sort_by(|left, right| {
                    let left = left.to_string_lossy();
                    let right = right.to_string_lossy();
                    left.to_ascii_lowercase()
                        .cmp(&right.to_ascii_lowercase())
                        .then_with(|| left.cmp(&right))
                });
                if folder_paths.is_empty() {
                    return Err(format!("No .winmd files found in folder: {}", dir));
                }
                for path in folder_paths {
                    eprintln!("Loading winmd from folder: {}", path.display());
                    winmd_parts.push(path.to_string_lossy().to_string());
                }
            }

            if let Some(ref w) = winmd {
                winmd_parts.extend(w.split(';').filter(|s| !s.is_empty()).map(String::from));
            }

            if let Some(ref lf) = winmd_list {
                winmd_parts.extend(read_path_list_file(lf)?);
            }

            // Collect ref winmd paths from --ref and --ref-list.
            let mut ref_paths: Vec<String> = Vec::new();
            if let Some(ref r) = ref_winmd {
                ref_paths.extend(r.split(';').filter(|s| !s.is_empty()).map(String::from));
            }
            if let Some(ref lf) = ref_list {
                ref_paths.extend(read_path_list_file(lf)?);
            }

            validate_winmd_paths(&winmd_parts, "winmd")?;
            validate_winmd_paths(&ref_paths, "ref")?;

            let winmd_namespaces = list_namespaces_for_paths(&winmd_parts);
            let ref_namespaces_vec = list_namespaces_for_paths(&ref_paths);

            // Auto-detect Windows SDK metadata only as a fallback. Integrators can
            // pass explicit Windows.* metadata (for example SDK.CPP split winmds)
            // via --ref/--ref-list to keep generation tied to a restored SDK version.
            let has_explicit_windows_metadata = has_windows_namespace(&winmd_namespaces)
                || has_windows_namespace(&ref_namespaces_vec);
            if !has_explicit_windows_metadata {
                if let Some(sdk_winmd) = find_windows_sdk_winmd() {
                    eprintln!("Auto-detected Windows SDK metadata: {}", sdk_winmd);
                    eprintln!(
                        "For reproducible generation, pass Windows SDK metadata via --ref or --ref-list."
                    );
                    winmd_parts.push(sdk_winmd);
                } else if folder.is_none() && winmd.is_none() && winmd_list.is_none() {
                    return Err(
                        "Could not auto-detect Windows.winmd. Please provide --winmd or --folder."
                            .into(),
                    );
                }
            }

            // Ref namespaces are excluded from generation and ref paths are appended
            // to the loaded metadata set for type resolution.
            let ref_namespaces: HashSet<String> = if !ref_paths.is_empty() {
                winmd_parts.extend(ref_paths.iter().cloned());
                ref_namespaces_vec.into_iter().collect()
            } else {
                HashSet::new()
            };

            let winmd_joined = winmd_parts.join(";");

            // Auto-discover sibling .winmd files in the same directories
            let winmd = meta::expand_winmd_paths(&winmd_joined);
            let metadata_session = meta::MetadataSession::open(&winmd);
            let mut win32_type_index = win32::FlatFunctionIndex::new(&winmd);

            // Build XML doc table from sibling .xml files of each winmd.
            let expanded_parts: Vec<String> = winmd
                .split(';')
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            let mut doc_table = DocTable::load_from_winmd_paths(&expanded_parts);
            // Load built-in docs as fallback (sibling .xml takes priority).
            doc_table.load_builtin_docs();

            if output.trim().is_empty() {
                return Err("JavaScript/Python output directory cannot be empty.".into());
            }
            let final_output_dir = Path::new(&output);
            let output_contains_cwd = output_contains_current_directory(final_output_dir)?;
            if matches!(lang.as_str(), "js" | "py") && !dry_run && output_contains_cwd {
                return Err(format!(
                    "Generated output directory '{}' contains the current working directory. \
                     Choose a dedicated child or sibling output directory so generation can be \
                     committed atomically.",
                    final_output_dir.display()
                ));
            }
            let mut output_transaction =
                if matches!(lang.as_str(), "js" | "py") && !dry_run && !output_contains_cwd {
                    Some(if lang == "py" {
                        OutputTransaction::begin_with_preflight(
                            final_output_dir,
                            validate_python_generator_version,
                        )?
                    } else {
                        OutputTransaction::begin(final_output_dir)?
                    })
                } else {
                    None
                };
            if lang == "py" && dry_run {
                validate_python_generator_version(final_output_dir)?;
            }
            let effective_output_dir = output_transaction
                .as_ref()
                .map(|transaction| transaction.stage_dir().to_path_buf())
                .unwrap_or_else(|| final_output_dir.to_path_buf());
            let output_dir = effective_output_dir.as_path();
            if lang == "py" && !dry_run {
                prepare_python_output_layout(output_dir, final_output_dir)?;
            }
            let bootstrap = winappsdk_output::prepare(
                output_dir,
                &lang,
                if lang == "py" {
                    "dynwinrt"
                } else {
                    &import_name
                },
                bootstrap_inputs,
            )?;
            let native_dlls = native_dll_output::prepare(
                output_dir,
                &lang,
                if lang == "py" {
                    "dynwinrt"
                } else {
                    &import_name
                },
                native_dll_inputs,
            )?;
            if let (Some(bootstrap_bundle), Some(native_bundle)) = (&bootstrap, &native_dlls)
                && bootstrap_bundle
                    .architectures()
                    .is_disjoint(&native_bundle.architectures())
            {
                return Err(
                    "Windows App SDK Bootstrap DLLs and --native-dll-path DLLs share no common target architecture (x64/arm64). Supply matching architectures for both bundles."
                        .into(),
                );
            }
            if lang == "js" {
                project::set_import_name(&import_name);
            }
            if !dry_run {
                fs::create_dir_all(output_dir).map_err(|e| {
                    format!("Failed to create output directory '{}': {}", output, e)
                })?;
                if bootstrap.is_some() && lang == "js" {
                    win32_output::wire_winappsdk_registration(output_dir)?;
                    winappsdk_output::wire_existing_com_files(output_dir)?;
                }
            }
            if lang == "py" && !dry_run && !pyi && class_name.is_some() {
                remove_all_generated_python_stubs(output_dir)?;
            }

            let mut python_namespace_summary = None;
            if let Some(ref cls_arg) = class_name {
                let class_requests = parse_class_requests(cls_arg, namespace.as_deref())?;

                // Partition the native domains before language projection.
                let mut classes = Vec::new();
                let mut win32_namespaces = BTreeSet::new();
                let mut requested_winrt_interfaces = Vec::new();
                let mut requested_winrt_structs = Vec::new();
                let mut com_interfaces: Vec<com_metadata::ComInterfaceMeta> = Vec::new();
                let mut com_coclasses: Vec<com_metadata::ComCoclassMeta> = Vec::new();
                let mut native_audio_completion = false;
                for (ns, cls) in &class_requests {
                    if ns.starts_with("Windows.Win32.")
                        && win32_type_index.has_flat_functions(ns, cls)?
                    {
                        if cls != "Apis" {
                            return Err(format!(
                                "Flat Win32 generation currently supports Apis containers, not {ns}.{cls}"
                            ));
                        }
                        win32_namespaces.insert(ns.clone());
                        continue;
                    }
                    if ns == com_metadata::completion::AUDIO_NAMESPACE
                        && cls == com_metadata::completion::AUDIO_EXPORT
                    {
                        native_audio_completion = true;
                        continue;
                    }
                    let com_iface_opt = if let Some(session) = metadata_session.as_ref() {
                        com_metadata::parse_com_interface_with_session(session, ns, cls)
                    } else {
                        com_metadata::parse_com_interface(&winmd, ns, cls)
                    };
                    if let Some(com_iface) = com_iface_opt {
                        // Route through classic-COM path when:
                        //   1) The interface is IUnknown-rooted (base +3), OR
                        //   2) It is a `*Interop` bridge (name ends with "Interop") — even
                        //      if IInspectable-rooted (base +6), because the emitter
                        //      handles that via `registerInterface`.
                        if com_iface.is_iunknown_rooted || cls.ends_with("Interop") {
                            com_interfaces.push(com_iface);
                            continue;
                        }
                        // Public IInspectable-rooted interfaces use the WinRT projection
                        // pipeline directly. `parse_class` intentionally accepts a raw
                        // TypeDef and cannot distinguish this case on its own.
                        let is_runtime_class = if let Some(session) = metadata_session.as_ref() {
                            session.is_runtime_class(ns, cls)
                        } else {
                            meta::parse_namespace(&winmd, ns)
                                .iter()
                                .any(|class| class.name == cls.as_str())
                        };
                        if !is_runtime_class {
                            let iface_opt = if let Some(session) = metadata_session.as_ref() {
                                session.parse_public_interface(ns, cls)
                            } else {
                                meta::parse_public_interface(&winmd, ns, cls)
                            };
                            if let Some(interface) = iface_opt {
                                requested_winrt_interfaces.push(interface);
                                continue;
                            }
                            return Err(format!(
                                "{}.{} is an exclusive IInspectable interface, not a public runtime \
                                 class or standalone WinRT interface.",
                                ns, cls
                            ));
                        }
                    }
                    let coclass_opt = if let Some(session) = metadata_session.as_ref() {
                        com_metadata::parse_com_coclass_with_session(session, ns, cls)?
                    } else {
                        com_metadata::parse_com_coclass(&winmd, ns, cls)?
                    };
                    if let Some(coclass) = coclass_opt {
                        com_coclasses.push(coclass);
                        continue;
                    }
                    let delegate_opt = if let Some(session) = metadata_session.as_ref() {
                        session.parse_delegate(ns, cls)?
                    } else {
                        meta::parse_delegate(&winmd, ns, cls)?
                    };
                    if let Some(delegate) = delegate_opt {
                        requested_winrt_interfaces.push(delegate);
                        continue;
                    }
                    let public_iface_opt = if let Some(session) = metadata_session.as_ref() {
                        session.parse_public_interface(ns, cls)
                    } else {
                        meta::parse_public_interface(&winmd, ns, cls)
                    };
                    if let Some(interface) = public_iface_opt {
                        requested_winrt_interfaces.push(interface);
                        continue;
                    }
                    let struct_opt = if let Some(session) = metadata_session.as_ref() {
                        session.parse_struct(ns, cls)
                    } else {
                        meta::parse_struct(&winmd, ns, cls)
                    };
                    if let Some(structure) = struct_opt {
                        requested_winrt_structs.push(structure);
                        continue;
                    }
                    let parsed_class = if let Some(session) = metadata_session.as_ref() {
                        session.parse_class(ns, cls)
                    } else {
                        meta::parse_class(&winmd, ns, cls)
                    };
                    match parsed_class {
                        Some(mut c) => {
                            doc_table.apply_to_class(&mut c);
                            classes.push(c);
                        }
                        None => {
                            return Err(format!("Class {}.{} not found in {}", ns, cls, winmd));
                        }
                    }
                }
                if !win32_namespaces.is_empty() {
                    if lang != "js" {
                        return Err(format!(
                            "--lang {lang} is not supported for flat Win32 DLL exports; use --lang js"
                        ));
                    }
                    let win32_only = classes.is_empty()
                        && requested_winrt_interfaces.is_empty()
                        && requested_winrt_structs.is_empty()
                        && com_interfaces.is_empty()
                        && com_coclasses.is_empty()
                        && !native_audio_completion;
                    if win32_only
                        && (!native_dll_path.is_empty()
                            || (native_dlls.is_some() && !output_dir.join("index.js").is_file()))
                    {
                        return Err(
                            "--native-dll-path bundles regfree WinRT component DLLs and requires \
                             WinRT output; it is not supported for Classic COM-only or flat \
                             Win32-only generation."
                                .into(),
                        );
                    }
                    win32_output::generate(
                        output_dir,
                        &winmd,
                        &win32_namespaces,
                        &import_name,
                        dry_run,
                        bootstrap.is_some(),
                    )?;
                    if win32_only {
                        if !dry_run {
                            if let Some(bootstrap) = bootstrap {
                                bootstrap.write(output_dir, pyi)?;
                            }
                            if let Some(native_dlls) = native_dlls {
                                native_dlls.write(output_dir, pyi)?;
                            }
                        }
                        if let Some(transaction) = output_transaction.take() {
                            transaction.commit()?;
                        }
                        return Ok(());
                    }
                }
                // Fail loud: classic-COM codegen only emits `.js` + `.d.ts`
                // today. If the user asked for a different language
                // (e.g. `--lang py`) but any of the requested `--class-name`
                // inputs resolved to a classic-COM interface, silently writing
                // JS files into a Python output directory would produce the
                // wrong artifact types with no diagnostic. Reject the
                // combination up front.
                if lang != "js"
                    && (!com_interfaces.is_empty()
                        || !com_coclasses.is_empty()
                        || native_audio_completion)
                {
                    let mut offenders: Vec<String> = Vec::new();
                    if native_audio_completion {
                        offenders.push("Windows.Win32.Media.Audio.ActivateAudioInterfaceAsync (native COM completion)".into());
                    }
                    for ci in &com_interfaces {
                        offenders.push(format!(
                            "{}.{} (classic-COM interface)",
                            ci.interface.namespace, ci.interface.name
                        ));
                    }
                    for coclass in &com_coclasses {
                        offenders.push(format!(
                            "{}.{} (classic-COM coclass)",
                            coclass.namespace, coclass.name
                        ));
                    }
                    return Err(format!(
                        "`--lang {}` is not supported for classic-COM interfaces \
                         (they emit only `.js` + `.d.ts` today). \
                         Offending inputs: {}. Re-run with `--lang js`, or split the \
                         invocation so the WinRT classes are generated with `--lang {}` and \
                         the COM classes with `--lang js`.",
                        lang,
                        offenders.join(", "),
                        lang
                    ));
                }

                // Classic COM occupies its own ESM subpackage so its symbols
                // cannot collide with or leak into the WinRT root barrel.
                if !com_interfaces.is_empty()
                    || !com_coclasses.is_empty()
                    || native_audio_completion
                {
                    if classes.is_empty()
                        && requested_winrt_interfaces.is_empty()
                        && requested_winrt_structs.is_empty()
                        && (!native_dll_path.is_empty()
                            || (native_dlls.is_some() && !output_dir.join("index.js").is_file()))
                    {
                        return Err(
                            "--native-dll-path bundles regfree WinRT component DLLs and requires \
                             WinRT output; it is not supported for Classic COM-only or flat \
                             Win32-only generation."
                                .into(),
                        );
                    }
                    let com_output_dir = output_dir.join("com");
                    let mut unsafe_metadata = None;

                    // Project every requested COM interface into memory FIRST,
                    // before writing anything. A later interface's projection
                    // failure (e.g. an unsupported native struct) must not
                    // leave an earlier interface's files newly written on
                    // disk — this batch is all-or-nothing. Pre-existing files
                    // from a prior, separate invocation (incremental
                    // generation) are untouched either way, since we never
                    // delete anything here.
                    let mut generated =
                        Vec::with_capacity(com_interfaces.len() + com_coclasses.len());
                    if native_audio_completion {
                        let out = com::generate_audio_completion_files(&winmd)?;
                        let module = com::canonical_module_path(
                            com_metadata::completion::AUDIO_NAMESPACE,
                            com_metadata::completion::AUDIO_EXPORT,
                        )?;
                        let mut files = vec![
                            (format!("{module}.js"), out.js),
                            (format!("{module}.d.ts"), out.dts),
                        ];
                        files.extend(out.extra_files);
                        generated.push(PlannedComRoot {
                            root: "Windows.Win32.Media.Audio.ActivateAudioInterfaceAsync".into(),
                            name: com_metadata::completion::AUDIO_EXPORT.into(),
                            files,
                            unsafe_support: None,
                            summary: None,
                            no_callable_error: None,
                        });
                    }
                    for com_iface in &com_interfaces {
                        let root = format!(
                            "{}.{}",
                            com_iface.interface.namespace, com_iface.interface.name
                        );
                        let name = com_iface.interface.name.clone();
                        match com::generate_com_interface_files(com_iface, &winmd) {
                            Ok(out) => {
                                let module = com::canonical_module_path(
                                    &com_iface.interface.namespace,
                                    &name,
                                )?;
                                let mut files = vec![
                                    (format!("{module}.js"), out.js),
                                    (format!("{module}.d.ts"), out.dts),
                                ];
                                files.extend(out.extra_files);
                                generated.push(PlannedComRoot {
                                    root,
                                    name,
                                    files,
                                    unsafe_support: None,
                                    summary: None,
                                    no_callable_error: None,
                                });
                            }
                            Err(safe_error) => {
                                if unsafe_metadata.is_none() {
                                    unsafe_metadata = Some(
                                        com::capability::metadata_set_identity_for_paths(&winmd)?,
                                    );
                                }
                                let unsafe_output =
                                    com::generate_unsafe_interface_files_with_metadata(
                                        com_iface,
                                        unsafe_metadata.as_ref().unwrap(),
                                    )
                                    .map_err(|error| {
                                        format!(
                                            "Classic-COM unsafe codegen for {name} failed after safe projection failed ({safe_error}): {error}"
                                        )
                                    })?;
                                let files = match (
                                    unsafe_output.js.clone(),
                                    unsafe_output.dts.clone(),
                                ) {
                                    (Some(js), Some(dts)) => vec![
                                        (format!("unsafe/{}.js", unsafe_output.module_path), js),
                                        (format!("unsafe/{}.d.ts", unsafe_output.module_path), dts),
                                    ],
                                    (None, None) => Vec::new(),
                                    _ => {
                                        return Err(format!(
                                            "Classic-COM unsafe codegen for {name} produced an incomplete class"
                                        ));
                                    }
                                };
                                let no_callable_error = (unsafe_output.metadata_complete_methods
                                    + unsafe_output.manual_methods
                                    == 0)
                                    .then(|| {
                                        let reasons = unsafe_output
                                            .support
                                            .methods
                                            .iter()
                                            .flat_map(|method| method.reasons.iter().cloned())
                                            .collect::<BTreeSet<_>>()
                                            .into_iter()
                                            .collect::<Vec<_>>();
                                        format!(
                                            "Classic-COM codegen for {name} emitted a support report but no callable class: {safe_error}. \
                                             No raw-metadata-complete outbound methods are available \
                                             (manual: {}, blocked: {}, reasons: {}).",
                                            unsafe_output.manual_methods,
                                            unsafe_output.blocked_methods,
                                            serde_json::to_string(&reasons)
                                                .expect("serializing string reasons cannot fail")
                                        )
                                    });
                                generated.push(PlannedComRoot {
                                    root,
                                    name,
                                    files,
                                    unsafe_support: Some(unsafe_output.support),
                                    summary: Some((
                                        unsafe_output.metadata_complete_methods,
                                        unsafe_output.manual_methods,
                                        unsafe_output.blocked_methods,
                                    )),
                                    no_callable_error,
                                });
                            }
                        }
                    }
                    for coclass in &com_coclasses {
                        let out =
                            com::generate_com_coclass_files(coclass, &winmd).map_err(|e| {
                                format!(
                                    "Classic-COM coclass codegen for {} failed: {}",
                                    coclass.name, e
                                )
                            })?;
                        let module = com::canonical_module_path(&coclass.namespace, &coclass.name)?;
                        let mut files = vec![
                            (format!("{module}.js"), out.js),
                            (format!("{module}.d.ts"), out.dts),
                        ];
                        files.extend(out.extra_files);
                        generated.push(PlannedComRoot {
                            root: format!("{}.{}", coclass.namespace, coclass.name),
                            name: coclass.name.clone(),
                            files,
                            unsafe_support: None,
                            summary: None,
                            no_callable_error: None,
                        });
                    }

                    let (mut planned_files, mut root_files) =
                        collect_planned_com_files(&generated)?;

                    if !dry_run {
                        ensure_safe_generated_parent(
                            output_dir,
                            &com_output_dir.join(".dynwinrt-write-check"),
                        )?;
                        let unsafe_package =
                            prepare_generated_unsafe_package(&com_output_dir, &generated)?;
                        for (file_name, content) in unsafe_package.files {
                            insert_planned_com_file(&mut planned_files, file_name, content)?;
                        }
                        for output in generated
                            .iter()
                            .filter(|output| output.unsafe_support.is_some())
                        {
                            let files = root_files.entry(output.root.clone()).or_default();
                            files.insert("unsafe/runtime.js".into());
                            files.insert("unsafe/runtime.d.ts".into());
                        }
                        if bootstrap.is_some() {
                            for (file, content) in &mut planned_files {
                                *content = winappsdk_output::javascript_registration(
                                    &Path::new("com").join(file),
                                    content,
                                );
                            }
                        }
                        let manifest_update = prepare_com_generation_manifest(
                            &com_output_dir,
                            &root_files,
                            &planned_files,
                        )?;
                        apply_com_generation_manifest(&com_output_dir, manifest_update)?;
                        for (file_name, content) in &planned_files {
                            let path = com_output_dir.join(file_name);
                            ensure_safe_generated_destination(output_dir, &path)?;
                            fs::write(&path, content)
                                .map_err(|e| format!("Failed to write {}: {}", file_name, e))?;
                        }
                        if unsafe_package.remove_existing {
                            remove_generated_unsafe_package_files(&com_output_dir)?;
                        }
                        write_com_js_barrel(&com_output_dir)?;
                    }
                    for output in &generated {
                        if dry_run {
                            if let Some((metadata_complete, manual, blocked)) = output.summary {
                                if output.no_callable_error.is_some() {
                                    let reasons = output
                                        .unsafe_support
                                        .as_ref()
                                        .into_iter()
                                        .flat_map(|support| &support.methods)
                                        .flat_map(|method| method.reasons.iter().cloned())
                                        .collect::<BTreeSet<_>>();
                                    println!(
                                        "[dry-run] Report-only {}Unsafe {{\"metadataComplete\":{metadata_complete},\"manual\":{manual},\"blocked\":{blocked},\"reasons\":{}}}",
                                        output.name,
                                        serde_json::to_string(&reasons)
                                            .expect("serializing string reasons cannot fail")
                                    );
                                } else {
                                    println!(
                                        "[dry-run] Would generate {}Unsafe (metadata-complete: {metadata_complete}, manual: {manual}, blocked: {blocked})",
                                        output.name
                                    );
                                }
                            } else {
                                println!("[dry-run] Would generate {}", output.name);
                            }
                        } else {
                            if let Some((metadata_complete, manual, blocked)) = output.summary {
                                if output.no_callable_error.is_some() {
                                    println!(
                                        "Generated {}Unsafe support report (raw metadata-complete: {metadata_complete}, manual: {manual}, blocked: {blocked}; no callable class)",
                                        output.name
                                    );
                                } else {
                                    println!(
                                        "Generated {}Unsafe (raw metadata-complete: {metadata_complete}, manual executable: {manual}, blocked omitted: {blocked})",
                                        output.name
                                    );
                                }
                            } else {
                                println!(
                                    "Generated {} ({} .js/.d.ts + {} extras)",
                                    output.name,
                                    2,
                                    output.files.len().saturating_sub(2)
                                );
                            }
                        }
                    }
                    let no_callable_errors = generated
                        .iter()
                        .filter_map(|output| output.no_callable_error.clone())
                        .collect::<Vec<_>>();
                    if bootstrap.is_some() && !no_callable_errors.is_empty() {
                        return Err(no_callable_errors.join("\n"));
                    }
                    if classes.is_empty()
                        && requested_winrt_interfaces.is_empty()
                        && requested_winrt_structs.is_empty()
                    {
                        if !dry_run {
                            finalize_com_generation(output_dir)?;
                        }
                        if !no_callable_errors.is_empty() {
                            if let Some(transaction) = output_transaction.take() {
                                transaction.commit()?;
                            }
                            return Err(no_callable_errors.join("\n"));
                        }
                        if !dry_run {
                            if let Some(bootstrap) = bootstrap {
                                bootstrap.write(output_dir, pyi)?;
                            }
                            if let Some(native_dlls) = native_dlls {
                                native_dlls.write(output_dir, pyi)?;
                            }
                        }
                        if let Some(transaction) = output_transaction.take() {
                            transaction.commit()?;
                        }
                        return Ok(());
                    }
                    if !no_callable_errors.is_empty() {
                        if !dry_run {
                            finalize_com_generation(output_dir)?;
                        }
                        if let Some(transaction) = output_transaction.take() {
                            transaction.commit()?;
                        }
                        return Err(no_callable_errors.join("\n"));
                    }
                }

                if let Some(session) = metadata_session.as_ref() {
                    winui::add_implicit_classes_with_session(session, &mut classes);
                } else {
                    winui::add_implicit_classes(&winmd, &mut classes);
                }
                let mut implicit_interfaces = requested_winrt_interfaces;
                if let Some(session) = metadata_session.as_ref() {
                    winui::add_implicit_interfaces_with_session(
                        session,
                        &classes,
                        &mut implicit_interfaces,
                    );
                } else {
                    winui::add_implicit_interfaces(&winmd, &classes, &mut implicit_interfaces);
                }
                let existing_python_identities = if lang == "py" && !dry_run {
                    read_python_type_inventory(output_dir)?
                        .into_iter()
                        .map(|typ| typ.identity)
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                let summary = generate_for_types_with_structs_session(
                    metadata_session.as_ref(),
                    &winmd,
                    output_dir,
                    final_output_dir,
                    classes,
                    implicit_interfaces,
                    Vec::new(),
                    requested_winrt_structs,
                    dry_run,
                    &lang,
                    &import_name,
                    pyi,
                    &doc_table,
                    &existing_python_identities,
                )?;

                // Write (or append to) the index file for the output directory
                if !dry_run && lang == "py" {
                    if let Some(py_index) = summary.python_index {
                        let ambiguous_owned;
                        let ambiguous = if let Some(session) = metadata_session.as_ref() {
                            session.ambiguous_named_type_names()
                        } else {
                            ambiguous_owned = meta::ambiguous_named_type_names(&winmd);
                            &ambiguous_owned
                        };
                        write_python_package_indexes_with_structs(
                            output_dir,
                            &py_index.classes,
                            &py_index.interfaces,
                            &py_index.enums,
                            &py_index.explicit_structs,
                            ambiguous,
                            pyi,
                            true,
                        )?;
                    }
                    record_python_supplemental_types(output_dir, &summary.shared_interfaces)?;
                }
            } else {
                let first_com_for_win32 = |ns: &str| {
                    if let Some(session) = metadata_session.as_ref() {
                        com_metadata::first_classic_com_interface_in_namespace_with_session(
                            session, ns,
                        )
                    } else {
                        com_metadata::first_classic_com_interface_in_namespace(&winmd, ns)
                    }
                };
                if let Some(ns) = namespace
                    .as_deref()
                    .filter(|ns| ns.starts_with("Windows.Win32."))
                    && first_com_for_win32(ns).is_none()
                    && win32_type_index.has_flat_functions(ns, "Apis")?
                {
                    if lang != "js" {
                        return Err(format!(
                            "--lang {lang} is not supported for flat Win32 DLL exports; use --lang js"
                        ));
                    }
                    if !native_dll_path.is_empty()
                        || (native_dlls.is_some() && !output_dir.join("index.js").is_file())
                    {
                        return Err(
                            "--native-dll-path bundles regfree WinRT component DLLs and requires \
                             WinRT output; it is not supported for Classic COM-only or flat \
                             Win32-only generation."
                                .into(),
                        );
                    }
                    win32_output::generate(
                        output_dir,
                        &winmd,
                        &BTreeSet::from([ns.to_string()]),
                        &import_name,
                        dry_run,
                        bootstrap.is_some(),
                    )?;
                    if !dry_run {
                        if let Some(bootstrap) = bootstrap {
                            bootstrap.write(output_dir, pyi)?;
                        }
                        if let Some(native_dlls) = native_dlls {
                            native_dlls.write(output_dir, pyi)?;
                        }
                    }
                    if let Some(transaction) = output_transaction.take() {
                        transaction.commit()?;
                    }
                    return Ok(());
                }
                if lang == "py" && !dry_run {
                    clean_python_generated_output(output_dir)?;
                }
                // Determine which namespaces to generate
                let namespaces = match namespace {
                    Some(ref ns) => vec![ns.clone()],
                    None => {
                        let all_ns = if let Some(session) = metadata_session.as_ref() {
                            session.list_namespaces()
                        } else {
                            meta::list_namespaces(&winmd)
                        };
                        let filtered: Vec<String> = all_ns
                            .into_iter()
                            .filter(|ns| {
                                !ns.starts_with("Windows.") && !ref_namespaces.contains(ns)
                            })
                            .collect();
                        if filtered.is_empty() {
                            return Err(
                                "No non-Windows namespaces found. Use --namespace to specify one."
                                    .into(),
                            );
                        }
                        eprintln!("Discovered {} namespace(s) to generate:", filtered.len());
                        for ns in &filtered {
                            eprintln!("  {}", ns);
                        }
                        filtered
                    }
                };

                let mut selected_classes = Vec::new();
                let mut selected_interfaces = Vec::new();
                let mut selected_enums = Vec::new();
                let mut selected_structs = Vec::new();
                for ns in &namespaces {
                    let classic_com_iface = if let Some(session) = metadata_session.as_ref() {
                        com_metadata::first_classic_com_interface_in_namespace_with_session(
                            session, ns,
                        )
                    } else {
                        com_metadata::first_classic_com_interface_in_namespace(&winmd, ns)
                    };
                    if let Some(interface) = classic_com_iface {
                        return Err(format!(
                            "classic-COM namespace projection is not supported because `{ns}` \
                             contains `{interface}`. Use `--class-name {interface}` (or a \
                             comma-separated class list) so each interface is validated by the \
                             Classic-COM ABI pipeline."
                        ));
                    }
                    if let Some(session) = metadata_session.as_ref() {
                        selected_classes.extend(session.parse_namespace(ns));
                        selected_interfaces.extend(session.parse_interfaces(ns));
                        selected_interfaces.extend(session.parse_delegates(ns)?);
                        selected_enums.extend(session.parse_enums(ns));
                        selected_structs.extend(session.parse_structs(ns));
                    } else {
                        selected_classes.extend(meta::parse_namespace(&winmd, ns));
                        selected_interfaces.extend(meta::parse_interfaces(&winmd, ns));
                        selected_interfaces.extend(meta::parse_delegates(&winmd, ns)?);
                        selected_enums.extend(meta::parse_enums(&winmd, ns));
                        selected_structs.extend(meta::parse_structs(&winmd, ns));
                    }
                }
                if let Some(session) = metadata_session.as_ref() {
                    winui::add_implicit_classes_with_session(session, &mut selected_classes);
                    winui::add_implicit_interfaces_with_session(
                        session,
                        &selected_classes,
                        &mut selected_interfaces,
                    );
                } else {
                    winui::add_implicit_classes(&winmd, &mut selected_classes);
                    winui::add_implicit_interfaces(
                        &winmd,
                        &selected_classes,
                        &mut selected_interfaces,
                    );
                }
                let summary = generate_for_types_with_structs_session(
                    metadata_session.as_ref(),
                    &winmd,
                    output_dir,
                    final_output_dir,
                    selected_classes,
                    selected_interfaces,
                    selected_enums,
                    selected_structs,
                    dry_run,
                    &lang,
                    &import_name,
                    pyi,
                    &doc_table,
                    &[],
                )?;
                let total_classes = summary.total_classes;
                let total_interfaces = summary.total_interfaces;
                let total_enums = summary.total_enums;
                let total_structs = summary.total_structs;

                // Generate index file combining everything (Python only; JS barrels
                // are already emitted inside `generate_for_types_with_structs_session`).
                if !dry_run
                    && lang == "py"
                    && !namespaces.is_empty()
                    && (total_classes + total_interfaces + total_enums + total_structs) > 0
                {
                    if let Some(py_index) = summary.python_index {
                        let ambiguous_owned;
                        let ambiguous = if let Some(session) = metadata_session.as_ref() {
                            session.ambiguous_named_type_names()
                        } else {
                            ambiguous_owned = meta::ambiguous_named_type_names(&winmd);
                            &ambiguous_owned
                        };
                        write_python_package_indexes_with_structs(
                            output_dir,
                            &py_index.classes,
                            &py_index.interfaces,
                            &py_index.enums,
                            &py_index.explicit_structs,
                            ambiguous,
                            pyi,
                            false,
                        )?;
                    }
                    record_python_supplemental_types(output_dir, &summary.shared_interfaces)?;
                }

                if dry_run {
                    if total_structs > 0 {
                        println!(
                            "Done. {} class(es) + {} interface(s) + {} enum(s) + {} struct(s) validated (dry run)",
                            total_classes, total_interfaces, total_enums, total_structs,
                        );
                    } else {
                        println!(
                            "Done. {} class(es) + {} interface(s) + {} enum(s) validated (dry run)",
                            total_classes, total_interfaces, total_enums,
                        );
                    }
                } else if lang == "py" {
                    python_namespace_summary =
                        Some((total_classes, total_interfaces, total_enums, total_structs));
                } else if total_structs > 0 {
                    println!(
                        "Done. {} class(es) + {} interface(s) + {} enum(s) + {} struct(s) generated in {}",
                        total_classes,
                        total_interfaces,
                        total_enums,
                        total_structs,
                        final_output_dir.display()
                    );
                } else {
                    println!(
                        "Done. {} class(es) + {} interface(s) + {} enum(s) generated in {}",
                        total_classes,
                        total_interfaces,
                        total_enums,
                        final_output_dir.display()
                    );
                }
            }

            if !dry_run {
                if let Some(bootstrap) = bootstrap {
                    bootstrap.write(output_dir, pyi)?;
                }
                if let Some(native_dlls) = native_dlls {
                    native_dlls.write(output_dir, pyi)?;
                }
            }
            let mut emitted_wheel: Option<PathBuf> = None;
            if lang == "py" && !dry_run {
                write_python_pyinstaller_hooks(output_dir, final_output_dir)?;
                write_python_package_manifest(output_dir, final_output_dir)?;
                let previous_emitted_wheel = read_python_emitted_wheel(output_dir)?;
                let mut recorded_emitted_wheel = previous_emitted_wheel.clone();
                if emit_wheel {
                    let metadata = python_distribution_metadata(output_dir, final_output_dir)?;
                    if let Some(transaction) = output_transaction.as_ref() {
                        let src_key = com::windows_relative_path_key("src")?;
                        let pkg_key = com::windows_relative_path_key(&format!(
                            "src/{}",
                            metadata.import_name
                        ))?;
                        let dist_key = com::windows_relative_path_key("dist")?;
                        for link in transaction.retained_links() {
                            if link.windows_key == src_key
                                || link.windows_key == pkg_key
                                || link.windows_key.starts_with(&format!("{pkg_key}/"))
                                || link.windows_key == dist_key
                                || link.windows_key.starts_with(&format!("{dist_key}/"))
                            {
                                return Err(format!(
                                    "Refusing to emit wheel with linked entry '{}' under packaged source or dist directory",
                                    link.display_path
                                ));
                            }
                        }
                    }
                    let staged_wheel = python_wheel::emit_wheel(
                        output_dir,
                        &metadata,
                        previous_emitted_wheel.as_deref(),
                    )?;
                    if let Some(name) = staged_wheel.file_name().and_then(|n| n.to_str()) {
                        recorded_emitted_wheel = Some(name.to_string());
                    }
                    let relative = staged_wheel
                        .strip_prefix(output_dir)
                        .unwrap_or(&staged_wheel);
                    emitted_wheel = Some(final_output_dir.join(relative));
                }
                write_python_generator_metadata(output_dir, recorded_emitted_wheel)?;
                let all_freshly_written = output_transaction
                    .as_ref()
                    .is_some_and(|transaction| !transaction.had_existing_output);
                let files = write_python_generated_inventory_with_freshness(
                    output_dir,
                    pyi,
                    all_freshly_written,
                )?;
                python_output_paths::warn(final_output_dir, &files)?;
            }
            if let Some(transaction) = output_transaction.take() {
                transaction.commit()?;
            }
            if let Some(wheel_path) = emitted_wheel {
                println!("Emitted wheel {}", wheel_path.display());
            }
            if let Some((classes, interfaces, enums, structs)) = python_namespace_summary {
                if structs > 0 {
                    println!(
                        "Done. {classes} class(es) + {interfaces} interface(s) + {enums} enum(s) + {structs} struct(s) generated in {}",
                        final_output_dir.display()
                    );
                } else {
                    println!(
                        "Done. {classes} class(es) + {interfaces} interface(s) + {enums} enum(s) generated in {}",
                        final_output_dir.display()
                    );
                }
            }
        }
    }
    Ok(())
}

struct PythonIndexInputs {
    classes: Vec<meta::ClassMeta>,
    interfaces: Vec<meta::InterfaceMeta>,
    enums: Vec<TypeMeta>,
    explicit_structs: Vec<TypeMeta>,
}

struct GeneratedTypesSummary {
    total_classes: usize,
    total_interfaces: usize,
    total_enums: usize,
    total_structs: usize,
    shared_interfaces: Vec<meta::InterfaceMeta>,
    python_index: Option<PythonIndexInputs>,
}

/// Generate files for a set of types plus their transitive dependencies.
/// When `dry_run` is true, all parsing/resolution runs but no files are written.
#[allow(dead_code)]
fn generate_for_types(
    winmd: &str,
    output_dir: &Path,
    final_output_dir: &Path,
    classes: Vec<meta::ClassMeta>,
    interfaces: Vec<meta::InterfaceMeta>,
    enums: Vec<TypeMeta>,
    dry_run: bool,
    lang: &str,
    runtime_import_name: &str,
    pyi: bool,
    doc_table: &DocTable,
    existing_python_identities: &[python::PythonTypeIdentity],
) -> Result<(usize, usize, usize, Vec<meta::InterfaceMeta>), String> {
    let summary = generate_for_types_with_structs_session(
        None,
        winmd,
        output_dir,
        final_output_dir,
        classes,
        interfaces,
        enums,
        Vec::new(),
        dry_run,
        lang,
        runtime_import_name,
        pyi,
        doc_table,
        existing_python_identities,
    )?;
    Ok((
        summary.total_classes,
        summary.total_interfaces,
        summary.total_enums,
        summary.shared_interfaces,
    ))
}

fn generate_for_types_with_structs_session(
    session: Option<&meta::MetadataSession>,
    winmd: &str,
    output_dir: &Path,
    final_output_dir: &Path,
    classes: Vec<meta::ClassMeta>,
    interfaces: Vec<meta::InterfaceMeta>,
    enums: Vec<TypeMeta>,
    structs: Vec<TypeMeta>,
    dry_run: bool,
    lang: &str,
    runtime_import_name: &str,
    pyi: bool,
    doc_table: &DocTable,
    existing_python_identities: &[python::PythonTypeIdentity],
) -> Result<GeneratedTypesSummary, String> {
    let owned_session = if session.is_none() {
        meta::MetadataSession::open(winmd)
    } else {
        None
    };
    let session = session.or(owned_session.as_ref());
    let deps = resolve_dependencies_for_lang_with_session(
        session,
        winmd,
        &classes,
        &interfaces,
        &enums,
        &structs,
        lang,
    );
    let mut all_classes = classes;
    let mut all_interfaces = interfaces;
    let mut all_enums = enums;
    let mut all_structs = structs;
    all_classes.extend(deps.classes);
    all_interfaces.extend(deps.interfaces);
    all_enums.extend(deps.enums);
    let previous_javascript_inventory = if lang != "py" {
        if dry_run {
            check_javascript_layout_inventory(output_dir)?;
        } else {
            ensure_javascript_layout_inventory(output_dir)?;
        }
        read_javascript_type_inventory(output_dir)?
    } else {
        JavaScriptTypeInventory::default()
    };
    let previous_javascript_records = previous_javascript_inventory.records;

    // Newly-merged dependency types haven't been doc-annotated yet. Apply doc table
    // uniformly so dependency classes/interfaces/enums carry the same XML docs as
    // the primary types.
    for c in all_classes.iter_mut() {
        doc_table.apply_to_class(c);
    }
    for i in all_interfaces.iter_mut() {
        doc_table.apply_to_interface(i);
    }
    for e in all_enums.iter_mut() {
        doc_table.apply_to_enum(e);
    }
    let current_javascript_records = if lang != "py" {
        javascript_type_layout_records_with_structs(
            &all_classes,
            &all_interfaces,
            &all_enums,
            &all_structs,
        )?
    } else {
        Vec::new()
    };
    let mut retained_javascript_renames = Vec::new();
    let javascript_context = if lang != "py" {
        validate_javascript_type_layout_records(
            &previous_javascript_records,
            &current_javascript_records,
        )?;
        let identities = previous_javascript_records
            .iter()
            .chain(current_javascript_records.iter())
            .map(|record| record.identity.clone());
        let mut context = javascript::create_javascript_projection_context_with_records(
            identities,
            previous_javascript_records.iter().cloned(),
            runtime_import_name,
        )?;
        let helper_records = previous_javascript_records
            .iter()
            .chain(current_javascript_records.iter())
            .map(|record| (record.identity.clone(), record.clone()))
            .collect::<BTreeMap<_, _>>();
        context.configure_implementation_helpers(&helper_records.into_values().collect::<Vec<_>>());
        let projected_names = context
            .output_targets()
            .into_iter()
            .map(|target| (target.identity.clone(), target.projected_name.clone()))
            .collect::<HashMap<_, _>>();
        let current_identities = current_javascript_records
            .iter()
            .map(|record| record.identity.clone())
            .collect::<HashSet<_>>();
        retained_javascript_renames = previous_javascript_records
            .iter()
            .filter(|record| {
                projected_names
                    .get(&record.identity)
                    .is_some_and(|projected| {
                        projected != &record.projected_name
                            || context.implementation_helpers(&record.identity)
                                != record.implementation_helpers
                    })
                    && !current_identities.contains(&record.identity)
            })
            .cloned()
            .collect::<Vec<_>>();
        let current_struct_helpers = javascript::validate_struct_helper_identities_with_explicit(
            &all_classes,
            &all_interfaces,
            &all_structs,
        )?;
        validate_generated_struct_helper_identities_against(
            &context,
            output_dir,
            &current_struct_helpers,
        )?;
        if !output_dir.join(JAVASCRIPT_TYPE_INVENTORY).is_file() {
            ensure_uninventoried_javascript_targets_absent(&context, output_dir)?;
        }
        javascript::apply_javascript_projected_names_with_structs(
            &context,
            &mut all_classes,
            &mut all_interfaces,
            &mut all_enums,
            &mut all_structs,
        );
        validate_unique_class_output_names(&all_classes)?;
        Some(context)
    } else {
        None
    };

    if lang == "py" && !dry_run {
        let signature_types_owned;
        let signature_types = if let Some(session) = session {
            session.method_signature_type_names()?
        } else {
            signature_types_owned = meta::method_signature_type_names(winmd)?;
            &signature_types_owned
        };
        for class in &mut all_classes {
            class.is_referenced_as_value =
                signature_types.contains(&(class.namespace.clone(), class.name.clone()));
        }
    }

    // Compute the set of interfaces `generate_js_files` will actually emit
    // (matches the class-name-collision + no-IID filter there). Everything
    // downstream — `known_types`, the barrel index, generated imports — must
    // agree, or classes will try to `import` sibling files that never landed.
    let class_names_all: HashSet<String> = all_classes.iter().map(|c| c.name.clone()).collect();
    let class_identities_all: HashSet<(String, String)> = all_classes
        .iter()
        .map(|class| (class.namespace.clone(), class.name.clone()))
        .collect();
    let is_emittable_iface = |i: &meta::InterfaceMeta| -> bool {
        !i.iid.is_empty()
            && if lang == "py" {
                !class_identities_all.contains(&(i.namespace.clone(), i.name.clone()))
            } else {
                !class_names_all.contains(&i.name)
            }
    };
    let emittable_interfaces: Vec<meta::InterfaceMeta> = all_interfaces
        .iter()
        .filter(|i| is_emittable_iface(i))
        .cloned()
        .collect();

    let mut known_types: HashSet<String> = HashSet::new();
    for c in &all_classes {
        known_types.insert(c.name.clone());
        known_types.insert(c.full_name.clone());
    }
    for i in &emittable_interfaces {
        known_types.insert(i.name.clone());
        known_types.insert(format!("{}.{}", i.namespace, i.name));
    }
    for e in &all_enums {
        if let TypeMeta::Enum {
            namespace, name, ..
        } = e
        {
            let is_class = if lang == "py" {
                class_identities_all.contains(&(namespace.clone(), name.clone()))
            } else {
                class_names_all.contains(name)
            };
            if !is_class {
                known_types.insert(name.clone());
                known_types.insert(format!("{namespace}.{name}"));
            }
        }
    }
    if lang != "py" {
        for target in javascript_context
            .as_ref()
            .expect("JavaScript context")
            .output_targets()
        {
            known_types.insert(target.projected_name.clone());
            known_types.insert(format!(
                "{}.{}",
                target.identity.namespace, target.identity.name
            ));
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

    let mut req_iface_count: HashMap<String, (&meta::InterfaceMeta, usize)> = HashMap::new();
    for class in &all_classes {
        for ri in &class.required_interfaces {
            if ri.iid.is_empty() || ri.generic_piid.is_some() {
                continue;
            }
            req_iface_count
                .entry(ri.iid.clone())
                .and_modify(|(_, c)| *c += 1)
                .or_insert((ri, 1));
        }
    }
    let mut shared_iids: HashSet<String> = req_iface_count
        .iter()
        .filter(|(_, (_, count))| *count >= 2)
        .map(|(iid, _)| iid.clone())
        .collect();
    if lang == "py" {
        shared_iids.extend(
            emittable_interfaces
                .iter()
                .filter(|interface| interface.generic_piid.is_none())
                .map(|interface| interface.iid.clone()),
        );
    } else {
        shared_iids.extend(
            all_interfaces
                .iter()
                .filter(|interface| interface.generic_piid.is_none())
                .map(|interface| interface.iid.clone()),
        );
        shared_iids.extend(previous_javascript_records.iter().filter_map(|record| {
            (record.identity.kind == javascript::JavaScriptTypeKind::Interface
                && record.abi_identity.starts_with("iid:"))
            .then(|| record.abi_identity.strip_prefix("iid:"))
            .flatten()
            .map(str::to_string)
        }));
    }

    let shared_interfaces: Vec<meta::InterfaceMeta> = req_iface_count
        .iter()
        .filter(|(_, (_, count))| *count >= 2)
        .map(|(_, (iface, _))| (*iface).clone())
        .collect();
    if lang == "py" {
        let mut struct_interfaces = emittable_interfaces.clone();
        struct_interfaces.extend(shared_interfaces.iter().cloned());
        python::validate_struct_symbol_uniqueness_with_explicit(
            &all_classes,
            &struct_interfaces,
            &all_structs,
        )?;
        validate_python_interface_abi_identities(&struct_interfaces)?;
    }
    for iface in &shared_interfaces {
        known_types.insert(iface.name.clone());
    }
    let resolved_python_structs = if lang == "py" {
        let mut struct_interfaces = emittable_interfaces.clone();
        struct_interfaces.extend(shared_interfaces.iter().cloned());
        let resolved =
            python::package_structs_with_explicit(&all_classes, &struct_interfaces, &all_structs);
        for typ in &resolved {
            if let TypeMeta::Struct {
                namespace, name, ..
            } = typ
            {
                known_types.insert(name.clone());
                known_types.insert(format!("{namespace}.{name}"));
            }
        }
        resolved
    } else {
        Vec::new()
    };

    let python_context = if lang == "py" {
        Some(python_generation_context_with_structs_session(
            session,
            winmd,
            &all_classes,
            &emittable_interfaces,
            &all_enums,
            &all_structs,
            &shared_interfaces,
            &resolved_python_structs,
            existing_python_identities,
        )?)
    } else {
        None
    };
    if dry_run && let Some(context) = python_context.as_ref() {
        let mut struct_interfaces = emittable_interfaces.clone();
        struct_interfaces.extend_from_slice(&shared_interfaces);
        let mut implementations = python_type_identities_with_structs(
            &all_classes,
            &struct_interfaces,
            &all_enums,
            &all_structs,
        );
        let mut public_types = python_type_identities_with_structs(
            &all_classes,
            &emittable_interfaces,
            &all_enums,
            &all_structs,
        );
        implementations
            .retain(|identity| !python_type_shadowed_by_class(identity, &class_identities_all));
        public_types
            .retain(|identity| !python_type_shadowed_by_class(identity, &class_identities_all));
        python_output_paths::warn(
            &PythonOutputLayout::new(final_output_dir, final_output_dir)?.package_root(),
            &python_output_paths::dry_run_source_files(
                context,
                &implementations,
                &public_types,
                pyi,
            ),
        )?;
    }
    let (delegate_signatures, delegate_sig_refs) =
        if let Some(context) = javascript_context.as_ref() {
            project::build_delegate_signatures(
                context,
                &all_interfaces,
                &delegate_type_names,
                &known_types,
            )
        } else {
            Default::default()
        };

    if !dry_run {
        if lang == "py" {
            let upgrades = if pyi {
                migrate_python_implementation_inventory_with_session(
                    session,
                    winmd,
                    output_dir,
                    &all_classes,
                    &emittable_interfaces,
                    &shared_interfaces,
                )?
            } else {
                Vec::new()
            };
            let mut python_interfaces = emittable_interfaces.clone();
            let mut python_shared = shared_interfaces.clone();
            let mut known_upgrade_identities: HashSet<TypeIdentity> = python_interfaces
                .iter()
                .chain(&python_shared)
                .map(meta::InterfaceMeta::type_identity)
                .collect();
            for (interface, public) in &upgrades {
                if known_upgrade_identities.insert(interface.type_identity()) {
                    if *public {
                        python_interfaces.push(interface.clone());
                    } else {
                        python_shared.push(interface.clone());
                    }
                }
            }
            let precomputed_py_structs = if upgrades.is_empty() {
                Some(resolved_python_structs.as_slice())
            } else {
                None
            };
            generate_py_files_with_precomputed_structs(
                python_context
                    .as_ref()
                    .expect("Python generation context must be available"),
                output_dir,
                &all_classes,
                &python_interfaces,
                &all_enums,
                &all_structs,
                &python_shared,
                precomputed_py_structs,
                &shared_iids,
                pyi,
            )?;
            let public_upgrades = upgrades
                .into_iter()
                .filter_map(|(interface, public)| public.then_some(interface))
                .collect::<Vec<_>>();
            if !public_upgrades.is_empty() {
                let ambiguous_owned;
                let ambiguous = if let Some(session) = session {
                    session.ambiguous_named_type_names()
                } else {
                    ambiguous_owned = meta::ambiguous_named_type_names(winmd);
                    &ambiguous_owned
                };
                write_python_package_indexes(
                    output_dir,
                    &[],
                    &public_upgrades,
                    &[],
                    ambiguous,
                    pyi,
                    true,
                )?;
            }
        } else {
            let mut plan = generate_js_files_with_structs(
                javascript_context.as_ref().expect("JavaScript context"),
                output_dir,
                &all_classes,
                &all_interfaces,
                &all_enums,
                &all_structs,
                &shared_interfaces,
                &known_types,
                &delegate_type_names,
                &shared_iids,
                &delegate_signatures,
                &delegate_sig_refs,
            )?;
            let context = javascript_context.as_ref().expect("JavaScript context");
            write_retained_javascript_projected_aliases(
                context,
                output_dir,
                &retained_javascript_renames,
            )?;
            validate_generated_struct_helper_identities_with_plan(
                context,
                output_dir,
                &BTreeMap::new(),
                Some(&plan.modules),
            )?;
            write_javascript_type_inventory(
                output_dir,
                &emitted_javascript_type_records(
                    context,
                    output_dir,
                    &previous_javascript_records,
                    &current_javascript_records,
                )?,
            )?;
            write_js_barrel_and_manifest_with_runtime(
                output_dir,
                &mut plan,
                context.runtime_import_name(),
            )?;
        }
    }

    let total_classes = all_classes.len();
    let total_interfaces = all_interfaces.len();
    let total_enums = all_enums.len();
    let total_structs = if lang == "py" {
        resolved_python_structs.len()
    } else {
        all_structs.len()
    };
    let python_index = if lang == "py" && !dry_run {
        let filtered_enums = all_enums
            .into_iter()
            .filter(|e| match e {
                TypeMeta::Enum {
                    namespace, name, ..
                } => !class_identities_all.contains(&(namespace.clone(), name.clone())),
                _ => true,
            })
            .collect();
        Some(PythonIndexInputs {
            classes: all_classes,
            interfaces: emittable_interfaces,
            enums: filtered_enums,
            explicit_structs: all_structs,
        })
    } else {
        None
    };

    Ok(GeneratedTypesSummary {
        total_classes,
        total_interfaces,
        total_enums,
        total_structs,
        shared_interfaces,
        python_index,
    })
}

#[allow(dead_code)]
fn python_type_identities(
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
) -> Vec<python::PythonTypeIdentity> {
    python_type_identities_with_structs(classes, interfaces, enums, &[])
}

fn python_type_identities_with_structs(
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
    structs: &[TypeMeta],
) -> Vec<python::PythonTypeIdentity> {
    let mut identities = Vec::new();
    identities.extend(classes.iter().map(|class| {
        TypeIdentity::named(
            TypeIdentityKind::Class,
            class.namespace.clone(),
            class.name.clone(),
        )
    }));
    identities.extend(interfaces.iter().map(meta::InterfaceMeta::type_identity));
    identities.extend(
        enums
            .iter()
            .filter(|typ| matches!(typ, TypeMeta::Enum { .. }))
            .map(TypeMeta::type_identity),
    );
    identities.extend(
        python::package_structs_with_explicit(classes, interfaces, structs)
            .iter()
            .map(TypeMeta::type_identity),
    );
    identities
}

#[allow(dead_code)]
fn python_generation_context(
    winmd: &str,
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
    supplemental_interfaces: &[meta::InterfaceMeta],
    existing_identities: &[python::PythonTypeIdentity],
) -> Result<python::PythonProjectionContext, String> {
    python_generation_context_with_structs(
        winmd,
        classes,
        interfaces,
        enums,
        &[],
        supplemental_interfaces,
        existing_identities,
    )
}

fn python_generation_context_with_structs_session(
    session: Option<&meta::MetadataSession>,
    winmd: &str,
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
    structs: &[TypeMeta],
    supplemental_interfaces: &[meta::InterfaceMeta],
    precomputed_structs: &[TypeMeta],
    existing_identities: &[python::PythonTypeIdentity],
) -> Result<python::PythonProjectionContext, String> {
    let mut identities = Vec::new();
    identities.extend(classes.iter().map(|class| {
        TypeIdentity::named(
            TypeIdentityKind::Class,
            class.namespace.clone(),
            class.name.clone(),
        )
    }));
    identities.extend(interfaces.iter().map(meta::InterfaceMeta::type_identity));
    identities.extend(
        enums
            .iter()
            .filter(|typ| matches!(typ, TypeMeta::Enum { .. }))
            .map(TypeMeta::type_identity),
    );
    identities.extend(precomputed_structs.iter().map(TypeMeta::type_identity));
    identities.extend(
        supplemental_interfaces
            .iter()
            .map(meta::InterfaceMeta::type_identity),
    );
    let _ = structs;
    identities.extend_from_slice(existing_identities);
    let class_names = classes
        .iter()
        .map(|class| (class.namespace.clone(), class.name.clone()))
        .collect();
    identities.retain(|identity| !python_type_shadowed_by_class(identity, &class_names));
    let ambiguous = if let Some(session) = session {
        session.ambiguous_named_type_names().clone()
    } else {
        meta::ambiguous_named_type_names(winmd)
    };
    python::PythonProjectionContext::packaged_with_ambiguities(identities, ambiguous)
}

#[allow(dead_code)]
fn python_generation_context_with_structs(
    winmd: &str,
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
    structs: &[TypeMeta],
    supplemental_interfaces: &[meta::InterfaceMeta],
    existing_identities: &[python::PythonTypeIdentity],
) -> Result<python::PythonProjectionContext, String> {
    let mut all_ifaces = interfaces.to_vec();
    all_ifaces.extend_from_slice(supplemental_interfaces);
    let precomputed_structs = python::package_structs_with_explicit(classes, &all_ifaces, structs);
    python_generation_context_with_structs_session(
        None,
        winmd,
        classes,
        interfaces,
        enums,
        structs,
        supplemental_interfaces,
        &precomputed_structs,
        existing_identities,
    )
}

fn validate_python_interface_abi_identities(
    interfaces: &[meta::InterfaceMeta],
) -> Result<(), String> {
    let mut abi_by_identity = HashMap::<TypeIdentity, String>::new();
    for interface in interfaces {
        let identity = interface.type_identity();
        let abi = interface
            .generic_piid
            .as_ref()
            .map(|piid| format!("piid:{piid}"))
            .unwrap_or_else(|| format!("iid:{}", interface.iid));
        if let Some(existing) = abi_by_identity.insert(identity.clone(), abi.clone())
            && existing != abi
        {
            return Err(format!(
                "Python semantic identity `{}` has conflicting ABI identities `{existing}` and \
                 `{abi}`",
                python::python_identity_display_name(&identity)
            ));
        }
    }
    Ok(())
}

const JAVASCRIPT_TYPE_INVENTORY: &str = ".dynwinrt-js-types";
const JAVASCRIPT_TYPE_INVENTORY_VERSION: u32 = 1;

#[derive(Debug, Default, Deserialize, Serialize)]
struct JavaScriptTypeInventory {
    version: u32,
    records: Vec<javascript::JavaScriptTypeLayoutRecord>,
}

fn ensure_javascript_layout_inventory(output_dir: &Path) -> Result<(), String> {
    if !output_dir.is_dir() {
        return Ok(());
    }
    check_javascript_layout_inventory(output_dir)
}

fn check_javascript_layout_inventory(output_dir: &Path) -> Result<(), String> {
    if !output_dir.is_dir() {
        return Ok(());
    }
    if output_dir.join(JAVASCRIPT_TYPE_INVENTORY).is_file() {
        return Ok(());
    }
    fn contains_generated_implementation(root: &Path, current: &Path) -> bool {
        let Ok(entries) = fs::read_dir(current) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_link_or_reparse_point(&metadata) {
                continue;
            }
            if metadata.is_dir() {
                if current == root
                    && path
                        .file_name()
                        .is_some_and(|name| name == "com" || name == "win32")
                {
                    continue;
                }
                if contains_generated_implementation(root, &path) {
                    return true;
                }
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if matches!(
                name,
                "index.js"
                    | "index.mjs"
                    | "index.d.ts"
                    | "index.proxy.js"
                    | "index.getter.js"
                    | "lifetime.js"
                    | "lifetime.d.ts"
                    | "package.json"
            ) {
                continue;
            }
            if (name.ends_with(".js") || name.ends_with(".d.ts"))
                && fs::read_to_string(&path)
                    .map(|content| content.starts_with("// Generated by dynwinrt-codegen"))
                    .unwrap_or(false)
            {
                return true;
            }
        }
        false
    }

    if contains_generated_implementation(output_dir, output_dir) {
        return Err(format!(
            "Existing JavaScript bindings in '{}' use the legacy flat layout and cannot be \
             updated incrementally without type identities. Remove that generated directory \
             and regenerate it once to migrate to the namespace layout.",
            output_dir.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
fn javascript_type_identities(
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
) -> Result<Vec<javascript::JavaScriptTypeIdentity>, String> {
    Ok(
        javascript_type_layout_records_with_structs(classes, interfaces, enums, &[])?
            .into_iter()
            .map(|record| record.identity)
            .collect(),
    )
}

fn javascript_interface_abi_identity(interface: &meta::InterfaceMeta) -> String {
    javascript::interface_abi_identity(interface)
}

#[cfg(test)]
fn javascript_type_layout_records(
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
) -> Result<Vec<javascript::JavaScriptTypeLayoutRecord>, String> {
    javascript_type_layout_records_with_structs(classes, interfaces, enums, &[])
}

fn javascript_type_layout_records_with_structs(
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
    structs: &[TypeMeta],
) -> Result<Vec<javascript::JavaScriptTypeLayoutRecord>, String> {
    let record = |identity: javascript::JavaScriptTypeIdentity, abi_identity: String| {
        javascript::JavaScriptTypeLayoutRecord::new(
            identity.clone(),
            identity.name.clone(),
            abi_identity,
        )
    };
    let interface_record = |interface: &meta::InterfaceMeta| {
        let abi_identity = javascript_interface_abi_identity(interface);
        let kind = javascript_interface_kind(interface);
        let identity = if interface.generic_piid.is_some() {
            javascript::JavaScriptTypeIdentity::with_variant(
                &interface.namespace,
                &javascript::parameterized_interface_name(
                    &interface.namespace,
                    &interface.name,
                    interface.generic_piid.as_deref().unwrap_or_default(),
                    &interface.generic_args,
                ),
                kind,
                &javascript::parameterized_reference_identity(
                    interface.generic_piid.as_deref().unwrap_or_default(),
                    &interface.generic_args,
                ),
            )
        } else {
            javascript::JavaScriptTypeIdentity::new(&interface.namespace, &interface.name, kind)
        };
        let mut record = record(identity, abi_identity);
        record.implementation_helpers = javascript::implementation_helper_records(interface);
        record.reserved_symbols =
            javascript::implementation_reserved_symbols(&[], std::slice::from_ref(interface));
        record
    };
    let class_identities = classes
        .iter()
        .map(|class| (class.namespace.as_str(), class.name.as_str()))
        .collect::<HashSet<_>>();
    let mut required_iid_counts = HashMap::<&str, usize>::new();
    for interface in classes
        .iter()
        .flat_map(|class| class.required_interfaces.iter())
        .filter(|interface| interface.generic_piid.is_none() && !interface.iid.is_empty())
    {
        *required_iid_counts
            .entry(interface.iid.as_str())
            .or_default() += 1;
    }
    let mut records = classes
        .iter()
        .map(|class| {
            let mut record = record(
                javascript::JavaScriptTypeIdentity::new(
                    &class.namespace,
                    &class.name,
                    javascript::JavaScriptTypeKind::Class,
                ),
                "type".into(),
            );
            record.reserved_symbols =
                javascript::implementation_reserved_symbols(std::slice::from_ref(class), &[]);
            record
        })
        .collect::<Vec<_>>();
    let mut seen_shared_required: HashSet<(&str, &str, &str)> = HashSet::new();
    records.extend(
        classes
            .iter()
            .flat_map(|class| class.required_interfaces.iter())
            .filter(|interface| {
                !interface.iid.is_empty()
                    && interface.generic_piid.is_none()
                    && required_iid_counts
                        .get(interface.iid.as_str())
                        .is_some_and(|count| *count >= 2)
                    && !class_identities
                        .contains(&(interface.namespace.as_str(), interface.name.as_str()))
                    && seen_shared_required.insert((
                        interface.namespace.as_str(),
                        interface.name.as_str(),
                        interface.iid.as_str(),
                    ))
            })
            .map(interface_record)
            .collect::<Vec<_>>(),
    );
    records.extend(
        interfaces
            .iter()
            .filter(|interface| {
                !interface.iid.is_empty()
                    && !class_identities
                        .contains(&(interface.namespace.as_str(), interface.name.as_str()))
            })
            .map(interface_record)
            .collect::<Vec<_>>(),
    );
    records.extend(enums.iter().filter_map(|typ| {
        let TypeMeta::Enum {
            namespace, name, ..
        } = typ
        else {
            return None;
        };
        (!class_identities.contains(&(namespace.as_str(), name.as_str()))).then(|| {
            record(
                javascript::JavaScriptTypeIdentity::new(
                    namespace,
                    name,
                    javascript::JavaScriptTypeKind::Enum,
                ),
                "type".into(),
            )
        })
    }));
    let mut seen_structs = HashSet::new();
    records.extend(structs.iter().filter_map(|typ| {
        let TypeMeta::Struct {
            namespace, name, ..
        } = typ
        else {
            return None;
        };
        if name == "HResult"
            || class_identities.contains(&(namespace.as_str(), name.as_str()))
            || !seen_structs.insert((namespace.as_str(), name.as_str()))
        {
            return None;
        }
        Some(record(
            javascript::JavaScriptTypeIdentity::new(
                namespace,
                name,
                javascript::JavaScriptTypeKind::Struct,
            ),
            javascript::struct_abi_identity(typ),
        ))
    }));
    Ok(records)
}

fn javascript_interface_kind(interface: &meta::InterfaceMeta) -> javascript::JavaScriptTypeKind {
    if interface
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
    }
}

fn read_javascript_type_inventory(output_dir: &Path) -> Result<JavaScriptTypeInventory, String> {
    if output_dir.is_dir() && !output_contains_current_directory(output_dir)? {
        ensure_generated_tree_has_no_links(output_dir)?;
    }
    let path = output_dir.join(JAVASCRIPT_TYPE_INVENTORY);
    if !path.is_file() {
        return Ok(JavaScriptTypeInventory::default());
    }
    let content = fs::read_to_string(&path)
        .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
    let mut inventory =
        serde_json::from_str::<JavaScriptTypeInventory>(&content).map_err(|error| {
            format!(
                "Invalid JavaScript type inventory {}: {error}",
                path.display()
            )
        })?;
    if inventory.version != JAVASCRIPT_TYPE_INVENTORY_VERSION {
        return Err(format!(
            "Unsupported or invalid JavaScript type inventory in {}",
            path.display()
        ));
    }
    validate_javascript_type_layout_records(&inventory.records, &[])?;
    validate_javascript_inventory_files(output_dir, &inventory.records)?;
    hydrate_legacy_javascript_helpers(output_dir, &mut inventory.records)?;
    Ok(inventory)
}

fn hydrate_legacy_javascript_helpers(
    output_dir: &Path,
    records: &mut [javascript::JavaScriptTypeLayoutRecord],
) -> Result<(), String> {
    let path = output_dir.join("index.d.ts");
    if !path.is_file() {
        return Ok(());
    }
    let index = fs::read_to_string(&path)
        .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
    let context = javascript::create_javascript_projection_context(
        records.iter().map(|record| record.identity.clone()),
    )?;
    let mut exports_by_module: HashMap<String, Vec<String>> = HashMap::new();
    for line in index.lines() {
        if let Some(rest) = line.strip_prefix("export type ")
            && let Some((names, module)) = parse_root_export_metadata(&format!("export {rest}"))
        {
            exports_by_module.entry(module).or_default().extend(names);
        }
    }
    for record in records.iter_mut().filter(|record| {
        record.implementation_helpers.is_empty()
            && record.identity.kind != javascript::JavaScriptTypeKind::Struct
    }) {
        let target = context
            .target_for_identity(&record.identity)
            .expect("inventory identity");
        let Some(symbols) = exports_by_module.get(&target.canonical_module) else {
            continue;
        };
        for symbol in symbols {
            let helper = javascript::ImplementationHelper::legacy_javascript(
                &record.implementation_name,
                symbol,
            )
            .or_else(|| {
                javascript::ImplementationHelper::legacy_javascript(&record.projected_name, symbol)
            })
            .ok_or_else(|| {
                format!(
                    "Unknown retained implementation helper {symbol} in {}",
                    path.display()
                )
            })?;
            record.implementation_helpers.push(helper);
        }
    }
    Ok(())
}

fn validate_javascript_inventory_files(
    output_dir: &Path,
    records: &[javascript::JavaScriptTypeLayoutRecord],
) -> Result<(), String> {
    let context = javascript::create_javascript_projection_context_with_records(
        records.iter().map(|record| record.identity.clone()),
        records.iter().cloned(),
        "@microsoft/dynwinrt",
    )?;
    let targets = context.output_targets().cloned().collect::<Vec<_>>();
    let target_layout = targets
        .iter()
        .map(|target| {
            (
                &target.identity,
                (
                    target.projected_name.as_str(),
                    &target.compatibility_aliases,
                ),
            )
        })
        .collect::<HashMap<_, _>>();
    if let Some(record) = records.iter().find(|record| {
        target_layout
            .get(&record.identity)
            .is_none_or(|(projected, aliases)| {
                *projected != record.projected_name || *aliases != &record.compatibility_aliases
            })
    }) {
        return Err(format!(
            "JavaScript type inventory has non-deterministic projected name `{}` for `{}.{}`",
            record.projected_name, record.identity.namespace, record.identity.name
        ));
    }
    let expected_canonical = targets
        .iter()
        .map(|target| target.canonical_module.clone())
        .collect::<BTreeSet<_>>();
    let shared_output = output_contains_current_directory(output_dir)?;
    let expected_namespace_roots = expected_canonical
        .iter()
        .filter_map(|module| module.split('/').next().map(str::to_string))
        .collect::<BTreeSet<_>>();
    let classic_com_modules = fs::read_to_string(output_dir.join("com").join("index.d.ts"))
        .map(|index| {
            collect_com_index_modules(&index)
                .into_iter()
                .map(|module| format!("com/{module}"))
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    let mut actual_canonical = BTreeSet::new();

    fn visit(
        root: &Path,
        current: &Path,
        actual_canonical: &mut BTreeSet<String>,
        shared_output: bool,
        expected_namespace_roots: &BTreeSet<String>,
        classic_com_modules: &BTreeSet<String>,
    ) {
        let Ok(entries) = fs::read_dir(current) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if current == root
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| {
                            matches!(name, "com" | "win32")
                                && !expected_namespace_roots.contains(name)
                        })
                {
                    continue;
                }
                if shared_output
                    && current == root
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_none_or(|name| !expected_namespace_roots.contains(name))
                {
                    continue;
                }
                visit(
                    root,
                    &path,
                    actual_canonical,
                    shared_output,
                    expected_namespace_roots,
                    classic_com_modules,
                );
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !name.ends_with(".js")
                || matches!(
                    name,
                    "index.js" | "index.proxy.js" | "index.getter.js" | "lifetime.js"
                )
            {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            if content.starts_with("// Generated by dynwinrt-codegen")
                && let Ok(relative) = path.strip_prefix(root)
            {
                let canonical = relative
                    .with_extension("")
                    .to_string_lossy()
                    .replace('\\', "/");
                if !classic_com_modules.contains(&canonical) {
                    actual_canonical.insert(canonical);
                }
            }
        }
    }
    visit(
        output_dir,
        output_dir,
        &mut actual_canonical,
        shared_output,
        &expected_namespace_roots,
        &classic_com_modules,
    );

    if actual_canonical != expected_canonical {
        let summarize =
            |values: BTreeSet<String>| values.into_iter().take(5).collect::<Vec<_>>().join(", ");
        return Err(format!(
            "JavaScript generated type inventory does not match '{}' (missing canonical: [{}]; \
             unexpected canonical: [{}])",
            output_dir.display(),
            summarize(
                expected_canonical
                    .difference(&actual_canonical)
                    .cloned()
                    .collect()
            ),
            summarize(
                actual_canonical
                    .difference(&expected_canonical)
                    .cloned()
                    .collect()
            ),
        ));
    }
    let records_by_identity = records
        .iter()
        .map(|record| (&record.identity, record))
        .collect::<HashMap<_, _>>();
    for target in targets {
        for suffix in ["js", "d.ts"] {
            let canonical = output_dir.join(format!("{}.{suffix}", target.canonical_module));
            if !canonical.is_file() {
                return Err(format!(
                    "JavaScript generated type inventory references missing files for `{}.{}`",
                    target.identity.namespace, target.identity.name
                ));
            }
        }
        let record = records_by_identity[&target.identity];
        let js_path = output_dir.join(format!("{}.js", target.canonical_module));
        let js = fs::read_to_string(&js_path)
            .map_err(|error| format!("Failed to read {}: {error}", js_path.display()))?;
        let implementation_export =
            if target.identity.kind == javascript::JavaScriptTypeKind::Delegate {
                format!("exports.IID_{} =", record.implementation_name)
            } else if target.identity.kind == javascript::JavaScriptTypeKind::Struct {
                format!("exports.pack{} =", record.implementation_name)
            } else {
                format!("exports.{} =", record.implementation_name)
            };
        if !js.contains(&implementation_export) {
            return Err(format!(
                "JavaScript type inventory implementation `{}` is missing from '{}'",
                record.implementation_name,
                js_path.display()
            ));
        }
    }
    Ok(())
}

fn ensure_uninventoried_javascript_targets_absent(
    context: &javascript::JavaScriptProjectionContext,
    output_dir: &Path,
) -> Result<(), String> {
    for target in context.output_targets() {
        for suffix in ["js", "d.ts"] {
            let path = output_dir.join(format!("{}.{suffix}", target.canonical_module));
            if path.exists() {
                return Err(format!(
                    "Existing JavaScript canonical module '{}' has no type inventory. Remove the \
                     incomplete generated output and regenerate it.",
                    path.display()
                ));
            }
        }
    }
    Ok(())
}

fn validate_javascript_type_layout_records(
    previous: &[javascript::JavaScriptTypeLayoutRecord],
    current: &[javascript::JavaScriptTypeLayoutRecord],
) -> Result<(), String> {
    let mut previous_by_identity = HashMap::new();
    for record in previous {
        if previous_by_identity
            .insert(record.identity.clone(), record)
            .is_some()
        {
            return Err(format!(
                "JavaScript type inventory contains duplicate layout records for `{}.{}`",
                record.identity.namespace, record.identity.name
            ));
        }
    }

    let mut abi_by_identity = previous
        .iter()
        .map(|record| (record.identity.clone(), record.abi_identity.as_str()))
        .collect::<HashMap<_, _>>();
    for record in current {
        if let Some(existing) = abi_by_identity.get(&record.identity) {
            if *existing != record.abi_identity {
                return Err(format!(
                    "JavaScript output identity `{}.{}` maps to multiple WinRT ABI identities \
                     (`{existing}` and `{}`). Closed generic interfaces with identical generated \
                     names are not supported; generation stopped before either module was overwritten.",
                    record.identity.namespace, record.identity.name, record.abi_identity,
                ));
            }
        } else {
            abi_by_identity.insert(record.identity.clone(), &record.abi_identity);
        }
    }
    Ok(())
}

fn write_retained_javascript_projected_aliases(
    context: &javascript::JavaScriptProjectionContext,
    output_dir: &Path,
    renamed: &[javascript::JavaScriptTypeLayoutRecord],
) -> Result<(), String> {
    // Retained modules have no metadata to re-render, so their historical
    // implementation symbols remain internal details while public aliases advance.
    let targets = context
        .output_targets()
        .into_iter()
        .map(|target| (target.identity.clone(), target.clone()))
        .collect::<HashMap<_, _>>();
    let append = |content: &mut String, line: String| {
        if !content.contains(&line) {
            if !content.ends_with('\n') {
                content.push('\n');
            }
            content.push_str(&line);
        }
    };
    for record in renamed {
        let target = targets.get(&record.identity).ok_or_else(|| {
            format!(
                "JavaScript module layout does not contain renamed type `{}.{}`",
                record.identity.namespace, record.identity.name
            )
        })?;
        let js_path = output_dir.join(format!("{}.js", target.canonical_module));
        let dts_path = output_dir.join(format!("{}.d.ts", target.canonical_module));
        let mut js = fs::read_to_string(&js_path)
            .map_err(|error| format!("Failed to read {}: {error}", js_path.display()))?;
        let mut dts = fs::read_to_string(&dts_path)
            .map_err(|error| format!("Failed to read {}: {error}", dts_path.display()))?;
        let implementation = &record.implementation_name;
        let new = &target.projected_name;
        if target.projected_name != record.implementation_name
            && record.identity.kind == javascript::JavaScriptTypeKind::Delegate
        {
            if !js.contains(&format!("exports.IID_{implementation} =")) {
                return Err(format!(
                    "Retained delegate module '{}' does not export IID_{implementation}",
                    js_path.display()
                ));
            }
            append(
                &mut js,
                format!(
                    "exports.IID_{new} = exports.IID_{implementation};\n\
                     exports.{new}_PARAM_TYPES = exports.{implementation}_PARAM_TYPES;\n"
                ),
            );
            append(
                &mut dts,
                format!(
                    "export {{ IID_{implementation} as IID_{new}, \
                     {implementation}_PARAM_TYPES as {new}_PARAM_TYPES }};\n\
                     export type {new} = {implementation};\n"
                ),
            );
        } else if target.projected_name != record.implementation_name
            && record.identity.kind == javascript::JavaScriptTypeKind::Struct
        {
            if !js.contains(&format!("exports.pack{implementation} =")) {
                return Err(format!(
                    "Retained struct module '{}' does not export `pack{implementation}`",
                    js_path.display()
                ));
            }
            append(
                &mut js,
                format!(
                    "exports.pack{new} = exports.pack{implementation};\n\
                     exports.unpack{new} = exports.unpack{implementation};\n\
                     exports.{new}_Type = exports.{implementation}_Type;\n"
                ),
            );
            append(
                &mut dts,
                format!(
                    "export {{ pack{implementation} as pack{new}, \
                     unpack{implementation} as unpack{new}, \
                     {implementation}_Type as {new}_Type }};\n\
                     export type {new} = {implementation};\n"
                ),
            );
        } else if target.projected_name != record.implementation_name {
            if !js.contains(&format!("exports.{implementation} =")) {
                return Err(format!(
                    "Retained JavaScript module '{}' does not export `{implementation}`",
                    js_path.display()
                ));
            }
            append(
                &mut js,
                format!("exports.{new} = exports.{implementation};\n"),
            );
            append(
                &mut dts,
                format!("export {{ {implementation} as {new} }};\n"),
            );
            if js.contains(&format!("exports.IID_{implementation} =")) {
                append(
                    &mut js,
                    format!("exports.IID_{new} = exports.IID_{implementation};\n"),
                );
                append(
                    &mut dts,
                    format!("export {{ IID_{implementation} as IID_{new} }};\n"),
                );
            }
        }
        let previous_helpers_by_key: HashMap<&str, &javascript::ImplementationHelper> = record
            .implementation_helpers
            .iter()
            .map(|helper| (helper.key.as_str(), helper))
            .collect();
        for helper in context.implementation_helpers(&record.identity) {
            let Some(previous) = previous_helpers_by_key.get(helper.key.as_str()) else {
                continue;
            };
            if helper.name != previous.implementation_name {
                if helper.is_value_export() {
                    append(
                        &mut js,
                        format!(
                            "exports.{} = exports.{};\n",
                            helper.name, previous.implementation_name
                        ),
                    );
                }
                append(
                    &mut dts,
                    format!(
                        "export {}{{ {} as {} }};\n",
                        if helper.is_value_export() {
                            ""
                        } else {
                            "type "
                        },
                        previous.implementation_name,
                        helper.name
                    ),
                );
            }
        }
        ensure_safe_generated_destination(output_dir, &js_path)?;
        ensure_safe_generated_destination(output_dir, &dts_path)?;
        fs::write(&js_path, js)
            .map_err(|error| format!("Failed to write {}: {error}", js_path.display()))?;
        fs::write(&dts_path, dts)
            .map_err(|error| format!("Failed to write {}: {error}", dts_path.display()))?;
    }
    Ok(())
}

fn write_javascript_type_inventory(
    output_dir: &Path,
    records: &[javascript::JavaScriptTypeLayoutRecord],
) -> Result<(), String> {
    let inventory = JavaScriptTypeInventory {
        version: JAVASCRIPT_TYPE_INVENTORY_VERSION,
        records: records.to_vec(),
    };
    let content = serde_json::to_string_pretty(&inventory)
        .map_err(|error| format!("Failed to serialize JavaScript type inventory: {error}"))?;
    let path = output_dir.join(JAVASCRIPT_TYPE_INVENTORY);
    ensure_safe_generated_destination(output_dir, &path)?;
    write_file(&path, &format!("{content}\n"))
}

fn emitted_javascript_type_records(
    context: &javascript::JavaScriptProjectionContext,
    output_dir: &Path,
    previous: &[javascript::JavaScriptTypeLayoutRecord],
    current: &[javascript::JavaScriptTypeLayoutRecord],
) -> Result<Vec<javascript::JavaScriptTypeLayoutRecord>, String> {
    let identities = previous
        .iter()
        .chain(current)
        .map(|record| (record.identity.clone(), record.abi_identity.clone()))
        .collect::<HashMap<_, _>>();
    let previous_implementations = previous
        .iter()
        .map(|record| (record.identity.clone(), record.implementation_name.clone()))
        .collect::<HashMap<_, _>>();
    let current_identities = current
        .iter()
        .map(|record| record.identity.clone())
        .collect::<HashSet<_>>();
    let mut reserved_by_identity: HashMap<&javascript::JavaScriptTypeIdentity, &BTreeSet<String>> =
        HashMap::with_capacity(current.len() + previous.len());
    for record in current.iter().chain(previous) {
        reserved_by_identity
            .entry(&record.identity)
            .or_insert(&record.reserved_symbols);
    }
    context
        .output_targets()
        .into_iter()
        .filter(|target| {
            output_dir
                .join(format!("{}.js", target.canonical_module))
                .is_file()
                && output_dir
                    .join(format!("{}.d.ts", target.canonical_module))
                    .is_file()
        })
        .map(|target| {
            let abi_identity = identities.get(&target.identity).cloned().ok_or_else(|| {
                format!(
                    "Missing WinRT ABI identity for JavaScript output `{}.{}`",
                    target.identity.namespace, target.identity.name
                )
            })?;
            let compatibility_aliases = target.compatibility_aliases.clone();
            let implementation_name = if current_identities.contains(&target.identity) {
                target.projected_name.clone()
            } else {
                previous_implementations
                    .get(&target.identity)
                    .cloned()
                    .ok_or_else(|| {
                        format!(
                            "Missing implementation name for retained JavaScript output `{}.{}`",
                            target.identity.namespace, target.identity.name
                        )
                    })?
            };
            let mut record = javascript::JavaScriptTypeLayoutRecord::new(
                target.identity.clone(),
                target.projected_name.clone(),
                abi_identity,
            )
            .with_implementation_name(implementation_name)
            .with_compatibility_aliases(compatibility_aliases);
            record.implementation_helpers =
                context.implementation_helpers(&target.identity).to_vec();
            record.reserved_symbols = reserved_by_identity
                .get(&target.identity)
                .map(|symbols| (*symbols).clone())
                .unwrap_or_default();
            if current_identities.contains(&target.identity) {
                for helper in &mut record.implementation_helpers {
                    helper.implementation_name = helper.name.clone();
                }
            }
            Ok(record)
        })
        .collect()
}

fn generated_struct_helper_identities(content: &str) -> Vec<(String, String)> {
    content
        .lines()
        .filter_map(|line| {
            let declaration = line.trim_start().strip_prefix("const ")?;
            let (name, value) = declaration.split_once("_Type = DynWinRtType.structType('")?;
            let (identity, _) = value.split_once('\'')?;
            (!name.is_empty() && !identity.is_empty())
                .then(|| (name.to_string(), identity.to_string()))
        })
        .collect()
}

fn validate_generated_struct_helper_identities_with_plan(
    context: &javascript::JavaScriptProjectionContext,
    output_dir: &Path,
    current: &BTreeMap<String, String>,
    in_memory_modules: Option<
        &BTreeMap<String, dynwinrt_codegen::codegen::projected::GeneratedModule>,
    >,
) -> Result<(), String> {
    let mut owners = current
        .iter()
        .map(|(name, identity)| {
            (
                name.clone(),
                (identity.clone(), "current generation".to_string()),
            )
        })
        .collect::<HashMap<_, _>>();
    for target in context.output_targets() {
        let content_owned;
        let content: &str = if let Some(js) = in_memory_modules
            .and_then(|modules| modules.get(&target.canonical_module))
            .and_then(|module| module.javascript.as_deref())
        {
            js
        } else {
            let path = output_dir.join(format!("{}.js", target.canonical_module));
            if !path.is_file() {
                continue;
            }
            content_owned = fs::read_to_string(&path)
                .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
            &content_owned
        };
        for (name, identity) in generated_struct_helper_identities(content) {
            if let Some((existing, existing_module)) = owners.insert(
                name.clone(),
                (identity.clone(), target.canonical_module.clone()),
            ) && existing != identity
            {
                return Err(format!(
                    "JavaScript struct helper collision: `{existing}` from `{existing_module}` and \
                     `{identity}` from `{}` both export `pack{name}`. Generate these bindings into \
                     separate output directories.",
                    target.canonical_module
                ));
            }
        }
    }
    Ok(())
}

fn validate_generated_struct_helper_identities_against(
    context: &javascript::JavaScriptProjectionContext,
    output_dir: &Path,
    current: &BTreeMap<String, String>,
) -> Result<(), String> {
    validate_generated_struct_helper_identities_with_plan(context, output_dir, current, None)
}

#[cfg(test)]
fn validate_generated_struct_helper_identities(
    context: &javascript::JavaScriptProjectionContext,
    output_dir: &Path,
) -> Result<(), String> {
    validate_generated_struct_helper_identities_with_plan(
        context,
        output_dir,
        &BTreeMap::new(),
        None,
    )
}

fn validate_unique_class_output_names(classes: &[meta::ClassMeta]) -> Result<(), String> {
    let mut full_name_by_short_name: HashMap<&str, &str> = HashMap::new();
    for class in classes {
        match full_name_by_short_name.get(class.name.as_str()) {
            Some(existing) if *existing != class.full_name => {
                return Err(format!(
                    "Cannot generate `{}` and `{}` in one output directory because both use \
                     the short class name `{}`. Generate them separately or select only one type.",
                    existing, class.full_name, class.name
                ));
            }
            Some(_) => {}
            None => {
                full_name_by_short_name.insert(&class.name, &class.full_name);
            }
        }
    }
    Ok(())
}

fn load_effective_generation_plan(
    context: &javascript::JavaScriptProjectionContext,
    output_dir: &Path,
    regenerated_modules: &HashSet<String>,
) -> Result<dynwinrt_codegen::codegen::projected::GenerationPlan, String> {
    use dynwinrt_codegen::codegen::projected::{GeneratedModule, GenerationPlan};

    let mut plan = GenerationPlan::default();
    let mut retained_public_modules = BTreeSet::new();
    for target in context.output_targets() {
        if output_dir
            .join(format!("{}.js", target.canonical_module))
            .is_file()
            && output_dir
                .join(format!("{}.d.ts", target.canonical_module))
                .is_file()
        {
            plan.insert(GeneratedModule::retained(&target.canonical_module))?;
            if target.identity.kind != javascript::JavaScriptTypeKind::Delegate
                && !regenerated_modules.contains(&target.canonical_module)
            {
                retained_public_modules.insert(target.canonical_module.clone());
            }
        }
    }

    // Incremental generation may retain modules from the previous inventory.
    // Their user-facing exports are loaded only from the previous root metadata;
    // newly rendered JavaScript is never parsed.
    let index_path = output_dir.join("index.d.ts");
    let mut indexed_modules = BTreeSet::new();
    if index_path.is_file() {
        let index = fs::read_to_string(&index_path)
            .map_err(|error| format!("Failed to read {}: {error}", index_path.display()))?;
        for line in index.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with("//") {
                continue;
            }
            let type_only = line.starts_with("export type ");
            let metadata_line = if type_only {
                line.replacen("export type ", "export ", 1)
            } else {
                line.to_string()
            };
            let (names, module) = parse_root_export_metadata(&metadata_line).ok_or_else(|| {
                format!(
                    "Invalid retained JavaScript root export metadata in {}: `{line}`",
                    index_path.display()
                )
            })?;
            // COM subpaths are planned independently from the `com/` manifest.
            if module.starts_with("com/") && !plan.modules.contains_key(&module) {
                continue;
            }
            indexed_modules.insert(module.clone());
            if module == "lifetime" {
                let mut retained = GeneratedModule::retained("lifetime");
                retained.public_exports.extend(names);
                plan.insert(retained)?;
            } else if let Some(retained) = plan.modules.get_mut(&module) {
                if type_only {
                    retained.public_type_exports.extend(names);
                } else {
                    retained.public_exports.extend(names);
                }
            } else {
                return Err(format!(
                    "Retained JavaScript root export metadata references missing canonical module `{module}`"
                ));
            }
        }
    } else if !retained_public_modules.is_empty() {
        return Err(format!(
            "Retained JavaScript modules require root export metadata in {}",
            index_path.display()
        ));
    }
    if let Some(module) = retained_public_modules.difference(&indexed_modules).next() {
        return Err(format!(
            "Retained JavaScript module `{module}` is missing root export metadata in {}",
            index_path.display()
        ));
    }
    for target in context.output_targets() {
        if regenerated_modules.contains(&target.canonical_module) {
            continue;
        }
        let Some(module) = plan.modules.get_mut(&target.canonical_module) else {
            continue;
        };
        if target.identity.kind == javascript::JavaScriptTypeKind::Struct {
            if target.collides {
                module
                    .public_exports
                    .remove(&format!("pack{}", target.identity.name));
                module
                    .public_exports
                    .remove(&format!("unpack{}", target.identity.name));
                module.public_type_exports.remove(&target.identity.name);
            }
            let retained_struct_alias = target.compatibility_aliases.iter().any(|alias| {
                module.public_exports.contains(&format!("pack{alias}"))
                    || module.public_type_exports.contains(alias)
            });
            for alias in &target.compatibility_aliases {
                module.public_exports.remove(&format!("pack{alias}"));
                module.public_exports.remove(&format!("unpack{alias}"));
                module.public_type_exports.remove(alias);
            }
            let pack_name = format!("pack{}", target.projected_name);
            let unpack_name = format!("unpack{}", target.projected_name);
            if retained_struct_alias {
                module.public_exports.insert(pack_name.clone());
                module.public_exports.insert(unpack_name.clone());
                module
                    .public_type_exports
                    .insert(target.projected_name.clone());
            }
            if !module.public_exports.contains(&pack_name) {
                return Err(format!(
                    "Retained JavaScript struct module `{}` does not export `{pack_name}` in {}",
                    target.canonical_module,
                    index_path.display()
                ));
            }
            module.primary_exports.insert(pack_name);
            module.primary_exports.insert(unpack_name);
            module
                .primary_type_exports
                .insert(target.projected_name.clone());
            module.compatibility_aliases = target.compatibility_aliases.clone();
            continue;
        }
        if target.collides {
            module.public_exports.remove(&target.identity.name);
        }
        let retained_projected_alias = target
            .compatibility_aliases
            .iter()
            .any(|alias| module.public_exports.contains(alias));
        for alias in &target.compatibility_aliases {
            module.public_exports.remove(alias);
        }
        if target.identity.kind != javascript::JavaScriptTypeKind::Delegate {
            if retained_projected_alias {
                module.public_exports.insert(target.projected_name.clone());
            }
            if !module.public_exports.contains(&target.projected_name) {
                return Err(format!(
                    "Retained JavaScript module `{}` does not export its projected type `{}` in {}",
                    target.canonical_module,
                    target.projected_name,
                    index_path.display()
                ));
            }
            module.primary_export = Some(target.projected_name.clone());
        }
        if !module.public_type_exports.is_empty() {
            module.public_type_exports = context
                .implementation_helpers(&target.identity)
                .iter()
                .filter(|helper| !helper.is_value_export())
                .map(|helper| helper.name.clone())
                .collect();
        }
        if target.identity.kind == javascript::JavaScriptTypeKind::Delegate {
            // A delegate module can also own public struct pack/unpack functions.
            module
                .public_exports
                .retain(|name| !target.previous_value_helpers.contains(name));
            module.public_exports.extend(
                context
                    .implementation_helpers(&target.identity)
                    .iter()
                    .filter(|helper| helper.is_value_export())
                    .map(|helper| helper.name.clone()),
            );
        }
        module.compatibility_aliases = target.compatibility_aliases.clone();
    }
    Ok(plan)
}

fn parse_root_export_metadata(line: &str) -> Option<(Vec<String>, String)> {
    let line = line.trim().trim_end_matches(';');
    let rest = line.strip_prefix("export {")?;
    let (names, source) = rest.split_once("} from './")?;
    let module = source.strip_suffix(".js'")?.to_string();
    let names = names
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    (!names.is_empty()).then_some((names, module))
}

fn write_generation_plan_modules(
    output_dir: &Path,
    plan: &dynwinrt_codegen::codegen::projected::GenerationPlan,
) -> Result<(), String> {
    let mut verified_dirs = VerifiedOutputDirs::new(output_dir)?;
    let mut tasks: Vec<(PathBuf, PathBuf, &str, &str)> = Vec::new();
    for module in plan.modules.values() {
        let (Some(js), Some(dts)) = (&module.javascript, &module.declarations) else {
            continue;
        };
        let js_path = output_dir.join(format!("{}.js", module.canonical_module));
        let dts_path = output_dir.join(format!("{}.d.ts", module.canonical_module));
        verified_dirs.verify_parent(&js_path)?;
        verified_dirs.verify_parent(&dts_path)?;
        tasks.push((js_path, dts_path, js.as_str(), dts.as_str()));
    }
    let results = parallel_map_indexed(&tasks, |(js_path, dts_path, js, dts)| {
        write_generated_javascript_file_verified_parent(js_path, js)?;
        write_generated_javascript_file_verified_parent(dts_path, dts)?;
        Ok::<(), String>(())
    });
    for result in results {
        result?;
    }
    if !tasks.is_empty() {
        let mut lines = String::new();
        for (js_path, _, _, _) in &tasks {
            if !lines.is_empty() {
                lines.push('\n');
            }
            lines.push_str("Generated ");
            lines.push_str(&js_path.display().to_string());
        }
        println!("{lines}");
    }
    Ok(())
}

fn emit_javascript_projected_file(
    context: &javascript::JavaScriptProjectionContext,
    mut projected: dynwinrt_codegen::codegen::projected::ProjectedFile,
) -> Result<dynwinrt_codegen::codegen::projected::GeneratedModule, String> {
    use dynwinrt_codegen::codegen::projected::{GeneratedModule, PlannedImport};

    let public_exports = projected.public_exports();
    let public_type_exports = projected.public_type_exports();
    let internal_exports = projected.internal_exports();
    let dependencies = projected
        .imports
        .iter()
        .map(|import| {
            if import.is_runtime_package {
                return None;
            }
            import
                .from
                .strip_prefix("./")
                .and_then(|source| source.strip_suffix(".js"))
                .map(|name| {
                    context.output_target(name).map_or_else(
                        || name.to_string(),
                        |target| target.canonical_module.clone(),
                    )
                })
        })
        .collect::<Vec<_>>();
    let target = context
        .configure_projected_file(&mut projected)
        .ok_or_else(|| {
            format!(
                "JavaScript module layout does not contain projected type `{}`",
                projected.name
            )
        })?;
    let mut js = render_js::render(&projected);
    let mut dts = render_dts::render(&projected);
    let lifetime = javascript::root_relative_module(&target.canonical_module, "lifetime");
    js = js.replace(
        "require('./lifetime.js')",
        &format!("require('{lifetime}.js')"),
    );
    if target.collides {
        if target.identity.kind == javascript::JavaScriptTypeKind::Delegate {
            js.push_str(&format!(
                "exports.IID_{native} = exports.IID_{projected};\n\
                 exports.{native}_PARAM_TYPES = exports.{projected}_PARAM_TYPES;\n",
                native = target.identity.name,
                projected = target.projected_name,
            ));
            dts.push_str(&format!(
                "\nexport {{ IID_{projected} as IID_{native}, \
                 {projected}_PARAM_TYPES as {native}_PARAM_TYPES }};\n\
                 export type {native} = {projected};\n",
                projected = target.projected_name,
                native = target.identity.name,
            ));
        } else if target.identity.kind == javascript::JavaScriptTypeKind::Struct {
            js.push_str(&format!(
                "exports.pack{native} = exports.pack{projected};\n\
                 exports.unpack{native} = exports.unpack{projected};\n\
                 exports.{native}_Type = exports.{projected}_Type;\n",
                native = target.identity.name,
                projected = target.projected_name,
            ));
            dts.push_str(&format!(
                "\nexport {{ pack{projected} as pack{native}, \
                 unpack{projected} as unpack{native}, \
                 {projected}_Type as {native}_Type }};\n\
                 export type {native} = {projected};\n",
                projected = target.projected_name,
                native = target.identity.name,
            ));
        } else {
            if js.contains(&format!("exports.{} =", target.projected_name)) {
                js.push_str(&format!(
                    "exports.{native} = {projected};\n",
                    native = target.identity.name,
                    projected = target.projected_name,
                ));
            }
            let projected_iid = format!("exports.IID_{} =", target.projected_name);
            if js.contains(&projected_iid) {
                js.push_str(&format!(
                    "exports.IID_{native} = exports.IID_{projected};\n",
                    native = target.identity.name,
                    projected = target.projected_name,
                ));
            }
            dts.push_str(&format!(
                "\nexport {{ {projected} as {native} }};\n",
                projected = target.projected_name,
                native = target.identity.name,
            ));
            if dts.contains(&format!("IID_{}", target.projected_name)) {
                dts.push_str(&format!(
                    "export {{ IID_{projected} as IID_{native} }};\n",
                    projected = target.projected_name,
                    native = target.identity.name,
                ));
            }
        }
    }
    for alias in &target.compatibility_aliases {
        if target.identity.kind == javascript::JavaScriptTypeKind::Delegate {
            js.push_str(&format!(
                "exports.IID_{alias} = exports.IID_{projected};\n\
                 exports.{alias}_PARAM_TYPES = exports.{projected}_PARAM_TYPES;\n",
                projected = target.projected_name,
            ));
            dts.push_str(&format!(
                "\nexport {{ IID_{projected} as IID_{alias}, \
                 {projected}_PARAM_TYPES as {alias}_PARAM_TYPES }};\n\
                 export type {alias} = {projected};\n",
                projected = target.projected_name,
            ));
        } else if target.identity.kind == javascript::JavaScriptTypeKind::Struct {
            js.push_str(&format!(
                "exports.pack{alias} = exports.pack{projected};\n\
                 exports.unpack{alias} = exports.unpack{projected};\n\
                 exports.{alias}_Type = exports.{projected}_Type;\n",
                projected = target.projected_name,
            ));
            dts.push_str(&format!(
                "\nexport {{ pack{projected} as pack{alias}, \
                 unpack{projected} as unpack{alias}, \
                 {projected}_Type as {alias}_Type }};\n\
                 export type {alias} = {projected};\n",
                projected = target.projected_name,
            ));
        } else {
            if js.contains(&format!("exports.{} =", target.projected_name)) {
                js.push_str(&format!(
                    "exports.{alias} = {projected};\n",
                    projected = target.projected_name,
                ));
            }
            if js.contains(&format!("exports.IID_{} =", target.projected_name)) {
                js.push_str(&format!(
                    "exports.IID_{alias} = exports.IID_{projected};\n",
                    projected = target.projected_name,
                ));
            }
            dts.push_str(&format!(
                "\nexport {{ {projected} as {alias} }};\n",
                projected = target.projected_name,
            ));
            if dts.contains(&format!("IID_{}", target.projected_name)) {
                dts.push_str(&format!(
                    "export {{ IID_{projected} as IID_{alias} }};\n",
                    projected = target.projected_name,
                ));
            }
        }
    }
    let imports = projected
        .imports
        .iter()
        .zip(dependencies)
        .map(|(import, canonical_dependency)| PlannedImport {
            source: import.from.clone(),
            symbols: import.symbols.iter().cloned().collect(),
            runtime_only: import.runtime_only,
            dts_only: import.dts_only,
            is_runtime_package: import.is_runtime_package,
            canonical_dependency,
        })
        .collect();
    let (primary_export, primary_exports, primary_type_exports) = match target.identity.kind {
        javascript::JavaScriptTypeKind::Delegate => (None, BTreeSet::new(), BTreeSet::new()),
        javascript::JavaScriptTypeKind::Struct => (
            None,
            BTreeSet::from([
                format!("pack{}", target.projected_name),
                format!("unpack{}", target.projected_name),
            ]),
            BTreeSet::from([target.projected_name.clone()]),
        ),
        _ => (
            Some(target.projected_name.clone()),
            BTreeSet::new(),
            BTreeSet::new(),
        ),
    };
    Ok(GeneratedModule {
        canonical_module: target.canonical_module.clone(),
        package_subpath: target.canonical_module,
        javascript: Some(js),
        declarations: Some(dts),
        imports,
        public_exports,
        public_type_exports,
        primary_export,
        primary_exports,
        primary_type_exports,
        internal_exports,
        compatibility_aliases: target.compatibility_aliases,
    })
}

struct VerifiedOutputDirs {
    root: PathBuf,
    canonical_root: PathBuf,
    verified_parents: HashSet<PathBuf>,
}

impl VerifiedOutputDirs {
    fn new(output_dir: &Path) -> Result<Self, String> {
        if !output_dir.exists() {
            fs::create_dir_all(output_dir).map_err(|error| {
                format!(
                    "Failed to create JavaScript output directory {}: {error}",
                    output_dir.display()
                )
            })?;
        }
        let canonical_root = fs::canonicalize(output_dir)
            .map_err(|error| format!("Failed to resolve {}: {error}", output_dir.display()))?;
        let mut verified_parents = HashSet::new();
        verified_parents.insert(PathBuf::new());
        Ok(Self {
            root: output_dir.to_path_buf(),
            canonical_root,
            verified_parents,
        })
    }

    fn verify_parent(&mut self, destination: &Path) -> Result<(), String> {
        let relative = destination.strip_prefix(&self.root).map_err(|_| {
            format!(
                "Generated JavaScript path '{}' is outside output directory '{}'",
                destination.display(),
                self.root.display()
            )
        })?;
        let relative_parent = relative.parent().unwrap_or_else(|| Path::new(""));
        if self.verified_parents.contains(relative_parent) {
            return Ok(());
        }
        let mut current = self.root.clone();
        let mut rel_so_far = PathBuf::new();
        for component in relative_parent.components() {
            let std::path::Component::Normal(segment) = component else {
                return Err(format!(
                    "Generated JavaScript path '{}' contains an unsafe component",
                    destination.display()
                ));
            };
            current.push(segment);
            rel_so_far.push(segment);
            if self.verified_parents.contains(&rel_so_far) {
                continue;
            }
            if current.exists() {
                let metadata = fs::symlink_metadata(&current)
                    .map_err(|error| format!("Failed to inspect {}: {error}", current.display()))?;
                if is_link_or_reparse_point(&metadata) {
                    return Err(format!(
                        "Refusing to write generated JavaScript through linked directory '{}'",
                        current.display()
                    ));
                }
                if !metadata.is_dir() {
                    return Err(format!(
                        "Generated JavaScript parent '{}' is not a directory",
                        current.display()
                    ));
                }
            } else {
                fs::create_dir(&current)
                    .map_err(|error| format!("Failed to create {}: {error}", current.display()))?;
            }
        }
        let resolved_parent = fs::canonicalize(&current)
            .map_err(|error| format!("Failed to resolve {}: {error}", current.display()))?;
        if !resolved_parent.starts_with(&self.canonical_root) {
            return Err(format!(
                "Resolved JavaScript parent '{}' escapes output directory '{}'",
                resolved_parent.display(),
                self.canonical_root.display()
            ));
        }
        let mut rel_acc = PathBuf::new();
        for component in relative_parent.components() {
            if let std::path::Component::Normal(segment) = component {
                rel_acc.push(segment);
                self.verified_parents.insert(rel_acc.clone());
            }
        }
        Ok(())
    }
}

fn ensure_safe_generated_parent(output_dir: &Path, destination: &Path) -> Result<(), String> {
    let mut dirs = VerifiedOutputDirs::new(output_dir)?;
    dirs.verify_parent(destination)
}

fn is_link_or_reparse_point(metadata: &fs::Metadata) -> bool {
    let mut is_link = metadata.file_type().is_symlink();
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        is_link |= metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    }
    is_link
}

fn ensure_generated_tree_has_no_links(output_dir: &Path) -> Result<(), String> {
    fn visit(current: &Path) -> Result<(), String> {
        let entries = fs::read_dir(current)
            .map_err(|error| format!("Failed to read {}: {error}", current.display()))?;
        for entry in entries {
            let entry =
                entry.map_err(|error| format!("Failed to read directory entry: {error}"))?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)
                .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))?;
            if is_link_or_reparse_point(&metadata) {
                return Err(format!(
                    "Generated JavaScript output contains linked path '{}'",
                    path.display()
                ));
            }
            if metadata.is_dir() {
                visit(&path)?;
            }
        }
        Ok(())
    }
    visit(output_dir)
}

fn ensure_safe_generated_destination(output_dir: &Path, destination: &Path) -> Result<(), String> {
    ensure_safe_generated_parent(output_dir, destination)?;
    match fs::symlink_metadata(destination) {
        Ok(metadata) if is_link_or_reparse_point(&metadata) => Err(format!(
            "Refusing to write generated JavaScript through linked file '{}'",
            destination.display()
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "Failed to inspect generated JavaScript destination {}: {error}",
            destination.display()
        )),
    }
}

fn write_generated_javascript_file_verified_parent(
    path: &Path,
    content: &str,
) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if is_link_or_reparse_point(&metadata) => {
            return Err(format!(
                "Refusing to write generated JavaScript through linked file '{}'",
                path.display()
            ));
        }
        Ok(metadata) if metadata.is_file() => {
            if !fs::read_to_string(path)
                .map(|existing| existing.starts_with("// Generated by dynwinrt-codegen"))
                .unwrap_or(false)
            {
                return Err(format!(
                    "Refusing to overwrite non-generated JavaScript binding '{}'",
                    path.display()
                ));
            }
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Failed to inspect generated JavaScript destination {}: {error}",
                path.display()
            ));
        }
    }
    write_file(path, content)
}

#[allow(dead_code)]
fn write_generated_javascript_file(
    output_dir: &Path,
    path: &Path,
    content: &str,
) -> Result<(), String> {
    ensure_safe_generated_parent(output_dir, path)?;
    write_generated_javascript_file_verified_parent(path, content)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn generate_js_files(
    context: &javascript::JavaScriptProjectionContext,
    output_dir: &Path,
    all_classes: &[meta::ClassMeta],
    all_interfaces: &[meta::InterfaceMeta],
    all_enums: &[TypeMeta],
    shared_interfaces: &[meta::InterfaceMeta],
    known_types: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
    shared_iids: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    delegate_sig_refs: &HashMap<String, Vec<String>>,
) -> Result<dynwinrt_codegen::codegen::projected::GenerationPlan, String> {
    generate_js_files_with_structs(
        context,
        output_dir,
        all_classes,
        all_interfaces,
        all_enums,
        &[],
        shared_interfaces,
        known_types,
        delegate_type_names,
        shared_iids,
        delegate_sigs,
        delegate_sig_refs,
    )
}

#[allow(clippy::too_many_arguments)]
fn generate_js_files_with_structs(
    context: &javascript::JavaScriptProjectionContext,
    output_dir: &Path,
    all_classes: &[meta::ClassMeta],
    all_interfaces: &[meta::InterfaceMeta],
    all_enums: &[TypeMeta],
    all_structs: &[TypeMeta],
    shared_interfaces: &[meta::InterfaceMeta],
    known_types: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
    shared_iids: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    delegate_sig_refs: &HashMap<String, Vec<String>>,
) -> Result<dynwinrt_codegen::codegen::projected::GenerationPlan, String> {
    // Exclusive interfaces paired with a runtime class are implementation
    // details. The projected layout already qualifies genuine cross-namespace
    // collisions, so this name check only removes those class-owned entries.
    let class_names: HashSet<&str> = all_classes.iter().map(|c| c.name.as_str()).collect();

    // Interface entries with no IID and no generic PIID are synthesized stubs
    // (typically parameterized instantiations named after a class type
    // parameter, e.g. `UIElement` from `IIterable<UIElement>`). They must not
    // be emitted — the file would have a broken `registerInterface` call with
    // no matching IID declaration and would overwrite any real class file of
    // the same name.
    fn is_emittable_interface(iface: &meta::InterfaceMeta) -> bool {
        !iface.iid.is_empty()
    }

    let all_interface_modules = all_interfaces
        .iter()
        .filter(|iface| !class_names.contains(iface.name.as_str()) && is_emittable_interface(iface))
        .filter_map(|iface| {
            context
                .output_target(&iface.name)
                .map(|target| target.canonical_module.clone())
        })
        .collect::<HashSet<_>>();
    let mut regenerated_modules = all_classes
        .iter()
        .filter_map(|class| {
            context
                .output_target(&class.name)
                .map(|target| target.canonical_module.clone())
        })
        .chain(all_interface_modules.iter().cloned())
        .collect::<HashSet<_>>();
    regenerated_modules.extend(shared_interfaces.iter().filter_map(|iface| {
        (!class_names.contains(iface.name.as_str()) && is_emittable_interface(iface))
            .then(|| context.output_target(&iface.name))
            .flatten()
            .map(|target| target.canonical_module.clone())
    }));
    regenerated_modules.extend(all_enums.iter().filter_map(|en| {
        let TypeMeta::Enum { name, .. } = en else {
            return None;
        };
        (!name.contains('<') && !class_names.contains(name.as_str()))
            .then(|| context.output_target(name))
            .flatten()
            .map(|target| target.canonical_module.clone())
    }));
    regenerated_modules.extend(all_structs.iter().filter_map(|structure| {
        let TypeMeta::Struct { name, .. } = structure else {
            return None;
        };
        (name != "HResult" && !class_names.contains(name.as_str()))
            .then(|| context.output_target(name))
            .flatten()
            .map(|target| target.canonical_module.clone())
    }));
    let mut plan = load_effective_generation_plan(context, output_dir, &regenerated_modules)?;
    let mut interface_lookup: HashMap<dynwinrt_codegen::types::TypeIdentity, &meta::InterfaceMeta> =
        HashMap::new();
    for iface in shared_interfaces.iter().chain(all_interfaces.iter()) {
        interface_lookup
            .entry(iface.type_identity())
            .or_insert(iface);
    }
    enum JsWorkItem<'a> {
        Interface(&'a meta::InterfaceMeta),
        Enum(&'a TypeMeta),
        Struct(&'a TypeMeta),
        Class(&'a meta::ClassMeta),
    }

    let mut work_items: Vec<JsWorkItem<'_>> = Vec::new();
    for iface in shared_interfaces {
        if class_names.contains(iface.name.as_str()) {
            continue;
        }
        if !is_emittable_interface(iface) {
            continue;
        }
        if context
            .output_target(&iface.name)
            .is_some_and(|target| all_interface_modules.contains(&target.canonical_module))
        {
            continue;
        }
        work_items.push(JsWorkItem::Interface(iface));
    }
    for iface in all_interfaces {
        if class_names.contains(iface.name.as_str()) {
            continue;
        }
        if !is_emittable_interface(iface) {
            continue;
        }
        work_items.push(JsWorkItem::Interface(iface));
    }
    for en in all_enums {
        if let TypeMeta::Enum { name, .. } = en {
            if name.contains('<') {
                continue;
            } // skip CLR projection types
            if class_names.contains(name.as_str()) {
                continue;
            }
            work_items.push(JsWorkItem::Enum(en));
        }
    }
    let mut emitted_structs = HashSet::new();
    for structure in all_structs {
        if let TypeMeta::Struct { name, .. } = structure {
            if name == "HResult" || class_names.contains(name.as_str()) {
                continue;
            }
            if !emitted_structs.insert(name.as_str()) {
                continue;
            }
            work_items.push(JsWorkItem::Struct(structure));
        }
    }
    // First pass: emit "real" classes. A class is emit-worthy if any of these
    // hold:
    //   * it has a default interface with a resolvable IID (normal
    //     activatable / composable class), OR
    //   * it has factory/statics interfaces (statics-only utility classes such
    //     as `LimitedAccessFeatures`, `AICapabilities`, `PowerManager`), OR
    //   * it has required or overridable methods callable on an inbound obj.
    //
    // Only synthetic parameterized "instantiations" (e.g. `IIterable<UIElement>`
    // reprojected as a class stub) with nothing at all fall through to the
    // stub-emission pass below.
    let mut emitted_class_names: HashSet<String> = HashSet::new();
    let class_is_usable = |class: &meta::ClassMeta| -> bool {
        let has_default_iid = class
            .default_interface
            .as_ref()
            .map_or(false, |di| !di.iid.is_empty());
        let has_statics_or_factory =
            !class.static_interfaces.is_empty() || !class.factory_interfaces.is_empty();
        let has_required = !class.required_interfaces.is_empty();
        has_default_iid || has_statics_or_factory || has_required
    };
    for class in all_classes {
        if !class_is_usable(class) {
            continue;
        }
        work_items.push(JsWorkItem::Class(class));
        emitted_class_names.insert(class.name.clone());
    }

    let runtime_import = context.runtime_import_name().to_string();
    let projected_modules = parallel_map_indexed_with_init(
        &work_items,
        || project::set_import_name(&runtime_import),
        |item| match item {
            JsWorkItem::Interface(iface) => {
                let projected = project::project_interface_with_required(
                    context,
                    iface,
                    known_types,
                    delegate_type_names,
                    delegate_sigs,
                    delegate_sig_refs,
                    &interface_lookup,
                );
                emit_javascript_projected_file(context, projected).map(Some)
            }
            JsWorkItem::Enum(en) => match project::project_enum(en) {
                Some(projected) => emit_javascript_projected_file(context, projected).map(Some),
                None => Ok(None),
            },
            JsWorkItem::Struct(structure) => {
                match project::project_struct(context, structure, known_types) {
                    Some(projected) => emit_javascript_projected_file(context, projected).map(Some),
                    None => Ok(None),
                }
            }
            JsWorkItem::Class(class) => {
                let projected = project::project_class(
                    context,
                    class,
                    known_types,
                    delegate_type_names,
                    shared_iids,
                    delegate_sigs,
                    delegate_sig_refs,
                );
                emit_javascript_projected_file(context, projected).map(Some)
            }
        },
    );
    for module in projected_modules {
        if let Some(module) = module? {
            plan.insert(module)?;
        }
    }
    // Second pass: emit stubs for genuinely empty class shells (parameterized
    // synthetics from the projection layer that carry no methods). Stubs keep
    // ESM barrel imports linkable even when the underlying type isn't
    // constructible at runtime.
    for class in all_classes {
        if class_is_usable(class) {
            continue;
        }
        if emitted_class_names.contains(&class.name) {
            continue;
        }
        let mut stub_js = format!(
            "// Generated by dynwinrt-codegen \u{2014} do not edit\n\
             // Placeholder for a class whose default interface has no IID in\n\
             // the loaded winmd graph. Any attempt to use it will throw.\n\
             const __unavailable = () => {{ throw new Error(\"'{name}' has no default interface in the loaded winmd graph and cannot be constructed. Add its owning package to `additionalWinmds` / `additionalRefs`.\"); }};\n\
             class {name} {{ constructor() {{ __unavailable(); }} }}\n\
             exports.{name} = {name};\n",
            name = class.name,
        );
        let mut stub_dts = format!(
            "// Generated by dynwinrt-codegen \u{2014} do not edit\n\
             // Placeholder: throwing at construction. Typed as a class so
             // other .d.ts files can still use `{name}` as a parameter /
             // return type.\n\
             export declare class {name} {{ private constructor(); }}\n",
            name = class.name,
        );
        let target = context.output_target(&class.name).ok_or_else(|| {
            format!(
                "JavaScript module layout does not contain projected type `{}`",
                class.name
            )
        })?;
        if target.collides {
            stub_js.push_str(&format!(
                "exports.{native} = {projected};\n",
                native = target.identity.name,
                projected = target.projected_name,
            ));
            stub_dts.push_str(&format!(
                "export {{ {projected} as {native} }};\n",
                projected = target.projected_name,
                native = target.identity.name,
            ));
        }
        for alias in &target.compatibility_aliases {
            stub_js.push_str(&format!(
                "exports.{alias} = {projected};\n",
                projected = target.projected_name,
            ));
            stub_dts.push_str(&format!(
                "export {{ {projected} as {alias} }};\n",
                projected = target.projected_name,
            ));
        }
        plan.insert(dynwinrt_codegen::codegen::projected::GeneratedModule {
            canonical_module: target.canonical_module.clone(),
            package_subpath: target.canonical_module.clone(),
            javascript: Some(stub_js),
            declarations: Some(stub_dts),
            imports: Vec::new(),
            public_exports: [target.projected_name.clone()].into_iter().collect(),
            public_type_exports: Default::default(),
            primary_export: Some(target.projected_name.clone()),
            primary_exports: BTreeSet::new(),
            primary_type_exports: BTreeSet::new(),
            internal_exports: BTreeSet::new(),
            compatibility_aliases: target.compatibility_aliases.clone(),
        })?;
        emitted_class_names.insert(class.name.clone());
    }

    plan.validate_dependencies()?;
    write_generation_plan_modules(output_dir, &plan)?;
    Ok(plan)
}

/// Write the four root barrel entries plus `package.json` alongside canonical
/// namespaced implementations.
///
/// The four barrels are:
///   * `index.js`         — CJS `Object.defineProperty` getter barrel — real
///                          values, lazy, default for `require('@winapp/bindings')`.
///   * `index.mjs`        — standard ESM re-export barrel — real values,
///                          tree-shakable for bundlers.
///   * `index.proxy.js`   — legacy CJS Proxy barrel — lexer-visible
///                          `exports.X = ...` assignments for opt-in
///                          compatibility via `@winapp/bindings/proxy`.
///   * `index.d.ts`       — TypeScript declarations shared across every path.
///
/// Root barrels point directly at canonical modules. Package subpaths expose
/// only canonical namespace paths.
#[cfg(test)]
fn write_js_barrel_and_manifest(
    output_dir: &Path,
    plan: &mut dynwinrt_codegen::codegen::projected::GenerationPlan,
) -> Result<(), String> {
    write_js_barrel_and_manifest_with_runtime(output_dir, plan, "@microsoft/dynwinrt")
}

fn write_js_barrel_and_manifest_with_runtime(
    output_dir: &Path,
    plan: &mut dynwinrt_codegen::codegen::projected::GenerationPlan,
    runtime_import: &str,
) -> Result<(), String> {
    use dynwinrt_codegen::codegen::projected::GeneratedModule;

    let js_path = output_dir.join("index.js");
    let mjs_path = output_dir.join("index.mjs");
    let proxy_path = output_dir.join("index.proxy.js");
    let dts_path = output_dir.join("index.d.ts");
    write_lifetime_module_with_runtime(output_dir, runtime_import)?;
    let lifetime = plan
        .modules
        .entry("lifetime".into())
        .or_insert_with(|| GeneratedModule::retained("lifetime"));
    lifetime.public_exports.extend(
        [
            "createProjectedLifetimeScope",
            "withProjectedLifetimeScope",
            "projectAs",
            "releaseProjected",
        ]
        .into_iter()
        .map(str::to_string),
    );

    // Clean up any stale `.index.ts` cache from older codegen versions.
    let stale = output_dir.join(".index.ts");
    if stale.exists() {
        ensure_safe_generated_destination(output_dir, &stale)?;
        fs::remove_file(&stale)
            .map_err(|error| format!("Failed to remove {}: {error}", stale.display()))?;
    }

    // Remove the previous opt-in getter barrel name if it exists from older
    // generated output. `index.js` is now the getter barrel and
    // `index.proxy.js` is the explicit compatibility path.
    let stale_getter = output_dir.join("index.getter.js");
    if stale_getter.exists() {
        ensure_safe_generated_destination(output_dir, &stale_getter)?;
        fs::remove_file(&stale_getter)
            .map_err(|error| format!("Failed to remove {}: {error}", stale_getter.display()))?;
    }

    plan.validate_dependencies()?;
    let index_content = plan.render_root_index();

    let js_content = typescript::esm_index_to_cjs_static_getter(&index_content);
    ensure_safe_generated_destination(output_dir, &js_path)?;
    fs::write(&js_path, &js_content)
        .map_err(|e| format!("Failed to write {}: {}", js_path.display(), e))?;

    let mjs_content = typescript::esm_index_to_esm(&index_content);
    ensure_safe_generated_destination(output_dir, &mjs_path)?;
    fs::write(&mjs_path, &mjs_content)
        .map_err(|e| format!("Failed to write {}: {}", mjs_path.display(), e))?;

    let proxy_content = typescript::esm_index_to_cjs_lazy(&index_content);
    ensure_safe_generated_destination(output_dir, &proxy_path)?;
    fs::write(&proxy_path, &proxy_content)
        .map_err(|e| format!("Failed to write {}: {}", proxy_path.display(), e))?;

    ensure_safe_generated_destination(output_dir, &dts_path)?;
    fs::write(&dts_path, &index_content)
        .map_err(|e| format!("Failed to write {}: {}", dts_path.display(), e))?;

    write_bindings_manifest_with_plan(output_dir, Some(plan))?;

    println!("Generated {}", js_path.display());
    Ok(())
}

fn prepare_com_generation_manifest(
    com_output_dir: &Path,
    updated_roots: &BTreeMap<String, BTreeSet<String>>,
    planned_files: &BTreeMap<String, String>,
) -> Result<ComManifestUpdate, String> {
    let path = com_output_dir.join(COM_MANIFEST_FILE);
    let existing_manifest = read_com_generation_manifest(com_output_dir)?;
    if existing_manifest.is_none() && com_output_dir.join("index.d.ts").is_file() {
        return Err(format!(
            "Existing COM bindings in '{}' have no version {} generation manifest; delete and regenerate the complete bindings directory",
            com_output_dir.display(),
            COM_MANIFEST_VERSION
        ));
    }
    let mut manifest = existing_manifest.unwrap_or_else(|| ComGenerationManifest {
        version: COM_MANIFEST_VERSION,
        roots: BTreeMap::new(),
    });
    if manifest.version != COM_MANIFEST_VERSION {
        return Err(format!(
            "Unsupported COM generation manifest version {} in {}; delete and regenerate the complete bindings directory",
            manifest.version,
            path.display()
        ));
    }

    let mut retained_paths = BTreeMap::<String, (String, BTreeSet<String>)>::new();
    for (root, files) in &manifest.roots {
        for file in files {
            let key = com::windows_relative_path_key(file).map_err(|error| {
                format!("Invalid retained COM manifest path `{file}` for root `{root}`: {error}")
            })?;
            if let Some((existing, owners)) = retained_paths.get_mut(&key) {
                if existing != file {
                    return Err(format!(
                        "Retained COM manifest paths `{existing}` and `{file}` collide on \
                         case-insensitive Windows path key `{key}`"
                    ));
                }
                owners.insert(root.clone());
            } else {
                retained_paths.insert(key, (file.clone(), BTreeSet::from([root.clone()])));
            }
        }
    }
    let updated = updated_roots.keys().cloned().collect::<BTreeSet<_>>();
    for (file, content) in planned_files {
        let key = com::windows_relative_path_key(file)?;
        let Some((retained_path, owners)) = retained_paths.get(&key) else {
            continue;
        };
        let outside_owners = owners.difference(&updated).collect::<Vec<_>>();
        if outside_owners.is_empty() {
            continue;
        }
        if retained_path != file {
            return Err(format!(
                "Planned COM path `{file}` collides with retained path `{retained_path}` \
                 owned by {}",
                outside_owners
                    .iter()
                    .map(|owner| owner.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let staged_path = com_output_dir.join(retained_path);
        if !staged_path.is_file() {
            return Err(format!(
                "Cannot share planned COM path `{file}` with retained root ownership {}: \
                 staged file is missing",
                outside_owners
                    .iter()
                    .map(|owner| owner.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let existing = fs::read(&staged_path)
            .map_err(|error| format!("Failed to read {}: {error}", staged_path.display()))?;
        if existing != content.as_bytes() {
            return Err(format!(
                "Cannot overwrite shared COM path `{file}` owned by {}: planned bytes differ \
                 from the staged public identity",
                outside_owners
                    .iter()
                    .map(|owner| owner.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }

    let previous_files = updated_roots
        .keys()
        .filter_map(|root| manifest.roots.get(root))
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>();
    for (root, files) in updated_roots {
        manifest.roots.insert(root.clone(), files.clone());
    }
    let retained_files = manifest
        .roots
        .values()
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>();
    let stale_files = previous_files
        .difference(&retained_files)
        .cloned()
        .collect::<BTreeSet<_>>();
    for stale in &stale_files {
        com::windows_relative_path_key(stale)
            .map_err(|error| format!("Invalid stale COM manifest path `{stale}`: {error}"))?;
        let relative = Path::new(stale);
        let components = relative.components().collect::<Vec<_>>();
        let all_normal = components
            .iter()
            .all(|component| matches!(component, std::path::Component::Normal(_)));
        let safe_location = all_normal && !components.is_empty();
        if !safe_location || !(stale.ends_with(".js") || stale.ends_with(".d.ts")) {
            return Err(format!(
                "Refusing unsafe path `{stale}` in COM generation manifest {}",
                path.display()
            ));
        }
    }
    Ok(ComManifestUpdate {
        manifest,
        stale_files,
    })
}

fn apply_com_generation_manifest(
    com_output_dir: &Path,
    update: ComManifestUpdate,
) -> Result<(), String> {
    let output_dir = com_output_dir.parent().unwrap_or(com_output_dir);
    let path = com_output_dir.join(COM_MANIFEST_FILE);
    for stale in &update.stale_files {
        let stale_path = com_output_dir.join(stale);
        ensure_safe_generated_destination(output_dir, &stale_path)?;
        if stale_path.exists() {
            fs::remove_file(&stale_path)
                .map_err(|error| format!("Failed to remove {}: {error}", stale_path.display()))?;
            remove_empty_com_parents(stale_path.parent(), com_output_dir)?;
        }
    }

    let content = serde_json::to_string_pretty(&update.manifest)
        .map_err(|error| format!("Failed to serialize COM generation manifest: {error}"))?;
    ensure_safe_generated_destination(output_dir, &path)?;
    fs::write(&path, format!("{content}\n"))
        .map_err(|error| format!("Failed to write {}: {error}", path.display()))
}

fn read_com_generation_manifest(
    com_output_dir: &Path,
) -> Result<Option<ComGenerationManifest>, String> {
    let path = com_output_dir.join(COM_MANIFEST_FILE);
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(&path)
        .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
    serde_json::from_str::<ComGenerationManifest>(&content)
        .map(Some)
        .map_err(|error| {
            format!(
                "Invalid COM generation manifest {}: {error}",
                path.display()
            )
        })
}

fn remove_empty_com_parents(
    mut current: Option<&Path>,
    com_output_dir: &Path,
) -> Result<(), String> {
    while let Some(directory) = current {
        if directory == com_output_dir {
            break;
        }
        match fs::remove_dir(directory) {
            Ok(()) => current = directory.parent(),
            Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                current = directory.parent();
            }
            Err(error) => {
                return Err(format!(
                    "Failed to remove empty COM output directory {}: {error}",
                    directory.display()
                ));
            }
        }
    }
    Ok(())
}

const GENERATED_UNSAFE_PACKAGE_FILES: [&str; 7] = [
    "unsafe/index.js",
    "unsafe/index.mjs",
    "unsafe/index.d.ts",
    "unsafe/package.json",
    "unsafe/support.json",
    "unsafe/runtime.js",
    "unsafe/runtime.d.ts",
];

#[derive(Clone, Debug, Eq, PartialEq)]
struct GeneratedUnsafePackagePlan {
    files: Vec<(String, String)>,
    remove_existing: bool,
}

fn remove_generated_unsafe_package_files(com_output_dir: &Path) -> Result<(), String> {
    for relative in GENERATED_UNSAFE_PACKAGE_FILES {
        let path = com_output_dir.join(relative);
        if path.exists() {
            fs::remove_file(&path)
                .map_err(|error| format!("Failed to remove {}: {error}", path.display()))?;
        }
    }
    Ok(())
}

fn prepare_generated_unsafe_package(
    com_output_dir: &Path,
    outputs: &[PlannedComRoot],
) -> Result<GeneratedUnsafePackagePlan, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ExistingSupport {
        schema_version: u32,
        interfaces: Vec<com::UnsafeInterfaceSupport>,
    }

    let support_path = com_output_dir.join("unsafe").join("support.json");
    let mut supports = if support_path.exists() {
        let content = fs::read_to_string(&support_path)
            .map_err(|error| format!("Failed to read {}: {error}", support_path.display()))?;
        let existing: ExistingSupport = serde_json::from_str(&content)
            .map_err(|error| format!("Invalid {}: {error}", support_path.display()))?;
        if existing.schema_version != com::UNSAFE_SUPPORT_SCHEMA_VERSION {
            return Err(format!(
                "Unsupported generated unsafe support schema {} (expected {}); delete and regenerate the complete bindings directory",
                existing.schema_version,
                com::UNSAFE_SUPPORT_SCHEMA_VERSION
            ));
        }
        existing.interfaces
    } else {
        Vec::new()
    };
    let updated = outputs
        .iter()
        .map(|output| output.root.as_str())
        .collect::<BTreeSet<_>>();
    supports.retain(|support| !updated.contains(support.interface_name.as_str()));
    supports.extend(
        outputs
            .iter()
            .filter_map(|output| output.unsafe_support.clone()),
    );
    supports.sort_by(|left, right| left.interface_name.cmp(&right.interface_name));
    if supports.is_empty() {
        return Ok(GeneratedUnsafePackagePlan {
            files: Vec::new(),
            remove_existing: support_path.exists(),
        });
    }
    Ok(GeneratedUnsafePackagePlan {
        files: com::render_unsafe_package_files(&supports)?,
        remove_existing: false,
    })
}

fn write_com_js_barrel(com_output_dir: &Path) -> Result<(), String> {
    let output_dir = com_output_dir.parent().unwrap_or(com_output_dir);
    ensure_safe_generated_parent(output_dir, &com_output_dir.join(".dynwinrt-write-check"))?;
    let mut modules: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut contents: BTreeMap<String, String> = BTreeMap::new();
    collect_com_barrel_modules(com_output_dir, com_output_dir, &mut modules, &mut contents)?;
    deduplicate_com_barrel_exports(&mut modules, &contents)?;
    modules.retain(|_, exports| !exports.is_empty());

    let mut index = String::from("// Generated by dynwinrt-codegen - do not edit\n");
    for (module, exports) in &modules {
        index.push_str(&format!(
            "export {{ {} }} from './{module}.js';\n",
            exports.iter().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let cjs_index = typescript::esm_index_to_cjs_getter(&index);
    let esm_index = typescript::esm_index_to_esm(&index);
    let index_js = com_output_dir.join("index.js");
    let index_mjs = com_output_dir.join("index.mjs");
    let index_dts = com_output_dir.join("index.d.ts");
    let package_json = com_output_dir.join("package.json");
    for path in [&index_js, &index_mjs, &index_dts, &package_json] {
        ensure_safe_generated_destination(output_dir, path)?;
    }
    fs::write(&index_js, &cjs_index)
        .map_err(|error| format!("Failed to write COM index.js: {error}"))?;
    fs::write(&index_mjs, &esm_index)
        .map_err(|error| format!("Failed to write COM index.mjs: {error}"))?;
    fs::write(&index_dts, &index)
        .map_err(|error| format!("Failed to write COM index.d.ts: {error}"))?;

    let package = "{\n  \"type\": \"commonjs\",\n  \"sideEffects\": false\n}\n";
    fs::write(&package_json, package)
        .map_err(|error| format!("Failed to write COM package boundary: {error}"))?;
    Ok(())
}

fn deduplicate_com_barrel_exports(
    modules: &mut BTreeMap<String, BTreeSet<String>>,
    contents: &BTreeMap<String, String>,
) -> Result<(), String> {
    let mut owners = BTreeMap::<String, Vec<(String, Option<String>)>>::new();
    for (module, exports) in modules.iter() {
        let content = &contents[module];
        for name in exports {
            owners
                .entry(name.clone())
                .or_default()
                .push((module.clone(), native_pod_factory_signature(content, name)));
        }
    }
    for (name, owners) in owners {
        if owners.len() < 2 {
            continue;
        }
        let shared_factory = owners[0].1.is_some()
            && owners
                .iter()
                .all(|(_, signature)| signature == &owners[0].1);
        for (index, (module, _)) in owners.into_iter().enumerate() {
            if !shared_factory || index > 0 {
                modules
                    .get_mut(&module)
                    .expect("barrel module exists")
                    .remove(&name);
            }
        }
    }
    Ok(())
}

fn collect_com_barrel_modules(
    com_output_dir: &Path,
    current: &Path,
    modules: &mut BTreeMap<String, BTreeSet<String>>,
    contents: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let mut entries = fs::read_dir(current)
        .map_err(|error| {
            format!(
                "Failed to read COM output directory {}: {error}",
                current.display()
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            format!(
                "Failed to read COM output directory {}: {error}",
                current.display()
            )
        })?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))?;
        if is_link_or_reparse_point(&metadata) {
            continue;
        }
        if metadata.is_dir() {
            if current == com_output_dir && entry.file_name() == std::ffi::OsStr::new("unsafe") {
                continue;
            }
            collect_com_barrel_modules(com_output_dir, &path, modules, contents)?;
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if file_name == "index.js" || !file_name.ends_with(".js") {
            continue;
        }
        let relative = path
            .strip_prefix(com_output_dir)
            .expect("recursive COM path remains under output root");
        let module = relative
            .to_string_lossy()
            .replace('\\', "/")
            .strip_suffix(".js")
            .expect("JavaScript suffix checked")
            .to_string();
        let content = fs::read_to_string(&path)
            .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
        let exports = collect_com_cjs_exports(&content);
        if !exports.is_empty() {
            modules.insert(module.clone(), exports);
            contents.insert(module, content);
        }
    }
    Ok(())
}

fn native_pod_factory_signature(content: &str, export_name: &str) -> Option<String> {
    let pod_name = export_name.strip_prefix("create")?;
    if pod_name.is_empty() {
        return None;
    }
    let pod_name = pod_name.strip_suffix("Array").unwrap_or(pod_name);
    [
        format!("const _nativeLayout_{pod_name} = "),
        format!("const _nativeUnionLayout_{pod_name} = "),
    ]
    .into_iter()
    .find_map(|prefix| {
        content
            .lines()
            .find(|line| line.starts_with(&prefix))
            .map(str::to_string)
    })
}

fn finalize_com_generation(output_dir: &Path) -> Result<(), String> {
    write_bindings_manifest(output_dir)
}

fn collect_com_index_modules(index: &str) -> BTreeSet<String> {
    index
        .lines()
        .filter_map(|line| {
            let (_, module) = line.split_once(" from './")?;
            let module = module.strip_suffix(".js';")?;
            (!module.is_empty() && !module.contains('\\')).then(|| module.to_string())
        })
        .collect()
}

fn has_winrt_root(output_dir: &Path) -> bool {
    ["index.mjs", "index.proxy.js", "lifetime.js"]
        .iter()
        .any(|name| output_dir.join(name).is_file())
}

fn write_bindings_manifest(output_dir: &Path) -> Result<(), String> {
    write_bindings_manifest_with_plan(output_dir, None)
}

fn write_bindings_manifest_with_plan(
    output_dir: &Path,
    plan: Option<&dynwinrt_codegen::codegen::projected::GenerationPlan>,
) -> Result<(), String> {
    let has_winrt_root = has_winrt_root(output_dir);
    let winrt_subpath_names = if let Some(plan) = plan {
        plan.package_subpaths()
    } else if has_winrt_root {
        collect_subpath_names_from_dir(output_dir)?
    } else {
        BTreeSet::new()
    };
    let has_com_output = has_com_output(&output_dir.join("com"))?;
    let win32_namespaces = win32_output::namespace_paths(output_dir)?;
    let content = package::render_bindings_package_json_with_win32(
        &package::BindingsPackageManifestInput {
            has_winrt_root,
            has_com_output,
            winrt_subpath_names: &winrt_subpath_names,
        },
        &win32_namespaces,
    );
    let path = output_dir.join("package.json");
    ensure_safe_generated_destination(output_dir, &path)?;
    fs::write(&path, content)
        .map_err(|error| format!("Failed to write {}: {error}", path.display()))
}

fn has_com_output(com_output_dir: &Path) -> Result<bool, String> {
    if let Some(manifest) = read_com_generation_manifest(com_output_dir)? {
        if manifest.version != COM_MANIFEST_VERSION {
            return Err(format!(
                "Unsupported COM generation manifest version {} in {}; delete and regenerate the complete bindings directory",
                manifest.version,
                com_output_dir.join(COM_MANIFEST_FILE).display()
            ));
        }
        return Ok(!manifest.roots.is_empty());
    }
    let index_path = com_output_dir.join("index.d.ts");
    if index_path.is_file() {
        return Err(format!(
            "Existing COM bindings in '{}' have no version {} generation manifest; delete and regenerate the complete bindings directory",
            com_output_dir.display(),
            COM_MANIFEST_VERSION
        ));
    }
    Ok(false)
}

fn collect_com_cjs_exports(content: &str) -> BTreeSet<String> {
    content
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let rest = line.strip_prefix("exports.")?;
            let name = rest
                .chars()
                .take_while(|character| {
                    character.is_ascii_alphanumeric() || *character == '_' || *character == '$'
                })
                .collect::<String>();
            (!name.is_empty() && rest[name.len()..].trim_start().starts_with('=')).then_some(name)
        })
        .collect()
}

#[cfg(test)]
fn write_lifetime_module(output_dir: &Path) -> Result<(), String> {
    write_lifetime_module_with_runtime(output_dir, "@microsoft/dynwinrt")
}

fn write_lifetime_module_with_runtime(
    output_dir: &Path,
    runtime_import: &str,
) -> Result<(), String> {
    let js_path = output_dir.join("lifetime.js");
    let dts_path = output_dir.join("lifetime.d.ts");
    ensure_safe_generated_destination(output_dir, &js_path)?;
    ensure_safe_generated_destination(output_dir, &dts_path)?;
    fs::write(&js_path, javascript::lifetime::LIFETIME_MODULE_JS)
        .map_err(|e| format!("Failed to write lifetime.js: {e}"))?;
    fs::write(
        &dts_path,
        javascript::lifetime::lifetime_module_dts(runtime_import),
    )
    .map_err(|e| format!("Failed to write lifetime.d.ts: {e}"))?;
    Ok(())
}

/// Enumerate generated `.js` modules recursively and return package subpaths
/// without extensions. Excludes root/nested barrels and the domain-specific
/// Classic COM tree, which is added separately.
fn collect_subpath_names_from_dir(output_dir: &Path) -> Result<BTreeSet<String>, String> {
    const BARREL_STEMS: &[&str] = &["index", "index.getter", "index.proxy"];
    if output_dir.join(JAVASCRIPT_TYPE_INVENTORY).is_file() {
        let records = read_javascript_type_inventory(output_dir)?.records;
        let context = javascript::create_javascript_projection_context_with_records(
            records.iter().map(|record| record.identity.clone()),
            records.iter().cloned(),
            "@microsoft/dynwinrt",
        )?;
        let mut names = context
            .output_targets()
            .into_iter()
            .map(|target| target.canonical_module.clone())
            .collect::<BTreeSet<_>>();
        if output_dir.join("lifetime.js").is_file() {
            names.insert("lifetime".into());
        }
        return Ok(names);
    }

    // Legacy flat output has no identity inventory. Only inspect generated
    // root files; never recurse into an application tree or dependencies when
    // `--output .` is used.
    let mut names = BTreeSet::new();
    let entries = fs::read_dir(output_dir)
        .map_err(|error| format!("Failed to read {}: {error}", output_dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("Failed to read directory entry: {error}"))?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))?;
        if is_link_or_reparse_point(&metadata) || !metadata.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(stem) = fname.strip_suffix(".js") else {
            continue;
        };
        if BARREL_STEMS.iter().any(|barrel| stem == *barrel) {
            continue;
        }
        let generated = fs::read_to_string(&path)
            .map(|content| content.starts_with("// Generated by dynwinrt-codegen"))
            .unwrap_or(false);
        if generated || stem == "lifetime" {
            names.insert(stem.into());
        }
    }
    Ok(names)
}

#[allow(dead_code)]
fn generate_py_files(
    context: &python::PythonProjectionContext,
    output_dir: &Path,
    all_classes: &[meta::ClassMeta],
    all_interfaces: &[meta::InterfaceMeta],
    all_enums: &[TypeMeta],
    shared_interfaces: &[meta::InterfaceMeta],
    shared_iids: &HashSet<String>,
    pyi: bool,
) -> Result<(), String> {
    generate_py_files_with_structs(
        context,
        output_dir,
        all_classes,
        all_interfaces,
        all_enums,
        &[],
        shared_interfaces,
        shared_iids,
        pyi,
    )
}

fn generate_py_files_with_structs(
    context: &python::PythonProjectionContext,
    output_dir: &Path,
    all_classes: &[meta::ClassMeta],
    all_interfaces: &[meta::InterfaceMeta],
    all_enums: &[TypeMeta],
    all_structs: &[TypeMeta],
    shared_interfaces: &[meta::InterfaceMeta],
    shared_iids: &HashSet<String>,
    pyi: bool,
) -> Result<(), String> {
    generate_py_files_with_precomputed_structs(
        context,
        output_dir,
        all_classes,
        all_interfaces,
        all_enums,
        all_structs,
        shared_interfaces,
        None,
        shared_iids,
        pyi,
    )
}

fn generate_py_files_with_precomputed_structs(
    context: &python::PythonProjectionContext,
    output_dir: &Path,
    all_classes: &[meta::ClassMeta],
    all_interfaces: &[meta::InterfaceMeta],
    all_enums: &[TypeMeta],
    all_structs: &[TypeMeta],
    shared_interfaces: &[meta::InterfaceMeta],
    precomputed_structs: Option<&[TypeMeta]>,
    shared_iids: &HashSet<String>,
    pyi: bool,
) -> Result<(), String> {
    use dynwinrt_codegen::codegen::python_stub;

    let previous = read_python_type_inventory(output_dir)?;
    let layout = python_output_layout(output_dir)?;
    let package_root = layout.package_root();
    ensure_safe_generated_parent(output_dir, &package_root.join("__init__.py"))?;
    let output_dir = package_root.as_path();
    let mut struct_interfaces = all_interfaces.to_vec();
    struct_interfaces.extend_from_slice(shared_interfaces);
    let owned_structs;
    let structs: &[TypeMeta] = if let Some(precomputed) = precomputed_structs {
        precomputed
    } else {
        owned_structs =
            python::package_structs_with_explicit(all_classes, &struct_interfaces, all_structs);
        &owned_structs
    };
    let mut current = python_generated_types_with_precomputed_structs(
        all_classes,
        &struct_interfaces,
        all_enums,
        structs,
    );
    let public_interfaces = all_interfaces
        .iter()
        .map(meta::InterfaceMeta::type_identity)
        .collect::<HashSet<_>>();
    for typ in &mut current {
        if let Some(item) = &mut typ.implementation {
            item.pair_eligible = public_interfaces.contains(&typ.identity) && !item.is_delegate();
        }
    }
    let mut types = merge_python_generated_types(previous.clone(), current.clone());
    let mut configured = context.clone();
    configured.set_emit_runtime_xml_docs(!pyi);
    configured.configure_implementation_helpers(types.iter().map(|typ| {
        (
            typ.identity.clone(),
            typ.implementation
                .as_ref()
                .map_or_else(Vec::new, |item| item.helpers.clone()),
        )
    }));
    configured.register_delegate_invokes(
        all_classes
            .iter()
            .flat_map(|class| {
                class
                    .all_interfaces()
                    .chain(class.overridable_interfaces.iter())
            })
            .chain(all_interfaces)
            .chain(shared_interfaces),
    );
    configured.register_callable_delegates(all_interfaces.iter().chain(shared_interfaces));
    let context = &configured;
    let current_identities = current
        .iter()
        .map(|typ| typ.identity.clone())
        .collect::<HashSet<_>>();
    if pyi {
        let missing = types
            .iter()
            .filter(|typ| !current_identities.contains(&typ.identity))
            .filter(|typ| {
                !output_dir
                    .join(format!(
                        "{}.pyi",
                        context.implementation_module(&typ.identity)
                    ))
                    .is_file()
            })
            .map(|typ| python::python_identity_display_name(&typ.identity))
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            return Err(format!(
                "Typed incremental generation requires retained .pyi modules for: {}. Regenerate those types with their original WinMD/--ref inputs as part of this request, or fully regenerate the package; --no-pyi keeps runtime-only generation available. Existing output has not been replaced.",
                missing.join(", ")
            ));
        }
    }
    update_python_helper_layout(context, &mut types, &current_identities);
    reconcile_retained_python_helpers(
        context,
        output_dir,
        &previous,
        &types,
        &current_identities,
        pyi,
    )?;

    let requires_composable_overrides = types.iter().any(|typ| typ.composable_overrides);
    write_file(
        &output_dir.join("_runtime.py"),
        &python::generate_runtime_support_module_with_composable_overrides(
            requires_composable_overrides,
        ),
    )?;
    if pyi {
        write_file(
            &output_dir.join("_runtime.pyi"),
            &python_stub::generate_runtime_support_stub(),
        )?;
        write_file(
            &output_dir.join("_typing.pyi"),
            &python_stub::generate_typing_support_module(),
        )?;
    }

    enum PyModuleTask<'a> {
        Class {
            class: &'a meta::ClassMeta,
            module: String,
        },
        Enum {
            en: &'a TypeMeta,
            module: String,
        },
        Interface {
            iface: &'a meta::InterfaceMeta,
            module: String,
        },
        Struct {
            typ: &'a TypeMeta,
            module: String,
        },
    }

    let mut generated_modules = HashSet::new();
    let mut tasks: Vec<PyModuleTask<'_>> = Vec::with_capacity(
        all_classes.len()
            + all_enums.len()
            + all_interfaces.len()
            + shared_interfaces.len()
            + structs.len(),
    );

    // A runtime class owns its public identity when metadata also exposes an
    // interface or enum with the same namespace/name. Generate in precedence
    // order and render each final module exactly once.
    for class in all_classes {
        let identity = TypeIdentity::named(
            TypeIdentityKind::Class,
            class.namespace.clone(),
            class.name.clone(),
        );
        let module = context.implementation_module(&identity);
        if !generated_modules.insert(module.clone()) {
            continue;
        }
        tasks.push(PyModuleTask::Class { class, module });
    }
    for en in all_enums {
        if let TypeMeta::Enum { .. } = en {
            let module = context.implementation_module_for_type(en);
            if !generated_modules.insert(module.clone()) {
                continue;
            }
            tasks.push(PyModuleTask::Enum { en, module });
        }
    }
    for iface in all_interfaces.iter().chain(shared_interfaces) {
        let module = context.implementation_module_for_interface(iface);
        if !generated_modules.insert(module.clone()) {
            continue;
        }
        tasks.push(PyModuleTask::Interface { iface, module });
    }
    for typ in structs {
        let TypeMeta::Struct {
            namespace, name, ..
        } = typ
        else {
            continue;
        };
        let module = context.implementation_module_for_type(typ);
        if !generated_modules.insert(module.clone()) {
            return Err(format!(
                "Python struct module `{namespace}.{name}` collides with another generated type"
            ));
        }
        tasks.push(PyModuleTask::Struct { typ, module });
    }

    let results = parallel_map_indexed(&tasks, |task| match task {
        PyModuleTask::Class { class, module } => {
            let (code, stub) = python::generate_class_pair(context, class, shared_iids, pyi);
            let filepath = output_dir.join(format!("{module}.py"));
            write_file(&filepath, &code)?;
            if let Some(stub) = stub {
                write_file(&output_dir.join(format!("{module}.pyi")), &stub)?;
            }
            Ok::<Option<PathBuf>, String>(Some(filepath))
        }
        PyModuleTask::Enum { en, module } => {
            let mut written = None;
            if let Some(code) = python::generate_enum(context, en) {
                let filepath = output_dir.join(format!("{module}.py"));
                write_file(&filepath, &code)?;
                written = Some(filepath);
            }
            if pyi && let Some(stub) = python_stub::generate_enum_stub(context, en) {
                let p = output_dir.join(format!("{module}.pyi"));
                write_file(&p, &stub)?;
            }
            Ok(written)
        }
        PyModuleTask::Interface { iface, module } => {
            let code = python::generate_interface(context, iface);
            let filepath = output_dir.join(format!("{module}.py"));
            write_file(&filepath, &code)?;
            if pyi {
                let stub = python_stub::generate_interface_stub(context, iface);
                write_file(&output_dir.join(format!("{module}.pyi")), &stub)?;
            }
            Ok(Some(filepath))
        }
        PyModuleTask::Struct { typ, module } => {
            let mut written = None;
            if let Some(code) = python::generate_struct(context, typ) {
                let filepath = output_dir.join(format!("{module}.py"));
                write_file(&filepath, &code)?;
                written = Some(filepath);
            }
            if pyi && let Some(stub) = python_stub::generate_struct_stub(context, typ) {
                write_file(&output_dir.join(format!("{module}.pyi")), &stub)?;
            }
            Ok(written)
        }
    });
    let mut generated_paths = Vec::with_capacity(results.len());
    for result in results {
        if let Some(path) = result? {
            generated_paths.push(path);
        }
    }
    if !generated_paths.is_empty() {
        let mut lines = String::new();
        for filepath in &generated_paths {
            if !lines.is_empty() {
                lines.push('\n');
            }
            lines.push_str("Generated ");
            lines.push_str(&filepath.display().to_string());
        }
        println!("{lines}");
    }
    if pyi {
        write_python_implementation_pair_types(output_dir, &types)?;
        let marker = output_dir.join("py.typed");
        write_file(&marker, "")?;
    }
    reconcile_python_implementation_root_exports(context, output_dir, &previous, &types, pyi)?;
    write_python_type_inventory(&layout.project_root, &types)?;
    Ok(())
}

fn write_python_implementation_pair_types(
    output_dir: &Path,
    types: &[PythonGeneratedType],
) -> Result<(), String> {
    let modules = types
        .iter()
        .filter_map(|typ| typ.implementation.as_ref())
        .filter(|item| item.pair_eligible)
        .map(|item| item.module.clone())
        .collect::<BTreeSet<_>>();
    write_file(
        &output_dir.join("_implementation_types.pyi"),
        &dynwinrt_codegen::codegen::python_stub::generate_implementation_pair_types(
            &modules.into_iter().collect::<Vec<_>>(),
        ),
    )
}

#[derive(Default)]
struct PythonNamespaceGroup {
    classes: Vec<meta::ClassMeta>,
    interfaces: Vec<meta::InterfaceMeta>,
    enums: Vec<TypeMeta>,
    structs: Vec<TypeMeta>,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
struct PythonGeneratedType {
    kind: String,
    identity: python::PythonTypeIdentity,
    #[serde(default = "legacy_python_inventory_version")]
    schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    implementation: Option<PythonImplementationInventory>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    composable_overrides: bool,
}

fn legacy_python_inventory_version() -> u32 {
    1
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
struct PythonImplementationInventory {
    module: String,
    interface_export: String,
    handler_export: String,
    helpers: Vec<python::ImplementationHelper>,
    pair_eligible: bool,
}

impl PythonImplementationInventory {
    fn is_delegate(&self) -> bool {
        self.helpers
            .iter()
            .any(|helper| helper.key == "delegate-callable")
    }
}

fn merge_python_generated_types(
    previous: Vec<PythonGeneratedType>,
    current: Vec<PythonGeneratedType>,
) -> Vec<PythonGeneratedType> {
    let class_names = current
        .iter()
        .filter(|typ| typ.kind == "class")
        .filter_map(|typ| {
            Some((
                typ.identity.namespace()?.to_string(),
                typ.identity.definition_name()?.to_string(),
            ))
        })
        .collect();
    previous
        .into_iter()
        .chain(current)
        .filter(|typ| !python_type_shadowed_by_class(&typ.identity, &class_names))
        .map(|typ| (typ.identity.clone(), typ))
        .collect::<BTreeMap<_, _>>()
        .into_values()
        .collect()
}

fn python_type_shadowed_by_class(
    identity: &TypeIdentity,
    classes: &HashSet<(String, String)>,
) -> bool {
    matches!(identity, TypeIdentity::Named { kind: TypeIdentityKind::Interface | TypeIdentityKind::Enum, namespace, name }
        if classes.contains(&(namespace.clone(), name.clone())))
}

fn update_python_helper_layout(
    context: &python::PythonProjectionContext,
    types: &mut [PythonGeneratedType],
    regenerated: &HashSet<TypeIdentity>,
) {
    for typ in types {
        if let Some(item) = &mut typ.implementation {
            item.module = context.implementation_module(&typ.identity);
            item.interface_export = context.projected_name(&typ.identity);
            item.helpers = context.implementation_helpers(&typ.identity).to_vec();
            if regenerated.contains(&typ.identity) {
                for helper in &mut item.helpers {
                    helper.implementation_name = helper.name.clone();
                }
            }
            item.handler_export = item
                .helpers
                .iter()
                .find(|helper| matches!(helper.key.as_str(), "handlers" | "delegate-callable"))
                .expect("validated callback projection has a handler contract")
                .name
                .clone();
        }
    }
}

fn migrate_python_implementation_inventory_with_session(
    session: Option<&meta::MetadataSession>,
    winmd: &str,
    output_dir: &Path,
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    supplemental: &[meta::InterfaceMeta],
) -> Result<Vec<(meta::InterfaceMeta, bool)>, String> {
    let mut types = read_python_type_inventory(output_dir)?;
    let layout = python_output_layout(output_dir)?;
    let package_root = layout.package_root();
    let output_dir = package_root.as_path();
    let class_names = classes
        .iter()
        .map(|class| (class.namespace.clone(), class.name.clone()))
        .collect();
    types.retain(|typ| !python_type_shadowed_by_class(&typ.identity, &class_names));
    if !types.iter().any(|typ| typ.schema_version == 1) {
        return Ok(Vec::new());
    }
    let owned_session = if session.is_none() {
        meta::MetadataSession::open(winmd)
    } else {
        None
    };
    let session = session.or(owned_session.as_ref());
    let ambiguous = if let Some(session) = session {
        session.ambiguous_named_type_names().clone()
    } else {
        meta::ambiguous_named_type_names(winmd)
    };
    let context = python::PythonProjectionContext::packaged_with_ambiguities(
        types.iter().map(|typ| typ.identity.clone()),
        ambiguous,
    )?;
    let mut available = interfaces
        .iter()
        .chain(supplemental)
        .cloned()
        .map(|interface| (interface.type_identity(), interface))
        .collect::<BTreeMap<_, _>>();
    let namespaces = types
        .iter()
        .filter(|typ| typ.schema_version == 1 && typ.kind == "interface")
        .filter_map(|typ| typ.identity.namespace())
        .collect::<BTreeSet<_>>();
    for namespace in namespaces {
        let parsed = if let Some(session) = session {
            session.parse_interfaces(namespace)
        } else {
            meta::parse_interfaces(winmd, namespace)
        };
        for interface in parsed {
            available.insert(interface.type_identity(), interface);
        }
    }
    // Some emitted interfaces originate in a runtime class's required set and
    // intentionally cannot be selected through the public namespace parser.
    for typ in types.iter().filter(|typ| typ.kind == "class") {
        let ns = typ.identity.namespace().unwrap_or_default();
        let name = typ.identity.definition_name().unwrap_or_default();
        let Some(class) = (if let Some(session) = session {
            session.parse_class(ns, name)
        } else {
            meta::parse_class(winmd, ns, name)
        }) else {
            continue;
        };
        for interface in class.required_interfaces {
            available.insert(interface.type_identity(), interface);
        }
    }
    let mut missing = Vec::new();
    let mut upgrades = Vec::new();
    for typ in &mut types {
        if typ.schema_version != 1 {
            continue;
        }
        if matches!(
            typ.identity,
            TypeIdentity::Named {
                kind: TypeIdentityKind::Interface,
                ..
            }
        ) {
            if let Some(interface) = available.get(&typ.identity) {
                let facade = context
                    .public_qualified_module(&typ.identity)
                    .replace('.', "\\");
                let public = output_dir.join(format!("{facade}.py")).is_file();
                upgrades.push((interface.clone(), public));
                typ.implementation = python_interface_implementation_inventory(&context, interface);
                if let Some(item) = &mut typ.implementation {
                    item.pair_eligible = public;
                    // Version 1 always used these original helper spellings.
                    // Recover from metadata, never by parsing rendered stubs.
                    for helper in &mut item.helpers {
                        helper.name = format!("{}{}", item.interface_export, helper.suffix);
                        helper.implementation_name = helper.name.clone();
                    }
                    item.handler_export = format!("{}Handlers", item.interface_export);
                }
            } else {
                missing.push(python::python_identity_display_name(&typ.identity));
                continue;
            }
        }
        typ.schema_version = 2;
    }
    if !missing.is_empty() {
        return Err(format!(
            "Python implementation inventory v1 needs original metadata for: {}. Supply the original WinMD/--ref inputs and retry, or fully regenerate the package. Existing output has not been replaced.",
            missing.join(", ")
        ));
    }
    write_python_type_inventory(&layout.project_root, &types)?;
    Ok(upgrades)
}

fn reconcile_retained_python_helpers(
    context: &python::PythonProjectionContext,
    output_dir: &Path,
    previous: &[PythonGeneratedType],
    current: &[PythonGeneratedType],
    regenerated: &HashSet<TypeIdentity>,
    pyi: bool,
) -> Result<(), String> {
    let previous_by_identity: HashMap<&TypeIdentity, &PythonImplementationInventory> = previous
        .iter()
        .filter_map(|old| {
            old.implementation
                .as_ref()
                .map(|impl_| (&old.identity, impl_))
        })
        .collect();
    for typ in current
        .iter()
        .filter(|typ| !regenerated.contains(&typ.identity))
    {
        let Some(item) = &typ.implementation else {
            continue;
        };
        let Some(old) = previous_by_identity.get(&typ.identity).copied() else {
            continue;
        };
        if old.helpers == item.helpers {
            continue;
        }
        for extension in if pyi { &["py", "pyi"][..] } else { &["py"][..] } {
            let path = output_dir.join(format!("{}.{}", item.module, extension));
            let mut source = fs::read_to_string(&path)
                .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
            for helper in &item.helpers {
                let Some(original) = old.helpers.iter().find(|old| old.key == helper.key) else {
                    continue;
                };
                if helper.name != original.implementation_name {
                    let alias = format!("\n{} = {}\n", helper.name, original.implementation_name);
                    if !source.contains(&alias) {
                        source.push_str(&alias);
                    }
                }
            }
            write_file(&path, &source)?;
        }
        if !item.pair_eligible && !item.is_delegate() {
            continue;
        }
        let namespace = typ.identity.namespace().expect("named interface");
        let segments = python::python_namespace_segments(namespace);
        let mut directory = output_dir.to_path_buf();
        for segment in &segments {
            directory.push(segment);
        }
        let value_export = if item.is_delegate() {
            format!("{}_PARAM_TYPES", item.interface_export)
        } else {
            item.interface_export.clone()
        };
        let implementation_index = format!(
            "from .{} import IID_{}, {}\n{}",
            item.module,
            item.interface_export,
            value_export,
            item.helpers
                .iter()
                .map(|helper| format!("from .{} import {}\n", item.module, helper.name))
                .collect::<String>()
        );
        let mut runtime_exports = Vec::new();
        write_python_facade(
            context,
            &directory,
            &segments,
            &typ.identity,
            &item.interface_export,
            &implementation_index,
            "py",
            &mut runtime_exports,
        )?;
        let mut stub_exports = Vec::new();
        if pyi {
            write_python_facade(
                context,
                &directory,
                &segments,
                &typ.identity,
                &item.interface_export,
                &implementation_index,
                "pyi",
                &mut stub_exports,
            )?;
        }
        write_python_lazy_root_index(
            &directory.join("__init__.py"),
            &format!("{GENERATED_PYTHON_HEADER}{}", runtime_exports.join("\n")),
            true,
            &HashSet::new(),
        )?;
        if pyi {
            write_python_index(
                &directory.join("__init__.pyi"),
                &format!("{GENERATED_PYTHON_HEADER}{}", stub_exports.join("\n")),
                true,
                &HashSet::new(),
            )?;
        }
    }
    Ok(())
}

fn reconcile_python_implementation_root_exports(
    context: &python::PythonProjectionContext,
    output_dir: &Path,
    previous: &[PythonGeneratedType],
    current: &[PythonGeneratedType],
    pyi: bool,
) -> Result<(), String> {
    let previous_by_identity: HashMap<&TypeIdentity, &PythonImplementationInventory> = previous
        .iter()
        .filter_map(|old| {
            old.implementation
                .as_ref()
                .map(|impl_| (&old.identity, impl_))
        })
        .collect();
    let mut replaced_modules = HashSet::new();
    let mut generated = String::from(GENERATED_PYTHON_HEADER);
    for typ in current {
        let old = previous_by_identity.get(&typ.identity).copied();
        let item = typ.implementation.as_ref();
        if old.is_none() && item.is_none() {
            continue;
        }
        replaced_modules.extend([
            format!(".{}", context.implementation_module(&typ.identity)),
            format!(".{}", context.public_qualified_module(&typ.identity)),
        ]);
        for record in old.into_iter().chain(item) {
            replaced_modules.insert(format!(".{}", record.module));
            replaced_modules.insert(format!(
                ".{}",
                context.public_qualified_module_for_export(&typ.identity, &record.interface_export)
            ));
        }
        if let Some(item) = item.filter(|item| {
            (item.pair_eligible || item.is_delegate())
                && context.root_name_is_unambiguous(&typ.identity)
        }) {
            let module = context.public_qualified_module(&typ.identity);
            for name in (!item.is_delegate())
                .then_some(item.interface_export.as_str())
                .into_iter()
                .chain(item.helpers.iter().map(|helper| helper.name.as_str()))
            {
                generated.push_str(&format!("from .{module} import {name} as {name}\n"));
            }
        }
    }
    if replaced_modules.is_empty() {
        return Ok(());
    }
    // Visibility is independent of helper spelling. An empty set removes
    // an owner's old root exports without touching its namespace facade.
    for extension in if pyi { &["py", "pyi"][..] } else { &["py"][..] } {
        let path = output_dir.join(format!("__init__.{extension}"));
        let existing = if path.is_file() {
            fs::read_to_string(&path)
                .map_err(|error| format!("Failed to read {}: {error}", path.display()))?
        } else {
            GENERATED_PYTHON_HEADER.to_string()
        };
        let content = if *extension == "py" {
            merge_python_lazy_root_indexes_replacing(
                &existing,
                &generated,
                &HashSet::new(),
                &replaced_modules,
            )
        } else {
            merge_python_indexes_replacing(
                &existing,
                &generated,
                &HashSet::new(),
                &replaced_modules,
            )
        };
        write_file(&path, &content)?;
    }
    Ok(())
}

fn write_python_package_indexes(
    output_dir: &Path,
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
    ambiguous_named_types: &HashSet<String>,
    pyi: bool,
    append: bool,
) -> Result<(), String> {
    write_python_package_indexes_with_structs(
        output_dir,
        classes,
        interfaces,
        enums,
        &[],
        ambiguous_named_types,
        pyi,
        append,
    )
}

fn write_python_package_indexes_with_structs(
    output_dir: &Path,
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
    structs: &[TypeMeta],
    ambiguous_named_types: &HashSet<String>,
    pyi: bool,
    append: bool,
) -> Result<(), String> {
    use dynwinrt_codegen::codegen::python_stub;

    validate_python_interface_abi_identities(interfaces)?;
    let current_structs = python::package_structs_with_explicit(classes, interfaces, structs);
    let current_types = python_generated_types_with_precomputed_structs(
        classes,
        interfaces,
        enums,
        &current_structs,
    );
    let regenerated: HashSet<TypeIdentity> = current_types
        .iter()
        .map(|typ| typ.identity.clone())
        .collect();
    let mut all_types = if append {
        read_python_type_inventory(output_dir)?
    } else {
        Vec::new()
    };
    let layout = python_output_layout(output_dir)?;
    let package_root = layout.package_root();
    ensure_safe_generated_parent(output_dir, &package_root.join("__init__.py"))?;
    let output_dir = package_root.as_path();
    all_types = merge_python_generated_types(all_types, current_types);

    let module_identities = all_types
        .iter()
        .map(|typ| typ.identity.clone())
        .collect::<Vec<_>>();
    let mut context = python::PythonProjectionContext::packaged_with_ambiguities(
        module_identities.clone(),
        ambiguous_named_types.iter().cloned(),
    )?;
    context.configure_implementation_helpers(all_types.iter().map(|typ| {
        (
            typ.identity.clone(),
            typ.implementation
                .as_ref()
                .map_or_else(Vec::new, |item| item.helpers.clone()),
        )
    }));
    update_python_helper_layout(&context, &mut all_types, &regenerated);
    validate_python_public_identities(&context, &module_identities)?;

    let suppressed_root_names = module_identities
        .iter()
        .filter(|identity| !context.root_name_is_unambiguous(identity))
        .flat_map(|identity| {
            [
                context.compatibility_name(identity),
                context.projected_name(identity),
                context.reference_name(identity),
            ]
        })
        .collect::<HashSet<_>>();
    let root_classes = classes
        .iter()
        .filter(|class| {
            context.root_name_is_unambiguous(&TypeIdentity::named(
                TypeIdentityKind::Class,
                class.namespace.clone(),
                class.name.clone(),
            ))
        })
        .cloned()
        .collect::<Vec<_>>();
    let root_interfaces = interfaces
        .iter()
        .filter(|interface| context.root_name_is_unambiguous(&interface.type_identity()))
        .cloned()
        .collect::<Vec<_>>();
    let root_enums = enums
        .iter()
        .filter(|typ| {
            matches!(typ, TypeMeta::Enum { .. })
                && context.root_name_is_unambiguous(&typ.type_identity())
        })
        .cloned()
        .collect::<Vec<_>>();
    let root_structs = current_structs
        .iter()
        .filter(|typ| {
            matches!(typ, TypeMeta::Struct { .. })
                && context.root_name_is_unambiguous(&typ.type_identity())
        })
        .cloned()
        .collect::<Vec<_>>();

    let mut root_index =
        python::generate_public_index(&context, &root_classes, &root_interfaces, &root_enums);
    root_index.push_str(
        python::generate_public_struct_index(&context, &root_structs)
            .strip_prefix(GENERATED_PYTHON_HEADER)
            .unwrap_or_default(),
    );
    let requires_composable_overrides =
        classes.iter().any(python::class_has_composable_constructor)
            || all_types.iter().any(|typ| typ.composable_overrides);
    write_python_lazy_root_index_with_composable_overrides(
        &output_dir.join("__init__.py"),
        &root_index,
        append,
        &suppressed_root_names,
        requires_composable_overrides,
    )?;
    if pyi {
        let mut root_stub = python_stub::generate_public_index_stub(
            &context,
            &root_classes,
            &root_interfaces,
            &root_enums,
        );
        root_stub.push_str(
            python_stub::generate_public_struct_index_stub(&context, &root_structs)
                .strip_prefix(GENERATED_PYTHON_HEADER)
                .unwrap_or_default(),
        );
        write_python_index(
            &output_dir.join("__init__.pyi"),
            &root_stub,
            append,
            &suppressed_root_names,
        )?;
        write_file(&output_dir.join("py.typed"), "")?;
    }

    let mut groups = BTreeMap::<String, PythonNamespaceGroup>::new();
    for class in classes {
        groups
            .entry(class.namespace.clone())
            .or_default()
            .classes
            .push(class.clone());
    }
    for interface in interfaces {
        groups
            .entry(interface.namespace.clone())
            .or_default()
            .interfaces
            .push(interface.clone());
    }
    for typ in enums {
        if let TypeMeta::Enum { namespace, .. } = typ {
            groups
                .entry(namespace.clone())
                .or_default()
                .enums
                .push(typ.clone());
        }
    }
    for typ in current_structs {
        if let TypeMeta::Struct { namespace, .. } = &typ {
            groups
                .entry(namespace.clone())
                .or_default()
                .structs
                .push(typ);
        }
    }

    // Phase A (sequential): create all namespace directories and placeholder
    // `__init__.py` / `__init__.pyi` files before parallel writes so parent
    // and child namespaces can never race on shared ancestor directories.
    let mut group_entries: Vec<(String, PathBuf, Vec<String>, PythonNamespaceGroup)> =
        Vec::with_capacity(groups.len());
    for (namespace, group) in groups {
        let segments = python::python_namespace_segments(&namespace);
        if segments.is_empty() {
            continue;
        }
        let mut package_dir = output_dir.to_path_buf();
        for segment in &segments {
            package_dir.push(segment);
            fs::create_dir_all(&package_dir)
                .map_err(|e| format!("Failed to create {}: {}", package_dir.display(), e))?;
            let runtime_init = package_dir.join("__init__.py");
            if !runtime_init.exists() {
                write_file(&runtime_init, GENERATED_PYTHON_HEADER)?;
            }
            if pyi {
                let stub_init = package_dir.join("__init__.pyi");
                if !stub_init.exists() {
                    write_file(&stub_init, GENERATED_PYTHON_HEADER)?;
                }
            }
        }
        group_entries.push((namespace, package_dir, segments, group));
    }

    // Phase B: plan all facade files and final `__init__` updates across all
    // namespace groups, then write every independent file in parallel.
    let mut pending_writes: Vec<(PathBuf, String)> = Vec::new();
    let planned_groups = parallel_map_indexed(
        &group_entries,
        |(_namespace, package_dir, segments, group)| {
            plan_python_namespace_group_writes(&context, package_dir, segments, group, pyi, append)
        },
    );
    for result in planned_groups {
        pending_writes.extend(result?);
    }
    let write_results =
        parallel_map_indexed(&pending_writes, |(path, content)| write_file(path, content));
    for result in write_results {
        result?;
    }
    write_python_type_inventory(&layout.project_root, &all_types)?;
    Ok(())
}

fn plan_python_namespace_group_writes(
    context: &python::PythonProjectionContext,
    package_dir: &Path,
    segments: &[String],
    group: &PythonNamespaceGroup,
    pyi: bool,
    append: bool,
) -> Result<Vec<(PathBuf, String)>, String> {
    use dynwinrt_codegen::codegen::python_stub;

    let mut writes: Vec<(PathBuf, String)> = Vec::new();
    let mut runtime_exports = Vec::new();
    let mut stub_exports = Vec::new();
    let mut seen = HashSet::new();

    for class in &group.classes {
        let identity = TypeIdentity::named(
            TypeIdentityKind::Class,
            class.namespace.clone(),
            class.name.clone(),
        );
        if !seen.insert(identity.clone()) {
            continue;
        }
        let type_name = context.projected_name(&identity);
        let runtime = python::generate_index(context, std::slice::from_ref(class), &[], &[]);
        writes.push(build_python_facade(
            context,
            package_dir,
            segments,
            &identity,
            &type_name,
            &runtime,
            "py",
            &mut runtime_exports,
        )?);
        if pyi {
            let stub =
                python_stub::generate_index_stub(context, std::slice::from_ref(class), &[], &[]);
            writes.push(build_python_facade(
                context,
                package_dir,
                segments,
                &identity,
                &type_name,
                &stub,
                "pyi",
                &mut stub_exports,
            )?);
        }
    }
    for interface in &group.interfaces {
        let identity = interface.type_identity();
        if !seen.insert(identity.clone()) {
            continue;
        }
        let type_name = context.projected_name(&identity);
        let runtime = python::generate_index(context, &[], std::slice::from_ref(interface), &[]);
        writes.push(build_python_facade(
            context,
            package_dir,
            segments,
            &identity,
            &type_name,
            &runtime,
            "py",
            &mut runtime_exports,
        )?);
        if pyi {
            let stub = python_stub::generate_index_stub(
                context,
                &[],
                std::slice::from_ref(interface),
                &[],
            );
            writes.push(build_python_facade(
                context,
                package_dir,
                segments,
                &identity,
                &type_name,
                &stub,
                "pyi",
                &mut stub_exports,
            )?);
        }
    }
    for typ in &group.enums {
        let TypeMeta::Enum { .. } = typ else {
            continue;
        };
        let identity = typ.type_identity();
        if !seen.insert(identity.clone()) {
            continue;
        }
        let type_name = context.projected_name(&identity);
        let runtime = python::generate_index(context, &[], &[], std::slice::from_ref(typ));
        writes.push(build_python_facade(
            context,
            package_dir,
            segments,
            &identity,
            &type_name,
            &runtime,
            "py",
            &mut runtime_exports,
        )?);
        if pyi {
            let stub =
                python_stub::generate_index_stub(context, &[], &[], std::slice::from_ref(typ));
            writes.push(build_python_facade(
                context,
                package_dir,
                segments,
                &identity,
                &type_name,
                &stub,
                "pyi",
                &mut stub_exports,
            )?);
        }
    }
    for typ in &group.structs {
        let TypeMeta::Struct { .. } = typ else {
            continue;
        };
        let identity = typ.type_identity();
        if !seen.insert(identity.clone()) {
            continue;
        }
        let type_name = context.projected_name(&identity);
        let runtime = python::generate_struct_index(context, std::slice::from_ref(typ));
        if runtime.lines().any(|line| line.starts_with("from .")) {
            writes.push(build_python_facade(
                context,
                package_dir,
                segments,
                &identity,
                &type_name,
                &runtime,
                "py",
                &mut runtime_exports,
            )?);
        }
        if pyi {
            let stub = python_stub::generate_struct_index_stub(context, std::slice::from_ref(typ));
            if stub.lines().any(|line| line.starts_with("from .")) {
                writes.push(build_python_facade(
                    context,
                    package_dir,
                    segments,
                    &identity,
                    &type_name,
                    &stub,
                    "pyi",
                    &mut stub_exports,
                )?);
            }
        }
    }

    let runtime_index = format!("{}{}", GENERATED_PYTHON_HEADER, runtime_exports.join("\n"));
    let suppressed_root_names = HashSet::new();
    let subpkg_composable = group
        .classes
        .iter()
        .any(python::class_has_composable_constructor);
    let runtime_init_path = package_dir.join("__init__.py");
    let existing_runtime = if append && runtime_init_path.exists() {
        fs::read_to_string(&runtime_init_path)
            .map_err(|e| format!("Failed to read {}: {}", runtime_init_path.display(), e))?
    } else {
        GENERATED_PYTHON_HEADER.to_string()
    };
    let runtime_content = merge_python_lazy_root_indexes_with_capabilities(
        &existing_runtime,
        &runtime_index,
        &suppressed_root_names,
        &HashSet::new(),
        subpkg_composable,
    );
    writes.push((runtime_init_path, runtime_content));
    if pyi {
        let stub_index = format!("{}{}", GENERATED_PYTHON_HEADER, stub_exports.join("\n"));
        let stub_init_path = package_dir.join("__init__.pyi");
        let stub_content = if append && stub_init_path.exists() {
            let existing = fs::read_to_string(&stub_init_path)
                .map_err(|e| format!("Failed to read {}: {}", stub_init_path.display(), e))?;
            merge_python_indexes(&existing, &stub_index, &suppressed_root_names)
        } else {
            merge_python_indexes(GENERATED_PYTHON_HEADER, &stub_index, &suppressed_root_names)
        };
        writes.push((stub_init_path, stub_content));
    }
    Ok(writes)
}

fn build_python_facade(
    context: &python::PythonProjectionContext,
    package_dir: &Path,
    namespace_segments: &[String],
    identity: &python::PythonTypeIdentity,
    type_name: &str,
    implementation_index: &str,
    extension: &str,
    package_exports: &mut Vec<String>,
) -> Result<(PathBuf, String), String> {
    let import_line = implementation_index
        .lines()
        .find(|line| line.starts_with("from ."))
        .ok_or_else(|| format!("Generated index for `{type_name}` has no import"))?;
    let (source, exports) = import_line
        .strip_prefix("from .")
        .and_then(|line| line.split_once(" import "))
        .ok_or_else(|| format!("Generated index import for `{type_name}` is invalid"))?;
    let mut exports = exports
        .split('#')
        .next()
        .unwrap_or(exports)
        .trim()
        .to_string();
    let mut additional_exports = Vec::new();
    for line in implementation_index
        .lines()
        .filter(|line| line.starts_with("from ."))
        .skip(1)
    {
        let (extra_source, extra) = line
            .strip_prefix("from .")
            .and_then(|line| line.split_once(" import "))
            .ok_or_else(|| format!("Generated helper import for `{type_name}` is invalid"))?;
        if extra_source != source {
            return Err(format!(
                "Generated helper exports for `{type_name}` must use the same implementation module"
            ));
        }
        let extra = extra.split('#').next().unwrap_or(extra).trim();
        for export in extra.split(',') {
            additional_exports.push(
                export
                    .trim()
                    .split_once(" as ")
                    .map_or_else(|| export.trim(), |(_, alias)| alias.trim())
                    .to_string(),
            );
        }
        exports.push_str(", ");
        exports.push_str(extra);
    }
    let exported_type = exports.split(',').any(|export| {
        export
            .trim()
            .split_once(" as ")
            .map_or_else(|| export.trim(), |(_, alias)| alias.trim())
            == type_name
    });
    let exports = if extension == "pyi" {
        exports
            .split(',')
            .map(|export| {
                let export = export.trim();
                if export.contains(" as ") {
                    export.to_string()
                } else {
                    format!("{export} as {export}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        exports.to_string()
    };
    let relative_root = ".".repeat(namespace_segments.len() + 1);
    let mut facade =
        format!("{GENERATED_PYTHON_HEADER}from {relative_root}{source} import {exports}\n");
    if extension == "py" && exported_type {
        facade.push_str(&format!("\n{type_name}.__module__ = __name__\n"));
    }
    let public_module = context.public_module(identity);
    let facade_path = package_dir.join(format!("{public_module}.{extension}"));
    if exported_type {
        let package_export = if extension == "pyi" {
            format!("from .{public_module} import {type_name} as {type_name}")
        } else {
            format!("from .{public_module} import {type_name}")
        };
        package_exports.push(package_export);
    } else if !exports.is_empty() {
        package_exports.push(format!("from .{public_module} import {exports}"));
    }
    for helper in additional_exports {
        package_exports.push(if extension == "pyi" {
            format!("from .{public_module} import {helper} as {helper}")
        } else {
            format!("from .{public_module} import {helper}")
        });
    }
    Ok((facade_path, facade))
}

fn write_python_facade(
    context: &python::PythonProjectionContext,
    package_dir: &Path,
    namespace_segments: &[String],
    identity: &python::PythonTypeIdentity,
    type_name: &str,
    implementation_index: &str,
    extension: &str,
    package_exports: &mut Vec<String>,
) -> Result<(), String> {
    let (path, facade) = build_python_facade(
        context,
        package_dir,
        namespace_segments,
        identity,
        type_name,
        implementation_index,
        extension,
        package_exports,
    )?;
    write_file(&path, &facade)
}

fn write_python_index(
    path: &Path,
    generated: &str,
    append: bool,
    suppressed_names: &HashSet<String>,
) -> Result<(), String> {
    let content = if append && path.exists() {
        let existing = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read {}: {}", path.display(), e))?;
        merge_python_indexes(&existing, generated, suppressed_names)
    } else {
        merge_python_indexes(GENERATED_PYTHON_HEADER, generated, suppressed_names)
    };
    write_file(path, &content)
}

fn write_python_lazy_root_index(
    path: &Path,
    generated: &str,
    append: bool,
    suppressed_names: &HashSet<String>,
) -> Result<(), String> {
    write_python_lazy_root_index_with_composable_overrides(
        path,
        generated,
        append,
        suppressed_names,
        false,
    )
}

fn write_python_lazy_root_index_with_composable_overrides(
    path: &Path,
    generated: &str,
    append: bool,
    suppressed_names: &HashSet<String>,
    require_composable_overrides: bool,
) -> Result<(), String> {
    let existing = if append && path.exists() {
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {}", path.display(), e))?
    } else {
        GENERATED_PYTHON_HEADER.to_string()
    };
    let content = merge_python_lazy_root_indexes_with_capabilities(
        &existing,
        generated,
        suppressed_names,
        &HashSet::new(),
        require_composable_overrides,
    );
    write_file(path, &content)
}

#[cfg(test)]
fn merge_python_lazy_root_indexes(
    existing: &str,
    generated: &str,
    suppressed_names: &HashSet<String>,
) -> String {
    merge_python_lazy_root_indexes_replacing(existing, generated, suppressed_names, &HashSet::new())
}

fn merge_python_lazy_root_indexes_replacing(
    existing: &str,
    generated: &str,
    suppressed_names: &HashSet<String>,
    replaced_modules: &HashSet<String>,
) -> String {
    merge_python_lazy_root_indexes_with_capabilities(
        existing,
        generated,
        suppressed_names,
        replaced_modules,
        false,
    )
}

fn merge_python_lazy_root_indexes_with_capabilities(
    existing: &str,
    generated: &str,
    suppressed_names: &HashSet<String>,
    replaced_modules: &HashSet<String>,
    require_composable_overrides: bool,
) -> String {
    let mut exports = BTreeMap::<String, (String, String)>::new();
    collect_python_root_exports(generated, suppressed_names, &mut exports);
    let replaced_modules = exports
        .values()
        .map(|(module, _)| module.clone())
        .chain(replaced_modules.iter().cloned())
        .collect::<HashSet<_>>();
    let mut retained = BTreeMap::new();
    collect_python_root_exports(existing, suppressed_names, &mut retained);
    for (name, (module, symbol)) in retained {
        if !replaced_modules.contains(&module) {
            exports.entry(name).or_insert((module, symbol));
        }
    }

    let retain_composable = existing.contains(&format!(
        "\"{}\"",
        package::PYTHON_COMPOSABLE_OVERRIDES_CAPABILITY
    ));
    let mut out = String::from(GENERATED_PYTHON_HEADER);
    out.push_str("from importlib import import_module as _import_module\n\n");
    let required_caps = package::PYTHON_REQUIRED_RUNTIME_CAPABILITIES
        .iter()
        .copied()
        .chain(
            (require_composable_overrides || retain_composable)
                .then_some(package::PYTHON_COMPOSABLE_OVERRIDES_CAPABILITY),
        )
        .map(|cap| format!("\"{cap}\""))
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!(
        "def _check_runtime_contract():\n\
         \x20   try:\n\
         \x20       import dynwinrt as _dynwinrt_pkg\n\
         \x20   except ModuleNotFoundError as _exc:\n\
         \x20       if _exc.name != \"dynwinrt\":\n\
         \x20           raise\n\
         \x20       return\n\
         \x20   _require = getattr(_dynwinrt_pkg, \"_require_runtime_contract\", None)\n\
         \x20   if not callable(_require):\n\
         \x20       raise RuntimeError(\n\
         \x20           \"Incompatible dynwinrt runtime: missing runtime ABI contract support \"\n\
         \x20           \"(generated bindings require ABI >={min_abi},<{max_abi}). \"\n\
         \x20           \"Upgrade 'dynwinrt' or regenerate bindings with a matching 'dynwinrt-codegen'.\"\n\
         \x20       )\n\
         \x20   _require({min_abi}, {max_abi}, ({required_caps},))\n\
         \n\
         \n\
         _check_runtime_contract()\n\n",
        min_abi = package::PYTHON_RUNTIME_ABI_VERSION,
        max_abi = package::PYTHON_RUNTIME_ABI_MAX_EXCLUSIVE,
    ));
    out.push_str("__all__ = (\n");
    for name in exports.keys() {
        out.push_str(&format!("    \"{name}\",\n"));
    }
    out.push_str(")\n\n");
    out.push_str("_EXPORTS = {\n");
    for (name, (module, symbol)) in &exports {
        out.push_str(&format!("    \"{name}\": (\"{module}\", \"{symbol}\"),\n"));
    }
    out.push_str(
        "}\n\n\
         \n\
         def __getattr__(name):\n\
         \x20   try:\n\
         \x20       module_name, symbol_name = _EXPORTS[name]\n\
         \x20   except KeyError:\n\
         \x20       raise AttributeError(\n\
         \x20           f\"module {__name__!r} has no attribute {name!r}\"\n\
         \x20       ) from None\n\
         \x20   value = getattr(_import_module(module_name, __name__), symbol_name)\n\
         \x20   globals()[name] = value\n\
         \x20   return value\n\
         \n\
         \n\
         def __dir__():\n\
         \x20   return sorted(set(globals()) | set(__all__))\n",
    );
    out
}

fn collect_python_root_exports(
    content: &str,
    suppressed_names: &HashSet<String>,
    exports: &mut BTreeMap<String, (String, String)>,
) {
    for line in content.lines() {
        if let Some((module, symbols)) = parse_python_import_line(line) {
            for (source_symbol, exported_symbol) in symbols {
                if suppressed_names.contains(&source_symbol)
                    || suppressed_names.contains(&exported_symbol)
                {
                    continue;
                }
                exports
                    .entry(exported_symbol)
                    .or_insert_with(|| (module.clone(), source_symbol));
            }
        } else if let Some((exported_symbol, module, source_symbol)) =
            parse_python_lazy_export(line)
        {
            if suppressed_names.contains(&source_symbol)
                || suppressed_names.contains(&exported_symbol)
            {
                continue;
            }
            exports
                .entry(exported_symbol)
                .or_insert((module, source_symbol));
        }
    }
}

fn parse_python_import_line(line: &str) -> Option<(String, Vec<(String, String)>)> {
    let line = line.split_once("  #").map_or(line, |(line, _)| line);
    let (source, exports) = line.split_once(" import ")?;
    let module = source.strip_prefix("from ")?.to_string();
    if !module.starts_with('.') {
        return None;
    }
    let exports = exports
        .split(',')
        .map(str::trim)
        .filter(|export| !export.is_empty())
        .map(|export| {
            export.split_once(" as ").map_or_else(
                || (export.to_string(), export.to_string()),
                |(source, alias)| (source.trim().to_string(), alias.trim().to_string()),
            )
        })
        .collect();
    Some((module, exports))
}

fn parse_python_lazy_export(line: &str) -> Option<(String, String, String)> {
    let line = line.trim();
    let line = line.strip_prefix('"')?;
    let (exported_symbol, line) = line.split_once("\": (\"")?;
    let (module, source_symbol) = line.split_once("\", \"")?;
    let source_symbol = source_symbol.strip_suffix("\"),")?;
    Some((
        exported_symbol.to_string(),
        module.to_string(),
        source_symbol.to_string(),
    ))
}

fn merge_python_indexes(
    existing: &str,
    generated: &str,
    suppressed_names: &HashSet<String>,
) -> String {
    merge_python_indexes_replacing(existing, generated, suppressed_names, &HashSet::new())
}

fn merge_python_indexes_replacing(
    existing: &str,
    generated: &str,
    suppressed_names: &HashSet<String>,
    replaced_modules: &HashSet<String>,
) -> String {
    let mut imports = BTreeSet::new();
    let mut exported_symbols = HashSet::new();
    // A regenerated module supplies its complete current exports. In particular,
    // do not retain stale Handler/Delegate aliases after implementation support
    // is removed, while leaving unrelated incremental modules untouched.
    let replaced_modules = generated
        .lines()
        .filter_map(parse_python_import_line)
        .map(|(module, _)| module)
        .chain(replaced_modules.iter().cloned())
        .collect::<HashSet<_>>();
    let retained = existing.lines().filter(|line| {
        parse_python_import_line(line).is_none_or(|(module, _)| !replaced_modules.contains(&module))
    });
    for line in generated.lines().chain(retained) {
        if line.starts_with("from .") {
            let (line, comment) = line
                .split_once("  #")
                .map_or((line, None), |(line, comment)| (line, Some(comment)));
            let Some((source, exports)) = line.split_once(" import ") else {
                continue;
            };
            let exports = exports
                .split(',')
                .map(str::trim)
                .filter(|export| {
                    let source_symbol = export
                        .split_once(" as ")
                        .map_or(*export, |(name, _)| name.trim());
                    let exported_symbol = export
                        .split_once(" as ")
                        .map_or(*export, |(_, alias)| alias.trim());
                    !suppressed_names.contains(source_symbol)
                        && exported_symbols.insert(exported_symbol.to_string())
                })
                .collect::<Vec<_>>();
            if !exports.is_empty() {
                let mut import = format!("{source} import {}", exports.join(", "));
                if let Some(comment) = comment {
                    import.push_str("  #");
                    import.push_str(comment);
                }
                imports.insert(import);
            }
        }
    }
    let mut merged = GENERATED_PYTHON_HEADER.to_string();
    for import in imports {
        merged.push_str(&import);
        merged.push('\n');
    }
    merged
}

const GENERATED_PYTHON_HEADER: &str = "# Generated by dynwinrt-codegen — do not edit\n";

fn python_generated_types(
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
) -> Vec<PythonGeneratedType> {
    let structs = python::package_structs_with_explicit(classes, interfaces, &[]);
    python_generated_types_with_precomputed_structs(classes, interfaces, enums, &structs)
}

fn python_generated_types_with_precomputed_structs(
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
    structs: &[TypeMeta],
) -> Vec<PythonGeneratedType> {
    let mut types =
        Vec::with_capacity(classes.len() + interfaces.len() + enums.len() + structs.len());
    types.extend(classes.iter().map(|class| PythonGeneratedType {
        kind: "class".into(),
        schema_version: 2,
        implementation: None,
        composable_overrides: python::class_has_composable_constructor(class),
        identity: TypeIdentity::named(
            TypeIdentityKind::Class,
            class.namespace.clone(),
            class.name.clone(),
        ),
    }));
    let default_context = python::PythonProjectionContext::default();
    let interface_types = parallel_map_indexed(interfaces, |interface| PythonGeneratedType {
        kind: "interface".into(),
        identity: interface.type_identity(),
        schema_version: 2,
        composable_overrides: false,
        implementation: python_interface_implementation_inventory(&default_context, interface),
    });
    types.extend(interface_types);
    types.extend(enums.iter().filter_map(|typ| {
        let TypeMeta::Enum { .. } = typ else {
            return None;
        };
        Some(PythonGeneratedType {
            kind: "enum".into(),
            identity: typ.type_identity(),
            schema_version: 2,
            composable_overrides: false,
            implementation: None,
        })
    }));
    types.extend(structs.iter().map(|typ| PythonGeneratedType {
        kind: "struct".into(),
        identity: typ.type_identity(),
        schema_version: 2,
        composable_overrides: false,
        implementation: None,
    }));
    types
}

fn python_interface_implementation_inventory(
    context: &python::PythonProjectionContext,
    interface: &meta::InterfaceMeta,
) -> Option<PythonImplementationInventory> {
    let helpers = python::implementation_helper_records(context, interface);
    let handler_export = helpers
        .iter()
        .find(|helper| matches!(helper.key.as_str(), "handlers" | "delegate-callable"))?
        .name
        .clone();
    Some(PythonImplementationInventory {
        module: context.implementation_module_for_interface(interface),
        interface_export: context.projected_name_for_interface(interface),
        handler_export,
        helpers,
        pair_eligible: !interface.is_delegate(),
    })
}

fn read_python_type_inventory(output_dir: &Path) -> Result<Vec<PythonGeneratedType>, String> {
    let path = output_dir.join(PYTHON_TYPE_INVENTORY);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    fs::read_to_string(&path)
        .map_err(|e| format!("Failed to read {}: {}", path.display(), e))?
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let typ: PythonGeneratedType = serde_json::from_str(line)
                .map_err(|error| format!("Invalid generated type inventory entry: {error}"))?;
            if !matches!(typ.schema_version, 1 | 2) {
                return Err(format!(
                    "Unsupported Python generated type inventory version {}",
                    typ.schema_version
                ));
            }
            if let Some(item) = &typ.implementation {
                let identifier = |name: &str| {
                    !name.is_empty()
                        && name
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                };
                if typ.kind != "interface"
                    || !identifier(&item.module)
                    || !identifier(&item.interface_export)
                    || !identifier(&item.handler_export)
                    || !item
                        .helpers
                        .iter()
                        .all(python::ImplementationHelper::is_valid)
                    || item
                        .helpers
                        .iter()
                        .map(|helper| &helper.key)
                        .collect::<BTreeSet<_>>()
                        .len()
                        != item.helpers.len()
                    || !item.helpers.iter().any(|helper| {
                        matches!(helper.key.as_str(), "handlers" | "delegate-callable")
                            && helper.name == item.handler_export
                    })
                    || (item.is_delegate() && item.pair_eligible)
                {
                    return Err(format!(
                        "Invalid Python implementation inventory for {}",
                        python::python_identity_display_name(&typ.identity)
                    ));
                }
            }
            if !matches!(typ.kind.as_str(), "class" | "interface" | "enum" | "struct") {
                return Err(format!(
                    "Invalid generated type inventory kind `{}`",
                    typ.kind
                ));
            }
            Ok(typ)
        })
        .collect()
}

fn write_python_type_inventory(
    output_dir: &Path,
    types: &[PythonGeneratedType],
) -> Result<(), String> {
    let mut lines = types
        .iter()
        .map(|typ| {
            serde_json::to_string(typ)
                .map_err(|error| format!("Failed to serialize Python type inventory: {error}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    lines.sort();
    lines.dedup();
    write_file(
        &output_dir.join(PYTHON_TYPE_INVENTORY),
        &format!("{}\n", lines.join("\n")),
    )
}

fn record_python_supplemental_types(
    output_dir: &Path,
    interfaces: &[meta::InterfaceMeta],
) -> Result<(), String> {
    if interfaces.is_empty() {
        return Ok(());
    }
    let existing = read_python_type_inventory(output_dir)?;
    let types =
        merge_python_generated_types(python_generated_types(&[], interfaces, &[]), existing);
    write_python_type_inventory(output_dir, &types)
}

#[cfg(test)]
fn validate_python_public_paths(
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
) -> Result<(), String> {
    let identities = python_type_identities(classes, interfaces, enums);
    let context = python::PythonProjectionContext::packaged(identities.clone())?;
    validate_python_public_identities(&context, &identities)
}

fn validate_python_public_identities(
    context: &python::PythonProjectionContext,
    identities: &[python::PythonTypeIdentity],
) -> Result<(), String> {
    let mut namespace_owners = HashMap::<String, String>::new();
    let mut namespace_paths = HashSet::new();
    for identity in identities {
        let namespace = identity.namespace().ok_or_else(|| {
            format!(
                "Python public type identity must be named: {}",
                python::python_identity_display_name(identity)
            )
        })?;
        let segments = python::python_namespace_segments(namespace);
        let normalized = segments.join("/");
        if let Some(existing) = namespace_owners.insert(normalized.clone(), namespace.to_string()) {
            if existing != namespace {
                return Err(format!(
                    "Python namespace collision: `{existing}` and `{}` both normalize to `{normalized}`",
                    namespace
                ));
            }
        }
        for depth in 1..=segments.len() {
            namespace_paths.insert(segments[..depth].join("/"));
        }
    }

    let mut module_owners = HashMap::<String, python::PythonTypeIdentity>::new();
    for identity in identities {
        let namespace = identity.namespace().expect("validated named identity");
        let mut segments = python::python_namespace_segments(namespace);
        segments.push(context.public_module(identity));
        let module_path = segments.join("/");
        if namespace_paths.contains(&module_path) {
            return Err(format!(
                "Python package/module collision: `{}` normalizes to package path `{module_path}`",
                python::python_identity_display_name(identity)
            ));
        }
        if let Some(existing) = module_owners.insert(module_path.clone(), identity.clone()) {
            if existing != *identity {
                return Err(format!(
                    "Python module collision: `{}` and `{}` both normalize to `{module_path}.py`",
                    python::python_identity_display_name(&existing),
                    python::python_identity_display_name(identity)
                ));
            }
        }
    }
    Ok(())
}

fn output_contains_current_directory(output_dir: &Path) -> Result<bool, String> {
    if output_dir.as_os_str().is_empty() {
        return Err("Generated output directory cannot be empty.".into());
    }
    let current = std::env::current_dir()
        .and_then(fs::canonicalize)
        .map_err(|error| format!("Failed to resolve current directory: {error}"))?;
    let absolute = if output_dir.is_absolute() {
        output_dir.to_path_buf()
    } else {
        current.join(output_dir)
    };
    let output = if absolute.exists() {
        fs::canonicalize(&absolute)
            .map_err(|error| format!("Failed to resolve {}: {error}", absolute.display()))?
    } else {
        let mut ancestor = absolute.as_path();
        let mut missing = Vec::new();
        while !ancestor.exists() {
            let leaf = ancestor.file_name().ok_or_else(|| {
                format!(
                    "Invalid generated output directory '{}'",
                    output_dir.display()
                )
            })?;
            missing.push(leaf.to_os_string());
            ancestor = ancestor.parent().ok_or_else(|| {
                format!(
                    "Invalid generated output directory '{}'",
                    output_dir.display()
                )
            })?;
        }
        let mut resolved = fs::canonicalize(ancestor)
            .map_err(|error| format!("Failed to resolve {}: {error}", ancestor.display()))?;
        for component in missing.into_iter().rev() {
            resolved.push(component);
        }
        resolved
    };
    Ok(current.starts_with(output))
}

struct OutputTransaction {
    final_dir: PathBuf,
    stage_dir: PathBuf,
    backup_dir: PathBuf,
    nonce: String,
    had_existing_output: bool,
    retained_links: Vec<RetainedLink>,
    lock_file: Option<fs::File>,
    committed: bool,
}

#[derive(Debug, Clone)]
struct RetainedLink {
    relative_path: PathBuf,
    display_path: String,
    windows_key: String,
}

const OUTPUT_TRANSACTION_OWNER: &str = ".dynwinrt-transaction-owner";

fn transaction_nonce(final_dir: &Path) -> String {
    static NEXT_NONCE: AtomicU64 = AtomicU64::new(0);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NEXT_NONCE.fetch_add(1, Ordering::Relaxed);
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    final_dir.hash(&mut hasher);
    timestamp.hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    sequence.hash(&mut hasher);
    format!("{timestamp:032x}{:016x}", hasher.finish())
}

fn transaction_owner_path(directory: &Path) -> PathBuf {
    directory.join(OUTPUT_TRANSACTION_OWNER)
}

fn write_transaction_owner(directory: &Path, nonce: &str) -> Result<(), String> {
    let marker = transaction_owner_path(directory);
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&marker)
        .map_err(|error| format!("Failed to create {}: {error}", marker.display()))?;
    use std::io::Write;
    file.write_all(nonce.as_bytes())
        .map_err(|error| format!("Failed to write {}: {error}", marker.display()))
}

fn validate_transaction_owner(directory: &Path, nonce: &str) -> Result<(), String> {
    let metadata = fs::symlink_metadata(directory)
        .map_err(|error| format!("Failed to inspect {}: {error}", directory.display()))?;
    if is_link_or_reparse_point(&metadata) || !metadata.is_dir() {
        return Err(format!(
            "Invalid generated output transaction directory '{}'",
            directory.display()
        ));
    }
    let marker = transaction_owner_path(directory);
    let metadata = fs::symlink_metadata(&marker)
        .map_err(|error| format!("Missing ownership marker '{}': {error}", marker.display()))?;
    if is_link_or_reparse_point(&metadata) || !metadata.is_file() {
        return Err(format!(
            "Invalid transaction ownership marker '{}'",
            marker.display()
        ));
    }
    let actual = fs::read_to_string(&marker)
        .map_err(|error| format!("Failed to read {}: {error}", marker.display()))?;
    if actual != nonce {
        return Err(format!(
            "Transaction ownership marker '{}' does not match the active transaction",
            marker.display()
        ));
    }
    Ok(())
}

fn remove_transaction_owner(directory: &Path, nonce: &str) -> Result<(), String> {
    validate_transaction_owner(directory, nonce)?;
    let marker = transaction_owner_path(directory);
    fs::remove_file(&marker)
        .map_err(|error| format!("Failed to remove {}: {error}", marker.display()))
}

fn remove_owned_transaction_dir(directory: &Path, nonce: &str) -> Result<(), String> {
    if !directory.exists() {
        return Ok(());
    }
    validate_transaction_owner(directory, nonce)?;
    let marker = transaction_owner_path(directory);
    let mut entries = fs::read_dir(directory)
        .map_err(|error| format!("Failed to inspect {}: {error}", directory.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("Failed to inspect {}: {error}", directory.display()))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if entry.path() == marker {
            continue;
        }
        remove_path_no_follow(&entry.path())
            .map_err(|error| format!("Failed to remove {}: {error}", entry.path().display()))?;
    }
    fs::remove_file(&marker)
        .map_err(|error| format!("Failed to remove {}: {error}", marker.display()))?;
    if let Err(error) = fs::remove_dir(directory) {
        let marker_error = write_transaction_owner(directory, nonce).err();
        return Err(format!(
            "Failed to remove {} after clearing its ownership marker: {error}{}",
            directory.display(),
            marker_error
                .map(|error| format!(". Failed to restore ownership marker: {error}"))
                .unwrap_or_default()
        ));
    }
    Ok(())
}

fn ensure_no_orphaned_transaction_artifacts(parent: &Path, leaf: &str) -> Result<(), String> {
    let stage_prefix = format!(".{leaf}.dynwinrt-stage-").to_ascii_lowercase();
    let backup_prefix = format!(".{leaf}.dynwinrt-backup-").to_ascii_lowercase();
    for entry in fs::read_dir(parent)
        .map_err(|error| format!("Failed to inspect {}: {error}", parent.display()))?
    {
        let entry =
            entry.map_err(|error| format!("Failed to inspect transaction entry: {error}"))?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with(&stage_prefix) || name.starts_with(&backup_prefix) {
            return Err(format!(
                "Incomplete generated output transaction artifact '{}' must be recovered or removed manually",
                entry.path().display()
            ));
        }
    }
    Ok(())
}

#[derive(Default)]
struct OutputTransactionResidue {
    stage: Option<PathBuf>,
    backup: Option<PathBuf>,
}

#[cfg(test)]
thread_local! {
    static INJECTED_RENAME_FAILURE_SOURCE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

fn rename_transaction_path(source: &Path, destination: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if INJECTED_RENAME_FAILURE_SOURCE.with(|path| path.borrow().as_deref() == Some(source)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "injected terminal transaction rename failure",
        ));
    }
    const TIMEOUT: Duration = Duration::from_secs(10);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match fs::rename(source, destination) {
            Ok(()) => return Ok(()),
            Err(error)
                if error.kind() == std::io::ErrorKind::PermissionDenied
                    || error.kind() == std::io::ErrorKind::WouldBlock
                    || matches!(error.raw_os_error(), Some(5 | 32 | 33)) =>
            {
                if Instant::now() >= deadline {
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(error),
        }
    }
}

fn recover_interrupted_output_transaction(
    parent: &Path,
    leaf: &str,
    final_dir: &Path,
    preflight: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let stage_prefix = format!(".{leaf}.dynwinrt-stage-");
    let backup_prefix = format!(".{leaf}.dynwinrt-backup-");
    let mut residues = BTreeMap::<String, OutputTransactionResidue>::new();
    for entry in fs::read_dir(parent)
        .map_err(|error| format!("Failed to inspect {}: {error}", parent.display()))?
    {
        let entry =
            entry.map_err(|error| format!("Failed to inspect {}: {error}", parent.display()))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let (nonce, is_stage) = if let Some(nonce) = name.strip_prefix(&stage_prefix) {
            (nonce, true)
        } else if let Some(nonce) = name.strip_prefix(&backup_prefix) {
            (nonce, false)
        } else {
            continue;
        };
        let residue = residues.entry(nonce.to_string()).or_default();
        let slot = if is_stage {
            &mut residue.stage
        } else {
            &mut residue.backup
        };
        if slot.replace(entry.path()).is_some() {
            return Err(format!(
                "Duplicate generated output transaction residue for nonce `{nonce}`"
            ));
        }
    }
    if residues.is_empty() {
        return preflight(final_dir);
    }
    if residues.len() != 1 {
        return Err(format!(
            "Multiple generated output transaction residues exist for '{}'",
            final_dir.display()
        ));
    }
    let (nonce, residue) = residues.into_iter().next().unwrap();
    if let Some(stage) = &residue.stage {
        validate_transaction_owner(stage, &nonce)?;
    }
    if let Some(backup) = &residue.backup {
        validate_transaction_owner(backup, &nonce)?;
    }

    let final_exists = path_entry_exists(final_dir);
    let final_owned = final_exists && transaction_owner_path(final_dir).exists();
    if final_owned {
        validate_transaction_owner(final_dir, &nonce)?;
    }
    preflight(if final_exists {
        final_dir
    } else {
        residue.backup.as_deref().unwrap_or(final_dir)
    })?;

    match (
        final_exists,
        final_owned,
        residue.stage.as_deref(),
        residue.backup.as_deref(),
    ) {
        (true, false, Some(stage), None) => {
            remove_owned_transaction_dir(stage, &nonce)?;
        }
        (true, false, None, Some(backup)) => {
            remove_owned_transaction_dir(backup, &nonce)?;
        }
        (true, true, Some(stage), None) => {
            remove_transaction_owner(final_dir, &nonce)?;
            remove_owned_transaction_dir(stage, &nonce)?;
        }
        (true, true, None, Some(backup)) => {
            remove_transaction_owner(final_dir, &nonce)?;
            remove_owned_transaction_dir(backup, &nonce)?;
        }
        (false, false, Some(stage), Some(backup)) => {
            recover_retained_links_from_stage(stage, backup)?;
            rename_transaction_path(backup, final_dir).map_err(|error| {
                format!(
                    "Failed to restore interrupted output backup '{}' to '{}': {error}",
                    backup.display(),
                    final_dir.display()
                )
            })?;
            remove_transaction_owner(final_dir, &nonce)?;
            remove_owned_transaction_dir(stage, &nonce)?;
        }
        (false, false, Some(stage), None) => {
            remove_owned_transaction_dir(stage, &nonce)?;
        }
        (false, false, None, Some(backup)) => {
            rename_transaction_path(backup, final_dir).map_err(|error| {
                format!(
                    "Failed to restore interrupted output backup '{}' to '{}': {error}",
                    backup.display(),
                    final_dir.display()
                )
            })?;
            remove_transaction_owner(final_dir, &nonce)?;
        }
        _ => {
            return Err(format!(
                "Ambiguous generated output transaction residue for '{}'",
                final_dir.display()
            ));
        }
    }
    Ok(())
}

fn inject_output_transaction_failure(point: &str) -> Result<(), String> {
    if std::env::var("DYNWINRT_CODEGEN_TEST_FAIL_OUTPUT_COMMIT").as_deref() == Ok(point) {
        Err(format!("Injected output transaction failure at `{point}`"))
    } else {
        Ok(())
    }
}

fn remove_committed_backup(path: &Path, nonce: &str) -> Result<(), String> {
    if std::env::var("DYNWINRT_CODEGEN_TEST_FAIL_BACKUP_CLEANUP").as_deref() == Ok("partial") {
        validate_transaction_owner(path, nonce)?;
        let mut entries = fs::read_dir(path)
            .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))?;
        entries.sort_by_key(|entry| entry.file_name());
        if let Some(entry) = entries
            .iter()
            .find(|entry| entry.file_name() != OUTPUT_TRANSACTION_OWNER)
        {
            remove_path_no_follow(&entry.path())
                .map_err(|error| format!("Failed to remove {}: {error}", entry.path().display()))?;
        }
        return Err("injected partial backup cleanup failure".into());
    }
    remove_owned_transaction_dir(path, nonce)
}

impl OutputTransaction {
    const LOCK_TIMEOUT: Duration = Duration::from_secs(120);

    fn begin(requested_final_dir: &Path) -> Result<Self, String> {
        Self::begin_with_preflight(requested_final_dir, |_| Ok(()))
    }

    fn begin_with_preflight(
        requested_final_dir: &Path,
        preflight: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<Self, String> {
        let absolute = if requested_final_dir.is_absolute() {
            requested_final_dir.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|e| format!("Failed to resolve current directory: {e}"))?
                .join(requested_final_dir)
        };
        let final_dir = if absolute.exists() {
            let metadata = fs::symlink_metadata(&absolute)
                .map_err(|e| format!("Failed to inspect {}: {}", absolute.display(), e))?;
            if is_link_or_reparse_point(&metadata) {
                return Err(format!(
                    "Generated output path '{}' cannot be a linked directory",
                    requested_final_dir.display()
                ));
            }
            fs::canonicalize(&absolute)
                .map_err(|e| format!("Failed to resolve {}: {}", absolute.display(), e))?
        } else {
            let leaf = absolute.file_name().ok_or_else(|| {
                format!(
                    "Invalid generated output directory '{}'",
                    requested_final_dir.display()
                )
            })?;
            let parent = absolute.parent().unwrap_or_else(|| Path::new("."));
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create {}: {}", parent.display(), e))?;
            fs::canonicalize(parent)
                .map_err(|e| format!("Failed to resolve {}: {}", parent.display(), e))?
                .join(leaf)
        };
        let parent = final_dir.parent().unwrap_or_else(|| Path::new("."));
        let leaf = final_dir
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                format!(
                    "Invalid generated output directory '{}'",
                    requested_final_dir.display()
                )
            })?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {}: {}", parent.display(), e))?;

        let lock_path = parent.join(format!(".{}.dynwinrt-lock", leaf));
        if lock_path.exists() {
            let metadata = fs::symlink_metadata(&lock_path)
                .map_err(|error| format!("Failed to inspect {}: {error}", lock_path.display()))?;
            if is_link_or_reparse_point(&metadata) || !metadata.is_file() {
                return Err(format!(
                    "Invalid generated output lock '{}'",
                    lock_path.display()
                ));
            }
        }
        let lock_file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|error| {
                format!(
                    "Failed to open generated output lock '{}': {error}",
                    lock_path.display()
                )
            })?;
        let deadline = Instant::now() + Self::LOCK_TIMEOUT;
        loop {
            match lock_file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "Timed out after {} seconds waiting for generated output lock '{}'",
                            Self::LOCK_TIMEOUT.as_secs(),
                            lock_path.display()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(std::fs::TryLockError::Error(error)) => {
                    return Err(format!(
                        "Failed to acquire generated output lock '{}': {error}",
                        lock_path.display()
                    ));
                }
            }
        }
        if let Ok(marker) = std::env::var("DYNWINRT_CODEGEN_TEST_OUTPUT_LOCK_MARKER") {
            fs::write(&marker, b"locked").map_err(|error| {
                format!("Failed to write output-lock marker '{marker}': {error}")
            })?;
        }
        if let Ok(delay) = std::env::var("DYNWINRT_CODEGEN_TEST_HOLD_OUTPUT_LOCK_MS") {
            let delay = delay
                .parse::<u64>()
                .map_err(|error| format!("Invalid output-lock delay '{delay}': {error}"))?;
            std::thread::sleep(Duration::from_millis(delay));
        }

        recover_interrupted_output_transaction(parent, leaf, &final_dir, preflight)?;
        ensure_no_orphaned_transaction_artifacts(parent, leaf)?;
        let nonce = transaction_nonce(&final_dir);
        let stage_dir = parent.join(format!(".{leaf}.dynwinrt-stage-{nonce}"));
        let backup_dir = parent.join(format!(".{leaf}.dynwinrt-backup-{nonce}"));
        if stage_dir.exists() || backup_dir.exists() {
            return Err("Generated output transaction nonce collision".into());
        }
        fs::create_dir(&stage_dir)
            .map_err(|error| format!("Failed to create {}: {error}", stage_dir.display()))?;
        if let Err(error) = write_transaction_owner(&stage_dir, &nonce) {
            let _ = fs::remove_dir(&stage_dir);
            return Err(error);
        }
        let had_existing_output = final_dir.exists();
        let mut retained_links = Vec::new();
        if had_existing_output {
            if !final_dir.is_dir() {
                let _ = remove_owned_transaction_dir(&stage_dir, &nonce);
                return Err(format!(
                    "Generated output path '{}' is not a directory",
                    final_dir.display()
                ));
            }
            if transaction_owner_path(&final_dir).exists() {
                let _ = remove_owned_transaction_dir(&stage_dir, &nonce);
                return Err(format!(
                    "Generated output '{}' contains a reserved transaction ownership marker",
                    final_dir.display()
                ));
            }
            if let Err(error) = snapshot_directory(&final_dir, &stage_dir, &mut retained_links) {
                let _ = remove_owned_transaction_dir(&stage_dir, &nonce);
                return Err(error);
            }
        }

        Ok(Self {
            final_dir,
            stage_dir,
            backup_dir,
            nonce,
            had_existing_output,
            retained_links,
            lock_file: Some(lock_file),
            committed: false,
        })
    }

    fn stage_dir(&self) -> &Path {
        &self.stage_dir
    }

    fn retained_links(&self) -> &[RetainedLink] {
        &self.retained_links
    }

    fn commit(mut self) -> Result<(), String> {
        validate_transaction_owner(&self.stage_dir, &self.nonce)?;
        validate_retained_links(&self.stage_dir, &self.retained_links)?;
        inject_output_transaction_failure("before_publish")?;
        let had_existing_output = self.had_existing_output;
        let mut moved_links = Vec::new();
        let cwd_relative = std::env::current_dir()
            .ok()
            .and_then(|cwd| fs::canonicalize(cwd).ok())
            .and_then(|cwd| {
                cwd.strip_prefix(&self.final_dir)
                    .ok()
                    .map(Path::to_path_buf)
            });
        if cwd_relative.is_some() {
            let parent = self.final_dir.parent().unwrap_or_else(|| Path::new("."));
            std::env::set_current_dir(parent).map_err(|e| {
                format!(
                    "Failed to leave generated output directory '{}' before replacement: {}",
                    self.final_dir.display(),
                    e
                )
            })?;
        }
        let cwd_output_dir = self.final_dir.clone();
        let restore_cwd = |relative: &Option<PathBuf>| -> Result<(), String> {
            if let Some(relative) = relative {
                let destination = cwd_output_dir.join(relative);
                std::env::set_current_dir(&destination).map_err(|e| {
                    format!(
                        "Failed to restore current directory '{}': {}",
                        destination.display(),
                        e
                    )
                })?;
            }
            Ok(())
        };
        if had_existing_output {
            write_transaction_owner(&self.final_dir, &self.nonce)?;
            if let Err(error) = rename_transaction_path(&self.final_dir, &self.backup_dir) {
                let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                let restore_error = restore_cwd(&cwd_relative).err();
                return Err(format!(
                    "Failed to stage existing output '{}' for replacement: {}",
                    self.final_dir.display(),
                    error
                ) + &restore_error
                    .map(|error| format!(". {error}"))
                    .unwrap_or_default());
            }
            if let Err(error) = inject_output_transaction_failure("after_backup_rename") {
                let rollback_error =
                    rename_transaction_path(&self.backup_dir, &self.final_dir).err();
                if rollback_error.is_none() {
                    let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                }
                let restore_error = restore_cwd(&cwd_relative).err();
                return Err(error
                    + &rollback_error
                        .map(|error| {
                            format!(
                                ". Failed to restore output directory '{}': {error}. The original output remains at '{}'",
                                self.final_dir.display(),
                                self.backup_dir.display()
                            )
                        })
                        .unwrap_or_default()
                    + &restore_error
                        .map(|error| format!(". {error}"))
                        .unwrap_or_default());
            }
            if let Err(error) = move_retained_links(
                &self.backup_dir,
                &self.stage_dir,
                &self.retained_links,
                &mut moved_links,
            ) {
                let link_rollback_error =
                    rollback_retained_links(&self.stage_dir, &self.backup_dir, &moved_links).err();
                let output_rollback_error = link_rollback_error
                    .is_none()
                    .then(|| rename_transaction_path(&self.backup_dir, &self.final_dir).err())
                    .flatten();
                if link_rollback_error.is_none() && output_rollback_error.is_none() {
                    let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                }
                let restore_error = restore_cwd(&cwd_relative).err();
                return Err(format!(
                    "Failed to retain linked filesystem entries while replacing '{}': {}",
                    self.final_dir.display(),
                    error
                ) + &link_rollback_error
                    .map(|error| format!(". Link rollback failed: {error}"))
                    .unwrap_or_default()
                    + if self.final_dir.exists() {
                        ""
                    } else {
                        ". Owner-marked stage and backup residue was preserved for the next locked recovery"
                    }
                    + &output_rollback_error
                        .map(|error| {
                            format!(
                                ". Output rollback failed: {error}. The original output remains at '{}'",
                                self.backup_dir.display()
                            )
                        })
                        .unwrap_or_default()
                    + &restore_error
                        .map(|error| format!(". {error}"))
                        .unwrap_or_default());
            }
            if let Err(error) = inject_output_transaction_failure("after_link_move") {
                let link_rollback_error =
                    rollback_retained_links(&self.stage_dir, &self.backup_dir, &moved_links).err();
                let output_rollback_error = link_rollback_error
                    .is_none()
                    .then(|| rename_transaction_path(&self.backup_dir, &self.final_dir).err())
                    .flatten();
                if link_rollback_error.is_none() && output_rollback_error.is_none() {
                    let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                }
                let restore_error = restore_cwd(&cwd_relative).err();
                return Err(error
                    + &link_rollback_error
                        .map(|error| format!(". Link rollback failed: {error}"))
                        .unwrap_or_default()
                    + if self.final_dir.exists() {
                        ""
                    } else {
                        ". Owner-marked stage and backup residue was preserved for the next locked recovery"
                    }
                    + &output_rollback_error
                        .map(|error| {
                            format!(
                                ". Output rollback failed: {error}. The original output remains at '{}'",
                                self.backup_dir.display()
                            )
                        })
                        .unwrap_or_default()
                    + &restore_error
                        .map(|error| format!(". {error}"))
                        .unwrap_or_default());
            }
        }

        if let Err(error) = rename_transaction_path(&self.stage_dir, &self.final_dir) {
            if had_existing_output {
                rollback_retained_links(&self.stage_dir, &self.backup_dir, &moved_links)?;
                if let Err(rollback_error) =
                    rename_transaction_path(&self.backup_dir, &self.final_dir)
                {
                    return Err(format!(
                        "Failed to replace generated output directory '{}': {}. Rollback also failed: \
                         {}. The original output remains at '{}'",
                        self.final_dir.display(),
                        error,
                        rollback_error,
                        self.backup_dir.display()
                    ));
                }
                let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
            }
            let restore_error = restore_cwd(&cwd_relative).err();
            return Err(format!(
                "Failed to replace generated output directory '{}': {}",
                self.final_dir.display(),
                error
            ) + &restore_error
                .map(|error| format!(". {error}"))
                .unwrap_or_default());
        }

        restore_cwd(&cwd_relative)?;
        remove_transaction_owner(&self.final_dir, &self.nonce)?;
        self.committed = true;
        let post_publish_error = inject_output_transaction_failure("after_publish").err();
        if had_existing_output
            && let Err(error) = remove_committed_backup(&self.backup_dir, &self.nonce)
        {
            eprintln!(
                "warning: output committed, but backup cleanup failed for '{}': {error}. \
                 The complete new output remains published; the residue will be retried on the next locked generation.",
                self.backup_dir.display()
            );
        }
        if let Some(error) = post_publish_error {
            return Err(format!(
                "{error}. The complete output remains committed at '{}'",
                self.final_dir.display()
            ));
        }
        Ok(())
    }
}

impl Drop for OutputTransaction {
    fn drop(&mut self) {
        if !self.committed {
            let mut stage_safe_to_remove = true;
            if self.backup_dir.exists() {
                if self.final_dir.exists() {
                    if validate_transaction_owner(&self.final_dir, &self.nonce).is_ok()
                        && validate_transaction_owner(&self.backup_dir, &self.nonce).is_ok()
                    {
                        let _ = remove_owned_transaction_dir(&self.backup_dir, &self.nonce);
                        let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                    }
                } else {
                    stage_safe_to_remove = false;
                    if validate_transaction_owner(&self.backup_dir, &self.nonce).is_ok()
                        && recover_retained_links_from_stage(&self.stage_dir, &self.backup_dir)
                            .is_ok()
                    {
                        stage_safe_to_remove = true;
                        if rename_transaction_path(&self.backup_dir, &self.final_dir).is_ok() {
                            let _ = remove_transaction_owner(&self.final_dir, &self.nonce);
                        }
                    }
                }
            }
            if stage_safe_to_remove && self.stage_dir.exists() {
                let _ = remove_owned_transaction_dir(&self.stage_dir, &self.nonce);
            }
        }
        drop(self.lock_file.take());
    }
}

fn snapshot_directory(
    source: &Path,
    destination: &Path,
    retained_links: &mut Vec<RetainedLink>,
) -> Result<(), String> {
    let mut seen_paths = BTreeMap::new();
    snapshot_directory_inner(source, destination, source, retained_links, &mut seen_paths)
}

fn snapshot_directory_inner(
    source: &Path,
    destination: &Path,
    root: &Path,
    retained_links: &mut Vec<RetainedLink>,
    seen_paths: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    fs::create_dir_all(destination)
        .map_err(|e| format!("Failed to create {}: {}", destination.display(), e))?;
    for entry in
        fs::read_dir(source).map_err(|e| format!("Failed to read {}: {}", source.display(), e))?
    {
        let entry =
            entry.map_err(|e| format!("Failed to read entry in {}: {}", source.display(), e))?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        let metadata = fs::symlink_metadata(&source_path)
            .map_err(|e| format!("Failed to inspect {}: {}", source_path.display(), e))?;
        let relative_path = source_path.strip_prefix(root).map_err(|error| {
            format!(
                "Failed to make '{}' relative to '{}': {error}",
                source_path.display(),
                root.display()
            )
        })?;
        let display_path = relative_output_path(relative_path)?;
        let windows_key = com::windows_relative_path_key(&display_path)?;
        if let Some(existing) = seen_paths.insert(windows_key.clone(), display_path.clone()) {
            if existing != display_path {
                return Err(format!(
                    "Output contains case-insensitive Windows path aliases: '{existing}' and '{display_path}'"
                ));
            }
        }
        if is_link_entry(&metadata) {
            fs::read_link(&source_path).map_err(|error| {
                format!(
                    "Unsupported reparse entry '{}': {error}. Only filesystem links understood by std::fs::read_link are retained",
                    source_path.display()
                )
            })?;
            retained_links.push(RetainedLink {
                relative_path: relative_path.to_path_buf(),
                display_path,
                windows_key,
            });
        } else if metadata.file_type().is_dir() {
            snapshot_directory_inner(
                &source_path,
                &destination_path,
                root,
                retained_links,
                seen_paths,
            )?;
        } else if metadata.file_type().is_file() {
            fs::copy(&source_path, &destination_path).map_err(|e| {
                format!(
                    "Failed to copy {} to {}: {}",
                    source_path.display(),
                    destination_path.display(),
                    e
                )
            })?;
        } else {
            return Err(format!(
                "Unsupported filesystem entry in output: {}",
                source_path.display()
            ));
        }
    }
    Ok(())
}

fn path_entry_exists(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
    }
}

fn is_link_entry(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{FileTypeExt, MetadataExt};
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_type().is_symlink_dir()
            || metadata.file_type().is_symlink_file()
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn relative_output_path(path: &Path) -> Result<String, String> {
    path.components()
        .map(|component| {
            let std::path::Component::Normal(segment) = component else {
                return Err(format!(
                    "Output entry has a non-relative path component: '{}'",
                    path.display()
                ));
            };
            segment.to_str().map(str::to_owned).ok_or_else(|| {
                format!(
                    "Output entry path is not valid Unicode: '{}'",
                    path.display()
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|segments| segments.join("/"))
}

#[derive(Debug)]
struct StageEntry {
    windows_key: String,
    is_directory: bool,
}

fn collect_stage_entries(root: &Path) -> Result<Vec<StageEntry>, String> {
    fn collect_paths(directory: &Path, paths: &mut Vec<PathBuf>) -> Result<(), String> {
        for entry in fs::read_dir(directory).map_err(|error| {
            format!(
                "Failed to read staged directory '{}': {error}",
                directory.display()
            )
        })? {
            let entry = entry.map_err(|error| {
                format!(
                    "Failed to read staged entry in '{}': {error}",
                    directory.display()
                )
            })?;
            let path = entry.path();
            paths.push(path.clone());
            if entry
                .file_type()
                .map_err(|error| {
                    format!(
                        "Failed to inspect staged entry '{}': {error}",
                        path.display()
                    )
                })?
                .is_dir()
            {
                let metadata = fs::symlink_metadata(&path).map_err(|error| {
                    format!(
                        "Failed to inspect staged entry '{}': {error}",
                        path.display()
                    )
                })?;
                if is_link_entry(&metadata) {
                    return Err(format!(
                        "Generated stage contains an unsupported reparse entry: '{}'",
                        path.display()
                    ));
                }
                collect_paths(&path, paths)?;
            }
        }
        Ok(())
    }

    let mut paths = Vec::new();
    collect_paths(root, &mut paths)?;
    let results = parallel_map_indexed(&paths, |path| {
        let metadata = fs::symlink_metadata(path).map_err(|error| {
            format!(
                "Failed to inspect staged entry '{}': {error}",
                path.display()
            )
        })?;
        if is_link_entry(&metadata) {
            return Err(format!(
                "Generated stage contains an unsupported reparse entry: '{}'",
                path.display()
            ));
        }
        let relative = path.strip_prefix(root).map_err(|error| {
            format!(
                "Failed to make staged path '{}' relative to '{}': {error}",
                path.display(),
                root.display()
            )
        })?;
        let display = relative_output_path(relative)?;
        Ok::<StageEntry, String>(StageEntry {
            windows_key: com::windows_relative_path_key(&display)?,
            is_directory: metadata.file_type().is_dir(),
        })
    });
    results.into_iter().collect()
}

fn validate_retained_links(
    stage_dir: &Path,
    retained_links: &[RetainedLink],
) -> Result<(), String> {
    let stage_entries = collect_stage_entries(stage_dir)?;
    let mut retained_keys = BTreeMap::new();
    let mut manifest_paths = BTreeSet::new();
    let com_manifest = stage_dir.join("com").join(COM_MANIFEST_FILE);
    if com_manifest.is_file() {
        let content = fs::read_to_string(&com_manifest)
            .map_err(|error| format!("Failed to read '{}': {error}", com_manifest.display()))?;
        let manifest: ComGenerationManifest = serde_json::from_str(&content)
            .map_err(|error| format!("Invalid '{}': {error}", com_manifest.display()))?;
        for file in manifest.roots.values().flatten() {
            manifest_paths.insert(com::windows_relative_path_key(&format!("com/{file}"))?);
        }
    }
    let python_inventory = stage_dir.join(PYTHON_GENERATED_INVENTORY);
    if python_inventory.is_file() {
        let content = fs::read_to_string(&python_inventory)
            .map_err(|error| format!("Failed to read '{}': {error}", python_inventory.display()))?;
        for file in content.lines().filter(|line| !line.trim().is_empty()) {
            manifest_paths.insert(com::windows_relative_path_key(file.trim())?);
        }
    }

    for link in retained_links {
        if let Some(existing) =
            retained_keys.insert(link.windows_key.clone(), link.display_path.clone())
        {
            return Err(format!(
                "Retained links use the same case-insensitive Windows path: '{existing}' and '{}'",
                link.display_path
            ));
        }
        if link.display_path.split('/').any(|segment| {
            segment.ends_with(".dynwinrt-stage")
                || segment.ends_with(".dynwinrt-backup")
                || segment.ends_with(".dynwinrt-failed-output")
                || segment.ends_with(".dynwinrt-generation.lock")
        }) {
            return Err(format!(
                "Retained link conflicts with transaction lock/residue naming: '{}'",
                link.display_path
            ));
        }
        for entry in &stage_entries {
            if entry.windows_key == link.windows_key
                || entry
                    .windows_key
                    .starts_with(&format!("{}/", link.windows_key))
                || (!entry.is_directory
                    && link
                        .windows_key
                        .starts_with(&format!("{}/", entry.windows_key)))
            {
                return Err(format!(
                    "Retained link '{}' conflicts with generated stage path '{}'",
                    link.display_path, entry.windows_key
                ));
            }
        }
        for managed in &manifest_paths {
            if managed == &link.windows_key
                || managed.starts_with(&format!("{}/", link.windows_key))
                || link.windows_key.starts_with(&format!("{managed}/"))
            {
                return Err(format!(
                    "Retained link '{}' conflicts with manifest-owned path '{}'",
                    link.display_path, managed
                ));
            }
        }
    }
    Ok(())
}

fn move_retained_links(
    source_root: &Path,
    destination_root: &Path,
    retained_links: &[RetainedLink],
    moved: &mut Vec<PathBuf>,
) -> Result<(), String> {
    for link in retained_links {
        let source = source_root.join(&link.relative_path);
        let destination = destination_root.join(&link.relative_path);
        let metadata = fs::symlink_metadata(&source).map_err(|error| {
            format!(
                "Failed to inspect retained link '{}' before move: {error}",
                source.display()
            )
        })?;
        if !is_link_entry(&metadata) || fs::read_link(&source).is_err() {
            return Err(format!(
                "Retained reparse entry changed or became unsupported before commit: '{}'",
                source.display()
            ));
        }
        if path_entry_exists(&destination) {
            return Err(format!(
                "Retained link destination already exists in stage: '{}'",
                destination.display()
            ));
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "Failed to create retained link parent '{}': {error}",
                    parent.display()
                )
            })?;
        }
        rename_transaction_path(&source, &destination).map_err(|error| {
            format!(
                "Failed to move retained link '{}' to '{}': {error}",
                source.display(),
                destination.display()
            )
        })?;
        moved.push(link.relative_path.clone());
    }
    Ok(())
}

fn rollback_retained_links(
    source_root: &Path,
    destination_root: &Path,
    moved: &[PathBuf],
) -> Result<(), String> {
    for relative in moved.iter().rev() {
        let source = source_root.join(relative);
        let destination = destination_root.join(relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "Failed to recreate retained link parent '{}': {error}",
                    parent.display()
                )
            })?;
        }
        rename_transaction_path(&source, &destination).map_err(|error| {
            format!(
                "Failed to roll retained link '{}' back to '{}': {error}",
                source.display(),
                destination.display()
            )
        })?;
    }
    Ok(())
}

fn recover_retained_links_from_stage(stage_dir: &Path, backup_dir: &Path) -> Result<(), String> {
    if !path_entry_exists(stage_dir) {
        return Ok(());
    }
    let retained_links = discover_retained_links(stage_dir)?;
    let mut moved = Vec::new();
    move_retained_links(stage_dir, backup_dir, &retained_links, &mut moved)
}

fn discover_retained_links(root: &Path) -> Result<Vec<RetainedLink>, String> {
    let mut links = Vec::new();
    let mut seen = BTreeMap::new();
    discover_retained_links_inner(root, root, &mut links, &mut seen)?;
    Ok(links)
}

fn discover_retained_links_inner(
    root: &Path,
    directory: &Path,
    links: &mut Vec<RetainedLink>,
    seen: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    for entry in fs::read_dir(directory).map_err(|error| {
        format!(
            "Failed to read transaction stage '{}': {error}",
            directory.display()
        )
    })? {
        let entry = entry.map_err(|error| {
            format!(
                "Failed to read transaction stage entry in '{}': {error}",
                directory.display()
            )
        })?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            format!(
                "Failed to inspect transaction stage entry '{}': {error}",
                path.display()
            )
        })?;
        let relative = path.strip_prefix(root).map_err(|error| {
            format!(
                "Failed to make transaction stage entry '{}' relative to '{}': {error}",
                path.display(),
                root.display()
            )
        })?;
        let display_path = relative_output_path(relative)?;
        let windows_key = com::windows_relative_path_key(&display_path)?;
        if let Some(existing) = seen.insert(windows_key.clone(), display_path.clone()) {
            if existing != display_path {
                return Err(format!(
                    "Transaction stage contains case-insensitive Windows path aliases: '{existing}' and '{display_path}'"
                ));
            }
        }
        if is_link_entry(&metadata) {
            fs::read_link(&path).map_err(|error| {
                format!(
                    "Unsupported reparse entry in transaction stage '{}': {error}",
                    path.display()
                )
            })?;
            links.push(RetainedLink {
                relative_path: relative.to_path_buf(),
                display_path,
                windows_key,
            });
        } else if metadata.file_type().is_dir() {
            discover_retained_links_inner(root, &path, links, seen)?;
        }
    }
    Ok(())
}

fn remove_path_no_follow(path: &Path) -> std::io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if is_link_entry(&metadata) {
        return fs::remove_file(path).or_else(|_| fs::remove_dir(path));
    }
    if metadata.file_type().is_dir() {
        for entry in fs::read_dir(path)? {
            remove_path_no_follow(&entry?.path())?;
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

fn write_python_pyinstaller_hooks(
    output_dir: &Path,
    final_output_dir: &Path,
) -> Result<(), String> {
    let layout = PythonOutputLayout::new(output_dir, final_output_dir)?;
    let package_root = layout.package_root();
    if !package_root.is_dir() {
        return Ok(());
    }
    let import_name = &layout.import_name;
    let distribution_name = import_name.replace('_', "-");
    let hook_dir = package_root.join("_pyinstaller");
    ensure_safe_generated_parent(output_dir, &hook_dir.join("__init__.py"))?;
    let expected_hook = format!("hook-{import_name}.py");
    if hook_dir.is_dir() {
        for entry in fs::read_dir(&hook_dir)
            .map_err(|error| format!("Failed to read {}: {error}", hook_dir.display()))?
        {
            let entry =
                entry.map_err(|error| format!("Failed to read hook directory entry: {error}"))?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("hook-") && name.ends_with(".py") && name != expected_hook {
                let path = entry.path();
                if path.is_file()
                    && fs::read_to_string(&path)
                        .map(|content| content.starts_with(GENERATED_PYTHON_HEADER))
                        .unwrap_or(false)
                {
                    fs::remove_file(&path).map_err(|error| {
                        format!("Failed to remove stale hook {}: {error}", path.display())
                    })?;
                }
            }
        }
    }
    let init_content = format!(
        "{GENERATED_PYTHON_HEADER}\
from __future__ import annotations\n\
\n\
from pathlib import Path\n\
\n\
__all__ = [\"get_hook_dirs\"]\n\
\n\
\n\
def get_hook_dirs() -> list[str]:\n\
\x20   return [str(Path(__file__).resolve().parent)]\n"
    );
    let hook_content = format!(
        "{GENERATED_PYTHON_HEADER}\
from __future__ import annotations\n\
\n\
from importlib import import_module as _import_module\n\
from typing import Any\n\
\n\
\n\
def _collect() -> tuple[list[str], list[tuple[str, str]]]:\n\
\x20   try:\n\
\x20       hooks: Any = _import_module(\"PyInstaller.utils.hooks\")\n\
\x20   except ModuleNotFoundError as exc:\n\
\x20       if exc.name not in (\"PyInstaller\", \"PyInstaller.utils\", \"PyInstaller.utils.hooks\"):\n\
\x20           raise\n\
\x20       return [], []\n\
\x20   hidden: list[str] = list(\n\
\x20       hooks.collect_submodules(\n\
\x20           \"{import_name}\",\n\
\x20           filter=lambda name: name != \"{import_name}._pyinstaller\"\n\
\x20           and not name.startswith(\"{import_name}._pyinstaller.\"),\n\
\x20       )\n\
\x20   )\n\
\x20   collected_datas: list[tuple[str, str]] = list(\n\
\x20       hooks.copy_metadata(\"{distribution_name}\")\n\
\x20   )\n\
\x20   collected_datas.extend(\n\
\x20       hooks.collect_data_files(\n\
\x20           \"{import_name}\",\n\
\x20           includes=[\"_winappsdk.json\", \"_native_dlls.json\", \"_native/**/*\"],\n\
\x20       )\n\
\x20   )\n\
\x20   return hidden, collected_datas\n\
\n\
\n\
hiddenimports, datas = _collect()\n"
    );
    write_file(&hook_dir.join("__init__.py"), &init_content)?;
    write_file(&hook_dir.join(&expected_hook), &hook_content)?;
    Ok(())
}

fn effective_python_platform_tags(output_dir: &Path) -> Result<Vec<String>, String> {
    let winappsdk_tags = winappsdk_output::python_platform_tags(output_dir)?;
    let native_tags = native_dll_output::python_platform_tags(output_dir)?;
    match (winappsdk_tags.is_empty(), native_tags.is_empty()) {
        (true, true) => Ok(Vec::new()),
        (false, true) => Ok(winappsdk_tags),
        (true, false) => Ok(native_tags),
        (false, false) => {
            let native_set: BTreeSet<&str> = native_tags.iter().map(String::as_str).collect();
            let intersection: Vec<String> = winappsdk_tags
                .into_iter()
                .filter(|tag| native_set.contains(tag.as_str()))
                .collect();
            if intersection.is_empty() {
                return Err(
                    "Windows App SDK Bootstrap DLLs and --native-dll-path DLLs share no common target architecture (x64/arm64). Supply matching architectures for both bundles."
                        .into(),
                );
            }
            Ok(intersection)
        }
    }
}

fn python_distribution_metadata(
    output_dir: &Path,
    final_output_dir: &Path,
) -> Result<package::PythonDistributionMetadata, String> {
    let layout = PythonOutputLayout::new(output_dir, final_output_dir)?;
    let import_name = &layout.import_name;
    let distribution_name = import_name.replace('_', "-");
    let version = env!("CARGO_PKG_VERSION");
    let namespace_packages = if layout.package_root().is_dir() {
        collect_python_namespace_packages(&layout.package_root())?
    } else {
        Vec::new()
    };
    let winappsdk = output_dir.join(winappsdk_output::MANIFEST).is_file();
    let platform_tags = effective_python_platform_tags(output_dir)?;
    Ok(package::PythonDistributionMetadata::new(
        &package::PythonPackageManifestInput {
            distribution_name: &distribution_name,
            import_name,
            package_version: version,
            runtime_version: version,
            namespace_packages: &namespace_packages,
        },
        winappsdk,
        &platform_tags,
    ))
}

fn cleanup_legacy_python_packaging_files(output_dir: &Path) -> Result<(), String> {
    let legacy_paths = ["setup.cfg", "MANIFEST.in", "src/_dynwinrt_build/wheel.py"];
    let mut removed_legacy_wheel_hook = false;
    for rel in legacy_paths {
        let rel_path = Path::new(rel);
        let full = output_dir.join(rel_path);
        let metadata = match fs::symlink_metadata(&full) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("Failed to inspect {}: {error}", full.display())),
        };
        if is_link_or_reparse_point(&metadata) || !metadata.is_file() {
            continue;
        }
        let tracked = python_inventory_contains(output_dir, rel_path)?;
        if !tracked {
            continue;
        }
        let content = fs::read_to_string(&full)
            .map_err(|error| format!("Failed to read {}: {error}", full.display()))?;
        if content.starts_with(GENERATED_PYTHON_HEADER) {
            fs::remove_file(&full).map_err(|error| {
                format!(
                    "Failed to remove legacy generated {}: {error}",
                    full.display()
                )
            })?;
            if rel == "src/_dynwinrt_build/wheel.py" {
                removed_legacy_wheel_hook = true;
            }
        }
    }
    if removed_legacy_wheel_hook {
        let legacy_build_dir = output_dir.join("src").join("_dynwinrt_build");
        if let Ok(meta) = fs::symlink_metadata(&legacy_build_dir)
            && !is_link_or_reparse_point(&meta)
            && meta.is_dir()
        {
            let _ = fs::remove_dir(&legacy_build_dir);
        }
    }
    Ok(())
}

fn write_python_package_manifest(output_dir: &Path, final_output_dir: &Path) -> Result<(), String> {
    let manifest_path = output_dir.join("pyproject.toml");
    let backend_path = output_dir.join("_dynwinrt_build.py");
    for (path, name) in [
        (&manifest_path, "pyproject.toml"),
        (&backend_path, "_dynwinrt_build.py"),
    ] {
        if path.exists() && !python_inventory_contains(output_dir, Path::new(name))? {
            return Err(format!(
                "Refusing to overwrite existing non-generated manifest '{}'",
                final_output_dir.join(name).display()
            ));
        }
    }
    cleanup_legacy_python_packaging_files(output_dir)?;
    let metadata = python_distribution_metadata(output_dir, final_output_dir)?;
    let manifest = metadata.render_pyproject();
    let backend = package::render_python_build_backend();
    write_file(&manifest_path, &manifest)?;
    write_file(&backend_path, &backend)
}

const PYTHON_GENERATED_INVENTORY: &str = ".dynwinrt-generated-files";
const PYTHON_TYPE_INVENTORY: &str = ".dynwinrt-generated-types";
const PYTHON_GENERATOR_METADATA: &str = ".dynwinrt-generator.json";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PythonGeneratorMetadata {
    generator_version: String,
    #[serde(default)]
    layout: Option<PythonPackageLayout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    emitted_wheel: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PythonPackageLayout {
    version: u32,
    import_name: String,
}

struct PythonOutputLayout {
    project_root: PathBuf,
    import_name: String,
}

impl PythonOutputLayout {
    fn new(project_root: &Path, final_output: &Path) -> Result<Self, String> {
        let leaf = final_output
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                format!(
                    "Cannot derive Python package name from '{}'",
                    final_output.display()
                )
            })?;
        let import_name = normalize_python_package_name(leaf);
        if import_name == "_dynwinrt_build" {
            return Err(
                "Python output name `_dynwinrt_build` conflicts with the build-only helper; choose a different --output leaf name"
                    .into(),
            );
        }
        Ok(Self {
            project_root: project_root.into(),
            import_name,
        })
    }

    fn package_prefix(&self) -> PathBuf {
        Path::new("src").join(&self.import_name)
    }

    fn package_root(&self) -> PathBuf {
        self.project_root.join(self.package_prefix())
    }
}

fn python_output_layout(output_dir: &Path) -> Result<PythonOutputLayout, String> {
    let path = output_dir.join(PYTHON_GENERATOR_METADATA);
    match fs::read_to_string(&path) {
        Ok(content) => {
            let metadata: PythonGeneratorMetadata = serde_json::from_str(&content)
                .map_err(|error| format!("Invalid {}: {error}", path.display()))?;
            let layout = metadata.layout.ok_or_else(|| {
                python_regeneration_error(
                    output_dir,
                    "Python output predates the src package layout",
                )
            })?;
            if layout.version != 1
                || layout.import_name.is_empty()
                || normalize_python_package_name(&layout.import_name) != layout.import_name
            {
                return Err(python_regeneration_error(
                    output_dir,
                    "Invalid Python src package layout",
                ));
            }
            Ok(PythonOutputLayout {
                project_root: output_dir.into(),
                import_name: layout.import_name,
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            PythonOutputLayout::new(output_dir, output_dir)
        }
        Err(error) => Err(format!("Failed to read {}: {error}", path.display())),
    }
}

fn prepare_python_output_layout(output_dir: &Path, final_output: &Path) -> Result<(), String> {
    let layout = PythonOutputLayout::new(output_dir, final_output)?;
    if output_dir.join(PYTHON_GENERATOR_METADATA).is_file() {
        let previous = python_output_layout(output_dir)?;
        if previous.import_name != layout.import_name {
            // Validate retained resources before relocating their ownership records.
            winappsdk_output::prepare(output_dir, "py", "dynwinrt", None)?;
            native_dll_output::prepare(output_dir, "py", "dynwinrt", None)?;
            let inventory = output_dir.join(PYTHON_GENERATED_INVENTORY);
            let content = fs::read_to_string(&inventory)
                .map_err(|error| format!("Failed to read {}: {error}", inventory.display()))?;
            let mut relocated = Vec::new();
            let mut moves = Vec::new();
            for line in content.lines() {
                let relative = Path::new(line);
                if !is_safe_relative_path(relative) {
                    return Err(format!("Invalid generated inventory path: {line}"));
                }
                if let Ok(suffix) = relative.strip_prefix(previous.package_prefix()) {
                    let target = layout.package_prefix().join(suffix);
                    if !is_generator_owned_python_source_file(output_dir, relative)?
                        || path_entry_exists(&output_dir.join(&target))
                    {
                        return Err(format!(
                            "Cannot relocate generated Python file `{line}` to '{}': source is not owned or destination already exists",
                            target.display()
                        ));
                    }
                    ensure_safe_generated_destination(output_dir, &output_dir.join(&target))?;
                    moves.push((relative.to_path_buf(), target.clone()));
                    relocated.push(target);
                } else {
                    relocated.push(relative.to_path_buf());
                }
            }
            for (source, target) in &moves {
                fs::rename(output_dir.join(source), output_dir.join(target))
                    .map_err(|error| format!("Failed to relocate {}: {error}", source.display()))?;
            }
            winappsdk_output::relocate_python_package(output_dir, &previous, &layout)?;
            native_dll_output::relocate_python_package(output_dir, &previous, &layout)?;
            write_file(
                &inventory,
                &format!(
                    "{}\n",
                    relocated
                        .iter()
                        .map(|path| path.to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("\n")
                ),
            )?;
            let mut directories = moves
                .iter()
                .filter_map(|(source, _)| source.parent())
                .flat_map(|parent| parent.ancestors())
                .filter(|parent| parent.starts_with(previous.package_prefix()))
                .map(Path::to_path_buf)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            directories.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
            for relative in directories {
                let path = output_dir.join(relative);
                match fs::remove_dir(&path) {
                    Ok(()) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                        ) => {}
                    Err(error) => {
                        return Err(format!(
                            "Failed to remove old package directory {}: {error}",
                            path.display()
                        ));
                    }
                }
            }
        }
    }
    fs::create_dir_all(output_dir)
        .map_err(|error| format!("Failed to create {}: {error}", output_dir.display()))?;
    write_python_layout_metadata(&layout)
}

fn python_regeneration_error(output_dir: &Path, reason: &str) -> String {
    format!(
        "{reason} in '{}'. Manually clean the dedicated codegen output directory \
         and regenerate the entire bindings selection with dynwinrt-codegen {}. \
         Existing output has not been changed.",
        output_dir.display(),
        env!("CARGO_PKG_VERSION"),
    )
}

fn validate_python_generator_version(output_dir: &Path) -> Result<(), String> {
    validate_python_generator_version_against(output_dir, env!("CARGO_PKG_VERSION"))
}

fn validate_python_generator_version_against(
    output_dir: &Path,
    generator_version: &str,
) -> Result<(), String> {
    let metadata = match fs::symlink_metadata(output_dir) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "Failed to inspect {}: {error}",
                output_dir.display()
            ));
        }
    };
    if is_link_or_reparse_point(&metadata) || !metadata.is_dir() {
        return Err(format!(
            "Python generated output '{}' must be a non-linked directory",
            output_dir.display()
        ));
    }
    let path = output_dir.join(PYTHON_GENERATOR_METADATA);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if is_link_or_reparse_point(&metadata) || !metadata.is_file() {
                return Err(python_regeneration_error(
                    output_dir,
                    "Invalid Python generator metadata",
                ));
            }
            let content = fs::read_to_string(&path)
                .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
            let metadata: PythonGeneratorMetadata =
                serde_json::from_str(&content).map_err(|error| {
                    python_regeneration_error(
                        output_dir,
                        &format!("Invalid Python generator metadata: {error}"),
                    )
                })?;
            if metadata.generator_version != generator_version {
                return Err(python_regeneration_error(
                    output_dir,
                    &format!(
                        "Python generator_version {:?} does not match current producer {:?}",
                        metadata.generator_version, generator_version,
                    ),
                ));
            }
            python_output_layout(output_dir)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if path_entry_exists(&output_dir.join(PYTHON_GENERATED_INVENTORY))
                || path_entry_exists(&output_dir.join(PYTHON_TYPE_INVENTORY))
                || !collect_generated_python_files(output_dir, false, false)?.is_empty()
            {
                return Err(python_regeneration_error(
                    output_dir,
                    "Existing generated Python artifacts have no recorded generator_version",
                ));
            }
        }
        Err(error) => {
            return Err(format!("Failed to inspect {}: {error}", path.display()));
        }
    }
    Ok(())
}

fn read_python_emitted_wheel(output_dir: &Path) -> Result<Option<String>, String> {
    let path = output_dir.join(PYTHON_GENERATOR_METADATA);
    match fs::read_to_string(&path) {
        Ok(content) => {
            let metadata: PythonGeneratorMetadata = serde_json::from_str(&content)
                .map_err(|error| format!("Invalid {}: {error}", path.display()))?;
            if let Some(ref name) = metadata.emitted_wheel
                && !python_wheel::is_safe_wheel_filename(name)
            {
                return Err(python_regeneration_error(
                    output_dir,
                    &format!("Invalid recorded emitted_wheel filename {name:?}"),
                ));
            }
            Ok(metadata.emitted_wheel)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Failed to read {}: {error}", path.display())),
    }
}

fn write_python_generator_metadata(
    output_dir: &Path,
    emitted_wheel: Option<String>,
) -> Result<(), String> {
    write_python_layout_metadata_with_wheel(&python_output_layout(output_dir)?, emitted_wheel)
}

fn write_python_layout_metadata(layout: &PythonOutputLayout) -> Result<(), String> {
    let preserved_wheel = read_python_emitted_wheel(&layout.project_root)?;
    write_python_layout_metadata_with_wheel(layout, preserved_wheel)
}

fn write_python_layout_metadata_with_wheel(
    layout: &PythonOutputLayout,
    emitted_wheel: Option<String>,
) -> Result<(), String> {
    let metadata = PythonGeneratorMetadata {
        generator_version: env!("CARGO_PKG_VERSION").into(),
        layout: Some(PythonPackageLayout {
            version: 1,
            import_name: layout.import_name.clone(),
        }),
        emitted_wheel,
    };
    let content = serde_json::to_string_pretty(&metadata)
        .map_err(|error| format!("Failed to serialize Python generator metadata: {error}"))?;
    write_file(
        &layout.project_root.join(PYTHON_GENERATOR_METADATA),
        &format!("{content}\n"),
    )
}

fn python_inventory_contains(output_dir: &Path, relative_path: &Path) -> Result<bool, String> {
    let inventory_path = output_dir.join(PYTHON_GENERATED_INVENTORY);
    if !inventory_path.is_file() {
        return Ok(false);
    }
    Ok(fs::read_to_string(&inventory_path)
        .map_err(|e| format!("Failed to read {}: {}", inventory_path.display(), e))?
        .lines()
        .map(Path::new)
        .any(|path| path == relative_path))
}

fn remove_all_generated_python_stubs(output_dir: &Path) -> Result<(), String> {
    let inventory_path = output_dir.join(PYTHON_GENERATED_INVENTORY);
    if inventory_path.is_file() {
        for relative in fs::read_to_string(&inventory_path)
            .map_err(|e| format!("Failed to read {}: {}", inventory_path.display(), e))?
            .lines()
            .map(PathBuf::from)
        {
            if !is_safe_relative_path(&relative) {
                return Err(format!(
                    "Invalid path `{}` in {}",
                    relative.display(),
                    inventory_path.display()
                ));
            }
            let is_stub = relative
                .extension()
                .is_some_and(|extension| extension == "pyi")
                || relative.file_name().is_some_and(|name| name == "py.typed");
            let path = output_dir.join(&relative);
            if is_stub
                && path.is_file()
                && is_generator_owned_python_source_file(output_dir, &relative)?
            {
                fs::remove_file(&path)
                    .map_err(|e| format!("Failed to remove {}: {}", path.display(), e))?;
            }
        }
        return Ok(());
    }

    fn visit(current: &Path) -> Result<(), String> {
        for entry in fs::read_dir(current)
            .map_err(|e| format!("Failed to inspect {}: {}", current.display(), e))?
        {
            let entry = entry
                .map_err(|e| format!("Failed to inspect entry in {}: {}", current.display(), e))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|e| format!("Failed to inspect {}: {}", path.display(), e))?;
            if file_type.is_dir() {
                if is_generated_python_namespace(&path)? {
                    visit(&path)?;
                }
            } else if file_type.is_file()
                && path.extension().is_some_and(|extension| extension == "pyi")
            {
                let generated = fs::read_to_string(&path)
                    .map_err(|e| format!("Failed to inspect {}: {}", path.display(), e))?
                    .starts_with("# Generated by dynwinrt-codegen");
                if generated {
                    fs::remove_file(&path)
                        .map_err(|e| format!("Failed to remove {}: {}", path.display(), e))?;
                }
            }
        }
        Ok(())
    }
    visit(output_dir)?;
    let package_root = python_output_layout(output_dir)?.package_root();
    if package_root.is_dir() {
        visit(&package_root)?;
    }
    Ok(())
}

fn clean_python_generated_output(output_dir: &Path) -> Result<(), String> {
    let inventory_path = output_dir.join(PYTHON_GENERATED_INVENTORY);
    let files = if inventory_path.is_file() {
        fs::read_to_string(&inventory_path)
            .map_err(|e| format!("Failed to read {}: {}", inventory_path.display(), e))?
            .lines()
            .map(PathBuf::from)
            .collect::<Vec<_>>()
    } else {
        collect_generated_python_files(output_dir, false, false)?
    };

    let files = files
        .into_iter()
        .map(|relative| {
            if !is_safe_relative_path(&relative) {
                return Err(format!(
                    "Invalid path `{}` in {}",
                    relative.display(),
                    inventory_path.display()
                ));
            }
            let owned = is_generator_owned_python_source_file(output_dir, &relative)?;
            Ok((relative, owned))
        })
        .collect::<Result<Vec<_>, String>>()?;

    let mut parent_dirs = HashSet::new();
    for (relative, owned) in files {
        if !owned || relative == Path::new(PYTHON_GENERATOR_METADATA) {
            continue;
        }
        let path = output_dir.join(&relative);
        if path.is_file() {
            fs::remove_file(&path)
                .map_err(|e| format!("Failed to remove stale {}: {}", path.display(), e))?;
        }
        if let Some(parent) = relative.parent() {
            if !parent.as_os_str().is_empty() {
                parent_dirs.insert(parent.to_path_buf());
            }
        }
    }
    if inventory_path.is_file() {
        fs::remove_file(&inventory_path)
            .map_err(|e| format!("Failed to remove {}: {}", inventory_path.display(), e))?;
    }
    let type_inventory = output_dir.join(PYTHON_TYPE_INVENTORY);
    if type_inventory.is_file() {
        fs::remove_file(&type_inventory)
            .map_err(|e| format!("Failed to remove {}: {}", type_inventory.display(), e))?;
    }

    let mut parent_dirs = parent_dirs.into_iter().collect::<Vec<_>>();
    parent_dirs.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for relative in parent_dirs {
        let path = output_dir.join(relative);
        if path.is_dir() {
            match fs::remove_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
                Err(error) => {
                    return Err(format!(
                        "Failed to remove stale package directory {}: {}",
                        path.display(),
                        error
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
fn write_python_generated_inventory(output_dir: &Path, pyi: bool) -> Result<Vec<PathBuf>, String> {
    write_python_generated_inventory_with_freshness(output_dir, pyi, false)
}

fn write_python_generated_inventory_with_freshness(
    output_dir: &Path,
    pyi: bool,
    trust_fresh_utf8: bool,
) -> Result<Vec<PathBuf>, String> {
    let files =
        collect_generated_python_files_with_utf8_trust(output_dir, true, pyi, trust_fresh_utf8)?;
    let content = files
        .iter()
        .map(|path| path.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n");
    write_file(
        &output_dir.join(PYTHON_GENERATED_INVENTORY),
        &format!("{content}\n"),
    )?;
    Ok(files)
}

fn file_starts_with(path: &Path, prefix: &[u8]) -> std::io::Result<bool> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut buf = vec![0u8; prefix.len()];
    let mut read_total = 0;
    while read_total < buf.len() {
        let n = file.read(&mut buf[read_total..])?;
        if n == 0 {
            return Ok(false);
        }
        read_total += n;
    }
    Ok(buf.as_slice() == prefix)
}

fn collect_generated_python_files(
    output_dir: &Path,
    include_root_manifest: bool,
    include_root_marker: bool,
) -> Result<Vec<PathBuf>, String> {
    collect_generated_python_files_with_utf8_trust(
        output_dir,
        include_root_manifest,
        include_root_marker,
        false,
    )
}

fn collect_generated_python_files_with_utf8_trust(
    output_dir: &Path,
    include_root_manifest: bool,
    include_root_marker: bool,
    trust_fresh_utf8: bool,
) -> Result<Vec<PathBuf>, String> {
    fn visit(
        root: &Path,
        current: &Path,
        package_root: &Path,
        include_root_manifest: bool,
        include_root_marker: bool,
        files: &mut Vec<PathBuf>,
        header_candidates: &mut Vec<(PathBuf, PathBuf)>,
    ) -> Result<(), String> {
        for entry in fs::read_dir(current)
            .map_err(|e| format!("Failed to inspect {}: {}", current.display(), e))?
        {
            let entry = entry
                .map_err(|e| format!("Failed to inspect entry in {}: {}", current.display(), e))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|e| format!("Failed to inspect {}: {}", path.display(), e))?;
            if file_type.is_dir() {
                if path == package_root
                    || is_generated_python_namespace(&path)?
                    || (current == root && entry.file_name() == "src")
                {
                    visit(
                        root,
                        &path,
                        package_root,
                        include_root_manifest,
                        include_root_marker,
                        files,
                        header_candidates,
                    )?;
                }
                continue;
            }
            if !file_type.is_file() || entry.file_name() == PYTHON_GENERATED_INVENTORY {
                continue;
            }

            match entry.file_name().to_str() {
                Some("py.typed") => {
                    if include_root_marker && (current == root || current == package_root) {
                        files.push(path.strip_prefix(root).unwrap().to_path_buf());
                    }
                }
                Some("pyproject.toml" | "_dynwinrt_build.py") => {
                    if include_root_manifest && current == root {
                        files.push(path.strip_prefix(root).unwrap().to_path_buf());
                    }
                }
                Some(PYTHON_GENERATOR_METADATA) => {
                    if include_root_manifest && current == root {
                        files.push(path.strip_prefix(root).unwrap().to_path_buf());
                    }
                }
                Some(name) if name.ends_with(".py") || name.ends_with(".pyi") => {
                    let rel = path.strip_prefix(root).unwrap().to_path_buf();
                    header_candidates.push((path, rel));
                }
                _ => {}
            }
        }
        Ok(())
    }

    let mut files = Vec::new();
    let mut header_candidates = Vec::new();
    visit(
        output_dir,
        output_dir,
        &python_output_layout(output_dir)?.package_root(),
        include_root_manifest,
        include_root_marker,
        &mut files,
        &mut header_candidates,
    )?;
    let prefix = "# Generated by dynwinrt-codegen";
    let header_checks = parallel_map_indexed(&header_candidates, |(path, rel)| {
        let matched = if trust_fresh_utf8 {
            file_starts_with(path, prefix.as_bytes())
                .map_err(|e| format!("Failed to inspect {}: {}", path.display(), e))?
        } else {
            fs::read_to_string(path)
                .map_err(|e| format!("Failed to inspect {}: {}", path.display(), e))?
                .starts_with(prefix)
        };
        Ok::<Option<PathBuf>, String>(matched.then(|| rel.clone()))
    });
    for checked in header_checks {
        if let Some(rel) = checked? {
            files.push(rel);
        }
    }
    files.extend(winappsdk_output::owned_files(output_dir)?);
    files.extend(native_dll_output::owned_files(output_dir)?);
    files.sort();
    files.dedup();
    Ok(files)
}

fn is_safe_relative_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
}

fn is_generated_python_namespace(path: &Path) -> Result<bool, String> {
    let init = path.join("__init__.py");
    if !init.is_file() {
        return Ok(false);
    }
    Ok(fs::read_to_string(&init)
        .map_err(|error| format!("Failed to inspect {}: {error}", init.display()))?
        .starts_with(GENERATED_PYTHON_HEADER))
}

fn is_generator_owned_python_source_file(
    output_dir: &Path,
    relative: &Path,
) -> Result<bool, String> {
    if !is_safe_relative_path(relative) {
        return Ok(false);
    }
    let path = output_dir.join(relative);
    if !path.is_file() {
        return Ok(false);
    }
    if winappsdk_output::owns(output_dir, relative)?
        || native_dll_output::owns(output_dir, relative)?
    {
        return Ok(true);
    }
    let package_prefix = python_output_layout(output_dir)?.package_prefix();
    if relative == package_prefix.join("py.typed") {
        return Ok(true);
    }
    let parent = relative
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if parent.is_none()
        && relative.file_name().is_some_and(|name| {
            matches!(
                name.to_str(),
                Some(
                    "pyproject.toml"
                        | "_dynwinrt_build.py"
                        | "py.typed"
                        | PYTHON_GENERATOR_METADATA
                )
            )
        })
    {
        return Ok(true);
    }
    if (parent.is_none()
        && relative
            .file_name()
            .is_some_and(|name| matches!(name.to_str(), Some("setup.cfg" | "MANIFEST.in"))))
        || relative == Path::new("src/_dynwinrt_build/wheel.py")
    {
        return Ok(fs::read_to_string(&path)
            .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))?
            .starts_with(GENERATED_PYTHON_HEADER));
    }
    if !relative
        .extension()
        .is_some_and(|extension| extension == "py" || extension == "pyi")
        || !fs::read_to_string(&path)
            .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))?
            .starts_with(GENERATED_PYTHON_HEADER)
    {
        return Ok(false);
    }
    let Some(parent) = parent else {
        return Ok(true);
    };
    let mut current = output_dir.to_path_buf();
    for component in parent.components() {
        let std::path::Component::Normal(component) = component else {
            return Ok(false);
        };
        current.push(component);
        if current == output_dir.join("src") || current == output_dir.join(&package_prefix) {
            continue;
        }
        if !is_generated_python_namespace(&current)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn collect_python_namespace_packages(output_dir: &Path) -> Result<Vec<String>, String> {
    fn visit(root: &Path, current: &Path, packages: &mut Vec<String>) -> Result<(), String> {
        for entry in fs::read_dir(current)
            .map_err(|e| format!("Failed to inspect {}: {}", current.display(), e))?
        {
            let entry = entry
                .map_err(|e| format!("Failed to inspect entry in {}: {}", current.display(), e))?;
            if !entry
                .file_type()
                .map_err(|e| format!("Failed to inspect {}: {}", entry.path().display(), e))?
                .is_dir()
            {
                continue;
            }
            let path = entry.path();
            if !is_generated_python_namespace(&path)? {
                continue;
            }
            let relative = path.strip_prefix(root).map_err(|e| {
                format!("Failed to normalize package path {}: {}", path.display(), e)
            })?;
            packages.push(
                relative
                    .components()
                    .map(|component| component.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("."),
            );
            visit(root, &path, packages)?;
        }
        Ok(())
    }

    let mut packages = Vec::new();
    visit(output_dir, output_dir, &mut packages)?;
    packages.sort();
    Ok(packages)
}

fn normalize_python_package_name(name: &str) -> String {
    let mut normalized = String::with_capacity(name.len());
    for character in name.chars() {
        if character.is_ascii_alphanumeric() || character == '_' {
            normalized.push(character.to_ascii_lowercase());
        } else {
            normalized.push('_');
        }
    }
    if normalized.is_empty() || normalized.starts_with(|character: char| character.is_ascii_digit())
    {
        normalized.insert(0, '_');
    }
    normalized
}

/// Write content to a file with a descriptive error message on failure.
fn write_file(path: &Path, content: &str) -> Result<(), String> {
    fs::write(path, content).map_err(|e| format!("Failed to write {}: {}", path.display(), e))
}

fn print_capabilities() {
    for capability in [
        "generate",
        "lang.js",
        "lang.py",
        "python.emit-wheel",
        "python.runtime-abi-contract",
        "python.winappsdk-bootstrap-config",
        "python.native-dll-bundle",
        "javascript.winappsdk-bootstrap-config",
        "javascript.native-dll-bundle",
        "input.winmd",
        "input.ref",
        "input.winmd-list",
        "input.ref-list",
        "selector.namespace-class",
    ] {
        println!("{}", capability);
    }
}

/// Read a list file of newline-separated .winmd paths. Trims each line and skips
/// blank lines and '#' comments. Used by --winmd-list and --ref-list to avoid
/// command-line length limits when many winmds are passed.
fn read_path_list_file(path: &str) -> Result<Vec<String>, String> {
    let content = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read list file '{}': {}", path, e))?;
    Ok(content
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect())
}

fn validate_winmd_paths(paths: &[String], label: &str) -> Result<(), String> {
    for path in paths {
        let metadata = fs::metadata(path)
            .map_err(|e| format!("{} path is not accessible: {} ({})", label, path, e))?;
        if !metadata.is_file() {
            return Err(format!("{} path is not a file: {}", label, path));
        }
    }
    Ok(())
}

fn list_namespaces_for_paths(paths: &[String]) -> Vec<String> {
    if paths.is_empty() {
        Vec::new()
    } else {
        meta::list_namespaces(&paths.join(";"))
    }
}

fn has_windows_namespace(namespaces: &[String]) -> bool {
    namespaces
        .iter()
        .any(|ns| ns == "Windows" || ns.starts_with("Windows."))
}

/// Find Windows SDK Windows.winmd by scanning the standard install location.
fn find_windows_sdk_winmd() -> Option<String> {
    let base = Path::new(r"C:\Program Files (x86)\Windows Kits\10\UnionMetadata");
    if !base.exists() {
        return None;
    }
    let mut versions: Vec<_> = fs::read_dir(base)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with("10."))
        .collect();
    versions.sort();
    for version in versions.iter().rev() {
        let winmd_path = base.join(version).join("Windows.winmd");
        if winmd_path.exists() {
            return Some(winmd_path.to_string_lossy().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn test_directory(name: &str) -> PathBuf {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "dynwinrt-codegen-{name}-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn collect_test_file_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
        fn visit(root: &Path, current: &Path, files: &mut BTreeMap<String, Vec<u8>>) {
            for entry in fs::read_dir(current).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(root, &path, files);
                } else {
                    let relative = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    files.insert(relative, fs::read(path).unwrap());
                }
            }
        }

        let mut files = BTreeMap::new();
        visit(root, root, &mut files);
        files
    }

    fn parse_javascript_export_assignments(source: &str) -> BTreeMap<String, String> {
        let mut assignments = BTreeMap::new();
        for line in source.lines().map(str::trim) {
            let Some(export) = line.strip_prefix("exports.") else {
                continue;
            };
            let (name, rhs) = export
                .strip_suffix(';')
                .and_then(|assignment| assignment.split_once(" = "))
                .unwrap_or_else(|| panic!("invalid export assignment: {line}"));
            assert!(
                !name.is_empty() && !rhs.is_empty(),
                "invalid export assignment: {line}"
            );
            assert!(
                assignments
                    .insert(name.to_string(), rhs.to_string())
                    .is_none(),
                "duplicate JavaScript export assignment for `{name}`"
            );
        }
        assignments
    }

    fn resolve_javascript_export(
        assignments: &BTreeMap<String, String>,
        exported_name: &str,
    ) -> String {
        let mut rhs = assignments
            .get(exported_name)
            .unwrap_or_else(|| panic!("missing JavaScript export `{exported_name}`"))
            .as_str();
        let mut visited = BTreeSet::new();
        while let Some(alias) = rhs.strip_prefix("exports.") {
            assert!(
                visited.insert(alias.to_string()),
                "cyclic JavaScript export alias for `{exported_name}`"
            );
            rhs = assignments
                .get(alias)
                .unwrap_or_else(|| panic!("missing JavaScript alias target `{alias}`"));
        }
        rhs.to_string()
    }

    fn parse_dts_export_surface(source: &str) -> BTreeMap<String, String> {
        fn insert_unique(map: &mut BTreeMap<String, String>, name: String, value: String) {
            assert!(
                map.insert(name.clone(), value).is_none(),
                "duplicate declaration or alias for `{name}`"
            );
        }

        let lines = source.lines().collect::<Vec<_>>();
        let mut declarations = BTreeMap::new();
        let mut aliases = BTreeMap::new();
        let mut index = 0;
        while index < lines.len() {
            let line = lines[index].trim();
            if let Some(rest) = line.strip_prefix("export declare class ") {
                let name = rest
                    .strip_suffix(" {")
                    .unwrap_or_else(|| panic!("invalid exported class declaration: {line}"));
                let mut declaration = Vec::new();
                let mut brace_depth = 0isize;
                loop {
                    let declaration_line = lines[index];
                    brace_depth += declaration_line.matches('{').count() as isize;
                    brace_depth -= declaration_line.matches('}').count() as isize;
                    declaration.push(declaration_line);
                    index += 1;
                    if brace_depth == 0 {
                        break;
                    }
                    assert!(index < lines.len(), "unterminated declaration for `{name}`");
                }
                insert_unique(
                    &mut declarations,
                    name.to_string(),
                    format!("class:{}", declaration.join("\n").replace(name, "$TYPE")),
                );
                continue;
            }
            if let Some(rest) = line.strip_prefix("export declare const ") {
                let (name, ty) = rest
                    .strip_suffix(';')
                    .and_then(|declaration| declaration.split_once(": "))
                    .unwrap_or_else(|| panic!("invalid exported const declaration: {line}"));
                insert_unique(&mut declarations, name.to_string(), format!("const:{ty}"));
            } else if let Some(rest) = line
                .strip_prefix("export {")
                .and_then(|rest| rest.strip_suffix("};"))
            {
                for alias in rest.split(',') {
                    let alias = alias.trim();
                    let (source, exported) = alias.split_once(" as ").unwrap_or((alias, alias));
                    assert!(
                        aliases
                            .insert(exported.to_string(), (source.to_string(), false))
                            .is_none(),
                        "duplicate declaration alias for `{exported}`"
                    );
                }
            } else if let Some(rest) = line.strip_prefix("export type ") {
                let (exported, source) = rest
                    .strip_suffix(';')
                    .and_then(|alias| alias.split_once(" = "))
                    .unwrap_or_else(|| panic!("invalid exported type alias: {line}"));
                assert!(
                    aliases
                        .insert(exported.to_string(), (source.to_string(), true))
                        .is_none(),
                    "duplicate type alias for `{exported}`"
                );
            } else {
                assert!(
                    !line.starts_with("export "),
                    "unrecognized exported declaration: {line}"
                );
            }
            index += 1;
        }

        let classify = |declaration: &str, type_only: bool| {
            if type_only {
                format!("type-only:{declaration}")
            } else if declaration.starts_with("class:") {
                format!("type+value:{declaration}")
            } else {
                format!("value:{declaration}")
            }
        };
        let mut surface = declarations
            .iter()
            .map(|(name, declaration)| (name.clone(), classify(declaration, false)))
            .collect::<BTreeMap<_, _>>();
        for exported in aliases.keys() {
            let mut target = exported.as_str();
            let mut type_only = false;
            let mut visited = BTreeSet::new();
            let declaration = loop {
                assert!(
                    visited.insert(target.to_string()),
                    "cyclic declaration alias for `{exported}`"
                );
                if let Some(declaration) = declarations.get(target) {
                    break declaration.clone();
                }
                let (source, alias_is_type_only) = aliases
                    .get(target)
                    .unwrap_or_else(|| panic!("missing declaration alias target `{target}`"));
                type_only |= alias_is_type_only;
                target = source;
            };
            insert_unique(
                &mut surface,
                exported.clone(),
                classify(&declaration, type_only),
            );
        }
        surface
    }

    fn synthetic_javascript_class(namespace: &str, iid: &str) -> meta::ClassMeta {
        meta::ClassMeta {
            name: "Widget".into(),
            namespace: namespace.into(),
            full_name: format!("{namespace}.Widget"),
            default_interface: Some(meta::InterfaceMeta {
                name: "IWidget".into(),
                namespace: namespace.into(),
                iid: iid.into(),
                methods: vec![meta::MethodMeta {
                    name: "GetValue".into(),
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn generate_test_javascript_stage(
        output: &Path,
        native_classes: &[meta::ClassMeta],
    ) -> Result<Vec<javascript::JavaScriptTypeLayoutRecord>, String> {
        generate_test_javascript_stage_with_previous(output, native_classes, None)
    }

    fn generate_test_javascript_stage_with_previous(
        output: &Path,
        native_classes: &[meta::ClassMeta],
        previous_records: Option<&[javascript::JavaScriptTypeLayoutRecord]>,
    ) -> Result<Vec<javascript::JavaScriptTypeLayoutRecord>, String> {
        generate_test_javascript_stage_observed(output, native_classes, previous_records)
            .map(|stage| stage.retained_renames)
    }

    struct TestJavaScriptStage {
        retained_renames: Vec<javascript::JavaScriptTypeLayoutRecord>,
        current_identities: BTreeSet<javascript::JavaScriptTypeIdentity>,
        freshly_generated_modules: BTreeSet<String>,
    }

    fn generate_test_javascript_stage_observed(
        output: &Path,
        native_classes: &[meta::ClassMeta],
        previous_records: Option<&[javascript::JavaScriptTypeLayoutRecord]>,
    ) -> Result<TestJavaScriptStage, String> {
        fs::create_dir_all(output)
            .map_err(|error| format!("Failed to create {}: {error}", output.display()))?;
        let previous_records = previous_records.map_or_else(
            || read_javascript_type_inventory(output).map(|inventory| inventory.records),
            |records| Ok(records.to_vec()),
        )?;
        let current_records = javascript_type_layout_records(native_classes, &[], &[])?;
        validate_javascript_type_layout_records(&previous_records, &current_records)?;
        let context = javascript::create_javascript_projection_context_with_records(
            previous_records
                .iter()
                .chain(&current_records)
                .map(|record| record.identity.clone()),
            previous_records.iter().cloned(),
            "@microsoft/dynwinrt",
        )?;
        let projected_names = context
            .output_targets()
            .map(|target| (target.identity.clone(), target.projected_name.clone()))
            .collect::<HashMap<_, _>>();
        let current_identities = current_records
            .iter()
            .map(|record| record.identity.clone())
            .collect::<BTreeSet<_>>();
        let retained_renames = previous_records
            .iter()
            .filter(|record| {
                projected_names
                    .get(&record.identity)
                    .is_some_and(|projected| projected != &record.projected_name)
                    && !current_identities.contains(&record.identity)
            })
            .cloned()
            .collect::<Vec<_>>();

        let mut classes = native_classes.to_vec();
        javascript::apply_javascript_projected_names(&context, &mut classes, &mut [], &mut []);
        let mut known_types = context
            .output_targets()
            .map(|target| target.projected_name.clone())
            .collect::<HashSet<_>>();
        for class in &classes {
            known_types.insert(class.name.clone());
            known_types.insert(class.full_name.clone());
        }
        let mut plan = generate_js_files(
            &context,
            output,
            &classes,
            &[],
            &[],
            &[],
            &known_types,
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
        )?;
        let freshly_generated_modules = plan.modules.keys().cloned().collect();
        write_retained_javascript_projected_aliases(&context, output, &retained_renames)?;
        validate_generated_struct_helper_identities(&context, output)?;
        let emitted =
            emitted_javascript_type_records(&context, output, &previous_records, &current_records)?;
        write_javascript_type_inventory(output, &emitted)?;
        write_js_barrel_and_manifest(output, &mut plan)?;
        Ok(TestJavaScriptStage {
            retained_renames,
            current_identities,
            freshly_generated_modules,
        })
    }

    #[test]
    fn com_barrel_deduplicates_only_identical_pod_factories() {
        let descriptor =
            "const _nativeLayout_RECT = '{\"name\":\"Windows.Win32.Foundation.RECT\"}';";
        let mut modules = BTreeMap::from([
            (
                "IFirst".into(),
                BTreeSet::from(["IFirst".into(), "createRECT".into()]),
            ),
            (
                "ISecond".into(),
                BTreeSet::from(["ISecond".into(), "createRECT".into()]),
            ),
        ]);
        let contents = BTreeMap::from([
            (
                "IFirst".into(),
                format!(
                    "{descriptor}\nexports.IFirst = IFirst;\nexports.createRECT = createRECT;\n"
                ),
            ),
            (
                "ISecond".into(),
                format!(
                    "{descriptor}\nexports.ISecond = ISecond;\nexports.createRECT = createRECT;\n"
                ),
            ),
        ]);

        deduplicate_com_barrel_exports(&mut modules, &contents).unwrap();
        assert!(modules["IFirst"].contains("createRECT"));
        assert!(!modules["ISecond"].contains("createRECT"));

        let mut conflicting_modules = modules.clone();
        conflicting_modules
            .get_mut("ISecond")
            .unwrap()
            .insert("createRECT".into());
        let mut conflicting_contents = contents;
        conflicting_contents.insert(
            "ISecond".into(),
            "const _nativeLayout_RECT = 'different';\nexports.createRECT = createRECT;\n".into(),
        );
        deduplicate_com_barrel_exports(&mut conflicting_modules, &conflicting_contents).unwrap();
        assert!(!conflicting_modules["IFirst"].contains("createRECT"));
        assert!(!conflicting_modules["ISecond"].contains("createRECT"));

        let union_descriptor = "const _nativeUnionLayout_VALUE = '{\"name\":\"Contoso.VALUE\"}';";
        let mut union_modules = BTreeMap::from([
            ("IFirst".into(), BTreeSet::from(["createVALUE".into()])),
            ("ISecond".into(), BTreeSet::from(["createVALUE".into()])),
        ]);
        let union_contents = BTreeMap::from([
            (
                "IFirst".into(),
                format!("{union_descriptor}\nexports.createVALUE = createVALUE;\n"),
            ),
            (
                "ISecond".into(),
                format!("{union_descriptor}\nexports.createVALUE = createVALUE;\n"),
            ),
        ]);
        deduplicate_com_barrel_exports(&mut union_modules, &union_contents).unwrap();
        assert!(union_modules["IFirst"].contains("createVALUE"));
        assert!(!union_modules["ISecond"].contains("createVALUE"));
    }

    #[test]
    fn distinct_classes_with_the_same_short_name_are_rejected() {
        let classes = vec![
            meta::ClassMeta {
                name: "ResourceManager".into(),
                namespace: "Contoso".into(),
                full_name: "Contoso.ResourceManager".into(),
                ..Default::default()
            },
            meta::ClassMeta {
                name: "ResourceManager".into(),
                namespace: "Microsoft.Windows.ApplicationModel.Resources".into(),
                full_name: "Microsoft.Windows.ApplicationModel.Resources.ResourceManager".into(),
                ..Default::default()
            },
        ];

        let error = validate_unique_class_output_names(&classes)
            .expect_err("same-name classes must not overwrite each other");
        assert!(error.contains("Contoso.ResourceManager"));
        assert!(error.contains("Microsoft.Windows.ApplicationModel.Resources.ResourceManager"));
        assert!(error.contains("short class name `ResourceManager`"));
    }

    #[test]
    fn duplicate_metadata_for_the_same_class_is_allowed() {
        let class = meta::ClassMeta {
            name: "Application".into(),
            namespace: "Microsoft.UI.Xaml".into(),
            full_name: "Microsoft.UI.Xaml.Application".into(),
            ..Default::default()
        };

        validate_unique_class_output_names(&[class.clone(), class])
            .expect("identical metadata does not create an ambiguous output");
    }

    #[cfg(windows)]
    #[test]
    fn generated_javascript_rejects_linked_namespace_directories() {
        use std::os::windows::fs::{symlink_dir, symlink_file};

        let output = test_directory("javascript-linked-namespace");
        let outside = test_directory("javascript-linked-namespace-outside");
        fs::create_dir_all(&output).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let link = output.join("contoso");
        if let Err(error) = symlink_dir(&outside, &link) {
            eprintln!("Skipping linked-directory test: {error}");
            fs::remove_dir_all(output).unwrap();
            fs::remove_dir_all(outside).unwrap();
            return;
        }

        let error = ensure_safe_generated_parent(&output, &link.join("Widget.js"))
            .expect_err("linked namespace components must be rejected");

        assert!(error.contains("linked directory"), "{error}");
        assert!(!outside.join("Widget.js").exists());
        fs::remove_dir(link).unwrap();

        let external_file = outside.join("Widget.js");
        fs::write(
            &external_file,
            "// Generated by dynwinrt-codegen — do not edit\n",
        )
        .unwrap();
        let linked_file = output.join("Widget.js");
        if symlink_file(&external_file, &linked_file).is_ok() {
            let error = write_generated_javascript_file(
                &output,
                &linked_file,
                "// Generated by dynwinrt-codegen — do not edit\nexports.Widget = Widget;\n",
            )
            .expect_err("linked destination files must be rejected");
            assert!(error.contains("linked file"), "{error}");
            assert_eq!(
                fs::read_to_string(&external_file).unwrap(),
                "// Generated by dynwinrt-codegen — do not edit\n"
            );
            fs::remove_file(linked_file).unwrap();
        }
        let external_lifetime = outside.join("lifetime.js");
        fs::write(&external_lifetime, "outside lifetime").unwrap();
        let linked_lifetime = output.join("lifetime.js");
        if symlink_file(&external_lifetime, &linked_lifetime).is_ok() {
            let error =
                write_lifetime_module(&output).expect_err("linked root artifacts must be rejected");
            assert!(error.contains("linked file"), "{error}");
            assert_eq!(
                fs::read_to_string(&external_lifetime).unwrap(),
                "outside lifetime"
            );
            fs::remove_file(linked_lifetime).unwrap();
        }
        fs::remove_dir_all(output).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn javascript_namespace_layout_emits_canonical_modules_and_qualified_root_exports() {
        let class = |namespace: &str, iid: &str| meta::ClassMeta {
            name: "Widget".into(),
            namespace: namespace.into(),
            full_name: format!("{namespace}.Widget"),
            default_interface: Some(meta::InterfaceMeta {
                name: "IWidget".into(),
                namespace: namespace.into(),
                iid: iid.into(),
                methods: vec![meta::MethodMeta {
                    name: "GetPoint".into(),
                    return_type: Some(TypeMeta::Struct {
                        namespace: "Windows.Foundation".into(),
                        name: "Point".into(),
                        fields: vec![
                            dynwinrt_codegen::types::FieldMeta {
                                name: "X".into(),
                                typ: TypeMeta::F32,
                            },
                            dynwinrt_codegen::types::FieldMeta {
                                name: "Y".into(),
                                typ: TypeMeta::F32,
                            },
                        ],
                    }),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut classes = vec![
            class("Contoso.Alpha", "11111111-1111-1111-1111-111111111111"),
            class("Fabrikam.Beta", "22222222-2222-2222-2222-222222222222"),
        ];
        let records = javascript_type_layout_records(&classes, &[], &[]).unwrap();
        let identities = records.iter().map(|record| record.identity.clone());
        let context = javascript::create_javascript_projection_context(identities).unwrap();
        javascript::apply_javascript_projected_names(&context, &mut classes, &mut [], &mut []);
        let known_types = classes
            .iter()
            .map(|class| class.name.clone())
            .collect::<HashSet<_>>();
        let output = test_directory("javascript-namespace-layout");
        fs::create_dir_all(&output).unwrap();

        let mut plan = generate_js_files(
            &context,
            &output,
            &classes,
            &[],
            &[],
            &[],
            &known_types,
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
        )
        .unwrap();
        write_javascript_type_inventory(
            &output,
            &emitted_javascript_type_records(&context, &output, &[], &records).unwrap(),
        )
        .unwrap();
        write_js_barrel_and_manifest(&output, &mut plan).unwrap();

        assert!(output.join("contoso/alpha/Widget.js").is_file());
        assert!(output.join("fabrikam/beta/Widget.js").is_file());
        assert!(!output.join("ContosoAlphaWidget.js").exists());
        assert!(!output.join("FabrikamBetaWidget.js").exists());
        assert!(!output.join("Widget.js").exists());
        let index = fs::read_to_string(output.join("index.d.ts")).unwrap();
        assert!(index.contains("ContosoAlphaWidget"));
        assert!(index.contains("FabrikamBetaWidget"));
        assert!(index.contains("packPoint"));
        let package = fs::read_to_string(output.join("package.json")).unwrap();
        assert!(!package.contains("\"./ContosoAlphaWidget\""));
        assert!(package.contains("\"./contoso/alpha/Widget\""));

        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn all_interface_projection_supersedes_shared_interface_duplicate() {
        let interface = |method_name: &str| meta::InterfaceMeta {
            name: "IWidget".into(),
            namespace: "Contoso".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
            methods: vec![meta::MethodMeta {
                name: method_name.into(),
                return_type: Some(TypeMeta::I32),
                ..Default::default()
            }],
            ..Default::default()
        };
        let all_interface = interface("NewValue");
        let shared_interface = interface("OldValue");
        let records =
            javascript_type_layout_records(&[], std::slice::from_ref(&all_interface), &[]).unwrap();
        let context = javascript::create_javascript_projection_context(
            records.iter().map(|record| record.identity.clone()),
        )
        .unwrap();
        let output = test_directory("javascript-shared-interface-dedup");
        fs::create_dir_all(&output).unwrap();

        let plan = generate_js_files(
            &context,
            &output,
            &[],
            std::slice::from_ref(&all_interface),
            &[],
            std::slice::from_ref(&shared_interface),
            &HashSet::from(["IWidget".into()]),
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
        )
        .unwrap();
        let generated = plan.modules["contoso/IWidget"]
            .javascript
            .as_deref()
            .unwrap();
        assert!(generated.contains("newValue()"), "{generated}");
        assert!(!generated.contains("oldValue()"), "{generated}");

        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn legacy_javascript_output_requires_one_time_clean_regeneration() {
        let output = test_directory("javascript-legacy-layout");
        fs::create_dir_all(&output).unwrap();
        fs::write(
            output.join("Widget.js"),
            "// Generated by dynwinrt-codegen — do not edit\nexports.Widget = Widget;\n",
        )
        .unwrap();

        let error = ensure_javascript_layout_inventory(&output)
            .expect_err("legacy generated files without identities must fail closed");

        assert!(error.contains("legacy flat layout"), "{error}");
        assert!(error.contains("regenerate it once"), "{error}");
        assert!(output.join("Widget.js").is_file());
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn retained_javascript_modules_require_complete_root_export_metadata() {
        let identity = javascript::JavaScriptTypeIdentity::new(
            "Com.Example",
            "Widget",
            javascript::JavaScriptTypeKind::Class,
        );
        let context = javascript::create_javascript_projection_context([identity.clone()]).unwrap();
        let output = test_directory("javascript-retained-root-metadata");
        let js = output.join("com/example/Widget.js");
        let dts = output.join("com/example/Widget.d.ts");
        fs::create_dir_all(js.parent().unwrap()).unwrap();
        fs::write(
            &js,
            "// Generated by dynwinrt-codegen — do not edit\nexports.Widget = Widget;\n",
        )
        .unwrap();
        fs::write(
            &dts,
            "// Generated by dynwinrt-codegen — do not edit\nexport declare class Widget {}\n",
        )
        .unwrap();
        let com_dir = output.join("com");
        fs::create_dir_all(&com_dir).unwrap();
        fs::write(
            com_dir.join("index.d.ts"),
            "// Generated by dynwinrt-codegen — do not edit\n\
             export { ITaskbarList3 } from './ITaskbarList3.js';\n",
        )
        .unwrap();
        fs::write(
            com_dir.join("ITaskbarList3.js"),
            "// Generated by dynwinrt-codegen — do not edit\nexports.ITaskbarList3 = ITaskbarList3;\n",
        )
        .unwrap();
        fs::write(
            com_dir.join("ITaskbarList3.d.ts"),
            "// Generated by dynwinrt-codegen — do not edit\nexport declare class ITaskbarList3 {}\n",
        )
        .unwrap();

        let error = match load_effective_generation_plan(&context, &output, &HashSet::new()) {
            Ok(_) => panic!("retained public modules without root metadata must fail closed"),
            Err(error) => error,
        };
        assert!(error.contains("require root export metadata"), "{error}");

        fs::write(
            output.join("index.d.ts"),
            "// Generated by dynwinrt-codegen — do not edit\n\
             export { Widget, packPoint, unpackPoint } from './com/example/Widget.js';\n\
             export { ITaskbarList3 } from './com/ITaskbarList3.js';\n",
        )
        .unwrap();
        let plan = load_effective_generation_plan(&context, &output, &HashSet::new()).unwrap();
        let retained = &plan.modules["com/example/Widget"];
        assert_eq!(
            retained.public_exports,
            ["Widget", "packPoint", "unpackPoint"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );
        assert!(!plan.modules.contains_key("com/ITaskbarList3"));
        write_javascript_type_inventory(
            &output,
            &[javascript::JavaScriptTypeLayoutRecord::new(
                identity, "Widget", "type",
            )],
        )
        .unwrap();
        let inventory = read_javascript_type_inventory(&output).unwrap();
        assert_eq!(inventory.records.len(), 1);

        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn generated_struct_helper_scan_rejects_cross_module_identity_collisions() {
        let identities = [
            javascript::JavaScriptTypeIdentity::new(
                "Contoso.Alpha",
                "First",
                javascript::JavaScriptTypeKind::Class,
            ),
            javascript::JavaScriptTypeIdentity::new(
                "Contoso.Beta",
                "Second",
                javascript::JavaScriptTypeKind::Class,
            ),
        ];
        let context = javascript::create_javascript_projection_context(identities).unwrap();
        let output = test_directory("javascript-cross-module-struct-helper");
        for (module, struct_identity) in [
            ("contoso/alpha/First", "Alpha.Payload"),
            ("contoso/beta/Second", "Beta.Payload"),
        ] {
            let path = output.join(format!("{module}.js"));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(
                path,
                format!(
                    "// Generated by dynwinrt-codegen — do not edit\n\
                     const Payload_Type = DynWinRtType.structType('{struct_identity}', []);\n"
                ),
            )
            .unwrap();
        }

        let error = validate_generated_struct_helper_identities(&context, &output)
            .expect_err("cross-module helper identity collision must fail closed");

        assert!(error.contains("Alpha.Payload"), "{error}");
        assert!(error.contains("Beta.Payload"), "{error}");
        assert!(error.contains("packPayload"), "{error}");
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn retained_projected_type_adds_new_module_alias_without_regeneration() {
        let windows = javascript::JavaScriptTypeIdentity::new(
            "Windows.Foundation",
            "Widget",
            javascript::JavaScriptTypeKind::Class,
        );
        let contoso = javascript::JavaScriptTypeIdentity::new(
            "Contoso",
            "Widget",
            javascript::JavaScriptTypeKind::Class,
        );
        let old_context =
            javascript::create_javascript_projection_context([windows.clone(), contoso.clone()])
                .unwrap();
        let previous = old_context
            .output_targets()
            .into_iter()
            .find(|target| target.identity == windows)
            .map(|target| {
                javascript::JavaScriptTypeLayoutRecord::new(
                    target.identity.clone(),
                    target.projected_name.clone(),
                    "type",
                )
            })
            .unwrap();
        let context = javascript::create_javascript_projection_context_with_records(
            [
                windows.clone(),
                contoso,
                javascript::JavaScriptTypeIdentity::new(
                    "Microsoft.UI.Foundation",
                    "Widget",
                    javascript::JavaScriptTypeKind::Class,
                ),
            ],
            [previous.clone()],
            "@microsoft/dynwinrt",
        )
        .unwrap();
        let output = test_directory("javascript-retained-projected-alias");
        let js = output.join("windows/foundation/Widget.js");
        let dts = output.join("windows/foundation/Widget.d.ts");
        fs::create_dir_all(js.parent().unwrap()).unwrap();
        fs::write(
            &js,
            "// Generated by dynwinrt-codegen — do not edit\nexports.FoundationWidget = FoundationWidget;\n",
        )
        .unwrap();
        fs::write(
            &dts,
            "// Generated by dynwinrt-codegen — do not edit\nexport class FoundationWidget {}\n",
        )
        .unwrap();
        fs::write(
            output.join("index.d.ts"),
            "// Generated by dynwinrt-codegen — do not edit\n\
             export { FoundationWidget } from './windows/foundation/Widget.js';\n",
        )
        .unwrap();

        let plan = load_effective_generation_plan(&context, &output, &HashSet::new()).unwrap();
        write_retained_javascript_projected_aliases(&context, &output, &[previous]).unwrap();

        assert!(
            fs::read_to_string(&js)
                .unwrap()
                .contains("exports.WindowsFoundationWidgetClass = exports.FoundationWidget;")
        );
        assert!(
            fs::read_to_string(&dts)
                .unwrap()
                .contains("export { FoundationWidget as WindowsFoundationWidgetClass };")
        );
        assert_eq!(
            plan.modules["windows/foundation/Widget"].public_exports,
            ["WindowsFoundationWidgetClass"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn incremental_javascript_collision_preserves_semantic_history_equivalence() {
        let windows = synthetic_javascript_class(
            "Windows.Foundation",
            "11111111-1111-1111-1111-111111111111",
        );
        let contoso = synthetic_javascript_class("Contoso", "22222222-2222-2222-2222-222222222222");
        let microsoft = synthetic_javascript_class(
            "Microsoft.UI.Foundation",
            "33333333-3333-3333-3333-333333333333",
        );
        let phased = test_directory("javascript-phased-collision");
        let clean = test_directory("javascript-clean-collision");

        assert!(
            generate_test_javascript_stage(&phased, &[windows.clone(), contoso.clone()])
                .unwrap()
                .is_empty()
        );
        let phase_one_inventory = read_javascript_type_inventory(&phased).unwrap();
        assert_eq!(phase_one_inventory.records.len(), 2);
        let phase_one_windows = phase_one_inventory
            .records
            .iter()
            .find(|record| record.identity.namespace == "Windows.Foundation")
            .unwrap();
        assert_eq!(phase_one_windows.projected_name, "FoundationWidget");
        assert!(phase_one_windows.compatibility_aliases.is_empty());
        let phase_one_projected_name = phase_one_windows.projected_name.clone();
        let phase_one_root = fs::read_to_string(phased.join("index.d.ts")).unwrap();
        assert_eq!(
            phase_one_root.matches(&phase_one_projected_name).count(),
            1,
            "{phase_one_root}"
        );
        let phase_one_package = fs::read_to_string(phased.join("package.json")).unwrap();
        assert!(phase_one_package.contains("\"./windows/foundation/Widget\""));
        assert!(phase_one_package.contains("\"./contoso/Widget\""));
        assert!(!phase_one_package.contains("\"./microsoft/ui/foundation/Widget\""));

        let phase_one_files = collect_test_file_tree(&phased);
        let phase_one_windows_js =
            fs::read_to_string(phased.join("windows/foundation/Widget.js")).unwrap();
        let phase_one_windows_dts =
            fs::read_to_string(phased.join("windows/foundation/Widget.d.ts")).unwrap();
        let phase_one_index = fs::read(phased.join("index.d.ts")).unwrap();
        fs::remove_file(phased.join("index.d.ts")).unwrap();
        let files_without_root = collect_test_file_tree(&phased);
        let error = match generate_test_javascript_stage(&phased, std::slice::from_ref(&microsoft))
        {
            Ok(_) => panic!("retained modules without root metadata must fail closed"),
            Err(error) => error,
        };
        assert!(error.contains("require root export metadata"), "{error}");
        assert_eq!(
            collect_test_file_tree(&phased),
            files_without_root,
            "failed generation must not partially write output"
        );
        fs::write(phased.join("index.d.ts"), phase_one_index).unwrap();
        assert_eq!(collect_test_file_tree(&phased), phase_one_files);

        let retained_renames =
            generate_test_javascript_stage(&phased, std::slice::from_ref(&microsoft)).unwrap();
        assert_eq!(retained_renames.len(), 1);
        assert_eq!(retained_renames[0].identity.namespace, "Windows.Foundation");
        assert_eq!(retained_renames[0].projected_name, phase_one_projected_name);

        let phase_two_windows_js =
            fs::read_to_string(phased.join("windows/foundation/Widget.js")).unwrap();
        let phase_two_windows_dts =
            fs::read_to_string(phased.join("windows/foundation/Widget.d.ts")).unwrap();
        let mut expected_windows_js = phase_one_windows_js.clone();
        expected_windows_js
            .push_str("exports.WindowsFoundationWidgetClass = exports.FoundationWidget;\n");
        let mut expected_windows_dts = phase_one_windows_dts.clone();
        expected_windows_dts
            .push_str("export { FoundationWidget as WindowsFoundationWidgetClass };\n");
        if phase_one_windows_js.contains("exports.IID_FoundationWidget =") {
            expected_windows_js.push_str(
                "exports.IID_WindowsFoundationWidgetClass = \
                 exports.IID_FoundationWidget;\n",
            );
            expected_windows_dts
                .push_str("export { IID_FoundationWidget as IID_WindowsFoundationWidgetClass };\n");
        }
        assert_eq!(phase_two_windows_js, expected_windows_js);
        assert_eq!(phase_two_windows_dts, expected_windows_dts);

        assert!(!clean.exists());
        let full_current_records = javascript_type_layout_records(
            &[windows.clone(), contoso.clone(), microsoft.clone()],
            &[],
            &[],
        )
        .unwrap();
        let clean_stage = generate_test_javascript_stage_observed(
            &clean,
            &[windows, contoso, microsoft.clone()],
            Some(&phase_one_inventory.records),
        )
        .unwrap();
        assert!(clean_stage.retained_renames.is_empty());
        assert_eq!(
            clean_stage.current_identities,
            full_current_records
                .iter()
                .map(|record| record.identity.clone())
                .collect()
        );
        assert_eq!(
            clean_stage.freshly_generated_modules,
            BTreeSet::from([
                "contoso/Widget".into(),
                "microsoft/ui/foundation/Widget".into(),
                "windows/foundation/Widget".into(),
            ])
        );

        let phased_inventory = read_javascript_type_inventory(&phased).unwrap();
        let clean_inventory = read_javascript_type_inventory(&clean).unwrap();
        assert_eq!(phased_inventory.version, JAVASCRIPT_TYPE_INVENTORY_VERSION);
        assert_eq!(clean_inventory.version, JAVASCRIPT_TYPE_INVENTORY_VERSION);
        assert_eq!(JAVASCRIPT_TYPE_INVENTORY_VERSION, 1);
        let windows_record = phased_inventory
            .records
            .iter()
            .find(|record| record.identity.namespace == "Windows.Foundation")
            .unwrap();
        let contoso_record = phased_inventory
            .records
            .iter()
            .find(|record| record.identity.namespace == "Contoso")
            .unwrap();
        let microsoft_record = phased_inventory
            .records
            .iter()
            .find(|record| record.identity.namespace == "Microsoft.UI.Foundation")
            .unwrap();
        assert_eq!(
            (
                windows_record.projected_name.as_str(),
                contoso_record.projected_name.as_str(),
                microsoft_record.projected_name.as_str(),
            ),
            (
                "WindowsFoundationWidgetClass",
                "ContosoWidget",
                "FoundationWidget",
            )
        );
        assert_eq!(
            windows_record.compatibility_aliases,
            BTreeSet::from([phase_one_projected_name.clone()]),
            "{windows_record:?}"
        );
        assert!(contoso_record.compatibility_aliases.is_empty());
        assert!(microsoft_record.compatibility_aliases.is_empty());

        let phased_records = phased_inventory
            .records
            .iter()
            .map(|record| (record.identity.clone(), record))
            .collect::<BTreeMap<_, _>>();
        let clean_records = clean_inventory
            .records
            .iter()
            .map(|record| (record.identity.clone(), record))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            phased_records.keys().collect::<Vec<_>>(),
            clean_records.keys().collect::<Vec<_>>()
        );
        for (identity, phased_record) in &phased_records {
            let clean_record = clean_records[identity];
            assert_eq!(phased_record.identity, clean_record.identity);
            assert_eq!(phased_record.projected_name, clean_record.projected_name);
            assert_eq!(phased_record.abi_identity, clean_record.abi_identity);
            assert_eq!(
                phased_record.compatibility_aliases,
                clean_record.compatibility_aliases
            );
            if identity.namespace == "Windows.Foundation" {
                assert_eq!(phased_record.implementation_name, "FoundationWidget");
                assert_eq!(
                    clean_record.implementation_name,
                    "WindowsFoundationWidgetClass"
                );
            } else {
                assert_eq!(
                    phased_record.implementation_name,
                    clean_record.implementation_name
                );
            }
        }

        let clean_windows_js =
            fs::read_to_string(clean.join("windows/foundation/Widget.js")).unwrap();
        let phased_assignments = parse_javascript_export_assignments(&phase_two_windows_js);
        let clean_assignments = parse_javascript_export_assignments(&clean_windows_js);
        assert_eq!(
            phased_assignments.keys().collect::<BTreeSet<_>>(),
            clean_assignments.keys().collect::<BTreeSet<_>>()
        );
        let required_windows_exports = [
            "Widget",
            windows_record.projected_name.as_str(),
            phase_one_projected_name.as_str(),
        ];
        let phased_implementation =
            resolve_javascript_export(&phased_assignments, required_windows_exports[0]);
        let clean_implementation =
            resolve_javascript_export(&clean_assignments, required_windows_exports[0]);
        let phased_iid = resolve_javascript_export(&phased_assignments, "IID_Widget");
        let clean_iid = resolve_javascript_export(&clean_assignments, "IID_Widget");
        for exported_name in required_windows_exports {
            assert_eq!(
                resolve_javascript_export(&phased_assignments, exported_name),
                phased_implementation
            );
            assert_eq!(
                resolve_javascript_export(&clean_assignments, exported_name),
                clean_implementation
            );
        }
        for exported_name in [
            "IID_Widget",
            "IID_FoundationWidget",
            "IID_WindowsFoundationWidgetClass",
        ] {
            assert_eq!(
                resolve_javascript_export(&phased_assignments, exported_name),
                phased_iid
            );
            assert_eq!(
                resolve_javascript_export(&clean_assignments, exported_name),
                clean_iid
            );
        }
        for exported_name in phased_assignments.keys() {
            let phased_target = resolve_javascript_export(&phased_assignments, exported_name);
            let clean_target = resolve_javascript_export(&clean_assignments, exported_name);
            if phased_target == phased_implementation && clean_target == clean_implementation {
                continue;
            }
            if phased_target == phased_iid && clean_target == clean_iid {
                continue;
            }
            assert_eq!(
                phased_target, clean_target,
                "JavaScript export `{exported_name}` resolves differently"
            );
        }

        let clean_windows_dts =
            fs::read_to_string(clean.join("windows/foundation/Widget.d.ts")).unwrap();
        let phased_dts_surface = parse_dts_export_surface(&phase_two_windows_dts);
        let clean_dts_surface = parse_dts_export_surface(&clean_windows_dts);
        assert_eq!(phased_dts_surface, clean_dts_surface);
        for exported_name in required_windows_exports {
            assert!(
                phased_dts_surface.contains_key(exported_name),
                "missing consumer-visible declaration `{exported_name}`"
            );
        }

        let root = fs::read_to_string(phased.join("index.d.ts")).unwrap();
        let root_exports = root
            .lines()
            .filter_map(parse_root_export_metadata)
            .map(|(names, module)| (module, names.into_iter().collect::<BTreeSet<_>>()))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            root_exports,
            BTreeMap::from([
                (
                    "contoso/Widget".into(),
                    BTreeSet::from(["ContosoWidget".into()])
                ),
                (
                    "lifetime".into(),
                    BTreeSet::from([
                        "createProjectedLifetimeScope".into(),
                        "projectAs".into(),
                        "releaseProjected".into(),
                        "withProjectedLifetimeScope".into(),
                    ])
                ),
                (
                    "microsoft/ui/foundation/Widget".into(),
                    BTreeSet::from(["FoundationWidget".into()])
                ),
                (
                    "windows/foundation/Widget".into(),
                    BTreeSet::from(["WindowsFoundationWidgetClass".into()])
                ),
            ]),
            "{root}"
        );

        let package = fs::read_to_string(phased.join("package.json")).unwrap();
        let package: serde_json::Value = serde_json::from_str(&package).unwrap();
        assert_eq!(
            package["exports"],
            serde_json::json!({
                ".": {
                    "types": "./index.d.ts",
                    "import": "./index.mjs",
                    "require": "./index.js"
                },
                "./proxy": {
                    "types": "./index.d.ts",
                    "require": "./index.proxy.js"
                },
                "./contoso/Widget": {
                    "types": "./contoso/Widget.d.ts",
                    "default": "./contoso/Widget.js"
                },
                "./lifetime": {
                    "types": "./lifetime.d.ts",
                    "default": "./lifetime.js"
                },
                "./microsoft/ui/foundation/Widget": {
                    "types": "./microsoft/ui/foundation/Widget.d.ts",
                    "default": "./microsoft/ui/foundation/Widget.js"
                },
                "./windows/foundation/Widget": {
                    "types": "./windows/foundation/Widget.d.ts",
                    "default": "./windows/foundation/Widget.js"
                }
            })
        );

        let phased_files = collect_test_file_tree(&phased);
        let clean_files = collect_test_file_tree(&clean);
        let all_paths = phased_files
            .keys()
            .chain(clean_files.keys())
            .cloned()
            .collect::<BTreeSet<_>>();
        let differing_paths = all_paths
            .iter()
            .filter(|path| phased_files.get(*path) != clean_files.get(*path))
            .cloned()
            .collect::<BTreeSet<_>>();
        assert_eq!(
            differing_paths,
            BTreeSet::from([
                JAVASCRIPT_TYPE_INVENTORY.into(),
                "windows/foundation/Widget.d.ts".into(),
                "windows/foundation/Widget.js".into(),
            ])
        );
        for path in all_paths.difference(&differing_paths) {
            assert_eq!(
                phased_files.get(path),
                clean_files.get(path),
                "phased and clean output differ at {path}"
            );
        }
        for path in [
            "index.js",
            "index.mjs",
            "index.proxy.js",
            "index.d.ts",
            "package.json",
        ] {
            assert_eq!(
                phased_files.get(path),
                clean_files.get(path),
                "root output differs at {path}"
            );
        }

        assert!(
            generate_test_javascript_stage(&phased, std::slice::from_ref(&microsoft))
                .unwrap()
                .is_empty()
        );
        assert_eq!(collect_test_file_tree(&phased), phased_files);

        fs::remove_dir_all(phased).unwrap();
        fs::remove_dir_all(clean).unwrap();
    }

    #[test]
    fn repeated_retained_renames_alias_the_original_implementation() {
        let contoso = javascript::JavaScriptTypeIdentity::new(
            "Contoso",
            "Widget",
            javascript::JavaScriptTypeKind::Class,
        );
        let previous =
            javascript::JavaScriptTypeLayoutRecord::new(contoso.clone(), "ContosoWidget", "type")
                .with_implementation_name("Widget");
        let context = javascript::create_javascript_projection_context_with_records(
            [
                contoso,
                javascript::JavaScriptTypeIdentity::new(
                    "Aardvark",
                    "Widget",
                    javascript::JavaScriptTypeKind::Class,
                ),
                javascript::JavaScriptTypeIdentity::new(
                    "Con.Toso",
                    "Widget",
                    javascript::JavaScriptTypeKind::Class,
                ),
            ],
            [previous.clone()],
            "@microsoft/dynwinrt",
        )
        .unwrap();
        let output = test_directory("javascript-repeated-retained-alias");
        let js = output.join("contoso/Widget.js");
        let dts = output.join("contoso/Widget.d.ts");
        fs::create_dir_all(js.parent().unwrap()).unwrap();
        fs::write(
            &js,
            "// Generated by dynwinrt-codegen — do not edit\n\
             class Widget {}\n\
             exports.Widget = Widget;\n\
             exports.ContosoWidget = Widget;\n",
        )
        .unwrap();
        fs::write(
            &dts,
            "// Generated by dynwinrt-codegen — do not edit\n\
             export declare class Widget {}\n\
             export { Widget as ContosoWidget };\n",
        )
        .unwrap();

        write_retained_javascript_projected_aliases(&context, &output, &[previous]).unwrap();

        let js = fs::read_to_string(js).unwrap();
        let dts = fs::read_to_string(dts).unwrap();
        assert!(
            js.contains("exports.ContosoWidgetClass = exports.Widget;"),
            "{js}"
        );
        assert!(
            dts.contains("export { Widget as ContosoWidgetClass };"),
            "{dts}"
        );
        assert!(
            !dts.contains("export { ContosoWidget as ContosoWidgetClass };"),
            "{dts}"
        );
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn retained_name_cycle_does_not_emit_a_self_alias() {
        let identity = javascript::JavaScriptTypeIdentity::new(
            "Contoso",
            "Widget",
            javascript::JavaScriptTypeKind::Class,
        );
        let previous =
            javascript::JavaScriptTypeLayoutRecord::new(identity.clone(), "ContosoWidget", "type")
                .with_implementation_name("Widget");
        let context = javascript::create_javascript_projection_context_with_records(
            [identity],
            [previous.clone()],
            "@microsoft/dynwinrt",
        )
        .unwrap();
        let output = test_directory("javascript-retained-name-cycle");
        let js = output.join("contoso/Widget.js");
        let dts = output.join("contoso/Widget.d.ts");
        fs::create_dir_all(js.parent().unwrap()).unwrap();
        fs::write(
            &js,
            "// Generated by dynwinrt-codegen — do not edit\nexports.Widget = Widget;\n",
        )
        .unwrap();
        fs::write(
            &dts,
            "// Generated by dynwinrt-codegen — do not edit\nexport class Widget {}\n",
        )
        .unwrap();

        write_retained_javascript_projected_aliases(&context, &output, &[previous]).unwrap();

        assert!(
            !fs::read_to_string(js)
                .unwrap()
                .contains("exports.Widget = exports.Widget")
        );
        assert!(
            !fs::read_to_string(dts)
                .unwrap()
                .contains("export { Widget as Widget }")
        );
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn com_subtree_does_not_trigger_legacy_winrt_detection() {
        let output = test_directory("javascript-ignore-com-subtree");
        fs::create_dir_all(output.join("com")).unwrap();
        fs::write(
            output.join("com").join("IWidget.js"),
            "// Generated by dynwinrt-codegen - do not edit\nexports.IWidget = IWidget;\n",
        )
        .unwrap();

        check_javascript_layout_inventory(&output)
            .expect("Classic COM modules are isolated from WinRT inventory detection");

        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn uninventoried_canonical_targets_fail_closed() {
        let output = test_directory("javascript-uninventoried-canonical");
        let canonical = output.join("contoso").join("Widget.js");
        fs::create_dir_all(canonical.parent().unwrap()).unwrap();
        fs::write(
            &canonical,
            "// Generated by dynwinrt-codegen — do not edit\nexports.Widget = Widget;\n",
        )
        .unwrap();
        let identity = javascript::JavaScriptTypeIdentity::new(
            "Contoso",
            "Widget",
            javascript::JavaScriptTypeKind::Class,
        );
        let context = javascript::create_javascript_projection_context([identity]).unwrap();

        let error = ensure_uninventoried_javascript_targets_absent(&context, &output)
            .expect_err("canonical output without inventory must fail closed");

        assert!(error.contains("has no type inventory"), "{error}");
        assert!(canonical.is_file());
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn colliding_empty_class_stubs_keep_native_canonical_aliases() {
        let mut classes = vec![
            meta::ClassMeta {
                name: "Widget".into(),
                namespace: "Contoso.Alpha".into(),
                full_name: "Contoso.Alpha.Widget".into(),
                ..Default::default()
            },
            meta::ClassMeta {
                name: "Widget".into(),
                namespace: "Fabrikam.Beta".into(),
                full_name: "Fabrikam.Beta.Widget".into(),
                ..Default::default()
            },
        ];
        let identities = javascript_type_identities(&classes, &[], &[]).unwrap();
        let context = javascript::create_javascript_projection_context(identities).unwrap();
        javascript::apply_javascript_projected_names(&context, &mut classes, &mut [], &mut []);
        let known_types = classes
            .iter()
            .map(|class| class.name.clone())
            .collect::<HashSet<_>>();
        let output = test_directory("javascript-colliding-stubs");
        fs::create_dir_all(&output).unwrap();

        generate_js_files(
            &context,
            &output,
            &classes,
            &[],
            &[],
            &[],
            &known_types,
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
        )
        .unwrap();

        let js = fs::read_to_string(output.join("contoso/alpha/Widget.js")).unwrap();
        assert!(js.contains("exports.Widget = ContosoAlphaWidget;"), "{js}");
        let dts = fs::read_to_string(output.join("contoso/alpha/Widget.d.ts")).unwrap();
        assert!(
            dts.contains("export { ContosoAlphaWidget as Widget };"),
            "{dts}"
        );
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn javascript_inventory_uses_initial_schema_version() {
        let output = test_directory("javascript-inventory-version");
        fs::create_dir_all(&output).unwrap();
        write_javascript_type_inventory(&output, &[]).unwrap();

        let content = fs::read_to_string(output.join(JAVASCRIPT_TYPE_INVENTORY)).unwrap();
        let inventory: serde_json::Value = serde_json::from_str(&content).unwrap();

        assert_eq!(inventory["version"], 1);
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn truncated_javascript_inventory_is_rejected() {
        let output = test_directory("javascript-truncated-inventory");
        let canonical = output.join("contoso").join("Widget.js");
        fs::create_dir_all(canonical.parent().unwrap()).unwrap();
        fs::write(
            &canonical,
            "// Generated by dynwinrt-codegen — do not edit\nexports.Widget = Widget;\n",
        )
        .unwrap();
        write_javascript_type_inventory(&output, &[]).unwrap();

        let error = read_javascript_type_inventory(&output)
            .expect_err("inventory missing an existing canonical type must fail closed");

        assert!(error.contains("does not match"), "{error}");
        assert!(canonical.is_file());
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn javascript_namespace_layout_handles_colliding_delegates_without_flat_files() {
        let delegate = |namespace: &str, iid: &str| meta::InterfaceMeta {
            name: "Handler".into(),
            namespace: namespace.into(),
            iid: iid.into(),
            methods: vec![
                meta::MethodMeta {
                    name: ".ctor".into(),
                    ..Default::default()
                },
                meta::MethodMeta {
                    name: "Invoke".into(),
                    return_type: Some(TypeMeta::Object),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let mut interfaces = vec![
            delegate("Contoso.Alpha", "11111111-1111-1111-1111-111111111111"),
            delegate("Fabrikam.Beta", "22222222-2222-2222-2222-222222222222"),
        ];
        let identities = javascript_type_identities(&[], &interfaces, &[]).unwrap();
        let context = javascript::create_javascript_projection_context(identities).unwrap();
        javascript::apply_javascript_projected_names(&context, &mut [], &mut interfaces, &mut []);
        let delegate_names = interfaces
            .iter()
            .map(|interface| interface.name.clone())
            .collect::<HashSet<_>>();
        let (signatures, references) = project::build_delegate_signatures(
            &context,
            &interfaces,
            &delegate_names,
            &delegate_names,
        );
        let output = test_directory("javascript-delegate-layout");
        fs::create_dir_all(&output).unwrap();

        generate_js_files(
            &context,
            &output,
            &[],
            &interfaces,
            &[],
            &[],
            &delegate_names,
            &delegate_names,
            &HashSet::new(),
            &signatures,
            &references,
        )
        .unwrap();

        for name in ["ContosoAlphaHandler", "FabrikamBetaHandler"] {
            assert!(!output.join(format!("{name}.js")).exists());
        }
        let contoso = fs::read_to_string(output.join("contoso/alpha/Handler.d.ts")).unwrap();
        assert!(contoso.contains("export type ContosoAlphaHandler"));
        assert!(contoso.contains("export type Handler = ContosoAlphaHandler"));

        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn colliding_interfaces_preserve_native_iid_exports() {
        let interface = |namespace: &str, iid: &str| meta::InterfaceMeta {
            name: "IWidget".into(),
            namespace: namespace.into(),
            iid: iid.into(),
            methods: vec![meta::MethodMeta {
                name: "GetValue".into(),
                return_type: Some(TypeMeta::I32),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut interfaces = vec![
            interface("Contoso.Alpha", "11111111-1111-1111-1111-111111111111"),
            interface("Fabrikam.Beta", "22222222-2222-2222-2222-222222222222"),
        ];
        let identities = javascript_type_identities(&[], &interfaces, &[]).unwrap();
        let context = javascript::create_javascript_projection_context(identities).unwrap();
        javascript::apply_javascript_projected_names(&context, &mut [], &mut interfaces, &mut []);
        let known_types = interfaces
            .iter()
            .map(|interface| interface.name.clone())
            .collect::<HashSet<_>>();
        let output = test_directory("javascript-interface-iid-aliases");
        fs::create_dir_all(&output).unwrap();

        generate_js_files(
            &context,
            &output,
            &[],
            &interfaces,
            &[],
            &[],
            &known_types,
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
        )
        .unwrap();

        let js = fs::read_to_string(output.join("contoso/alpha/IWidget.js")).unwrap();
        assert!(js.contains("exports.IID_ContosoAlphaIWidget ="), "{js}");
        assert!(
            js.contains("exports.IID_IWidget = exports.IID_ContosoAlphaIWidget"),
            "{js}"
        );
        let dts = fs::read_to_string(output.join("contoso/alpha/IWidget.d.ts")).unwrap();
        assert!(
            dts.contains("IID_ContosoAlphaIWidget as IID_IWidget"),
            "{dts}"
        );
        assert_eq!(
            dts.matches("export { ContosoAlphaIWidget as IWidget };")
                .count(),
            1,
            "{dts}"
        );

        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn collision_renamed_iclosable_uses_projected_import() {
        let closable = meta::InterfaceMeta {
            name: "IClosable".into(),
            namespace: "Windows.Foundation".into(),
            iid: "30d5a829-7fa4-4026-83bb-d75bae4ea99e".into(),
            methods: vec![meta::MethodMeta {
                name: "Close".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut classes = vec![meta::ClassMeta {
            name: "Resource".into(),
            namespace: "Contoso".into(),
            full_name: "Contoso.Resource".into(),
            default_interface: Some(meta::InterfaceMeta {
                name: "IResource".into(),
                namespace: "Contoso".into(),
                iid: "11111111-1111-1111-1111-111111111111".into(),
                ..Default::default()
            }),
            required_interfaces: vec![closable.clone()],
            ..Default::default()
        }];
        let mut interfaces = vec![
            closable,
            meta::InterfaceMeta {
                name: "IClosable".into(),
                namespace: "Contoso".into(),
                iid: "22222222-2222-2222-2222-222222222222".into(),
                ..Default::default()
            },
        ];
        let identities = javascript_type_identities(&classes, &interfaces, &[]).unwrap();
        let context = javascript::create_javascript_projection_context(identities).unwrap();
        javascript::apply_javascript_projected_names(
            &context,
            &mut classes,
            &mut interfaces,
            &mut [],
        );
        let projected_closable = classes[0].required_interfaces[0].name.clone();
        assert_ne!(projected_closable, "IClosable");
        let known = HashSet::from([
            classes[0].name.clone(),
            projected_closable.clone(),
            interfaces[1].name.clone(),
        ]);
        let projected = project::project_class(
            &context,
            &classes[0],
            &known,
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        let js = render_js::render(&projected);

        assert!(
            js.contains(&format!("__get_{projected_closable}()")),
            "{js}"
        );
        assert!(!js.contains("__get_IClosable()"), "{js}");
    }

    #[test]
    fn collision_renamed_element_factory_keeps_special_projection() {
        let mut interfaces = vec![
            meta::InterfaceMeta {
                name: "IElementFactory".into(),
                namespace: "Microsoft.UI.Xaml".into(),
                iid: "11111111-1111-1111-1111-111111111111".into(),
                ..Default::default()
            },
            meta::InterfaceMeta {
                name: "IElementFactory".into(),
                namespace: "Contoso".into(),
                iid: "22222222-2222-2222-2222-222222222222".into(),
                ..Default::default()
            },
        ];
        let identities = javascript_type_identities(&[], &interfaces, &[]).unwrap();
        let context = javascript::create_javascript_projection_context(identities).unwrap();
        javascript::apply_javascript_projected_names(&context, &mut [], &mut interfaces, &mut []);
        let known = interfaces
            .iter()
            .map(|interface| interface.name.clone())
            .collect::<HashSet<_>>();
        let projected = project::project_interface(
            &context,
            &interfaces[0],
            &known,
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        let dts = render_dts::render(&projected);

        assert_ne!(interfaces[0].name, "IElementFactory");
        assert!(dts.contains("static create(getElement:"), "{dts}");
    }

    #[test]
    fn closed_generics_use_complete_argument_identity() {
        let interface = |argument_namespace: &str, iid: &str| meta::InterfaceMeta {
            name: "IVector_Widget".into(),
            namespace: "Windows.Foundation.Collections".into(),
            iid: iid.into(),
            generic_piid: Some(meta::PIID_IVECTOR.into()),
            generic_args: vec![TypeMeta::RuntimeClass {
                namespace: argument_namespace.into(),
                name: "Widget".into(),
                default_interface: None,
            }],
            ..Default::default()
        };
        let first = interface("Contoso.Alpha", meta::PIID_IVECTOR);
        let second = interface("Fabrikam.Beta", meta::PIID_IVECTOR);
        let first_records =
            javascript_type_layout_records(&[], std::slice::from_ref(&first), &[]).unwrap();
        let second_records =
            javascript_type_layout_records(&[], std::slice::from_ref(&second), &[]).unwrap();
        let first_name = javascript::parameterized_interface_name(
            &first.namespace,
            &first.name,
            first.generic_piid.as_deref().unwrap(),
            &first.generic_args,
        );
        let second_name = javascript::parameterized_interface_name(
            &second.namespace,
            &second.name,
            second.generic_piid.as_deref().unwrap(),
            &second.generic_args,
        );

        assert_eq!(first_records[0].identity.name, first_name);
        assert_eq!(second_records[0].identity.name, second_name);
        assert_ne!(first_name, second_name);
        validate_javascript_type_layout_records(&first_records, &second_records)
            .expect("incremental generic identities must coexist");

        let mut interfaces = vec![first, second];
        let same_run_records = javascript_type_layout_records(&[], &interfaces, &[]).unwrap();
        validate_javascript_type_layout_records(&[], &same_run_records)
            .expect("same-run generic identities must coexist");
        let context = javascript::create_javascript_projection_context_with_records(
            same_run_records
                .iter()
                .map(|record| record.identity.clone()),
            same_run_records.iter().cloned(),
            "@microsoft/dynwinrt",
        )
        .unwrap();
        let modules = context
            .output_targets()
            .into_iter()
            .map(|target| target.canonical_module.clone())
            .collect::<BTreeSet<_>>();
        assert!(modules.contains(&format!("windows/foundation/collections/{first_name}")));
        assert!(modules.contains(&format!("windows/foundation/collections/{second_name}")));

        javascript::apply_javascript_projected_names(&context, &mut [], &mut interfaces, &mut []);
        assert_eq!(interfaces[0].name, first_name);
        assert_eq!(interfaces[1].name, second_name);
        let known_types = interfaces
            .iter()
            .map(|interface| interface.name.clone())
            .collect::<HashSet<_>>();
        let output = test_directory("javascript-complete-generic-identities");
        fs::create_dir_all(&output).unwrap();
        generate_js_files(
            &context,
            &output,
            &[],
            &interfaces,
            &[],
            &[],
            &known_types,
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
        )
        .unwrap();
        assert!(
            output
                .join(format!("windows/foundation/collections/{first_name}.js"))
                .is_file()
        );
        assert!(
            output
                .join(format!("windows/foundation/collections/{second_name}.js"))
                .is_file()
        );
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn python_duplicate_short_names_use_namespace_facades() {
        let output = test_directory("namespace-facades");
        let package = python_output_layout(&output).unwrap().package_root();
        fs::create_dir_all(&output).unwrap();
        let classes = vec![
            meta::ClassMeta {
                name: "ResourceManager".into(),
                namespace: "Contoso.Resources".into(),
                full_name: "Contoso.Resources.ResourceManager".into(),
                ..Default::default()
            },
            meta::ClassMeta {
                name: "ResourceManager".into(),
                namespace: "Fabrikam.Resources".into(),
                full_name: "Fabrikam.Resources.ResourceManager".into(),
                ..Default::default()
            },
        ];

        write_python_package_indexes(&output, &classes, &[], &[], &HashSet::new(), true, false)
            .unwrap();

        let root = fs::read_to_string(package.join("__init__.py")).unwrap();
        assert!(!root.contains("ResourceManager"));
        let contoso = fs::read_to_string(
            package
                .join("contoso")
                .join("resources")
                .join("resource_manager.py"),
        )
        .unwrap();
        assert!(
            contoso.contains("from ...contoso__resources__resource_manager import ResourceManager")
        );
        let fabrikam = fs::read_to_string(
            package
                .join("fabrikam")
                .join("resources")
                .join("resource_manager.py"),
        )
        .unwrap();
        assert!(
            fabrikam
                .contains("from ...fabrikam__resources__resource_manager import ResourceManager")
        );

        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn incremental_python_generation_removes_ambiguous_root_export() {
        let output = test_directory("incremental-root");
        let package = python_output_layout(&output).unwrap().package_root();
        fs::create_dir_all(&output).unwrap();
        let contoso = meta::ClassMeta {
            name: "ResourceManager".into(),
            namespace: "Contoso.Resources".into(),
            full_name: "Contoso.Resources.ResourceManager".into(),
            ..Default::default()
        };
        let fabrikam = meta::ClassMeta {
            name: "ResourceManager".into(),
            namespace: "Fabrikam.Resources".into(),
            full_name: "Fabrikam.Resources.ResourceManager".into(),
            ..Default::default()
        };

        write_python_package_indexes(
            &output,
            std::slice::from_ref(&contoso),
            &[],
            &[],
            &HashSet::new(),
            true,
            true,
        )
        .unwrap();
        assert!(
            fs::read_to_string(package.join("__init__.py"))
                .unwrap()
                .contains("ResourceManager")
        );

        write_python_package_indexes(
            &output,
            std::slice::from_ref(&fabrikam),
            &[],
            &[],
            &HashSet::new(),
            true,
            true,
        )
        .unwrap();
        assert!(
            !fs::read_to_string(package.join("__init__.py"))
                .unwrap()
                .contains("ResourceManager")
        );
        assert!(
            package
                .join("contoso")
                .join("resources")
                .join("resource_manager.py")
                .is_file()
        );
        assert!(
            package
                .join("fabrikam")
                .join("resources")
                .join("resource_manager.py")
                .is_file()
        );

        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn incremental_python_generation_removes_disambiguated_generic_root_export() {
        let output = test_directory("incremental-generic-root");
        let package = python_output_layout(&output).unwrap().package_root();
        fs::create_dir_all(&output).unwrap();
        let interface = |namespace: &str| meta::InterfaceMeta {
            name: "IBox_Point".into(),
            namespace: "Example.Collections".into(),
            iid: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".into(),
            generic_piid: Some("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".into()),
            generic_name: Some("IBox`1".into()),
            generic_args: vec![TypeMeta::Struct {
                namespace: namespace.into(),
                name: "Point".into(),
                fields: vec![],
            }],
            ..Default::default()
        };
        let left = interface("Example.Left");
        let right = interface("Example.Right");
        let ambiguity = HashSet::from(["Point".into()]);

        write_python_package_indexes(
            &output,
            &[],
            std::slice::from_ref(&left),
            &[],
            &ambiguity,
            true,
            true,
        )
        .unwrap();
        let first_root = fs::read_to_string(package.join("__init__.py")).unwrap();
        assert!(
            first_root.contains("IBox_Example_Left_Point_struct"),
            "{first_root}"
        );

        write_python_package_indexes(
            &output,
            &[],
            std::slice::from_ref(&right),
            &[],
            &ambiguity,
            true,
            true,
        )
        .unwrap();
        let final_root = fs::read_to_string(package.join("__init__.py")).unwrap();
        assert!(!final_root.contains("IBox_"), "{final_root}");

        fs::remove_dir_all(output).unwrap();
    }

    fn colliding_delegate(namespace: &str, iid: &str) -> meta::InterfaceMeta {
        meta::InterfaceMeta {
            name: "ChangedHandler".into(),
            namespace: namespace.into(),
            iid: iid.into(),
            methods: vec![
                meta::MethodMeta {
                    name: ".ctor".into(),
                    ..Default::default()
                },
                meta::MethodMeta {
                    name: "Invoke".into(),
                    vtable_index: 3,
                    params: vec![meta::ParamMeta {
                        name: "value".into(),
                        typ: TypeMeta::String,
                        direction: meta::ParamDirection::In,
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    fn colliding_interface(namespace: &str, iid: &str, delegate_iid: &str) -> meta::InterfaceMeta {
        meta::InterfaceMeta {
            name: "IValue".into(),
            namespace: namespace.into(),
            iid: iid.into(),
            methods: vec![meta::MethodMeta {
                name: "SetHandler".into(),
                params: vec![meta::ParamMeta {
                    name: "handler".into(),
                    typ: TypeMeta::Interface {
                        namespace: namespace.into(),
                        name: "ChangedHandler".into(),
                        iid: delegate_iid.into(),
                    },
                    direction: meta::ParamDirection::In,
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn python_output_tree(root: &Path) -> BTreeMap<String, String> {
        fn visit(root: &Path, directory: &Path, output: &mut BTreeMap<String, String>) {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(root, &path, output);
                } else {
                    output.insert(
                        path.strip_prefix(root)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/"),
                        fs::read_to_string(path).unwrap(),
                    );
                }
            }
        }

        let mut output = BTreeMap::new();
        let package = python_output_layout(root).unwrap().package_root();
        visit(&package, &package, &mut output);
        output.insert(
            PYTHON_TYPE_INVENTORY.into(),
            fs::read_to_string(root.join(PYTHON_TYPE_INVENTORY)).unwrap(),
        );
        output
    }

    #[test]
    fn same_short_interfaces_and_delegates_use_semantic_identity() {
        let output = test_directory("same-short-python-identities");
        let package = python_output_layout(&output).unwrap().package_root();
        fs::create_dir_all(&output).unwrap();
        let left_delegate =
            colliding_delegate("Example.Left", "11111111-1111-1111-1111-111111111111");
        let right_delegate =
            colliding_delegate("Example.Right", "22222222-2222-2222-2222-222222222222");
        let left_interface = colliding_interface(
            "Example.Left",
            "33333333-3333-3333-3333-333333333333",
            &left_delegate.iid,
        );
        let right_interface = colliding_interface(
            "Example.Right",
            "44444444-4444-4444-4444-444444444444",
            &right_delegate.iid,
        );
        let classes = vec![meta::ClassMeta {
            name: "Combined".into(),
            namespace: "Example.Cross".into(),
            full_name: "Example.Cross.Combined".into(),
            default_interface: Some(left_interface.clone()),
            required_interfaces: vec![right_interface.clone()],
            ..Default::default()
        }];
        let interfaces = vec![
            left_interface,
            right_interface,
            meta::InterfaceMeta {
                name: "ICrossNamespace".into(),
                namespace: "Example.Cross".into(),
                iid: "55555555-5555-5555-5555-555555555555".into(),
                methods: vec![meta::MethodMeta {
                    name: "UseValues".into(),
                    params: vec![
                        meta::ParamMeta {
                            name: "left".into(),
                            typ: TypeMeta::Interface {
                                namespace: "Example.Left".into(),
                                name: "IValue".into(),
                                iid: "33333333-3333-3333-3333-333333333333".into(),
                            },
                            direction: meta::ParamDirection::In,
                        },
                        meta::ParamMeta {
                            name: "right".into(),
                            typ: TypeMeta::Interface {
                                namespace: "Example.Right".into(),
                                name: "IValue".into(),
                                iid: "44444444-4444-4444-4444-444444444444".into(),
                            },
                            direction: meta::ParamDirection::In,
                        },
                    ],
                    ..Default::default()
                }],
                ..Default::default()
            },
            left_delegate,
            right_delegate,
        ];
        let ambiguity = HashSet::from(["IValue".into(), "ChangedHandler".into()]);
        let context = python::PythonProjectionContext::packaged_with_ambiguities(
            python_type_identities(&classes, &interfaces, &[]),
            ambiguity.iter().cloned(),
        )
        .unwrap();

        generate_py_files(
            &context,
            &output,
            &classes,
            &interfaces,
            &[],
            &[],
            &HashSet::new(),
            true,
        )
        .unwrap();
        write_python_package_indexes(&output, &classes, &interfaces, &[], &ambiguity, true, false)
            .unwrap();

        let left = fs::read_to_string(package.join("example__left__i_value.py")).unwrap();
        let right = fs::read_to_string(package.join("example__right__i_value.py")).unwrap();
        assert!(
            left.contains(
                "_dynwinrt_symbol('example__left__changed_handler', 'IID_ChangedHandler')"
            )
        );
        assert!(
            right.contains(
                "_dynwinrt_symbol('example__right__changed_handler', 'IID_ChangedHandler')"
            )
        );
        let cross =
            fs::read_to_string(package.join("example__cross__i_cross_namespace.py")).unwrap();
        assert!(
            cross.contains("IValue as Example_Left_IValue_interface"),
            "{cross}"
        );
        assert!(
            cross.contains("IValue as Example_Right_IValue_interface"),
            "{cross}"
        );
        assert!(
            cross.contains(
                "left: 'Example_Left_IValue_interface', right: 'Example_Right_IValue_interface'"
            ),
            "{cross}"
        );
        assert!(
            cross.contains("33333333-3333-3333-3333-333333333333"),
            "{cross}"
        );
        assert!(
            cross.contains("44444444-4444-4444-4444-444444444444"),
            "{cross}"
        );
        let combined = fs::read_to_string(package.join("example__cross__combined.py")).unwrap();
        assert!(
            combined.contains("IID_Example_Left_IValue_interface"),
            "{combined}"
        );
        assert!(
            combined.contains("IID_Example_Right_IValue_interface"),
            "{combined}"
        );
        assert!(
            combined.contains("_Example_Left_IValue_interface = DynWinRTType.register_interface"),
            "{combined}"
        );
        assert!(
            combined.contains("_Example_Right_IValue_interface = DynWinRTType.register_interface"),
            "{combined}"
        );
        let root = fs::read_to_string(package.join("__init__.py")).unwrap();
        assert!(!root.contains("IValue"), "{root}");
        assert!(!root.contains("ChangedHandler"), "{root}");
        for namespace in ["left", "right"] {
            let facade =
                fs::read_to_string(package.join("example").join(namespace).join("__init__.py"))
                    .unwrap();
            assert!(facade.contains("\"IValue\""), "{facade}");
            assert!(facade.contains("\"IID_ChangedHandler\""), "{facade}");
            assert!(
                facade.contains("\"ChangedHandler_PARAM_TYPES\""),
                "{facade}"
            );
            assert!(facade.contains("(\".i_value\", \"IValue\")"), "{facade}");
            assert!(
                facade.contains("(\".changed_handler\", \"IID_ChangedHandler\")"),
                "{facade}"
            );
        }
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn conflicting_abi_for_one_python_semantic_identity_fails_closed() {
        let interfaces = [
            meta::InterfaceMeta {
                name: "IValue".into(),
                namespace: "Example".into(),
                iid: "11111111-1111-1111-1111-111111111111".into(),
                ..Default::default()
            },
            meta::InterfaceMeta {
                name: "IValue".into(),
                namespace: "Example".into(),
                iid: "22222222-2222-2222-2222-222222222222".into(),
                ..Default::default()
            },
        ];

        let error = validate_python_interface_abi_identities(&interfaces).unwrap_err();
        assert!(error.contains("Example.IValue"), "{error}");
        assert!(error.contains("conflicting ABI identities"), "{error}");
    }

    #[test]
    fn same_short_python_generation_is_incrementally_byte_stable() {
        let one_shot = test_directory("same-short-one-shot");
        let phased = test_directory("same-short-phased");
        fs::create_dir_all(&one_shot).unwrap();
        fs::create_dir_all(&phased).unwrap();
        let left_delegate =
            colliding_delegate("Example.Left", "11111111-1111-1111-1111-111111111111");
        let right_delegate =
            colliding_delegate("Example.Right", "22222222-2222-2222-2222-222222222222");
        let left = vec![
            colliding_interface(
                "Example.Left",
                "33333333-3333-3333-3333-333333333333",
                &left_delegate.iid,
            ),
            left_delegate,
        ];
        let right = vec![
            colliding_interface(
                "Example.Right",
                "44444444-4444-4444-4444-444444444444",
                &right_delegate.iid,
            ),
            right_delegate,
        ];
        let all = [left.as_slice(), right.as_slice()].concat();
        let ambiguity = HashSet::from(["IValue".into(), "ChangedHandler".into()]);

        let one_shot_context = python::PythonProjectionContext::packaged_with_ambiguities(
            python_type_identities(&[], &all, &[]),
            ambiguity.iter().cloned(),
        )
        .unwrap();
        generate_py_files(
            &one_shot_context,
            &one_shot,
            &[],
            &all,
            &[],
            &[],
            &HashSet::new(),
            true,
        )
        .unwrap();
        write_python_package_indexes(&one_shot, &[], &all, &[], &ambiguity, true, false).unwrap();

        for phase in [&left, &right] {
            let existing = read_python_type_inventory(&phased)
                .unwrap()
                .into_iter()
                .map(|typ| typ.identity)
                .collect::<Vec<_>>();
            let mut identities = python_type_identities(&[], phase, &[]);
            identities.extend(existing);
            let context = python::PythonProjectionContext::packaged_with_ambiguities(
                identities,
                ambiguity.iter().cloned(),
            )
            .unwrap();
            generate_py_files(
                &context,
                &phased,
                &[],
                phase,
                &[],
                &[],
                &HashSet::new(),
                true,
            )
            .unwrap();
            write_python_package_indexes(&phased, &[], phase, &[], &ambiguity, true, true).unwrap();
        }

        assert_eq!(python_output_tree(&one_shot), python_output_tree(&phased));
        write_python_package_indexes(&phased, &[], &right, &[], &ambiguity, true, true).unwrap();
        assert_eq!(python_output_tree(&one_shot), python_output_tree(&phased));
        fs::remove_dir_all(one_shot).unwrap();
        fs::remove_dir_all(phased).unwrap();
    }

    #[test]
    fn python_implementation_pair_union_tracks_incremental_support_and_indexes() {
        let output = test_directory("implementation-pair-incremental");
        let package = python_output_layout(&output).unwrap().package_root();
        fs::create_dir_all(&output).unwrap();
        let interface = |namespace: &str, iid: &str| meta::InterfaceMeta {
            namespace: namespace.into(),
            name: "IValue".into(),
            iid: iid.into(),
            methods: vec![meta::MethodMeta {
                name: "Text".into(),
                vtable_index: 6,
                return_type: Some(TypeMeta::String),
                ..Default::default()
            }],
            ..Default::default()
        };
        let left = interface("Example.Left", "33333333-3333-3333-3333-333333333333");
        let right = interface("Example.Right", "44444444-4444-4444-4444-444444444444");
        let ambiguity = HashSet::from(["IValue".into()]);
        let context = python::PythonProjectionContext::packaged_with_ambiguities(
            python_type_identities(&[], &[left.clone(), right.clone()], &[]),
            ambiguity.iter().cloned(),
        )
        .unwrap();
        let emit = |interfaces: &[meta::InterfaceMeta]| {
            generate_py_files(
                &context,
                &output,
                &[],
                interfaces,
                &[],
                &[],
                &HashSet::new(),
                true,
            )
            .unwrap();
            write_python_package_indexes(&output, &[], interfaces, &[], &ambiguity, true, true)
                .unwrap();
        };
        emit(std::slice::from_ref(&left));
        let first = fs::read_to_string(package.join("_implementation_types.pyi")).unwrap();
        assert!(first.contains(".example__left__i_value import _ImplementationPair"));
        assert!(!first.contains("example__right__i_value"));
        fs::write(
            package.join("unrelated.pyi"),
            format!(
                "{GENERATED_PYTHON_HEADER}_ImplementationPair: TypeAlias = tuple[object, object]\n"
            ),
        )
        .unwrap();
        emit(std::slice::from_ref(&right));
        let complete = fs::read_to_string(package.join("_implementation_types.pyi")).unwrap();
        assert!(
            !complete.contains("unrelated"),
            "pair membership must come from validated inventory, never stub text"
        );
        assert!(complete.contains(".example__left__i_value import _ImplementationPair"));
        assert!(complete.contains(".example__right__i_value import _ImplementationPair"));
        assert!(!package.join("_implementation_types.py").exists());
        assert!(
            !fs::read_to_string(package.join("__init__.py"))
                .unwrap()
                .contains("_Pair")
        );
        for namespace in ["left", "right"] {
            let stub = package.join("example").join(namespace).join("__init__.pyi");
            let inventory = read_python_type_inventory(&output).unwrap();
            let handler = inventory
                .iter()
                .find(|typ| {
                    typ.identity.namespace()
                        == Some(&format!(
                            "Example.{}",
                            if namespace == "left" { "Left" } else { "Right" }
                        ))
                })
                .unwrap()
                .implementation
                .as_ref()
                .unwrap()
                .handler_export
                .clone();
            assert!(fs::read_to_string(stub).unwrap().contains(&handler));
        }

        let mut unsupported = left.clone();
        unsupported
            .implementation_metadata
            .diagnostics
            .push("Unsupported contract".into());
        emit(std::slice::from_ref(&unsupported));
        let reduced = fs::read_to_string(package.join("_implementation_types.pyi")).unwrap();
        assert!(!reduced.contains("example__left__i_value"));
        assert!(reduced.contains("example__right__i_value"));
        for extension in ["py", "pyi"] {
            let namespace = package.join("example").join("left");
            for module in ["__init__", "i_value"] {
                let text =
                    fs::read_to_string(namespace.join(format!("{module}.{extension}"))).unwrap();
                assert!(!text.contains("IValueHandlers"), "{text}");
                assert!(text.contains("IValue"), "{text}");
            }
        }
        emit(std::slice::from_ref(&left));
        assert_eq!(
            complete,
            fs::read_to_string(package.join("_implementation_types.pyi")).unwrap()
        );
        emit(std::slice::from_ref(&right));
        assert_eq!(
            complete,
            fs::read_to_string(package.join("_implementation_types.pyi")).unwrap()
        );
        remove_all_generated_python_stubs(&output).unwrap();
        assert!(!package.join("_implementation_types.pyi").exists());
        assert!(package.join("example__left__i_value.py").exists());
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn python_package_module_collisions_are_rejected() {
        let classes = vec![
            meta::ClassMeta {
                name: "Controls".into(),
                namespace: "Contoso".into(),
                full_name: "Contoso.Controls".into(),
                ..Default::default()
            },
            meta::ClassMeta {
                name: "Button".into(),
                namespace: "Contoso.Controls".into(),
                full_name: "Contoso.Controls.Button".into(),
                ..Default::default()
            },
        ];

        let error = validate_python_public_paths(&classes, &[], &[])
            .expect_err("module/package collisions must fail closed");
        assert!(error.contains("package/module collision"));
        assert!(error.contains("contoso/controls"));
    }

    #[test]
    fn com_manifest_ownership_allows_only_identical_cross_root_files() {
        let root = |name: &str, content: &str| PlannedComRoot {
            root: name.into(),
            name: name.into(),
            files: vec![("unsafe/Contoso/A/IFooUnsafe.js".into(), content.into())],
            unsafe_support: None,
            summary: None,
            no_callable_error: None,
        };
        let namespaced = collect_planned_com_files(&[
            PlannedComRoot {
                root: "Contoso.A.IFoo".into(),
                name: "IFoo".into(),
                files: vec![("unsafe/Contoso/A/IFooUnsafe.js".into(), "first".into())],
                unsafe_support: None,
                summary: None,
                no_callable_error: None,
            },
            PlannedComRoot {
                root: "Contoso.B.IFoo".into(),
                name: "IFoo".into(),
                files: vec![("unsafe/Contoso/B/IFooUnsafe.js".into(), "second".into())],
                unsafe_support: None,
                summary: None,
                no_callable_error: None,
            },
        ])
        .unwrap();
        assert_eq!(namespaced.0.len(), 2);
        assert_eq!(namespaced.1.len(), 2);

        let identical = collect_planned_com_files(&[
            root("Contoso.A.IFoo", "same"),
            root("Contoso.B.IFoo", "same"),
        ])
        .unwrap();
        assert_eq!(identical.0.len(), 1);
        assert_eq!(identical.1.len(), 2);

        let error = collect_planned_com_files(&[
            root("Contoso.A.IFoo", "first"),
            root("Contoso.B.IFoo", "second"),
        ])
        .unwrap_err();
        assert!(error.contains("conflicting"));
        assert!(error.contains("byte-identical"));

        let case_error = collect_planned_com_files(&[
            PlannedComRoot {
                root: "Contoso.A.IFoo".into(),
                name: "IFoo".into(),
                files: vec![("unsafe/Contoso/A/IFooUnsafe.js".into(), "same".into())],
                unsafe_support: None,
                summary: None,
                no_callable_error: None,
            },
            PlannedComRoot {
                root: "contoso.a.IFoo".into(),
                name: "IFoo".into(),
                files: vec![("unsafe/contoso/a/IFooUnsafe.js".into(), "same".into())],
                unsafe_support: None,
                summary: None,
                no_callable_error: None,
            },
        ])
        .unwrap_err();
        assert!(case_error.contains("case-insensitive Windows path key"));
        for (first, second) in [
            (("Foo.js", "first"), ("foo.js", "second")),
            (("foo.js", "second"), ("Foo.js", "first")),
            (("SharedExtra.d.ts", "same"), ("sharedextra.d.ts", "same")),
            (("sharedextra.d.ts", "same"), ("SharedExtra.d.ts", "same")),
        ] {
            let plan = |root: &str, file: &str, content: &str| PlannedComRoot {
                root: root.into(),
                name: root.into(),
                files: vec![(file.into(), content.into())],
                unsafe_support: None,
                summary: None,
                no_callable_error: None,
            };
            let error = collect_planned_com_files(&[
                plan("Contoso.First", first.0, first.1),
                plan("Contoso.Second", second.0, second.1),
            ])
            .unwrap_err();
            assert!(
                error.contains("case-insensitive Windows path key"),
                "{error}"
            );
        }

        let untouched = test_directory("same-batch-path-collision");
        fs::create_dir_all(&untouched).unwrap();
        fs::write(untouched.join("sentinel"), "unchanged").unwrap();
        let before = fs::read(untouched.join("sentinel")).unwrap();
        let collision = collect_planned_com_files(&[
            PlannedComRoot {
                root: "Contoso.SafeUpper".into(),
                name: "Foo".into(),
                files: vec![("Foo.js".into(), "upper".into())],
                unsafe_support: None,
                summary: None,
                no_callable_error: None,
            },
            PlannedComRoot {
                root: "Contoso.SafeLower".into(),
                name: "foo".into(),
                files: vec![("foo.js".into(), "lower".into())],
                unsafe_support: None,
                summary: None,
                no_callable_error: None,
            },
        ]);
        assert!(collision.is_err());
        assert_eq!(fs::read(untouched.join("sentinel")).unwrap(), before);
        fs::remove_dir_all(untouched).unwrap();

        let mut shared_package_files = BTreeMap::new();
        insert_planned_com_file(
            &mut shared_package_files,
            "unsafe/index.js".into(),
            "first".into(),
        )
        .unwrap();
        assert!(
            insert_planned_com_file(
                &mut shared_package_files,
                "Unsafe/INDEX.js".into(),
                "first".into(),
            )
            .unwrap_err()
            .contains("case-insensitive Windows path key")
        );

        assert!(
            collect_planned_com_files(&[PlannedComRoot {
                root: "Contoso.CON".into(),
                name: "CON".into(),
                files: vec![("unsafe/CON.js".into(), "same".into())],
                unsafe_support: None,
                summary: None,
                no_callable_error: None,
            }])
            .is_err()
        );
    }

    #[test]
    fn retained_manifest_paths_and_cross_root_overwrites_fail_closed() {
        let output = test_directory("retained-com-ownership");
        let com_dir = output.join("com");
        fs::create_dir_all(com_dir.join("unsafe/Contoso/A")).unwrap();
        let shared = "unsafe/Contoso/A/Shared.js";
        fs::write(com_dir.join(shared), "same").unwrap();

        let write_manifest = |roots: BTreeMap<String, BTreeSet<String>>| {
            let manifest = ComGenerationManifest {
                version: COM_MANIFEST_VERSION,
                roots,
            };
            fs::write(
                com_dir.join(COM_MANIFEST_FILE),
                format!("{}\n", serde_json::to_string_pretty(&manifest).unwrap()),
            )
            .unwrap();
        };
        for (existing_root, updated_root) in [
            ("Contoso.A.IFoo", "Contoso.B.IFoo"),
            ("Contoso.B.IFoo", "Contoso.A.IFoo"),
        ] {
            write_manifest(BTreeMap::from([(
                existing_root.into(),
                BTreeSet::from([shared.into()]),
            )]));
            let roots = BTreeMap::from([(updated_root.into(), BTreeSet::from([shared.into()]))]);
            let same = BTreeMap::from([(shared.into(), "same".into())]);
            assert!(prepare_com_generation_manifest(&com_dir, &roots, &same).is_ok());

            let before = fs::read(com_dir.join(COM_MANIFEST_FILE)).unwrap();
            let different = BTreeMap::from([(shared.into(), "different".into())]);
            let error = prepare_com_generation_manifest(&com_dir, &roots, &different).unwrap_err();
            assert!(error.contains("planned bytes differ"));
            assert_eq!(fs::read(com_dir.join(COM_MANIFEST_FILE)).unwrap(), before);

            fs::remove_file(com_dir.join(shared)).unwrap();
            let error = prepare_com_generation_manifest(&com_dir, &roots, &same).unwrap_err();
            assert!(error.contains("staged file is missing"));
            assert_eq!(fs::read(com_dir.join(COM_MANIFEST_FILE)).unwrap(), before);
            fs::write(com_dir.join(shared), "same").unwrap();
        }

        for invalid in [
            "unsafe/../escape.js",
            "unsafe/CON.js",
            "unsafe/Contoso/A/Bad.js.",
            "C:/absolute.js",
        ] {
            write_manifest(BTreeMap::from([(
                "Contoso.Invalid".into(),
                BTreeSet::from([invalid.into()]),
            )]));
            let before = fs::read(com_dir.join(COM_MANIFEST_FILE)).unwrap();
            assert!(
                prepare_com_generation_manifest(&com_dir, &BTreeMap::new(), &BTreeMap::new())
                    .is_err()
            );
            assert_eq!(fs::read(com_dir.join(COM_MANIFEST_FILE)).unwrap(), before);
        }
        write_manifest(BTreeMap::from([
            (
                "Contoso.A.IFoo".into(),
                BTreeSet::from(["unsafe/Contoso/A/IFooUnsafe.js".into()]),
            ),
            (
                "contoso.a.IFoo".into(),
                BTreeSet::from(["unsafe/contoso/a/IFooUnsafe.js".into()]),
            ),
        ]));
        assert!(
            prepare_com_generation_manifest(&com_dir, &BTreeMap::new(), &BTreeMap::new())
                .unwrap_err()
                .contains("case-insensitive Windows path key")
        );

        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn unsafe_support_sequential_orders_converge_and_stale_removal_restores_export() {
        fn support(namespace: &str) -> com::UnsafeInterfaceSupport {
            let interface_name = format!("{namespace}.IFoo");
            let module_path = com::canonical_module_path(namespace, "IFooUnsafe").unwrap();
            serde_json::from_value(serde_json::json!({
                "schemaVersion": com::UNSAFE_SUPPORT_SCHEMA_VERSION,
                "metadata": {
                    "setSha256": "00",
                    "files": [],
                    "definingFile": null
                },
                "interfaceName": interface_name,
                "interfaceIid": "10000000-0000-0000-c000-000000000046",
                "root": "IUnknown",
                "baseIids": [],
                "unsafeClass": "IFooUnsafe",
                "modulePath": module_path,
                "methods": [{
                    "name": "GetValue",
                    "projectedName": "getValue",
                    "declaringIid": "10000000-0000-0000-c000-000000000046",
                    "absoluteSlot": 3,
                    "signatureFingerprint": "00",
                    "status": "raw_metadata_complete",
                    "reasons": [],
                    "strategyRequirements": [],
                    "targets": {}
                }]
            }))
            .unwrap()
        }
        fn plan(root: &str, support: Option<com::UnsafeInterfaceSupport>) -> PlannedComRoot {
            PlannedComRoot {
                root: root.into(),
                name: "IFoo".into(),
                files: Vec::new(),
                unsafe_support: support,
                summary: None,
                no_callable_error: None,
            }
        }
        fn apply(output: &Path, plan: GeneratedUnsafePackagePlan) {
            for (relative, content) in plan.files {
                let path = output.join(relative);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, content).unwrap();
            }
            if plan.remove_existing {
                remove_generated_unsafe_package_files(output).unwrap();
            }
        }

        let first = support("Contoso.A");
        let second = support("Contoso.B");
        let forward = test_directory("unsafe-sequential-forward").join("com");
        let reverse = test_directory("unsafe-sequential-reverse").join("com");
        fs::create_dir_all(&forward).unwrap();
        fs::create_dir_all(&reverse).unwrap();

        apply(
            &forward,
            prepare_generated_unsafe_package(
                &forward,
                &[plan("Contoso.A.IFoo", Some(first.clone()))],
            )
            .unwrap(),
        );
        let forward_final = prepare_generated_unsafe_package(
            &forward,
            &[plan("Contoso.B.IFoo", Some(second.clone()))],
        )
        .unwrap();
        apply(&forward, forward_final.clone());

        apply(
            &reverse,
            prepare_generated_unsafe_package(
                &reverse,
                &[plan("Contoso.B.IFoo", Some(second.clone()))],
            )
            .unwrap(),
        );
        let reverse_final = prepare_generated_unsafe_package(
            &reverse,
            &[plan("Contoso.A.IFoo", Some(first.clone()))],
        )
        .unwrap();
        apply(&reverse, reverse_final.clone());

        assert_eq!(forward_final, reverse_final);
        assert!(
            !fs::read_to_string(forward.join("unsafe/index.js"))
                .unwrap()
                .contains("IFooUnsafe")
        );

        let restored =
            prepare_generated_unsafe_package(&forward, &[plan("Contoso.B.IFoo", None)]).unwrap();
        let restored_index = restored
            .files
            .iter()
            .find(|(path, _)| path == "unsafe/index.js")
            .unwrap()
            .1
            .as_str();
        assert!(restored_index.contains("require('./contoso/a/IFooUnsafe.js').IFooUnsafe"));
        apply(&forward, restored);

        let removed =
            prepare_generated_unsafe_package(&forward, &[plan("Contoso.A.IFoo", None)]).unwrap();
        assert!(removed.files.is_empty());
        assert!(removed.remove_existing);
        apply(&forward, removed);
        for relative in GENERATED_UNSAFE_PACKAGE_FILES {
            assert!(
                !forward.join(relative).exists(),
                "{relative} was not removed"
            );
        }

        fs::remove_dir_all(forward.parent().unwrap()).unwrap();
        fs::remove_dir_all(reverse.parent().unwrap()).unwrap();
    }

    #[test]
    fn com_context_manifest_mismatch_requires_clean_regeneration() {
        let output = test_directory("com-context-manifest").join("com");
        fs::create_dir_all(&output).unwrap();
        for version in [1, 2, 3, 4] {
            let content = serde_json::to_string(&ComGenerationManifest {
                version,
                roots: BTreeMap::new(),
            })
            .unwrap();
            fs::write(output.join(COM_MANIFEST_FILE), &content).unwrap();
            let error =
                prepare_com_generation_manifest(&output, &BTreeMap::new(), &BTreeMap::new())
                    .unwrap_err();
            assert!(error.contains("delete and regenerate"), "{error}");
            assert!(has_com_output(&output).is_err());
            assert_eq!(
                fs::read_to_string(output.join(COM_MANIFEST_FILE)).unwrap(),
                content
            );
        }
        fs::remove_dir_all(output.parent().unwrap()).unwrap();
    }

    #[test]
    fn unsafe_support_schema_mismatch_requires_clean_regeneration() {
        let output = test_directory("unsafe-schema-mismatch").join("com");
        let unsafe_dir = output.join("unsafe");
        fs::create_dir_all(&unsafe_dir).unwrap();
        fs::write(
            unsafe_dir.join("support.json"),
            "{\"schemaVersion\":11,\"interfaces\":[]}\n",
        )
        .unwrap();

        let error = prepare_generated_unsafe_package(&output, &[]).unwrap_err();
        assert!(
            error.contains("Unsupported generated unsafe support schema 11")
                && error.contains("expected 12"),
            "{error}"
        );

        fs::remove_dir_all(output.parent().unwrap()).unwrap();
    }

    #[test]
    fn unversioned_com_output_requires_clean_regeneration() {
        let output = test_directory("unversioned-com-output").join("com");
        fs::create_dir_all(&output).unwrap();
        fs::write(
            output.join("index.d.ts"),
            "// Generated by dynwinrt-codegen - do not edit\n",
        )
        .unwrap();

        let error = has_com_output(&output).unwrap_err();
        assert!(
            error.contains(&format!(
                "have no version {COM_MANIFEST_VERSION} generation manifest"
            )) && error.contains("delete and regenerate"),
            "{error}"
        );

        fs::remove_dir_all(output.parent().unwrap()).unwrap();
    }

    #[test]
    fn output_transaction_commits_complete_tree() {
        let output = test_directory("transaction-commit");
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("existing.py"), "old").unwrap();

        let transaction = OutputTransaction::begin(&output).unwrap();
        fs::write(transaction.stage_dir().join("existing.py"), "new").unwrap();
        fs::write(transaction.stage_dir().join("added.py"), "added").unwrap();
        transaction.commit().unwrap();

        assert_eq!(
            fs::read_to_string(output.join("existing.py")).unwrap(),
            "new"
        );
        assert_eq!(
            fs::read_to_string(output.join("added.py")).unwrap(),
            "added"
        );
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn output_transaction_preserves_unrelated_legacy_backup_directory() {
        let output = test_directory("transaction-unrelated-backup");
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("existing.js"), "original").unwrap();
        let parent = output.parent().unwrap();
        let leaf = output.file_name().unwrap().to_string_lossy();
        let backup = parent.join(format!(".{leaf}.dynwinrt-backup"));
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join("unrelated.txt"), "keep").unwrap();

        let transaction = OutputTransaction::begin(&output).unwrap();
        fs::write(transaction.stage_dir().join("existing.js"), "updated").unwrap();
        transaction.commit().unwrap();

        assert_eq!(
            fs::read_to_string(output.join("existing.js")).unwrap(),
            "updated"
        );
        assert_eq!(
            fs::read_to_string(backup.join("unrelated.txt")).unwrap(),
            "keep"
        );
        fs::remove_dir_all(output).unwrap();
        fs::remove_dir_all(backup).unwrap();
    }

    #[test]
    fn output_transaction_refuses_orphaned_nonce_artifacts() {
        let output = test_directory("transaction-orphan");
        fs::create_dir_all(&output).unwrap();
        let parent = output.parent().unwrap();
        let leaf = output.file_name().unwrap().to_string_lossy();
        let orphan = parent.join(format!(
            ".{}.dynwinrt-backup-orphan",
            leaf.to_ascii_uppercase()
        ));
        fs::create_dir_all(&orphan).unwrap();
        fs::write(orphan.join("unrelated.txt"), "keep").unwrap();

        let error = OutputTransaction::begin(&output)
            .err()
            .expect("orphaned nonce artifacts must fail closed");

        assert!(
            error.contains("Incomplete generated output transaction"),
            "{error}"
        );
        assert_eq!(
            fs::read_to_string(orphan.join("unrelated.txt")).unwrap(),
            "keep"
        );
        fs::remove_dir_all(output).unwrap();
        fs::remove_dir_all(orphan).unwrap();
    }

    #[test]
    fn output_transaction_excludes_concurrent_generation() {
        let output = test_directory("transaction-lock");
        fs::create_dir_all(&output).unwrap();
        let first = OutputTransaction::begin(&output).unwrap();

        let waiting_output = output.clone();
        let waiting = std::thread::spawn(move || {
            let transaction = OutputTransaction::begin(&waiting_output)?;
            drop(transaction);
            Ok::<_, String>(())
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !waiting.is_finished(),
            "a second transaction acquired the output lock concurrently"
        );
        drop(first);
        waiting
            .join()
            .unwrap()
            .expect("the waiting transaction must acquire the released lock");
        fs::remove_dir_all(output).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn owned_transaction_cleanup_preserves_marker_after_partial_failure() {
        use std::os::windows::fs::OpenOptionsExt;

        let output = test_directory("transaction-marker-preservation");
        fs::create_dir_all(&output).unwrap();
        let nonce = "marker-preservation";
        write_transaction_owner(&output, nonce).unwrap();
        fs::write(output.join("a-removable"), "remove first").unwrap();
        let blocked = output.join("b-blocked");
        fs::write(&blocked, "locked").unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&blocked)
            .unwrap();

        let error = remove_owned_transaction_dir(&output, nonce).unwrap_err();
        assert!(error.contains("b-blocked"), "{error}");
        assert!(!output.join("a-removable").exists());
        assert_eq!(
            fs::read_to_string(transaction_owner_path(&output)).unwrap(),
            nonce
        );

        drop(lock);
        remove_owned_transaction_dir(&output, nonce).unwrap();
        assert!(!output.exists());
    }

    #[test]
    fn output_transaction_recovers_owned_interrupted_publish() {
        let output = test_directory("transaction-owned-recovery");
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("state"), "old").unwrap();
        let transaction = OutputTransaction::begin(&output).unwrap();
        fs::write(transaction.stage_dir().join("state"), "new").unwrap();
        write_transaction_owner(&transaction.final_dir, &transaction.nonce).unwrap();
        fs::rename(&transaction.final_dir, &transaction.backup_dir).unwrap();
        drop(transaction);

        assert_eq!(fs::read_to_string(output.join("state")).unwrap(), "old");
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn output_transaction_recovers_process_exit_between_publication_renames() {
        let output = test_directory("transaction-process-exit-prepublish");
        let parent = output.parent().unwrap();
        let leaf = output.file_name().unwrap().to_string_lossy();
        let nonce = "prepublish-crash";
        let stage = parent.join(format!(".{leaf}.dynwinrt-stage-{nonce}"));
        let backup = parent.join(format!(".{leaf}.dynwinrt-backup-{nonce}"));

        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("state"), "old").unwrap();
        fs::create_dir_all(&stage).unwrap();
        fs::write(stage.join("state"), "new").unwrap();
        write_transaction_owner(&stage, nonce).unwrap();
        write_transaction_owner(&output, nonce).unwrap();
        fs::rename(&output, &backup).unwrap();

        let transaction = OutputTransaction::begin(&output).unwrap();
        assert_eq!(
            fs::read_to_string(transaction.stage_dir().join("state")).unwrap(),
            "old"
        );
        assert!(!stage.exists());
        assert!(!backup.exists());
        drop(transaction);
        assert_eq!(fs::read_to_string(output.join("state")).unwrap(), "old");
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn output_transaction_completes_process_exit_after_publication() {
        let output = test_directory("transaction-process-exit-postpublish");
        let parent = output.parent().unwrap();
        let leaf = output.file_name().unwrap().to_string_lossy();
        let nonce = "postpublish-crash";
        let backup = parent.join(format!(".{leaf}.dynwinrt-backup-{nonce}"));

        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("state"), "new").unwrap();
        write_transaction_owner(&output, nonce).unwrap();
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join("state"), "old").unwrap();
        write_transaction_owner(&backup, nonce).unwrap();

        let transaction = OutputTransaction::begin(&output).unwrap();
        assert_eq!(
            fs::read_to_string(transaction.stage_dir().join("state")).unwrap(),
            "new"
        );
        assert!(!backup.exists());
        drop(transaction);
        assert_eq!(fs::read_to_string(output.join("state")).unwrap(), "new");
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn retained_links_reject_stage_manifest_and_case_conflicts_without_mutation() {
        let output = test_directory("retained-link-conflicts");
        let stage = output.join("stage");
        fs::create_dir_all(stage.join("com")).unwrap();
        fs::write(stage.join("com").join("index.js"), "managed").unwrap();
        let before = fs::read(stage.join("com").join("index.js")).unwrap();
        let stage_conflict = RetainedLink {
            relative_path: PathBuf::from("COM").join("INDEX.js"),
            display_path: "COM/INDEX.js".into(),
            windows_key: com::windows_relative_path_key("COM/INDEX.js").unwrap(),
        };
        assert!(
            validate_retained_links(&stage, std::slice::from_ref(&stage_conflict))
                .unwrap_err()
                .contains("generated stage path")
        );
        assert_eq!(
            fs::read(stage.join("com").join("index.js")).unwrap(),
            before
        );

        let manifest = ComGenerationManifest {
            version: 1,
            roots: BTreeMap::from([(
                "Tests.IRoot".into(),
                BTreeSet::from(["unsafe/missing.js".into()]),
            )]),
        };
        fs::write(
            stage.join("com").join(COM_MANIFEST_FILE),
            serde_json::to_string(&manifest).unwrap(),
        )
        .unwrap();
        let manifest_conflict = RetainedLink {
            relative_path: PathBuf::from("com").join("unsafe").join("missing.js"),
            display_path: "com/unsafe/missing.js".into(),
            windows_key: com::windows_relative_path_key("com/unsafe/missing.js").unwrap(),
        };
        assert!(
            validate_retained_links(&stage, std::slice::from_ref(&manifest_conflict))
                .unwrap_err()
                .contains("manifest-owned path")
        );

        let case_first = RetainedLink {
            relative_path: PathBuf::from("other").join("Link"),
            display_path: "other/Link".into(),
            windows_key: com::windows_relative_path_key("other/Link").unwrap(),
        };
        let case_alias = RetainedLink {
            relative_path: PathBuf::from("OTHER").join("link"),
            display_path: "OTHER/link".into(),
            windows_key: case_first.windows_key.clone(),
        };
        assert!(
            validate_retained_links(&stage, &[case_first, case_alias])
                .unwrap_err()
                .contains("case-insensitive Windows path")
        );
        remove_path_no_follow(&output).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn output_transaction_rejects_linked_root() {
        use std::os::windows::fs::symlink_dir;

        let output = test_directory("transaction-linked-root");
        let target = test_directory("transaction-linked-root-target");
        fs::create_dir_all(&target).unwrap();
        if let Err(error) = symlink_dir(&target, &output) {
            eprintln!("Skipping transaction link test: {error}");
            fs::remove_dir_all(target).unwrap();
            return;
        }
        let error = OutputTransaction::begin(&output)
            .err()
            .expect("a linked transaction root must be rejected");
        assert!(error.contains("linked directory"), "{error}");
        fs::remove_dir(&output).unwrap();
        fs::remove_dir_all(target).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn output_transaction_preserves_available_file_and_directory_symlinks() {
        use std::os::windows::fs::{symlink_dir, symlink_file};

        let root = test_directory("retained-symlinks");
        let output = root.join("output");
        let external = root.join("external");
        fs::create_dir_all(&output).unwrap();
        fs::create_dir_all(&external).unwrap();
        let external_file = external.join("file.txt");
        let external_sentinel = external.join("sentinel.txt");
        fs::write(&external_file, "file-target").unwrap();
        fs::write(&external_sentinel, "sentinel").unwrap();
        let file_link = output.join("file-link");
        let directory_link = output.join("directory-link");

        if let Err(error) = symlink_file(&external_file, &file_link) {
            eprintln!("Skipping file/directory symlink transaction test: {error}");
            remove_path_no_follow(&root).unwrap();
            return;
        }
        if let Err(error) = symlink_dir(&external, &directory_link) {
            eprintln!("Directory symlink unavailable; file symlink remains covered: {error}");
        }

        let file_target = fs::read_link(&file_link).unwrap();
        let directory_target = fs::read_link(&directory_link).ok();
        let transaction = OutputTransaction::begin(&output).unwrap();
        fs::write(transaction.stage_dir().join("generated.txt"), "generated").unwrap();
        transaction.commit().unwrap();

        assert_eq!(fs::read_link(&file_link).unwrap(), file_target);
        if let Some(directory_target) = &directory_target {
            assert_eq!(fs::read_link(&directory_link).unwrap(), *directory_target);
        }
        assert_eq!(fs::read_to_string(&external_file).unwrap(), "file-target");
        assert_eq!(fs::read_to_string(&external_sentinel).unwrap(), "sentinel");
        assert_eq!(
            fs::read_to_string(output.join("generated.txt")).unwrap(),
            "generated"
        );

        let interrupted = OutputTransaction::begin(&output).unwrap();
        write_transaction_owner(&interrupted.final_dir, &interrupted.nonce).unwrap();
        fs::rename(&interrupted.final_dir, &interrupted.backup_dir).unwrap();
        let mut moved = Vec::new();
        move_retained_links(
            &interrupted.backup_dir,
            &interrupted.stage_dir,
            &interrupted.retained_links,
            &mut moved,
        )
        .unwrap();
        drop(interrupted);
        assert_eq!(fs::read_link(&file_link).unwrap(), file_target);
        if let Some(directory_target) = &directory_target {
            assert_eq!(fs::read_link(&directory_link).unwrap(), *directory_target);
        }

        remove_path_no_follow(&output).unwrap();
        assert_eq!(fs::read_to_string(&external_sentinel).unwrap(), "sentinel");
        remove_path_no_follow(&root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn terminal_link_rollback_failure_preserves_recoverable_residue() {
        use std::os::windows::fs::symlink_file;

        let root = test_directory("retained-link-terminal-rollback");
        let output = root.join("output");
        let external = root.join("external");
        fs::create_dir_all(&output).unwrap();
        fs::create_dir_all(&external).unwrap();
        let targets = [external.join("a.txt"), external.join("b.txt")];
        for (index, target) in targets.iter().enumerate() {
            fs::write(target, format!("target-{index}")).unwrap();
            if let Err(error) = symlink_file(target, output.join(format!("link-{index}"))) {
                eprintln!("Skipping terminal link rollback test: {error}");
                remove_path_no_follow(&root).unwrap();
                return;
            }
        }

        let transaction = OutputTransaction::begin(&output).unwrap();
        assert_eq!(transaction.retained_links.len(), 2);
        write_transaction_owner(&transaction.final_dir, &transaction.nonce).unwrap();
        rename_transaction_path(&transaction.final_dir, &transaction.backup_dir).unwrap();
        let mut moved = Vec::new();
        move_retained_links(
            &transaction.backup_dir,
            &transaction.stage_dir,
            &transaction.retained_links,
            &mut moved,
        )
        .unwrap();
        assert_eq!(moved.len(), 2);
        let stranded = transaction.stage_dir.join(&moved[0]);
        let stage = transaction.stage_dir.clone();
        let backup = transaction.backup_dir.clone();
        INJECTED_RENAME_FAILURE_SOURCE.with(|path| *path.borrow_mut() = Some(stranded));

        let error =
            rollback_retained_links(&transaction.stage_dir, &transaction.backup_dir, &moved)
                .unwrap_err();
        assert!(error.contains("injected terminal transaction rename failure"));
        drop(transaction);
        assert!(stage.is_dir());
        assert!(backup.is_dir());
        assert!(!output.exists());
        INJECTED_RENAME_FAILURE_SOURCE.with(|path| *path.borrow_mut() = None);

        let recovered = OutputTransaction::begin(&output).unwrap();
        for (index, target) in targets.iter().enumerate() {
            assert_eq!(
                fs::read_link(output.join(format!("link-{index}"))).unwrap(),
                *target
            );
        }
        drop(recovered);
        assert!(!stage.exists());
        assert!(!backup.exists());
        remove_path_no_follow(&root).unwrap();
    }

    #[test]
    fn python_generation_emits_shared_runtime_and_typing_support() {
        let output = test_directory("python-shared-support");
        let package = python_output_layout(&output).unwrap().package_root();
        fs::create_dir_all(&output).unwrap();
        let context = python::PythonProjectionContext::packaged([]).unwrap();

        generate_py_files(&context, &output, &[], &[], &[], &[], &HashSet::new(), true).unwrap();

        assert!(package.join("_runtime.py").is_file());
        assert!(package.join("_runtime.pyi").is_file());
        assert!(package.join("_typing.pyi").is_file());
        assert!(package.join("py.typed").is_file());
        let files = collect_generated_python_files(&output, false, true).unwrap();
        let prefix = python_output_layout(&output).unwrap().package_prefix();
        for file in ["_runtime.py", "_runtime.pyi", "_typing.pyi", "py.typed"] {
            assert!(files.contains(&prefix.join(file)), "{file}");
        }
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn python_generation_uses_one_canonical_struct_module() {
        let output = test_directory("python-canonical-struct");
        let package = python_output_layout(&output).unwrap().package_root();
        fs::create_dir_all(&output).unwrap();
        let point = TypeMeta::Struct {
            namespace: "Windows.Foundation".into(),
            name: "Point".into(),
            fields: vec![
                dynwinrt_codegen::types::FieldMeta {
                    name: "X".into(),
                    typ: TypeMeta::F32,
                },
                dynwinrt_codegen::types::FieldMeta {
                    name: "Y".into(),
                    typ: TypeMeta::F32,
                },
            ],
        };
        let interface = meta::InterfaceMeta {
            name: "IWidget".into(),
            namespace: "Contoso".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
            methods: vec![meta::MethodMeta {
                name: "SetPoint".into(),
                raw_name: "SetPoint".into(),
                params: vec![meta::ParamMeta {
                    name: "value".into(),
                    typ: point,
                    direction: meta::ParamDirection::In,
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let class = meta::ClassMeta {
            name: "Widget".into(),
            namespace: "Contoso".into(),
            full_name: "Contoso.Widget".into(),
            default_interface: Some(interface),
            ..Default::default()
        };
        let context =
            python_generation_context("", std::slice::from_ref(&class), &[], &[], &[], &[])
                .unwrap();
        generate_py_files(
            &context,
            &output,
            std::slice::from_ref(&class),
            &[],
            &[],
            &[],
            &HashSet::new(),
            true,
        )
        .unwrap();

        let class_py = fs::read_to_string(package.join("contoso__widget.py")).unwrap();
        let class_pyi = fs::read_to_string(package.join("contoso__widget.pyi")).unwrap();
        let struct_py = fs::read_to_string(package.join("windows__foundation__point.py")).unwrap();
        assert!(class_py.contains("from .windows__foundation__point import Point"));
        assert!(class_pyi.contains("from .windows__foundation__point import Point"));
        assert!(!class_py.contains("\nclass Point:"));
        assert!(!class_pyi.contains("\nclass Point:"));
        assert!(struct_py.contains("\nclass Point:"));

        write_python_package_indexes(
            &output,
            std::slice::from_ref(&class),
            &[],
            &[],
            &HashSet::new(),
            true,
            false,
        )
        .unwrap();
        let point_facade = fs::read_to_string(package.join("windows/foundation/point.py")).unwrap();
        assert!(point_facade.contains("Point.__module__ = __name__"));
        assert!(point_facade.contains("Point_TYPE"));
        assert!(point_facade.contains("pack_point"));
        assert!(point_facade.contains("unpack_point"));
        let point_stub = fs::read_to_string(package.join("windows/foundation/point.pyi")).unwrap();
        assert!(point_stub.contains("Point_TYPE as Point_TYPE"));
        assert!(point_stub.contains("pack_point as pack_point"));
        assert!(point_stub.contains("unpack_point as unpack_point"));
        let foundation_index =
            fs::read_to_string(package.join("windows/foundation/__init__.py")).unwrap();
        assert!(foundation_index.contains("def __getattr__(name):"));
        assert!(!foundation_index.contains("from .point import"));
        assert!(foundation_index.contains("\"Point\": (\".point\", \"Point\")"));
        assert!(!foundation_index.contains("Point_TYPE"));
        let root_index = fs::read_to_string(package.join("__init__.py")).unwrap();
        assert!(root_index.contains("\"Point\": (\".windows.foundation.point\", \"Point\")"));
        assert!(root_index.contains("\"Widget\": (\".contoso.widget\", \"Widget\")"));
        assert!(!root_index.contains("windows__foundation__point"));
        assert!(
            !fs::read_to_string(package.join("contoso/widget.py"))
                .unwrap()
                .contains("Point")
        );
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn python_generation_rejects_consumer_struct_symbol_collisions() {
        let point = |namespace: &str| TypeMeta::Struct {
            namespace: namespace.into(),
            name: "Point".into(),
            fields: vec![dynwinrt_codegen::types::FieldMeta {
                name: "Value".into(),
                typ: TypeMeta::I32,
            }],
        };
        let class = meta::ClassMeta {
            name: "Widget".into(),
            namespace: "Contoso".into(),
            full_name: "Contoso.Widget".into(),
            default_interface: Some(meta::InterfaceMeta {
                name: "IWidget".into(),
                namespace: "Contoso".into(),
                iid: "11111111-1111-1111-1111-111111111111".into(),
                methods: vec![meta::MethodMeta {
                    name: "Transform".into(),
                    raw_name: "Transform".into(),
                    params: vec![
                        meta::ParamMeta {
                            name: "source".into(),
                            typ: point("Contoso.Geometry"),
                            direction: meta::ParamDirection::In,
                        },
                        meta::ParamMeta {
                            name: "target".into(),
                            typ: point("Fabrikam.Geometry"),
                            direction: meta::ParamDirection::In,
                        },
                    ],
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };

        let output_dir = test_directory("python-struct-symbol-collision");
        let error = generate_for_types(
            "",
            &output_dir,
            &output_dir,
            vec![class],
            Vec::new(),
            Vec::new(),
            true,
            "py",
            "@microsoft/dynwinrt",
            true,
            &DocTable::default(),
            &[],
        )
        .unwrap_err();
        assert!(error.contains("Contoso.Widget"));
        assert!(error.contains("Contoso.Geometry.Point"));
        assert!(error.contains("Fabrikam.Geometry.Point"));
        assert!(error.contains("_pack_point"));
    }

    #[test]
    fn incremental_python_generation_reuses_existing_module_layout() {
        let existing = [TypeIdentity::named(
            TypeIdentityKind::Interface,
            "Windows.Foundation.Collections",
            "IIterable_IKeyValuePair_Object_Object",
        )];
        let context = python_generation_context("", &[], &[], &[], &[], &existing).unwrap();

        assert_eq!(
            context.implementation_module(&existing[0]),
            "windows__foundation__collections__i_ite_a890e3f1d2aa4c5f"
        );
    }

    #[test]
    fn python_generation_layout_and_inventory_include_shared_interfaces() {
        let output = test_directory("python-shared-interface-layout");
        fs::create_dir_all(&output).unwrap();
        let shared = [meta::InterfaceMeta {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IIterable_IKeyValuePair_Object_Object".into(),
            ..Default::default()
        }];

        let context = python_generation_context("", &[], &[], &[], &shared, &[]).unwrap();
        assert_eq!(
            context.implementation_module_for_interface(&shared[0]),
            "windows__foundation__collections__i_ite_a890e3f1d2aa4c5f"
        );

        write_python_type_inventory(&output, &[]).unwrap();
        record_python_supplemental_types(&output, &shared).unwrap();
        let inventory = read_python_type_inventory(&output).unwrap();
        assert!(
            inventory
                .iter()
                .any(|typ| typ.identity == shared[0].type_identity())
        );
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn dropped_output_transaction_preserves_existing_output() {
        let output = test_directory("transaction-drop");
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("existing.py"), "old").unwrap();

        {
            let transaction = OutputTransaction::begin(&output).unwrap();
            fs::write(transaction.stage_dir().join("existing.py"), "new").unwrap();
        }

        assert_eq!(
            fs::read_to_string(output.join("existing.py")).unwrap(),
            "old"
        );
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn python_package_names_are_normalized() {
        assert_eq!(normalize_python_package_name("My Bindings"), "my_bindings");
        assert_eq!(normalize_python_package_name("123"), "_123");
    }

    #[test]
    fn python_manifest_writes_zero_dep_backend_and_ignores_user_directories() {
        let output = test_directory("python-zero-dep-backend");
        fs::create_dir_all(&output).unwrap();
        fs::write(
            output.join("generated.py"),
            format!("{GENERATED_PYTHON_HEADER}VALUE = True\n"),
        )
        .unwrap();
        let cached = output
            .join(".venv")
            .join("Lib")
            .join("site-packages")
            .join("generated_bindings");
        fs::create_dir_all(&cached).unwrap();
        fs::write(
            cached.join("legacy.py"),
            format!("{GENERATED_PYTHON_HEADER}VALUE = True\n"),
        )
        .unwrap();

        write_python_package_manifest(&output, &output).unwrap();
        write_python_generated_inventory(&output, true).unwrap();
        let backend = fs::read_to_string(output.join("_dynwinrt_build.py")).unwrap();
        assert!(backend.contains("def build_wheel("));
        assert!(backend.contains("def build_editable("));
        assert!(!output.join("setup.cfg").exists());
        let inventory = fs::read_to_string(output.join(PYTHON_GENERATED_INVENTORY)).unwrap();
        assert!(inventory.lines().any(|line| line == "_dynwinrt_build.py"));
        assert!(inventory.lines().any(|line| line == "pyproject.toml"));
        assert!(!inventory.contains(".venv"));
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn python_producer_version_compares_complete_preview_versions() {
        let output = test_directory("python-preview-producer");
        fs::create_dir_all(&output).unwrap();
        let preview = "0.1.0-preview.21";
        fs::write(
            output.join(PYTHON_GENERATOR_METADATA),
            format!(r#"{{"generator_version":"{preview}","layout":{{"version":1,"import_name":"bindings"}}}}"#),
        )
        .unwrap();
        validate_python_generator_version_against(&output, preview).unwrap();
        for other in ["0.1.0", "0.1.0-preview.20", "0.1.0-preview.22"] {
            let error = validate_python_generator_version_against(&output, other).unwrap_err();
            assert!(error.contains(preview), "{error}");
            assert!(error.contains(other), "{error}");
            assert!(
                error.contains("regenerate the entire bindings selection"),
                "{error}"
            );
        }
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn python_producer_preflight_preserves_incompatible_interrupted_output() {
        let output = test_directory("python-incompatible-interrupted");
        let leaf = output.file_name().unwrap().to_str().unwrap();
        let parent = output.parent().unwrap();
        let nonce = "incompatible-producer";
        let backup = parent.join(format!(".{leaf}.dynwinrt-backup-{nonce}"));
        let stage = parent.join(format!(".{leaf}.dynwinrt-stage-{nonce}"));
        for directory in [&backup, &stage] {
            fs::create_dir_all(directory).unwrap();
            write_transaction_owner(directory, nonce).unwrap();
        }
        fs::write(
            backup.join(PYTHON_GENERATOR_METADATA),
            r#"{"generator_version":"0.0.1"}"#,
        )
        .unwrap();
        fs::write(backup.join("old.py"), GENERATED_PYTHON_HEADER).unwrap();
        let error = match OutputTransaction::begin_with_preflight(
            &output,
            validate_python_generator_version,
        ) {
            Ok(_) => panic!("incompatible backup must not be restored or changed"),
            Err(error) => error,
        };
        assert!(error.contains("does not match current producer"), "{error}");
        assert!(!output.exists());
        assert!(backup.join("old.py").exists());
        validate_transaction_owner(&backup, nonce).unwrap();
        validate_transaction_owner(&stage, nonce).unwrap();
        remove_owned_transaction_dir(&backup, nonce).unwrap();
        remove_owned_transaction_dir(&stage, nonce).unwrap();
    }

    #[test]
    fn stale_cleanup_removes_only_inventory_files() {
        let output = test_directory("stale-cleanup");
        fs::create_dir_all(output.join("old_namespace")).unwrap();
        fs::write(
            output.join("old.py"),
            format!("{GENERATED_PYTHON_HEADER}OLD = True\n"),
        )
        .unwrap();
        fs::write(
            output.join("old_namespace").join("__init__.py"),
            GENERATED_PYTHON_HEADER,
        )
        .unwrap();
        fs::write(output.join("manual.py"), "MANUAL = True\n").unwrap();
        fs::write(
            output.join(PYTHON_GENERATED_INVENTORY),
            "old.py\nold_namespace\\__init__.py\n",
        )
        .unwrap();

        clean_python_generated_output(&output).unwrap();

        assert!(!output.join("old.py").exists());
        assert!(!output.join("old_namespace").exists());
        assert!(output.join("manual.py").exists());
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn python_output_transaction_preserves_user_directories() {
        let output = test_directory("python-packaging-artifacts");
        let user_directories = [
            PathBuf::from("build").join("lib"),
            PathBuf::from("dist"),
            PathBuf::from("venv"),
            PathBuf::from(".venv"),
            PathBuf::from("env"),
            PathBuf::from(".tox"),
            PathBuf::from(".nox"),
            PathBuf::from("__pycache__"),
            PathBuf::from("generated_bindings.egg-info"),
            PathBuf::from("generated_bindings.dist-info"),
        ];
        fs::create_dir_all(&output).unwrap();
        for relative in &user_directories {
            fs::create_dir_all(output.join(relative)).unwrap();
            fs::write(output.join(relative).join("cached.py"), "cached\n").unwrap();
        }
        fs::write(output.join("existing.py"), "existing\n").unwrap();

        let transaction = OutputTransaction::begin(&output).unwrap();
        assert!(transaction.stage_dir().join("existing.py").exists());
        for relative in &user_directories {
            assert!(
                transaction
                    .stage_dir()
                    .join(relative)
                    .join("cached.py")
                    .exists()
            );
        }
        transaction.commit().unwrap();

        for relative in &user_directories {
            assert!(output.join(relative).join("cached.py").exists());
        }
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn manual_python_manifest_is_not_overwritten() {
        let output = test_directory("manual-manifest");
        fs::create_dir_all(&output).unwrap();
        fs::write(
            output.join("pyproject.toml"),
            "[project]\nname = \"manual\"\n",
        )
        .unwrap();

        let error = write_python_package_manifest(&output, &output)
            .expect_err("manual manifest must be preserved");

        assert!(error.contains("Refusing to overwrite"));
        assert!(
            fs::read_to_string(output.join("pyproject.toml"))
                .unwrap()
                .contains("name = \"manual\"")
        );
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn manual_python_build_backend_is_not_overwritten() {
        let output = test_directory("manual-build-backend");
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("_dynwinrt_build.py"), "# manual backend\n").unwrap();

        let error = write_python_package_manifest(&output, &output)
            .expect_err("manual build backend must be preserved");

        assert!(error.contains("Refusing to overwrite"));
        assert!(
            fs::read_to_string(output.join("_dynwinrt_build.py"))
                .unwrap()
                .contains("# manual backend")
        );
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn no_pyi_cleanup_preserves_manual_stubs() {
        let output = test_directory("stub-cleanup");
        fs::create_dir_all(&output).unwrap();
        fs::write(
            output.join("generated.pyi"),
            format!("{GENERATED_PYTHON_HEADER}class Generated: ...\n"),
        )
        .unwrap();
        fs::write(output.join("manual.pyi"), "class Manual: ...\n").unwrap();

        remove_all_generated_python_stubs(&output).unwrap();

        assert!(!output.join("generated.pyi").exists());
        assert!(output.join("manual.pyi").exists());
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn type_facades_keep_abi_symbols_while_public_indexes_export_types_only() {
        let output = test_directory("stub-reexports");
        let package = python_output_layout(&output).unwrap().package_root();
        fs::create_dir_all(&output).unwrap();
        let interface = meta::InterfaceMeta {
            name: "IWidget".into(),
            namespace: "Contoso.Foundation".into(),
            iid: "00000000-0000-0000-c000-000000000046".into(),
            ..Default::default()
        };

        write_python_package_indexes(
            &output,
            &[],
            std::slice::from_ref(&interface),
            &[],
            &HashSet::new(),
            true,
            false,
        )
        .unwrap();

        let facade = fs::read_to_string(
            package
                .join("contoso")
                .join("foundation")
                .join("i_widget.pyi"),
        )
        .unwrap();
        assert!(facade.contains("IID_IWidget as IID_IWidget"));
        assert!(facade.contains("IWidget as IWidget"));
        let root_runtime = fs::read_to_string(package.join("__init__.py")).unwrap();
        assert!(root_runtime.contains("def __getattr__(name):"));
        assert!(
            root_runtime.contains("\"IWidget\": (\".contoso.foundation.i_widget\", \"IWidget\")")
        );
        assert!(!root_runtime.contains("contoso__foundation__i_widget"));
        let root_stub = fs::read_to_string(package.join("__init__.pyi")).unwrap();
        assert!(root_stub.contains("from .contoso.foundation.i_widget import IWidget as IWidget"));
        assert!(!root_stub.contains("IID_IWidget"));
        let namespace_stub =
            fs::read_to_string(package.join("contoso/foundation/__init__.pyi")).unwrap();
        assert!(namespace_stub.contains("from .i_widget import IWidget as IWidget"));
        assert!(!namespace_stub.contains("IID_IWidget"));
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn root_suppression_preserves_unique_exports_from_same_module() {
        let existing = format!(
            "{GENERATED_PYTHON_HEADER}from .contoso__resource_manager import ResourceManager, Point, pack_point  # noqa: F401\n"
        );
        let suppressed = HashSet::from(["ResourceManager".to_string()]);

        let merged = merge_python_indexes(&existing, GENERATED_PYTHON_HEADER, &suppressed);

        assert!(!merged.contains("ResourceManager"));
        assert!(merged.contains("Point, pack_point  # noqa: F401"));
    }

    #[test]
    fn root_merge_deduplicates_shared_struct_exports() {
        let existing = format!(
            "{GENERATED_PYTHON_HEADER}from .contoso__first import First, EventRegistrationToken, pack_event_registration_token\n"
        );
        let generated = format!(
            "{GENERATED_PYTHON_HEADER}from .contoso__second import Second, EventRegistrationToken, pack_event_registration_token, TextSegment\n"
        );

        let merged = merge_python_indexes(&existing, &generated, &HashSet::new());

        assert!(merged.contains("from .contoso__first import First"));
        assert!(merged.contains(
            "from .contoso__second import Second, EventRegistrationToken, pack_event_registration_token, TextSegment"
        ));
        assert_eq!(merged.matches("EventRegistrationToken").count(), 1);
        assert_eq!(merged.matches("pack_event_registration_token").count(), 1);
    }

    #[test]
    fn lazy_root_merge_migrates_eager_indexes_and_appends_exports() {
        let existing =
            format!("{GENERATED_PYTHON_HEADER}from .contoso__first import First, Shared\n");
        let generated =
            format!("{GENERATED_PYTHON_HEADER}from .contoso__second import Second, Shared\n");

        let merged = merge_python_lazy_root_indexes(&existing, &generated, &HashSet::new());

        assert!(merged.contains("from importlib import import_module as _import_module"));
        assert!(merged.contains("\"First\": (\".contoso__first\", \"First\")"));
        assert!(merged.contains("\"Second\": (\".contoso__second\", \"Second\")"));
        assert!(merged.contains("\"Shared\": (\".contoso__second\", \"Shared\")"));
        assert_eq!(merged.matches("\"Shared\": (").count(), 1);
        assert!(!merged.contains("from .contoso__first import"));
        assert!(merged.contains("def __getattr__(name):"));
        assert!(merged.contains("def __dir__():"));

        let appended = merge_python_lazy_root_indexes(
            &merged,
            &format!("{GENERATED_PYTHON_HEADER}from .contoso__third import Third\n"),
            &HashSet::from(["Second".to_string()]),
        );
        assert!(appended.contains("\"First\": (\".contoso__first\", \"First\")"));
        assert!(appended.contains("\"Third\": (\".contoso__third\", \"Third\")"));
        assert!(!appended.contains("\"Second\": ("));
    }

    #[test]
    fn python_root_replacement_removes_empty_owners_and_previous_source_paths() {
        type Merge = fn(&str, &str, &HashSet<String>, &HashSet<String>) -> String;
        for merge in [
            merge_python_lazy_root_indexes_replacing as Merge,
            merge_python_indexes_replacing as Merge,
        ] {
            let prior = format!(
                "{GENERATED_PYTHON_HEADER}\
from .old.facade import IWidget as IWidget\n\
from .old__canonical import IWidgetHandlers as OldHandlers\n\
from .third.facade import IWidgetHandlers as IWidgetHandlers, Stable as PublicStable\n"
            );
            let owned = HashSet::from([
                ".old.facade".to_string(),
                ".old__canonical".to_string(),
                ".new.facade".to_string(),
            ]);
            let existing = merge(
                GENERATED_PYTHON_HEADER,
                &prior,
                &HashSet::new(),
                &HashSet::new(),
            );
            for replacement in [
                GENERATED_PYTHON_HEADER.to_string(),
                format!(
                    "{GENERATED_PYTHON_HEADER}from .new.facade import NewWidget as NewWidget\n"
                ),
            ] {
                let merged = merge(&existing, &replacement, &HashSet::new(), &owned);
                let mut exports = BTreeMap::new();
                collect_python_root_exports(&merged, &HashSet::new(), &mut exports);
                assert!(!exports.contains_key("IWidget"));
                assert!(!exports.contains_key("OldHandlers"));
                assert_eq!(
                    exports["IWidgetHandlers"],
                    (".third.facade".into(), "IWidgetHandlers".into())
                );
                assert_eq!(
                    exports["PublicStable"],
                    (".third.facade".into(), "Stable".into())
                );
                assert_eq!(
                    exports.contains_key("NewWidget"),
                    replacement.contains("NewWidget")
                );
                assert_eq!(
                    merged,
                    merge(&merged, &replacement, &HashSet::new(), &owned)
                );
            }
        }
    }

    #[test]
    fn generated_inventory_does_not_claim_nested_manual_metadata() {
        let output = test_directory("manual-metadata");
        let nested = output.join("manual_package");
        let namespace = output.join("windows").join("foundation");
        let cached = output
            .join("venv")
            .join("Lib")
            .join("site-packages")
            .join("generated_bindings");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&namespace).unwrap();
        fs::create_dir_all(&cached).unwrap();
        fs::write(
            nested.join("pyproject.toml"),
            "[project]\nname = \"manual\"\n",
        )
        .unwrap();
        fs::write(nested.join("py.typed"), "").unwrap();
        fs::write(
            output.join("windows").join("__init__.py"),
            GENERATED_PYTHON_HEADER,
        )
        .unwrap();
        fs::write(namespace.join("__init__.py"), GENERATED_PYTHON_HEADER).unwrap();
        fs::write(
            namespace.join("uri.py"),
            format!("{GENERATED_PYTHON_HEADER}class Uri: ...\n"),
        )
        .unwrap();
        fs::write(cached.join("__init__.py"), GENERATED_PYTHON_HEADER).unwrap();
        fs::write(
            cached.join("legacy.py"),
            format!("{GENERATED_PYTHON_HEADER}class Legacy: ...\n"),
        )
        .unwrap();
        fs::write(
            output.join("generated.py"),
            format!("{GENERATED_PYTHON_HEADER}VALUE = True\n"),
        )
        .unwrap();

        write_python_generated_inventory(&output, false).unwrap();
        let inventory = fs::read_to_string(output.join(PYTHON_GENERATED_INVENTORY)).unwrap();

        assert!(inventory.contains("generated.py"));
        assert!(
            inventory
                .lines()
                .map(Path::new)
                .any(|path| path == Path::new("windows").join("foundation").join("uri.py"))
        );
        assert!(!inventory.contains("venv"));
        assert!(!inventory.contains("pyproject.toml"));
        assert!(!inventory.contains("py.typed"));

        let polluted_inventory = [
            PathBuf::from("generated.py"),
            PathBuf::from("windows").join("__init__.py"),
            PathBuf::from("windows")
                .join("foundation")
                .join("__init__.py"),
            PathBuf::from("windows").join("foundation").join("uri.py"),
            PathBuf::from("venv")
                .join("Lib")
                .join("site-packages")
                .join("generated_bindings")
                .join("__init__.py"),
            PathBuf::from("venv")
                .join("Lib")
                .join("site-packages")
                .join("generated_bindings")
                .join("legacy.py"),
        ];
        fs::write(
            output.join(PYTHON_GENERATED_INVENTORY),
            format!(
                "{}\n",
                polluted_inventory
                    .iter()
                    .map(|path| path.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
        )
        .unwrap();
        clean_python_generated_output(&output).unwrap();
        assert!(!output.join("generated.py").exists());
        assert!(!output.join("windows").exists());
        assert!(cached.join("__init__.py").exists());
        assert!(cached.join("legacy.py").exists());
        assert!(nested.join("pyproject.toml").exists());
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn validate_retained_links_validates_com_manifest_without_retained_links() {
        let stage = test_directory("validate-com-manifest-no-links");
        let com_dir = stage.join("com");
        fs::create_dir_all(&com_dir).unwrap();
        let manifest = ComGenerationManifest {
            version: COM_MANIFEST_VERSION,
            roots: BTreeMap::from([(
                "Windows.Win32.UI.Shell.IShellLinkW".to_string(),
                BTreeSet::from(["placeholder.".to_string()]),
            )]),
        };
        fs::write(
            com_dir.join(COM_MANIFEST_FILE),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let error = validate_retained_links(&stage, &[])
            .expect_err("invalid COM manifest entry must fail closed even without retained links");
        assert!(
            error.contains("placeholder.") || error.contains("trailing"),
            "{error}"
        );
        fs::remove_dir_all(stage).unwrap();
    }

    #[test]
    fn python_inventory_rejects_invalid_utf8_in_retained_generated_file() {
        let output = test_directory("retained-invalid-utf8");
        let layout = PythonOutputLayout::new(&output, &output).unwrap();
        let pkg = layout.package_root();
        fs::create_dir_all(&pkg).unwrap();
        write_python_layout_metadata(&layout).unwrap();
        fs::write(pkg.join("__init__.py"), GENERATED_PYTHON_HEADER).unwrap();
        let mut corrupt = GENERATED_PYTHON_HEADER.as_bytes().to_vec();
        corrupt.extend_from_slice(b"class Uri:\n    # ");
        corrupt.push(0xFF);
        corrupt.push(b'\n');
        fs::write(pkg.join("windows__foundation__uri.py"), corrupt).unwrap();

        let error = write_python_generated_inventory(&output, true)
            .expect_err("retained generated file with invalid UTF-8 must fail closed");
        assert!(error.contains("windows__foundation__uri.py"), "{error}");
        fs::remove_dir_all(output).unwrap();
    }
}
