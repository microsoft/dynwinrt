// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

macro_rules! progress {
    ($($arg:tt)*) => {
        if crate::receipt::JSON_STDOUT.load(std::sync::atomic::Ordering::Relaxed) {
            eprintln!($($arg)*);
        } else {
            println!($($arg)*);
        }
    };
}

mod com_output_js;
mod com_output_py;
mod native_dll_output;
mod output_tx;
mod python_output_paths;
mod python_wheel;
mod receipt;
mod skill;
mod win32_census;
mod win32_output;
mod win32_output_py;
mod winappsdk_output;

use com_output_js::*;
use output_tx::*;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::time::Duration;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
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

#[derive(Clone, Copy)]
enum PackageTarget {
    Workspace,
    NpmJs,
    PypiPy,
}

impl PackageTarget {
    fn current() -> Self {
        if cfg!(feature = "package-py") {
            Self::PypiPy
        } else if std::env::var("DYNWINRT_CODEGEN_PACKAGE_TARGET").as_deref() == Ok("npm-js") {
            Self::NpmJs
        } else {
            Self::Workspace
        }
    }

    fn default_lang(&self) -> &'static str {
        match self {
            Self::Workspace | Self::NpmJs => "js",
            Self::PypiPy => "py",
        }
    }

    fn validate_lang(&self, lang: &str) -> Result<(), String> {
        match (self, lang) {
            (Self::NpmJs, "py") => Err(
                "The npm package supports only JavaScript/TypeScript. For --lang py, install \
                 dynwinrt-codegen from PyPI: pip install dynwinrt-codegen"
                    .into(),
            ),
            (Self::PypiPy, "js") => Err(
                "The PyPI package supports only Python. For --lang js, install the npm package: \
                 npm install -D @microsoft/dynwinrt-codegen"
                    .into(),
            ),
            (_, "js" | "py") => Ok(()),
            _ => Err(format!("Invalid --spec lang `{lang}`; expected js or py")),
        }
    }

    fn resolve_lang(&self, lang: Option<String>) -> Result<String, String> {
        let lang = lang.unwrap_or_else(|| self.default_lang().into());
        self.validate_lang(&lang)?;
        Ok(lang)
    }

    fn lang_help(&self) -> String {
        let languages = match self {
            Self::Workspace => "js or py",
            Self::NpmJs => "JavaScript/TypeScript only",
            Self::PypiPy => "Python only",
        };
        format!(
            "Target language ({languages}) [default: {}]",
            self.default_lang()
        )
    }
}

#[cfg(feature = "package-py")]
fn cli_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(not(feature = "package-py"))]
fn cli_version() -> &'static str {
    static VERSION: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        std::env::var("DYNWINRT_CODEGEN_NPM_VERSION")
            .ok()
            .filter(|version| !version.is_empty())
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").into())
    });
    &VERSION
}

#[derive(Parser)]
#[command(name = "dynwinrt-codegen", version = cli_version())]
#[command(about = "Generate typed language bindings from Windows metadata (.winmd) files")]
#[command(
    long_about = "dynwinrt-codegen reads .winmd metadata and generates typed bindings\n\
    for dynamic Windows API invocation. JavaScript and TypeScript output uses\n\
    @microsoft/dynwinrt; Python output uses dynwinrt. Both targets support\n\
    Classic COM interfaces and flat Win32 exports from Windows.Win32.winmd.\n\n\
    It auto-detects Windows SDK metadata and discovers sibling .winmd files\n\
    in the same directory, so you typically only need to point at one file."
)]
#[command(after_help = "\x1b[1mExamples:\x1b[0m\n\
    # Generate all namespaces from a WinAppSDK metadata folder\n\
    dynwinrt-codegen generate --folder C:\\Users\\you\\.winapp\\packages\\Microsoft.WindowsAppSDK.AI.1.8.39\\metadata\n\n\
    # Generate a single namespace (siblings auto-discovered)\n\
    dynwinrt-codegen generate --winmd path\\to\\Microsoft.Windows.AI.Imaging.winmd --namespace Microsoft.Windows.AI.Imaging\n\n\
    # Generate multiple namespaces in one invocation\n\
    dynwinrt-codegen generate --namespace Windows.Foundation --namespace Windows.Storage --output ./generated\n\n\
    # Select classes across namespaces\n\
    dynwinrt-codegen generate --target Windows.Foundation:Uri --target Windows.Storage.Streams:Buffer -o ./generated\n\n\
    # Generate a batch from a JSON specification file\n\
    dynwinrt-codegen generate --spec ./targets.json --output ./generated\n\n\
    # Generate a single class\n\
    dynwinrt-codegen generate --namespace Windows.Foundation --class-name Uri\n\n\
    # Custom output directory\n\
    dynwinrt-codegen generate --folder path\\to\\metadata --output ./src/generated")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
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
    dynwinrt_codegen::parallel::map_indexed_with_init(items, init_thread, f)
}

fn parallel_map_indexed<T: Sync, R: Send, F>(items: &[T], f: F) -> Vec<R>
where
    F: Fn(&T) -> R + Sync,
{
    dynwinrt_codegen::parallel::map_indexed(items, f)
}

fn resolve_dependencies_for_lang_with_session(
    session: Option<&meta::MetadataSession>,
    winmd: &str,
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
    structs: &[TypeMeta],
    lang: &str,
) -> Result<meta::ResolvedDeps, String> {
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

#[derive(Clone, Copy, Debug, clap::ValueEnum, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum CliModuleFormat {
    Cjs,
    Esm,
}

impl CliModuleFormat {
    fn into_format(self) -> javascript::JavaScriptModuleFormat {
        match self {
            Self::Cjs => javascript::JavaScriptModuleFormat::Cjs,
            Self::Esm => javascript::JavaScriptModuleFormat::Esm,
        }
    }
}

#[derive(Clone, Copy, Debug, clap::ValueEnum, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum CliRuntimeClassesMode {
    Eager,
    #[value(name = "on-demand")]
    OnDemand,
}

impl CliRuntimeClassesMode {
    fn into_mode(self) -> javascript::JavaScriptRuntimeClassesMode {
        match self {
            Self::Eager => javascript::JavaScriptRuntimeClassesMode::Eager,
            Self::OnDemand => javascript::JavaScriptRuntimeClassesMode::OnDemand,
        }
    }
}

#[derive(clap::Args)]
struct LanguageArgs {
    // A clap default here would override the language in --spec.
    #[arg(long, value_parser = ["js", "py"], hide_possible_values = true, help = PackageTarget::current().lang_help())]
    lang: Option<String>,
}

#[derive(Subcommand)]
enum Commands {
    /// Read or install the bundled dynwinrt agent skill.
    #[command(subcommand)]
    Skill(skill::Skill),

    /// Print supported machine-readable capabilities, one per line.
    Capabilities {
        /// Emit one JSON object including runtime ABI requirements.
        #[arg(long)]
        json: bool,
    },

    /// Find metadata names by case-insensitive substring.
    Search {
        query: String,
        /// Metadata files; repeat or separate paths with ';'.
        #[arg(long, value_name = "PATH", num_args = 1, action = clap::ArgAction::Append)]
        winmd: Vec<String>,
        /// Load .winmd files directly inside this directory.
        #[arg(long, value_name = "DIR")]
        folder: Option<String>,
        #[command(flatten)]
        language: LanguageArgs,
        #[arg(long, default_value = "all", value_parser = ["all", "winrt", "com", "win32"])]
        kind: String,
        #[arg(long, value_name = "PREFIX")]
        namespace: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },

    /// Show a fully qualified metadata name, its signatures and projection status.
    Inspect {
        full_name: String,
        /// Metadata files; repeat or separate paths with ';'.
        #[arg(long, value_name = "PATH", num_args = 1, action = clap::ArgAction::Append)]
        winmd: Vec<String>,
        /// Load .winmd files directly inside this directory.
        #[arg(long, value_name = "DIR")]
        folder: Option<String>,
        #[command(flatten)]
        language: LanguageArgs,
        #[arg(long)]
        json: bool,
    },

    /// Measure complete safe Classic COM interface generation.
    #[command(hide = true)]
    ComCensus {
        /// Windows.Win32.winmd metadata; repeat or separate paths with ';'.
        #[arg(long, value_name = "PATH", required = true, num_args = 1, action = clap::ArgAction::Append)]
        winmd: Vec<String>,

        #[command(flatten)]
        language: LanguageArgs,

        /// Emit one machine-readable JSON object.
        #[arg(long)]
        json: bool,
    },

    /// Measure flat Win32 coverage and verify JavaScript/Python projection parity.
    #[command(hide = true)]
    Win32Census {
        #[arg(long, value_name = "PATH", required = true, num_args = 1, action = clap::ArgAction::Append)]
        winmd: Vec<String>,

        #[arg(long)]
        json: bool,

        /// Include each omitted export's identity, first reason code and diagnostic.
        #[arg(long, requires = "json")]
        include_omissions: bool,
    },

    /// Generate exact per-target Classic COM raw/type capability reports.
    #[command(hide = true)]
    ComCapabilityCensus {
        /// Paths must all identify the same pinned Windows.Win32.winmd.
        #[arg(long, value_name = "PATH", required = true, num_args = 1, action = clap::ArgAction::Append)]
        winmd: Vec<String>,

        /// Directory receiving deterministic JSON, CSV, and Markdown reports.
        #[arg(long, alias = "output", value_name = "DIR")]
        output_dir: String,

        #[command(flatten)]
        language: LanguageArgs,

        /// Also emit large JSON duplicates of interface/type/shape CSV datasets.
        #[arg(long)]
        large_json: bool,
    },

    /// Generate bindings from .winmd files
    #[command(
        group(clap::ArgGroup::new("bootstrap_paths").args(["spec", "winappsdk_bootstrap_path"]).multiple(true)),
        group(clap::ArgGroup::new("bootstrap_version").args(["spec", "winappsdk_version"]).multiple(true)),
        long_about = "Parse .winmd metadata and generate typed binding files.\n\n\
        JavaScript output includes TypeScript declarations. Python output\n\
        includes type stubs and a py.typed marker by default.\n\n\
        The tool automatically:\n\
        - Detects Windows.winmd from the Windows SDK install path\n\
        - Discovers sibling .winmd files in the same directory as --winmd\n\
        - Resolves transitive type dependencies across namespaces\n\
        - Filters out Windows.* system namespaces when --namespace is omitted"
    )]
    Generate {
        /// Metadata files; repeat or separate paths with ';'.
        /// Sibling .winmd files in the same directory are auto-discovered.
        /// If omitted, auto-detects Windows.winmd from Windows SDK.
        #[arg(long, value_name = "PATH", num_args = 1, action = clap::ArgAction::Append, help_heading = "Metadata inputs")]
        winmd: Vec<String>,

        /// File containing newline-separated .winmd paths to emit (one path per line).
        /// Equivalent to --winmd but read from a file, avoiding command-line length
        /// limits when many winmds are involved. Blank lines and '#' comments are ignored.
        #[arg(
            long = "winmd-list",
            value_name = "FILE",
            help_heading = "Metadata inputs"
        )]
        winmd_list: Option<String>,

        /// Directory containing .winmd files.
        /// All .winmd files in this directory will be loaded.
        /// When --namespace is omitted, generates all non-Windows namespaces.
        #[arg(long, value_name = "DIR", help_heading = "Metadata inputs")]
        folder: Option<String>,

        /// Generate one or more namespaces (e.g. "Microsoft.Windows.AI.Imaging").
        /// Repeat `--namespace` (or pass a comma-separated list) to generate multiple
        /// namespaces in a single batch invocation. If omitted (along with `--class-name`
        /// `--target` and `--spec`), generates all non-Windows namespaces found in the winmd files.
        #[arg(long, value_name = "NS", num_args = 1, action = clap::ArgAction::Append, help_heading = "Target selection")]
        namespace: Vec<String>,

        /// Generate specific classes, public interfaces, or non-generic WinRT delegates,
        /// comma-separated.
        /// Names may be qualified, or unqualified when a single --namespace is supplied.
        /// E.g. --class-name Uri or --class-name Windows.Foundation.Uri
        #[arg(
            long,
            name = "class",
            value_name = "NAME",
            help_heading = "Target selection"
        )]
        class_name: Option<String>,

        /// Path to a JSON batch specification file selecting multiple namespaces and/or
        /// fully qualified classes in one invocation.
        /// Version 1 also accepts winmds, refs and generation defaults. Explicit flags override defaults.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["namespace", "class"], help_heading = "Target selection")]
        spec: Option<String>,

        /// Repeat to mix entire namespaces with Namespace:Class1,Class2 selections.
        #[arg(long, value_name = "SPEC", conflicts_with_all = ["spec", "namespace", "class"], help_heading = "Target selection")]
        target: Vec<String>,

        /// Additional .winmd files for type resolution only (no code generated).
        /// Repeat or separate paths with ';'. Sibling .winmd files are NOT auto-discovered.
        #[arg(long = "ref", value_name = "PATH", num_args = 1, action = clap::ArgAction::Append, help_heading = "Metadata inputs")]
        ref_winmd: Vec<String>,

        /// File containing newline-separated .winmd paths for type resolution only
        /// (no code generated). Equivalent to --ref but read from a file. Merged with
        /// --ref when both are given. Blank lines and '#' comments are ignored.
        #[arg(
            long = "ref-list",
            value_name = "FILE",
            help_heading = "Metadata inputs"
        )]
        ref_list: Option<String>,

        #[command(flatten, next_help_heading = "Output and language")]
        language: LanguageArgs,

        /// Dedicated codegen-owned output directory (default: ./generated).
        /// For Python, this is the installable project root; package sources are in src/<import_name>.
        /// Existing contents may be replaced or removed; do not store handwritten files here.
        #[arg(
            short = 'o',
            long,
            value_name = "DIR",
            help_heading = "Output and language"
        )]
        output: Option<String>,

        /// Custom runtime package import name for generated JS/TS files (--lang js).
        /// Defaults to "@microsoft/dynwinrt".
        /// Bootstrap bundling requires an npm package name, not a file path or package subpath.
        #[arg(long, value_name = "NAME", help_heading = "Output and language")]
        import_name: Option<String>,

        /// Validate metadata and resolve dependencies without writing files
        #[arg(long, help_heading = "Bundling and automation")]
        dry_run: bool,

        /// Print one JSON generation receipt to stdout; send progress to stderr.
        #[arg(long, help_heading = "Bundling and automation")]
        json: bool,

        /// Include the generated file list in --json or --manifest.
        #[arg(long, help_heading = "Bundling and automation")]
        json_verbose: bool,

        /// Atomically write the JSON receipt outside the managed output directory.
        #[arg(
            long,
            value_name = "PATH",
            conflicts_with = "dry_run",
            help_heading = "Bundling and automation"
        )]
        manifest: Option<PathBuf>,

        /// Emit Python type stubs (the default for --lang py; retained for compatibility).
        #[arg(long, conflicts_with = "no_pyi", hide = true)]
        pyi: bool,

        /// Skip .pyi type stubs and the py.typed marker (requires --lang py).
        #[arg(long, conflicts_with = "pyi", help_heading = "Output and language")]
        no_pyi: bool,

        /// Emit a ready-to-install PEP 427 .whl archive under <output>/dist/ (requires --lang py).
        #[arg(long, help_heading = "Bundling and automation")]
        emit_wheel: bool,

        /// Stable Windows App SDK product MAJOR.MINOR for an explicit initializer configuration.
        /// For example, 2.5, not a full NuGet servicing version.
        #[arg(
            long,
            help_heading = "Bundling and automation",
            value_name = "MAJOR.MINOR",
            requires = "bootstrap_paths"
        )]
        winappsdk_version: Option<String>,

        /// Bootstrap DLL file or directory to search recursively; repeat for multiple inputs.
        /// Directories match Microsoft.WindowsAppRuntime.Bootstrap.dll; architecture comes from PE.
        #[arg(
            long,
            help_heading = "Bundling and automation",
            value_name = "PATH",
            num_args = 1,
            requires = "bootstrap_version"
        )]
        winappsdk_bootstrap_path: Vec<String>,

        /// Third-party WinRT component DLL file or directory to bundle in generated
        /// JavaScript or Python packages; repeat for multiple inputs. Architecture
        /// (x64/arm64) comes from each PE.
        #[arg(
            long = "native-dll-path",
            value_name = "PATH",
            num_args = 1,
            help_heading = "Bundling and automation"
        )]
        native_dll_path: Vec<String>,

        /// [DEPRECATED] Disable `IInspectable::GetRuntimeClassName()` auto-projection on
        /// both WinRT `Object` returns (keeping raw `DynWinRtValue`/`DynWinRTValue`) and
        /// unsealed base-class returns (always wrapping as the declared base class)
        /// (requires --lang js or --lang py). Transitional escape hatch for legacy callers.
        #[arg(long, hide = true)]
        raw_object_returns: bool,

        /// JavaScript module format for WinRT bindings (`cjs` default, or `esm` for pure
        /// tree-shakable native ES modules with `"type": "module"` and `"sideEffects": false`).
        /// Requires --lang js; defaults --runtime-classes to `on-demand` when set to `esm`.
        #[arg(
            long = "module-format",
            value_enum,
            value_name = "FORMAT",
            help_heading = "Output and language"
        )]
        module_format: Option<CliModuleFormat>,

        /// Runtime-class auto-projection registration strategy for JavaScript WinRT bindings
        /// (`eager` registers all generated projectable classes in `_runtime_classes.js`;
        /// `on-demand` avoids static class references so bundlers can tree-shake unused classes,
        /// self-registering imported classes and exporting `registerRuntimeClasses`).
        /// Defaults to `eager` for `cjs` and `on-demand` for `esm`. Requires --lang js.
        #[arg(
            long = "runtime-classes",
            value_enum,
            value_name = "MODE",
            help_heading = "Output and language"
        )]
        runtime_classes: Option<CliRuntimeClassesMode>,
    },
}

#[derive(Debug, Serialize)]
struct ComCensusResult {
    metadata: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    lang: Option<String>,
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

fn run_com_census(winmd: &str, lang: &str, json: bool) -> Result<(), String> {
    let census_lang = com::capability::CensusLang::from_cli(lang)?;
    let session = com_metadata::ComMetadataSession::try_open(winmd)?
        .ok_or_else(|| format!("Failed to load Classic COM metadata from {winmd}"))?;
    let interfaces = com_metadata::parse_all_com_interfaces_with_com_session(&session)?;
    let eligible = interfaces
        .into_iter()
        .filter(|interface| {
            (interface.is_iunknown_rooted || interface.interface.name.ends_with("Interop"))
                && !(interface.interface.namespace == "Windows.Win32.UI.Controls.RichEdit"
                    && interface.interface.name == "ITextHost2")
        })
        .collect::<Vec<_>>();
    let complete = parallel_map_indexed(&eligible, |interface| match census_lang {
        com::capability::CensusLang::Js => {
            com::generate_complete_com_interface_files_with_session(interface, winmd, &session)
                .is_ok()
        }
        com::capability::CensusLang::Py => {
            com::generate_complete_py_com_interface_files_with_session(interface, winmd, &session)
                .is_ok()
        }
    })
    .into_iter()
    .filter(|ok| *ok)
    .count();
    let result = ComCensusResult {
        metadata: winmd.to_string(),
        lang: (census_lang != com::capability::CensusLang::Js).then(|| lang.to_string()),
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
    } else if census_lang == com::capability::CensusLang::Js {
        println!(
            "Classic COM complete interfaces: {}/{} ({:.6}%)",
            result.complete_interfaces, result.eligible_interfaces, result.coverage_percent
        );
    } else {
        println!(
            "Classic COM complete interfaces ({lang}): {}/{} ({:.6}%)",
            result.complete_interfaces, result.eligible_interfaces, result.coverage_percent
        );
    }
    Ok(())
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct GenerateBatchSpec {
    version: u32,
    #[serde(default)]
    namespaces: Vec<String>,
    #[serde(default)]
    classes: Vec<String>,
    #[serde(default)]
    winmds: Vec<String>,
    #[serde(default)]
    refs: Vec<String>,
    lang: Option<String>,
    output: Option<String>,
    module_format: Option<CliModuleFormat>,
    runtime_classes: Option<CliRuntimeClassesMode>,
    import_name: Option<String>,
    #[serde(default)]
    no_pyi: Option<bool>,
    #[serde(default)]
    emit_wheel: Option<bool>,
    #[serde(default)]
    winappsdk_version: Option<String>,
    #[serde(default)]
    winappsdk_bootstrap_paths: Vec<String>,
    #[serde(default)]
    native_dll_paths: Vec<String>,
}

const GENERATE_BATCH_SPEC_VERSION: u32 = 1;

enum BatchSelection {
    AllNonWindowsNamespaces,
    Explicit {
        namespaces: Vec<String>,
        classes: Vec<(String, String)>,
        namespace_mode: bool,
        from_spec: bool,
    },
}

fn validate_namespace_name(raw: &str, source: &str) -> Result<String, String> {
    let ns = raw.trim();
    if ns.is_empty() {
        return Err(format!("{source} contains an empty namespace entry"));
    }
    if ns.chars().any(char::is_whitespace) || ns.contains([';', ',']) {
        return Err(format!("Invalid namespace `{ns}` in {source}"));
    }
    if ns.split('.').any(|segment| segment.is_empty()) {
        return Err(format!("Invalid namespace `{ns}` in {source}"));
    }
    Ok(ns.to_string())
}

fn parse_namespace_args(args: &[String]) -> Result<Vec<String>, String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for arg in args {
        if arg.trim().is_empty() {
            return Err("--namespace cannot be empty".into());
        }
        for segment in arg.split(',') {
            let ns = validate_namespace_name(segment, "--namespace")?;
            if seen.insert(ns.clone()) {
                out.push(ns);
            }
        }
    }
    Ok(out)
}

fn parse_qualified_spec_class(raw: &str) -> Result<(String, String), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.contains([',', ';'])
    {
        return Err(format!("Invalid class target `{raw}` in --spec"));
    }
    let Some((ns, cls)) = trimmed.rsplit_once('.') else {
        return Err(format!(
            "--spec class target `{trimmed}` must be a fully qualified metadata name (e.g. `Windows.Foundation.Uri`)"
        ));
    };
    let ns = validate_namespace_name(ns, "--spec class target")?;
    if cls.is_empty() {
        return Err(format!(
            "Invalid qualified class name in --spec: `{trimmed}`"
        ));
    }
    Ok((ns, cls.to_string()))
}

fn read_batch_spec_file(path: &str) -> Result<GenerateBatchSpec, String> {
    let content = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read --spec file '{}': {e}", path))?;
    let mut spec: GenerateBatchSpec = serde_json::from_str(&content)
        .map_err(|e| format!("Invalid --spec JSON in '{}': {e}", path))?;
    if spec.version != GENERATE_BATCH_SPEC_VERSION {
        return Err(format!(
            "Unsupported --spec version {} in '{}' (expected {})",
            spec.version, path, GENERATE_BATCH_SPEC_VERSION
        ));
    }
    let parent = Path::new(path).parent().unwrap_or(Path::new(""));
    for (label, inputs) in [
        ("metadata", &mut spec.winmds),
        ("metadata", &mut spec.refs),
        (
            "winappsdk_bootstrap_paths",
            &mut spec.winappsdk_bootstrap_paths,
        ),
        ("native_dll_paths", &mut spec.native_dll_paths),
    ] {
        for input in inputs {
            if input.trim().is_empty() || input.contains(';') {
                return Err(format!("Invalid --spec {label} path `{input}` in '{path}'"));
            }
            *input = parent.join(&*input).to_string_lossy().into_owned();
        }
    }
    Ok(spec)
}

fn parse_targets(targets: &[String]) -> Result<GenerateBatchSpec, String> {
    let mut spec = GenerateBatchSpec::default();
    for target in targets {
        let (ns, names) = target
            .split_once(':')
            .map_or((target.as_str(), None), |(ns, names)| (ns, Some(names)));
        let ns = validate_namespace_name(ns, &format!("--target `{target}`"))?;
        if let Some(names) = names {
            for name in names.split(',').map(str::trim) {
                if name.is_empty()
                    || name.contains(['.', ':', ';'])
                    || name.chars().any(char::is_whitespace)
                {
                    return Err(format!(
                        "Invalid class `{name}` in --target `{target}`; expected Namespace:Class1,Class2"
                    ));
                }
                spec.classes.push(format!("{ns}.{name}"));
            }
        } else {
            spec.namespaces.push(ns);
        }
    }
    Ok(spec)
}

fn spec_selection(spec: &GenerateBatchSpec, path: &str) -> Result<BatchSelection, String> {
    let mut seen_ns = HashSet::new();
    let mut namespaces = Vec::with_capacity(spec.namespaces.len());
    for raw in &spec.namespaces {
        let ns = validate_namespace_name(raw, "--spec namespaces")?;
        if seen_ns.insert(ns.clone()) {
            namespaces.push(ns);
        }
    }
    let mut seen_cls = HashSet::new();
    let mut classes = Vec::with_capacity(spec.classes.len());
    for raw in &spec.classes {
        let pair = parse_qualified_spec_class(raw)?;
        if seen_cls.insert(pair.clone()) {
            classes.push(pair);
        }
    }
    if namespaces.is_empty() && classes.is_empty() {
        return Err(format!(
            "--spec file '{}' must specify at least one entry in `namespaces` or `classes`",
            path
        ));
    }
    let namespace_mode = !namespaces.is_empty();
    Ok(BatchSelection::Explicit {
        namespaces,
        classes,
        namespace_mode,
        from_spec: true,
    })
}

fn resolve_batch_selection(
    namespace_args: &[String],
    class_name: Option<&str>,
) -> Result<BatchSelection, String> {
    let namespaces = parse_namespace_args(namespace_args)?;
    match (namespaces.as_slice(), class_name) {
        ([], None) => Ok(BatchSelection::AllNonWindowsNamespaces),
        ([_, _, ..], Some(_)) => Err(
            "Cannot combine multiple --namespace values with --class-name; pass either multiple \
             --namespace values, a comma-separated list of qualified names to --class-name, or a \
             --spec manifest file for mixed namespace and class targets."
                .into(),
        ),
        ([single_ns], Some(cls_arg)) => {
            let mut seen = HashSet::new();
            let classes = parse_class_requests(cls_arg, Some(single_ns))?
                .into_iter()
                .filter(|pair| seen.insert(pair.clone()))
                .collect();
            Ok(BatchSelection::Explicit {
                namespaces: Vec::new(),
                classes,
                namespace_mode: false,
                from_spec: false,
            })
        }
        ([], Some(cls_arg)) => {
            let mut seen = HashSet::new();
            let classes = parse_class_requests(cls_arg, None)?
                .into_iter()
                .filter(|pair| seen.insert(pair.clone()))
                .collect();
            Ok(BatchSelection::Explicit {
                namespaces: Vec::new(),
                classes,
                namespace_mode: false,
                from_spec: false,
            })
        }
        (_, None) => Ok(BatchSelection::Explicit {
            namespaces,
            classes: Vec::new(),
            namespace_mode: true,
            from_spec: false,
        }),
    }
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

fn split_paths(values: &[String]) -> impl Iterator<Item = String> {
    values
        .iter()
        .flat_map(|value| value.split(';'))
        .filter(|path| !path.is_empty())
        .map(String::from)
}

fn folder_winmds(dir: &str) -> Result<Vec<String>, String> {
    if !Path::new(dir).is_dir() {
        return Err(format!("--folder path is not a directory: {dir}"));
    }
    let entries =
        fs::read_dir(dir).map_err(|error| format!("Failed to read --folder '{dir}': {error}"))?;
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|error| format!("Failed to read --folder entry: {error}"))?
            .path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("winmd"))
        {
            paths.push(path.to_string_lossy().into_owned());
        }
    }
    paths.sort_by(|left, right| {
        left.to_ascii_lowercase()
            .cmp(&right.to_ascii_lowercase())
            .then_with(|| left.cmp(right))
    });
    if paths.is_empty() {
        return Err(format!("No .winmd files found in folder: {dir}"));
    }
    Ok(paths)
}

fn required_winmd_paths(paths: Vec<String>) -> Result<Vec<String>, String> {
    if paths.is_empty() {
        return Err("--winmd requires at least one metadata path".into());
    }
    if let Some(path) = paths.iter().find(|p| p.contains(';')) {
        return Err(format!("A metadata file path cannot contain ';': {path}"));
    }
    validate_winmd_paths(&paths, "winmd")?;
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for path in paths {
        let canonical = fs::canonicalize(&path)
            .map_err(|error| format!("Failed to canonicalize winmd path '{path}': {error}"))?;
        if seen.insert(canonical) {
            unique.push(path);
        }
    }
    Ok(unique)
}

fn discovery_paths(winmd: &[String], folder: Option<&str>, kind: &str) -> Result<String, String> {
    let mut paths = Vec::new();
    if !winmd.is_empty() || folder.is_some() {
        if let Some(dir) = folder {
            paths = folder_winmds(dir)?;
        }
        paths.extend(split_paths(winmd));
    } else {
        if matches!(kind, "all" | "winrt") {
            paths.extend(find_windows_sdk_winmd());
        }
        if kind != "winrt"
            && let Some(path) = std::env::var_os("DYNWINRT_WIN32_WINMD").filter(|p| !p.is_empty())
        {
            paths.push(
                path.into_string()
                    .map_err(|_| "Invalid DYNWINRT_WIN32_WINMD path")?,
            );
        }
        if paths.is_empty() {
            return Err(match kind {
                "winrt" => "Could not auto-detect Windows.winmd; provide --winmd or --folder",
                _ => "No metadata found; provide --winmd or --folder, or set DYNWINRT_WIN32_WINMD to Windows.Win32.winmd",
            }.into());
        }
    }
    Ok(required_winmd_paths(paths)?.join(";"))
}

fn census_paths(winmd: &[String]) -> Result<Vec<String>, String> {
    required_winmd_paths(split_paths(winmd).collect())
}

fn run() -> Result<(), String> {
    let package_target = PackageTarget::current();
    // Build first so clap's implicit `help` command can stay callable but unlisted.
    let mut command = Cli::command();
    command.build();
    let mut matches = command
        .mut_subcommand("help", |cmd| cmd.hide(true))
        .get_matches();
    let cli = Cli::from_arg_matches_mut(&mut matches).unwrap_or_else(|err| err.exit());

    match cli.command {
        Commands::Skill(command) => command.run()?,
        Commands::Capabilities { json } => {
            print_capabilities(package_target, json);
        }
        Commands::Search {
            query,
            winmd,
            folder,
            language,
            kind,
            namespace,
            limit,
            json,
        } => {
            let lang = package_target.resolve_lang(language.lang)?;
            return dynwinrt_codegen::discovery::search_with_lang(
                &discovery_paths(&winmd, folder.as_deref(), &kind)?,
                &query,
                &kind,
                namespace.as_deref(),
                limit,
                &lang,
                json,
            );
        }
        Commands::Inspect {
            full_name,
            winmd,
            folder,
            language,
            json,
        } => {
            let lang = package_target.resolve_lang(language.lang)?;
            return dynwinrt_codegen::discovery::inspect(
                &discovery_paths(&winmd, folder.as_deref(), "all")?,
                &full_name,
                &lang,
                json,
            );
        }
        Commands::ComCensus {
            winmd,
            language,
            json,
        } => {
            let lang = package_target.resolve_lang(language.lang)?;
            // Match ComMetadataSession's list syntax before validating paths.
            let paths = split_paths(&winmd)
                .map(|path| path.trim().to_owned())
                .filter(|path| !path.is_empty())
                .collect();
            run_com_census(&required_winmd_paths(paths)?.join(";"), &lang, json)?;
        }
        Commands::Win32Census {
            winmd,
            json,
            include_omissions,
        } => {
            win32_census::run(&census_paths(&winmd)?.join(";"), json, include_omissions)?;
        }
        Commands::ComCapabilityCensus {
            winmd,
            output_dir,
            language,
            large_json,
        } => {
            let lang = package_target.resolve_lang(language.lang)?;
            let census_lang = com::capability::CensusLang::from_cli(&lang)?;
            let paths = census_paths(&winmd)?;
            // The report records one pinned metadata identity, never a mixed inventory.
            for path in &paths[1..] {
                use sha2::{Digest, Sha256};
                let bytes = fs::read(path).map_err(|e| format!("Failed to read {path}: {e}"))?;
                if format!("{:X}", Sha256::digest(bytes))
                    != com::capability::OFFICIAL_METADATA_SHA256
                {
                    return Err(format!(
                        "com-capability-census requires the pinned Windows.Win32.winmd for every --winmd path: {path}"
                    ));
                }
            }
            let report = com::capability::generate_capability_report_for_lang(
                Path::new(&paths[0]),
                Path::new(&output_dir),
                large_json,
                census_lang,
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
            spec,
            target,
            ref_winmd,
            ref_list,
            language,
            output,
            import_name,
            dry_run,
            json,
            json_verbose,
            manifest,
            pyi,
            no_pyi,
            emit_wheel,
            winappsdk_version,
            winappsdk_bootstrap_path,
            native_dll_path,
            raw_object_returns,
            module_format,
            runtime_classes,
        } => {
            let mut defaults = match &spec {
                Some(path) => {
                    if let Some(lang) = &language.lang {
                        package_target.validate_lang(lang)?;
                    }
                    read_batch_spec_file(path)?
                }
                None => parse_targets(&target)?,
            };
            let lang = package_target.resolve_lang(language.lang.or(defaults.lang.take()))?;
            if json_verbose && !json && manifest.is_none() {
                return Err("--json-verbose requires --json or --manifest".into());
            }
            receipt::JSON_STDOUT.store(json, std::sync::atomic::Ordering::Relaxed);
            let preview = json && dry_run;
            if preview {
                eprintln!(
                    "[dry-run] Rendering a disposable preview; no bindings or wheel will be published."
                );
            }
            // A JSON preview renders into a disposable overlay, so file counts
            // include all packaging, indexes, and optional artifacts.
            let dry_run = dry_run && !preview;
            let batch_selection = if spec.is_some() || !target.is_empty() {
                spec_selection(&defaults, spec.as_deref().unwrap_or("--target"))?
            } else {
                resolve_batch_selection(&namespace, class_name.as_deref())?
            };
            let output = output
                .or(defaults.output)
                .unwrap_or_else(|| "./generated".into());
            let import_name = import_name
                .or(defaults.import_name)
                .unwrap_or_else(|| "@microsoft/dynwinrt".into());
            let module_format = module_format.or(defaults.module_format);
            let runtime_classes = runtime_classes.or(defaults.runtime_classes);
            let no_pyi = no_pyi || (!pyi && defaults.no_pyi.unwrap_or(false));
            let emit_wheel = emit_wheel || defaults.emit_wheel.unwrap_or(false);
            let winappsdk_version = winappsdk_version.or(defaults.winappsdk_version);
            let winappsdk_bootstrap_path = if winappsdk_bootstrap_path.is_empty() {
                defaults.winappsdk_bootstrap_paths
            } else {
                winappsdk_bootstrap_path
            };
            let native_dll_path = if native_dll_path.is_empty() {
                defaults.native_dll_paths
            } else {
                native_dll_path
            };
            if lang != "py" && (pyi || no_pyi) {
                return Err("--pyi and --no-pyi require --lang py".into());
            }
            if lang != "py" && emit_wheel {
                return Err("--emit-wheel requires --lang py".into());
            }
            if lang != "js" && module_format.is_some() {
                return Err("--module-format requires --lang js".into());
            }
            if lang != "js" && runtime_classes.is_some() {
                return Err("--runtime-classes requires --lang js".into());
            }
            let effective_module_format = module_format
                .map(CliModuleFormat::into_format)
                .unwrap_or(javascript::JavaScriptModuleFormat::Cjs);
            let effective_runtime_classes = runtime_classes
                .map(CliRuntimeClassesMode::into_mode)
                .unwrap_or(match effective_module_format {
                    javascript::JavaScriptModuleFormat::Esm => {
                        javascript::JavaScriptRuntimeClassesMode::OnDemand
                    }
                    javascript::JavaScriptModuleFormat::Cjs => {
                        javascript::JavaScriptRuntimeClassesMode::Eager
                    }
                });
            if !matches!(lang.as_str(), "js" | "py") && raw_object_returns {
                return Err("--raw-object-returns requires --lang js or --lang py".into());
            }
            if raw_object_returns {
                eprintln!(
                    "warning: --raw-object-returns is deprecated and retained only for legacy \
                     compatibility; prefer default dynamic runtime-class projection on Object \
                     and unsealed base-class returns."
                );
            }
            let pyi = lang == "py" && !no_pyi;
            let bootstrap_inputs = winappsdk_output::parse_inputs(
                winappsdk_version.as_deref(),
                &winappsdk_bootstrap_path,
            )?;
            let native_dll_inputs = native_dll_output::parse_inputs(&native_dll_path)?;
            // Collect winmd paths from --folder and/or --winmd
            let legacy_inputs =
                defaults.winmds.is_empty() && defaults.refs.is_empty() && target.is_empty();
            let mut winmd_parts = defaults.winmds;

            if let Some(ref dir) = folder {
                for path in folder_winmds(dir)? {
                    eprintln!("Loading winmd from folder: {path}");
                    winmd_parts.push(path);
                }
            }
            winmd_parts.extend(split_paths(&winmd));

            if let Some(ref lf) = winmd_list {
                winmd_parts.extend(read_path_list_file(lf)?);
            }

            // Collect ref winmd paths from --ref and --ref-list.
            let mut ref_paths = defaults.refs;
            ref_paths.extend(split_paths(&ref_winmd));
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
                } else if winmd_parts.is_empty()
                    && folder.is_none()
                    && winmd.is_empty()
                    && winmd_list.is_none()
                {
                    return Err(
                        "Could not auto-detect Windows.winmd. Please provide --winmd or --folder."
                            .into(),
                    );
                }
            }

            let ref_namespaces: HashSet<String> = ref_namespaces_vec.into_iter().collect();
            let restrict_roots = !legacy_inputs && !ref_paths.is_empty();
            let (winmd, emit_files) = if legacy_inputs {
                // Existing CLI and v1 selector-only specs may rely on siblings of CLI refs.
                winmd_parts.extend(ref_paths);
                meta::expand_winmd_paths_with_refs(&winmd_parts.join(";"), &[])
            } else {
                meta::expand_winmd_paths_with_refs(&winmd_parts.join(";"), &ref_paths)
            };
            let metadata_session_cell: std::cell::OnceCell<
                Result<Option<meta::MetadataSession>, String>,
            > = std::cell::OnceCell::new();
            let get_metadata_session = || -> Result<Option<&meta::MetadataSession>, String> {
                metadata_session_cell
                    .get_or_init(|| {
                        if restrict_roots {
                            meta::MetadataSession::try_open_for_generation(&winmd, emit_files)
                        } else {
                            meta::MetadataSession::try_open(&winmd)
                        }
                    })
                    .as_ref()
                    .map(|session| session.as_ref())
                    .map_err(Clone::clone)
            };
            let com_session_cell: std::cell::OnceCell<
                Result<Option<com_metadata::ComMetadataSession>, String>,
            > = std::cell::OnceCell::new();
            let get_com_session =
                || -> Result<Option<&com_metadata::ComMetadataSession>, String> {
                    com_session_cell
                        .get_or_init(|| com_metadata::ComMetadataSession::try_open(&winmd))
                        .as_ref()
                        .map(|session| session.as_ref())
                        .map_err(Clone::clone)
                };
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
            let mut receipt = if json || manifest.is_some() {
                Some(receipt::Receipt::new(
                    final_output_dir,
                    manifest,
                    json_verbose,
                    preview,
                    &lang,
                    &import_name,
                    effective_module_format,
                    effective_runtime_classes,
                    raw_object_returns,
                )?)
            } else {
                None
            };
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
                    Some(if preview {
                        OutputTransaction::preview(&receipt.as_ref().unwrap().output_dir)?
                    } else if lang == "py" {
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
            if receipt.is_some()
                && let Some(tx) = output_transaction.as_mut()
            {
                tx.generated_files = Some(Default::default());
            }
            if lang == "py" && (dry_run || preview) {
                validate_python_generator_version(final_output_dir)?;
            }
            let output_view = output_transaction
                .as_ref()
                .map(|transaction| transaction.view())
                .unwrap_or_else(|| OutputView::direct(final_output_dir));
            if lang == "py" && !dry_run {
                prepare_python_output_layout_view(&output_view, final_output_dir)?;
            }
            let bootstrap = winappsdk_output::prepare(
                &output_view,
                &lang,
                if lang == "py" {
                    "dynwinrt"
                } else {
                    &import_name
                },
                bootstrap_inputs,
            )?;
            let native_dlls = native_dll_output::prepare(
                &output_view,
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
                output_view.create_dir_all("").map_err(|e| {
                    format!("Failed to create output directory '{}': {}", output, e)
                })?;
                if bootstrap.is_some() && lang == "js" {
                    win32_output::wire_winappsdk_registration(&output_view)?;
                    winappsdk_output::wire_existing_com_files(&output_view)?;
                }
            }
            let mut python_namespace_summary = None;
            let (requested_namespaces, class_requests, is_namespace_mode, from_spec) =
                match batch_selection {
                    BatchSelection::AllNonWindowsNamespaces => {
                        let all_ns = if let Some(session) = get_metadata_session()? {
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
                        (filtered, Vec::new(), true, false)
                    }
                    BatchSelection::Explicit {
                        namespaces,
                        classes,
                        namespace_mode,
                        from_spec,
                    } => (namespaces, classes, namespace_mode, from_spec),
                };

            if restrict_roots {
                let session = get_metadata_session()?.ok_or("No emit metadata loaded")?;
                let emit_namespaces = session.list_namespaces();
                for ns in &requested_namespaces {
                    if !emit_namespaces.contains(ns) {
                        return Err(format!(
                            "Namespace `{ns}` not found in emit metadata; references are resolution-only"
                        ));
                    }
                }
                for (ns, cls) in &class_requests {
                    let root = if ns == com_metadata::completion::AUDIO_NAMESPACE
                        && cls == com_metadata::completion::AUDIO_EXPORT
                    {
                        "Apis"
                    } else {
                        cls
                    };
                    if !session.has_emit_type(ns, root) {
                        return Err(format!(
                            "Target `{ns}.{cls}` not found in emit metadata; references are resolution-only"
                        ));
                    }
                }
            }

            let first_com_for_win32 = |ns: &str| {
                if let Some(session) = get_metadata_session()? {
                    com_metadata::first_classic_com_interface_in_namespace_with_session(session, ns)
                } else {
                    com_metadata::first_classic_com_interface_in_namespace(&winmd, ns)
                }
            };

            // Partition ALL requested targets (namespaces + explicit classes) across
            // native domains before writing any files so any invalid target fails closed.
            let mut win32_namespaces = BTreeSet::new();
            let mut winrt_namespaces = Vec::new();
            for ns in &requested_namespaces {
                let first_com = first_com_for_win32(ns)?;
                if ns.starts_with("Windows.Win32.")
                    && first_com.is_none()
                    && win32_type_index.has_flat_functions(ns, "Apis")?
                {
                    if restrict_roots
                        && !get_metadata_session()?.is_some_and(|s| s.has_emit_type(ns, "Apis"))
                    {
                        return Err(format!(
                            "`{ns}.Apis` not found in emit metadata; references are resolution-only"
                        ));
                    }
                    win32_namespaces.insert(ns.clone());
                } else {
                    if let Some(interface) = first_com {
                        return Err(format!(
                            "classic-COM namespace projection is not supported because `{ns}` \
                             contains `{interface}`. Use `--class-name {interface}` (or a \
                             comma-separated class list) so each interface is validated by the \
                             Classic-COM ABI pipeline."
                        ));
                    }
                    winrt_namespaces.push(ns.clone());
                }
            }

            // Fail closed on unknown/typoed WinRT namespaces before modifying or
            // cleaning any existing output (covers all WinMD TypeDef namespaces,
            // including pure-struct/enum/delegate/interface/class namespaces).
            if !winrt_namespaces.is_empty() {
                let known_namespaces: HashSet<String> =
                    if let Some(session) = get_metadata_session()? {
                        session.list_namespaces().into_iter().collect()
                    } else {
                        meta::list_namespaces(&winmd).into_iter().collect()
                    };
                for ns in &winrt_namespaces {
                    if !known_namespaces.contains(ns) {
                        return Err(format!(
                            "Namespace `{ns}` not found in loaded metadata ({winmd})"
                        ));
                    }
                }
            }

            let mut classes = Vec::new();
            let mut requested_winrt_interfaces = Vec::new();
            let mut requested_winrt_enums = Vec::new();
            let mut requested_winrt_structs = Vec::new();
            let mut com_interfaces: Vec<com_metadata::ComInterfaceMeta> = Vec::new();
            let mut com_coclasses: Vec<com_metadata::ComCoclassMeta> = Vec::new();
            let mut native_audio_completion = false;
            for (ns, cls) in &class_requests {
                if ns.starts_with("Windows.Win32.") {
                    let has_flat = if cls == "Apis" && com_session_cell.get().is_none() {
                        win32_type_index.has_flat_functions(ns, cls)?
                    } else if let Some(com_session) = get_com_session()? {
                        com_session.has_flat_functions(ns, cls)
                    } else {
                        win32_type_index.has_flat_functions(ns, cls)?
                    };
                    if has_flat {
                        win32::validate_container(ns, cls)?;
                        win32_namespaces.insert(ns.clone());
                        continue;
                    }
                }
                if ns == com_metadata::completion::AUDIO_NAMESPACE
                    && cls == com_metadata::completion::AUDIO_EXPORT
                {
                    native_audio_completion = true;
                    continue;
                }
                let mut is_non_classic_com_interface = false;
                if ns.starts_with("Windows.Win32.") || com_session_cell.get().is_some() {
                    if let Some(com_session) = get_com_session()? {
                        if let Some(com_iface) = com_metadata::parse_com_interface_with_com_session(
                            com_session,
                            ns,
                            cls,
                        )? {
                            // Route through classic-COM path when:
                            //   1) The interface is IUnknown-rooted (base +3), OR
                            //   2) It is a `*Interop` bridge (name ends with "Interop") — even
                            //      if IInspectable-rooted (base +6), because the emitter
                            //      handles that via `registerInterface`.
                            if com_iface.is_iunknown_rooted || cls.ends_with("Interop") {
                                com_interfaces.push(com_iface);
                                continue;
                            }
                            is_non_classic_com_interface = true;
                        } else if let Some(coclass) =
                            com_metadata::parse_com_coclass_with_com_session(com_session, ns, cls)?
                        {
                            com_coclasses.push(coclass);
                            continue;
                        }
                    }
                } else if let Some(session) = get_metadata_session()? {
                    match com_metadata::classify_com_request_with_metadata_session(
                        session, ns, cls,
                    )? {
                        com_metadata::ComRequestKind::ClassicComInterface => {
                            if let Some(com_session) = get_com_session()?
                                && let Some(com_iface) =
                                    com_metadata::parse_com_interface_with_com_session(
                                        com_session,
                                        ns,
                                        cls,
                                    )?
                                && (com_iface.is_iunknown_rooted || cls.ends_with("Interop"))
                            {
                                com_interfaces.push(com_iface);
                                continue;
                            }
                        }
                        com_metadata::ComRequestKind::ComCoclass => {
                            if let Some(com_session) = get_com_session()?
                                && let Some(coclass) =
                                    com_metadata::parse_com_coclass_with_com_session(
                                        com_session,
                                        ns,
                                        cls,
                                    )?
                            {
                                com_coclasses.push(coclass);
                                continue;
                            }
                        }
                        com_metadata::ComRequestKind::NonClassicComInterface => {
                            is_non_classic_com_interface = true;
                        }
                        com_metadata::ComRequestKind::None => {}
                    }
                }
                if is_non_classic_com_interface {
                    // Public IInspectable-rooted interfaces use the WinRT projection
                    // pipeline directly. `parse_class` intentionally accepts a raw
                    // TypeDef and cannot distinguish this case on its own.
                    let is_runtime_class = if let Some(session) = get_metadata_session()? {
                        session.is_runtime_class(ns, cls)
                    } else {
                        meta::parse_namespace(&winmd, ns)?
                            .iter()
                            .any(|class| class.name == cls.as_str())
                    };
                    if !is_runtime_class {
                        let iface_opt = if let Some(session) = get_metadata_session()? {
                            session.parse_public_interface(ns, cls)?
                        } else {
                            meta::parse_public_interface(&winmd, ns, cls)?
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
                let delegate_opt = if let Some(session) = get_metadata_session()? {
                    session.parse_delegate(ns, cls)?
                } else {
                    meta::parse_delegate(&winmd, ns, cls)?
                };
                if let Some(delegate) = delegate_opt {
                    requested_winrt_interfaces.push(delegate);
                    continue;
                }
                let public_iface_opt = if let Some(session) = get_metadata_session()? {
                    session.parse_public_interface(ns, cls)?
                } else {
                    meta::parse_public_interface(&winmd, ns, cls)?
                };
                if let Some(interface) = public_iface_opt {
                    requested_winrt_interfaces.push(interface);
                    continue;
                }
                let struct_opt = if let Some(session) = get_metadata_session()? {
                    session.parse_struct(ns, cls)?
                } else {
                    meta::parse_struct(&winmd, ns, cls)?
                };
                if let Some(structure) = struct_opt {
                    requested_winrt_structs.push(structure);
                    continue;
                }
                let parsed_class = if let Some(session) = get_metadata_session()? {
                    session.parse_class(ns, cls)?
                } else {
                    meta::parse_class(&winmd, ns, cls)?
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
            // Parse all requested WinRT namespaces and merge/deduplicate with any
            // explicitly requested WinRT classes, interfaces, or structs.
            if !winrt_namespaces.is_empty() {
                let mut ns_classes = Vec::new();
                let mut ns_interfaces = Vec::new();
                let mut ns_enums = Vec::new();
                let mut ns_structs = Vec::new();
                for ns in &winrt_namespaces {
                    if let Some(session) = get_metadata_session()? {
                        ns_classes.extend(session.parse_namespace(ns)?);
                        ns_interfaces.extend(session.parse_interfaces(ns)?);
                        ns_interfaces.extend(session.parse_delegates(ns)?);
                        ns_enums.extend(session.parse_enums(ns));
                        ns_structs.extend(session.parse_structs(ns)?);
                    } else {
                        ns_classes.extend(meta::parse_namespace(&winmd, ns)?);
                        ns_interfaces.extend(meta::parse_interfaces(&winmd, ns)?);
                        ns_interfaces.extend(meta::parse_delegates(&winmd, ns)?);
                        ns_enums.extend(meta::parse_enums(&winmd, ns));
                        ns_structs.extend(meta::parse_structs(&winmd, ns)?);
                    }
                }
                let mut seen_classes: HashSet<(String, String)> = HashSet::new();
                let mut merged_classes = Vec::with_capacity(ns_classes.len() + classes.len());
                for class in ns_classes.into_iter().chain(classes) {
                    if seen_classes.insert((class.namespace.clone(), class.name.clone())) {
                        merged_classes.push(class);
                    }
                }
                classes = merged_classes;

                let mut seen_ifaces: HashSet<TypeIdentity> = HashSet::new();
                let mut merged_ifaces =
                    Vec::with_capacity(ns_interfaces.len() + requested_winrt_interfaces.len());
                for iface in ns_interfaces.into_iter().chain(requested_winrt_interfaces) {
                    if seen_ifaces.insert(iface.type_identity()) {
                        merged_ifaces.push(iface);
                    }
                }
                requested_winrt_interfaces = merged_ifaces;

                let mut seen_enums: HashSet<TypeIdentity> = HashSet::new();
                for en in ns_enums {
                    if seen_enums.insert(en.type_identity()) {
                        requested_winrt_enums.push(en);
                    }
                }

                let mut seen_structs: HashSet<TypeIdentity> = HashSet::new();
                let mut merged_structs =
                    Vec::with_capacity(ns_structs.len() + requested_winrt_structs.len());
                for st in ns_structs.into_iter().chain(requested_winrt_structs) {
                    if seen_structs.insert(st.type_identity()) {
                        merged_structs.push(st);
                    }
                }
                requested_winrt_structs = merged_structs;
            }

            let has_winrt_selection = !winrt_namespaces.is_empty()
                || !classes.is_empty()
                || !requested_winrt_interfaces.is_empty()
                || !requested_winrt_enums.is_empty()
                || !requested_winrt_structs.is_empty();
            let has_com_selection =
                !com_interfaces.is_empty() || !com_coclasses.is_empty() || native_audio_completion;
            if let Some(r) = &mut receipt {
                r.select(
                    &winrt_namespaces,
                    &class_requests,
                    has_winrt_selection,
                    &import_name,
                );
                if lang == "js"
                    && let Some(bundle) = &bootstrap
                {
                    r.runtime_import(&bundle.javascript_import());
                }
            }

            if !win32_namespaces.is_empty() && !matches!(lang.as_str(), "js" | "py") {
                return Err(format!(
                    "--lang {lang} is not supported for flat Win32 DLL exports; use --lang js or --lang py"
                ));
            }
            if !matches!(lang.as_str(), "js" | "py") && has_com_selection {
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
                         (use `--lang js` or `--lang py`). \
                         Offending inputs: {}.",
                    lang,
                    offenders.join(", "),
                ));
            }
            if lang == "py" && (has_com_selection || !win32_namespaces.is_empty()) {
                let layout =
                    PythonOutputLayout::new(&output_view.logical_root(), final_output_dir)?;
                let has_existing_winrt =
                    output_view.is_file(layout.package_prefix().join("__init__.py"));
                if !has_winrt_selection && !has_existing_winrt && bootstrap.is_some() {
                    return Err(
                        "--winappsdk-version requires a WinRT package in src/<import_name>/; \
                         generate WinRT targets or omit --winappsdk-version."
                            .into(),
                    );
                }
            }

            if !has_winrt_selection
                && (!native_dll_path.is_empty()
                    || (native_dlls.is_some() && !output_view.is_file("index.js")))
            {
                return Err(
                    "--native-dll-path bundles regfree WinRT component DLLs and requires \
                         WinRT output; it is not supported for Classic COM-only or flat \
                         Win32-only generation."
                        .into(),
                );
            }

            if lang == "js" {
                if effective_module_format == javascript::JavaScriptModuleFormat::Esm {
                    if has_com_selection || !win32_namespaces.is_empty() {
                        return Err(
                            "--module-format esm is currently supported only for WinRT JavaScript \
                             bindings, not Classic COM or flat Win32 targets."
                                .into(),
                        );
                    }
                    if has_com_output_view(&output_view.scoped("com"))?
                        || !win32_output::namespace_paths(&output_view)?.is_empty()
                    {
                        return Err(format!(
                            "Cannot generate --module-format esm WinRT bindings into '{}' because \
                             it already contains Classic COM or flat Win32 outputs. Clean the \
                             output directory or choose a separate --output directory.",
                            output_view.logical_root().display()
                        ));
                    }
                }
                if runtime_classes.is_some()
                    && !has_winrt_selection
                    && (has_com_selection || !win32_namespaces.is_empty())
                {
                    return Err(
                        "--runtime-classes applies only to WinRT JavaScript bindings, not \
                         Classic COM or flat Win32 targets."
                            .into(),
                    );
                }
                if (has_com_selection || !win32_namespaces.is_empty())
                    && existing_javascript_module_format_view(&output_view)?
                        == Some(javascript::JavaScriptModuleFormat::Esm)
                {
                    return Err(format!(
                        "Cannot generate Classic COM or flat Win32 outputs into '{}' because \
                         existing WinRT bindings there use --module-format esm. Use a separate \
                         --output directory or regenerate the WinRT bindings with --module-format cjs.",
                        output_view.logical_root().display()
                    ));
                }
            }

            if !win32_namespaces.is_empty() && lang == "js" {
                win32_output::generate(
                    &output_view,
                    &winmd,
                    &win32_namespaces,
                    &import_name,
                    dry_run,
                    bootstrap.is_some(),
                    receipt.as_mut(),
                )?;
                if !has_winrt_selection && !has_com_selection {
                    if !dry_run {
                        if let Some(bootstrap) = bootstrap {
                            bootstrap.write(&output_view, pyi)?;
                        }
                        if let Some(native_dlls) = native_dlls {
                            native_dlls.write(&output_view, pyi)?;
                        }
                    }
                    drop(output_view);
                    return receipt::finish(receipt, output_transaction, None);
                }
            }

            if !win32_namespaces.is_empty() && lang == "py" {
                let win32_warn_paths = win32_output_py::generate(
                    &output_view,
                    &winmd,
                    &win32_namespaces,
                    pyi,
                    dry_run,
                    receipt.as_mut(),
                )?;
                if !dry_run {
                    python_output_paths::warn(final_output_dir, &win32_warn_paths)?;
                }
                if !has_winrt_selection && !has_com_selection {
                    let mut emitted_wheel: Option<PathBuf> = None;
                    if !dry_run {
                        if let Some(bootstrap) = bootstrap {
                            bootstrap.write(&output_view, pyi)?;
                        }
                        if let Some(native_dlls) = native_dlls {
                            native_dlls.write(&output_view, pyi)?;
                        }
                        emitted_wheel = finalize_python_packaging_and_wheel_view(
                            &output_view,
                            output_transaction.as_ref(),
                            final_output_dir,
                            emit_wheel,
                            false,
                            pyi,
                            false,
                            true,
                        )?;
                    }
                    drop(output_view);
                    receipt::finish(receipt, output_transaction, emitted_wheel.as_deref())?;
                    if !preview && let Some(wheel_path) = emitted_wheel {
                        progress!("Emitted wheel {}", wheel_path.display());
                    }
                    return Ok(());
                }
            }

            // Classic COM occupies its own `com/` subpackage so its symbols
            // cannot collide with or leak into the WinRT root surface.
            if has_com_selection && lang == "py" {
                let com_view = output_view.scoped("com");
                let unsafe_metadata: std::sync::OnceLock<
                    Result<com::capability::MetadataSetIdentity, String>,
                > = std::sync::OnceLock::new();
                let com_session = get_com_session()?
                    .ok_or_else(|| format!("Failed to load Classic COM metadata from {winmd}"))?;

                enum PyComWorkItem<'a> {
                    AudioCompletion,
                    Interface(&'a com_metadata::ComInterfaceMeta),
                    Coclass(&'a com_metadata::ComCoclassMeta),
                }

                let mut work_items = Vec::with_capacity(
                    com_interfaces.len()
                        + com_coclasses.len()
                        + usize::from(native_audio_completion),
                );
                if native_audio_completion {
                    work_items.push(PyComWorkItem::AudioCompletion);
                }
                work_items.extend(com_interfaces.iter().map(PyComWorkItem::Interface));
                work_items.extend(com_coclasses.iter().map(PyComWorkItem::Coclass));

                let projected_results = parallel_map_indexed(&work_items, |item| match item {
                    PyComWorkItem::AudioCompletion => {
                        let out = com::generate_py_audio_completion_files_with_session(
                            &winmd,
                            com_session,
                        )?;
                        let module = com::canonical_py_module_path(
                            com_metadata::completion::AUDIO_NAMESPACE,
                            com_metadata::completion::AUDIO_EXPORT,
                        )?;
                        let mut files = vec![(format!("{module}.py"), out.py)];
                        if pyi {
                            files.push((format!("{module}.pyi"), out.pyi));
                        }
                        files.extend(out.extra_files);
                        Ok(com_output_py::PlannedPyComRoot {
                            root: "Windows.Win32.Media.Audio.ActivateAudioInterfaceAsync".into(),
                            name: com_metadata::completion::AUDIO_EXPORT.into(),
                            files,
                            unsafe_support: None,
                            summary: None,
                            no_callable_error: None,
                        })
                    }
                    PyComWorkItem::Interface(com_iface) => {
                        let root = format!(
                            "{}.{}",
                            com_iface.interface.namespace, com_iface.interface.name
                        );
                        let name = com_iface.interface.name.clone();
                        match com::generate_py_com_interface_files_with_session(
                            com_iface,
                            &winmd,
                            com_session,
                        ) {
                            Ok(out) => {
                                let module = com::canonical_py_module_path(
                                    &com_iface.interface.namespace,
                                    &name,
                                )?;
                                let mut files = vec![(format!("{module}.py"), out.py)];
                                if pyi {
                                    files.push((format!("{module}.pyi"), out.pyi));
                                }
                                files.extend(out.extra_files);
                                Ok(com_output_py::PlannedPyComRoot {
                                    root,
                                    name,
                                    files,
                                    unsafe_support: None,
                                    summary: None,
                                    no_callable_error: None,
                                })
                            }
                            Err(safe_error) => {
                                let identity = unsafe_metadata
                                    .get_or_init(|| {
                                        com::capability::metadata_set_identity_for_session(
                                            com_session,
                                        )
                                    })
                                    .as_ref()
                                    .map_err(Clone::clone)?;
                                let unsafe_output =
                                    com::generate_py_unsafe_interface_files_with_metadata(
                                        com_iface,
                                        identity,
                                    )
                                    .map_err(|error| {
                                        format!(
                                            "Classic-COM Python unsafe codegen for {name} failed after safe projection failed ({safe_error}): {error}"
                                        )
                                    })?;
                                let files = match (
                                    unsafe_output.py.clone(),
                                    unsafe_output.pyi.clone(),
                                ) {
                                    (Some(py_code), Some(pyi_code)) => {
                                        let mut files = vec![(
                                            format!("unsafe/{}.py", unsafe_output.module_path),
                                            py_code,
                                        )];
                                        if pyi {
                                            files.push((
                                                format!("unsafe/{}.pyi", unsafe_output.module_path),
                                                pyi_code,
                                            ));
                                        }
                                        files
                                    }
                                    (None, None) => Vec::new(),
                                    _ => {
                                        return Err(format!(
                                            "Classic-COM Python unsafe codegen for {name} produced an incomplete class"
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
                                Ok(com_output_py::PlannedPyComRoot {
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
                                })
                            }
                        }
                    }
                    PyComWorkItem::Coclass(coclass) => {
                        let root = format!("{}.{}", coclass.namespace, coclass.name);
                        let out = com::generate_py_com_coclass_files_with_session(
                            coclass,
                            &winmd,
                            com_session,
                        )
                        .map_err(|e| {
                            format!(
                                "Classic-COM Python coclass codegen for {} failed: {}",
                                coclass.name, e
                            )
                        })?;
                        let module =
                            com::canonical_py_module_path(&coclass.namespace, &coclass.name)?;
                        let mut files = vec![(format!("{module}.py"), out.py)];
                        if pyi {
                            files.push((format!("{module}.pyi"), out.pyi));
                        }
                        files.extend(out.extra_files);
                        Ok(com_output_py::PlannedPyComRoot {
                            root,
                            name: coclass.name.clone(),
                            files,
                            unsafe_support: None,
                            summary: None,
                            no_callable_error: None,
                        })
                    }
                });
                let generated = projected_results
                    .into_iter()
                    .collect::<Result<Vec<_>, String>>()?;

                if let Some(r) = &mut receipt {
                    for item in &generated {
                        r.com(
                            &item.root,
                            &item.name,
                            &item.files,
                            item.unsafe_support.as_ref(),
                        );
                    }
                }
                let (mut planned_files, mut root_files) =
                    com_output_py::collect_planned_py_com_files(&generated, pyi)?;

                if !dry_run {
                    com_view.ensure_safe_parent(".dynwinrt-write-check")?;
                    let unsafe_package = com_output_py::prepare_py_generated_unsafe_package_view(
                        &com_view, &generated, pyi,
                    )?;
                    for (file_name, content) in unsafe_package.runtime_files {
                        com_output_py::insert_planned_py_com_file(
                            &mut planned_files,
                            file_name,
                            content,
                        )?;
                    }
                    for output in generated
                        .iter()
                        .filter(|output| output.unsafe_support.is_some())
                    {
                        let files = root_files.entry(output.root.clone()).or_default();
                        files.insert("unsafe/_runtime.py".into());
                        if pyi {
                            files.insert("unsafe/_runtime.pyi".into());
                        }
                    }
                    let manifest_update = com_output_py::prepare_py_com_manifest_view(
                        &com_view,
                        &root_files,
                        &planned_files,
                        pyi,
                    )?;
                    let remove_py_typed = manifest_update.remove_py_typed;
                    com_output_py::apply_py_com_manifest_view(&com_view, manifest_update)?;
                    if !pyi {
                        com_output_py::remove_generated_py_com_stubs_view(
                            &com_view,
                            remove_py_typed,
                        )?;
                    }
                    for file_name in planned_files.keys() {
                        com_view.ensure_safe_destination(file_name)?;
                    }
                    let batch: Vec<(&String, &String)> = planned_files.iter().collect();
                    com_view.write_str_batch(&batch)?;
                    if let Some(support_json) = &unsafe_package.support_json {
                        com_view.ensure_safe_destination("unsafe/support.json")?;
                        com_view.write_str("unsafe/support.json", support_json)?;
                    }
                    if unsafe_package.remove_existing {
                        com_output_py::remove_py_generated_unsafe_package_files_view(&com_view)?;
                    }
                    let mut warn_paths =
                        com_output_py::write_py_com_package_indexes_view(&com_view, pyi)?;
                    if unsafe_package.support_json.is_some() {
                        warn_paths.extend(com_output_py::write_py_unsafe_package_indexes_view(
                            &com_view, pyi,
                        )?);
                    }
                    python_output_paths::warn(final_output_dir, &warn_paths)?;
                } else {
                    let mut dry_run_paths = BTreeSet::new();
                    for file in planned_files.keys() {
                        let rel = Path::new("com").join(file);
                        dry_run_paths.insert(rel.clone());
                        let mut parent = rel.parent();
                        while let Some(dir) = parent
                            && !dir.as_os_str().is_empty()
                        {
                            dry_run_paths.insert(dir.join("__init__.py"));
                            if pyi {
                                dry_run_paths.insert(dir.join("__init__.pyi"));
                            }
                            parent = dir.parent();
                        }
                    }
                    python_output_paths::warn(
                        final_output_dir,
                        &dry_run_paths.into_iter().collect::<Vec<_>>(),
                    )?;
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
                                progress!(
                                    "[dry-run] Report-only {}Unsafe {{\"metadataComplete\":{metadata_complete},\"manual\":{manual},\"blocked\":{blocked},\"reasons\":{}}}",
                                    output.name,
                                    serde_json::to_string(&reasons)
                                        .expect("serializing string reasons cannot fail")
                                );
                            } else {
                                progress!(
                                    "[dry-run] Would generate {}Unsafe (metadata-complete: {metadata_complete}, manual: {manual}, blocked: {blocked}, Python COM)",
                                    output.name
                                );
                            }
                        } else {
                            progress!("[dry-run] Would generate {} (Python COM)", output.name);
                        }
                    } else if let Some((metadata_complete, manual, blocked)) = output.summary {
                        if output.no_callable_error.is_some() {
                            progress!(
                                "Generated {}Unsafe support report (raw metadata-complete: {metadata_complete}, manual: {manual}, blocked: {blocked}; no callable class, Python COM)",
                                output.name
                            );
                        } else {
                            progress!(
                                "Generated {}Unsafe (raw metadata-complete: {metadata_complete}, manual executable: {manual}, blocked omitted: {blocked}, Python COM)",
                                output.name
                            );
                        }
                    } else {
                        let main_count = if pyi { 2 } else { 1 };
                        let emitted = output
                            .files
                            .iter()
                            .filter(|(f, _)| pyi || !f.ends_with(".pyi"))
                            .count();
                        progress!(
                            "Generated {} ({} primary + {} extras, Python COM)",
                            output.name,
                            main_count,
                            emitted.saturating_sub(main_count)
                        );
                    }
                }

                let no_callable_errors = generated
                    .iter()
                    .filter_map(|output| output.no_callable_error.clone())
                    .collect::<Vec<_>>();
                let allow_report_only_com_commit = bootstrap.is_none()
                    && !from_spec
                    && !has_winrt_selection
                    && win32_namespaces.is_empty()
                    && class_requests.len() == 1;
                if !no_callable_errors.is_empty() && !allow_report_only_com_commit {
                    return Err(no_callable_errors.join("\n"));
                }

                if !has_winrt_selection {
                    if !no_callable_errors.is_empty() {
                        drop(com_view);
                        drop(output_view);
                        if !dry_run
                            && !preview
                            && let Some(transaction) = output_transaction.take()
                        {
                            transaction.commit()?;
                        }
                        return Err(no_callable_errors.join("\n"));
                    }
                    let mut emitted_wheel: Option<PathBuf> = None;
                    if !dry_run {
                        if let Some(bootstrap) = bootstrap {
                            bootstrap.write(&output_view, pyi)?;
                        }
                        if let Some(native_dlls) = native_dlls {
                            native_dlls.write(&output_view, pyi)?;
                        }
                        emitted_wheel = finalize_python_packaging_and_wheel_view(
                            &output_view,
                            output_transaction.as_ref(),
                            final_output_dir,
                            emit_wheel,
                            false,
                            pyi,
                            true,
                            !win32_namespaces.is_empty(),
                        )?;
                    }
                    drop(com_view);
                    drop(output_view);
                    receipt::finish(receipt, output_transaction, emitted_wheel.as_deref())?;
                    if !preview && let Some(wheel_path) = emitted_wheel {
                        progress!("Emitted wheel {}", wheel_path.display());
                    }
                    return Ok(());
                }
            }

            // Classic COM occupies its own ESM subpackage so its symbols
            // cannot collide with or leak into the WinRT root barrel.
            if has_com_selection && lang == "js" {
                let com_view = output_view.scoped("com");
                let unsafe_metadata: std::sync::OnceLock<
                    Result<com::capability::MetadataSetIdentity, String>,
                > = std::sync::OnceLock::new();
                let com_session = get_com_session()?
                    .ok_or_else(|| format!("Failed to load Classic COM metadata from {winmd}"))?;

                // Project every requested COM interface into memory FIRST,
                // before writing anything. A later interface's projection
                // failure (e.g. an unsupported native struct) must not
                // leave an earlier interface's files newly written on
                // disk — this batch is all-or-nothing. Pre-existing files
                // from a prior, separate invocation (incremental
                // generation) are untouched either way, since we never
                // delete anything here.
                enum JsComWorkItem<'a> {
                    AudioCompletion,
                    Interface(&'a com_metadata::ComInterfaceMeta),
                    Coclass(&'a com_metadata::ComCoclassMeta),
                }

                let mut work_items = Vec::with_capacity(
                    com_interfaces.len()
                        + com_coclasses.len()
                        + usize::from(native_audio_completion),
                );
                if native_audio_completion {
                    work_items.push(JsComWorkItem::AudioCompletion);
                }
                work_items.extend(com_interfaces.iter().map(JsComWorkItem::Interface));
                work_items.extend(com_coclasses.iter().map(JsComWorkItem::Coclass));

                let projected_results = parallel_map_indexed_with_init(
                    &work_items,
                    || project::set_import_name(&import_name),
                    |item| match item {
                        JsComWorkItem::AudioCompletion => {
                            let out = com::generate_audio_completion_files_with_session(
                                &winmd,
                                com_session,
                            )?;
                            let module = com::canonical_module_path(
                                com_metadata::completion::AUDIO_NAMESPACE,
                                com_metadata::completion::AUDIO_EXPORT,
                            )?;
                            let mut files = vec![
                                (format!("{module}.js"), out.js),
                                (format!("{module}.d.ts"), out.dts),
                            ];
                            files.extend(out.extra_files);
                            Ok(PlannedComRoot {
                                root: "Windows.Win32.Media.Audio.ActivateAudioInterfaceAsync"
                                    .into(),
                                name: com_metadata::completion::AUDIO_EXPORT.into(),
                                files,
                                unsafe_support: None,
                                summary: None,
                                no_callable_error: None,
                            })
                        }
                        JsComWorkItem::Interface(com_iface) => {
                            let root = format!(
                                "{}.{}",
                                com_iface.interface.namespace, com_iface.interface.name
                            );
                            let name = com_iface.interface.name.clone();
                            match com::generate_com_interface_files_with_session(
                                com_iface,
                                &winmd,
                                com_session,
                            ) {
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
                                    Ok(PlannedComRoot {
                                        root,
                                        name,
                                        files,
                                        unsafe_support: None,
                                        summary: None,
                                        no_callable_error: None,
                                    })
                                }
                                Err(safe_error) => {
                                    let identity = unsafe_metadata
                                        .get_or_init(|| {
                                            com::capability::metadata_set_identity_for_session(
                                                com_session,
                                            )
                                        })
                                        .as_ref()
                                        .map_err(Clone::clone)?;
                                    let unsafe_output =
                                    com::generate_unsafe_interface_files_with_metadata(
                                        com_iface,
                                        identity,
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
                                            (
                                                format!("unsafe/{}.js", unsafe_output.module_path),
                                                js,
                                            ),
                                            (
                                                format!(
                                                    "unsafe/{}.d.ts",
                                                    unsafe_output.module_path
                                                ),
                                                dts,
                                            ),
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
                                    Ok(PlannedComRoot {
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
                                    })
                                }
                            }
                        }
                        JsComWorkItem::Coclass(coclass) => {
                            let out = com::generate_com_coclass_files_with_session(
                                coclass,
                                &winmd,
                                com_session,
                            )
                            .map_err(|e| {
                                format!(
                                    "Classic-COM coclass codegen for {} failed: {}",
                                    coclass.name, e
                                )
                            })?;
                            let module =
                                com::canonical_module_path(&coclass.namespace, &coclass.name)?;
                            let mut files = vec![
                                (format!("{module}.js"), out.js),
                                (format!("{module}.d.ts"), out.dts),
                            ];
                            files.extend(out.extra_files);
                            Ok(PlannedComRoot {
                                root: format!("{}.{}", coclass.namespace, coclass.name),
                                name: coclass.name.clone(),
                                files,
                                unsafe_support: None,
                                summary: None,
                                no_callable_error: None,
                            })
                        }
                    },
                );
                let generated = projected_results
                    .into_iter()
                    .collect::<Result<Vec<_>, String>>()?;

                if let Some(r) = &mut receipt {
                    for item in &generated {
                        r.com(
                            &item.root,
                            &item.name,
                            &item.files,
                            item.unsafe_support.as_ref(),
                        );
                    }
                }
                let (mut planned_files, mut root_files) = collect_planned_com_files(&generated)?;

                if !dry_run {
                    com_view.ensure_safe_parent(".dynwinrt-write-check")?;
                    let unsafe_package =
                        prepare_generated_unsafe_package_view(&com_view, &generated)?;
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
                    let manifest_update = prepare_com_generation_manifest_view(
                        &com_view,
                        &root_files,
                        &planned_files,
                    )?;
                    apply_com_generation_manifest_view(&com_view, manifest_update)?;
                    for file_name in planned_files.keys() {
                        com_view.ensure_safe_destination(file_name)?;
                    }
                    let batch: Vec<(&String, &String)> = planned_files.iter().collect();
                    com_view.write_str_batch(&batch)?;
                    if unsafe_package.remove_existing {
                        remove_generated_unsafe_package_files_view(&com_view)?;
                    }
                    write_com_js_barrel_view(&com_view)?;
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
                                progress!(
                                    "[dry-run] Report-only {}Unsafe {{\"metadataComplete\":{metadata_complete},\"manual\":{manual},\"blocked\":{blocked},\"reasons\":{}}}",
                                    output.name,
                                    serde_json::to_string(&reasons)
                                        .expect("serializing string reasons cannot fail")
                                );
                            } else {
                                progress!(
                                    "[dry-run] Would generate {}Unsafe (metadata-complete: {metadata_complete}, manual: {manual}, blocked: {blocked})",
                                    output.name
                                );
                            }
                        } else {
                            progress!("[dry-run] Would generate {}", output.name);
                        }
                    } else {
                        if let Some((metadata_complete, manual, blocked)) = output.summary {
                            if output.no_callable_error.is_some() {
                                progress!(
                                    "Generated {}Unsafe support report (raw metadata-complete: {metadata_complete}, manual: {manual}, blocked: {blocked}; no callable class)",
                                    output.name
                                );
                            } else {
                                progress!(
                                    "Generated {}Unsafe (raw metadata-complete: {metadata_complete}, manual executable: {manual}, blocked omitted: {blocked})",
                                    output.name
                                );
                            }
                        } else {
                            progress!(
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
                // Preserve legacy single-target Classic COM report-only persistence ONLY
                // when generating a single COM target without `--spec` or WinAppSDK
                // bootstrap. In batch mode (`--spec` or multi-target invocations), fail
                // closed without committing any partial output across domains.
                let allow_report_only_com_commit = bootstrap.is_none()
                    && !from_spec
                    && !has_winrt_selection
                    && win32_namespaces.is_empty()
                    && class_requests.len() == 1;
                if !no_callable_errors.is_empty() && !allow_report_only_com_commit {
                    return Err(no_callable_errors.join("\n"));
                }
                if !has_winrt_selection {
                    if !dry_run {
                        finalize_com_generation_view(&output_view)?;
                    }
                    if !no_callable_errors.is_empty() {
                        drop(com_view);
                        drop(output_view);
                        if !preview && let Some(transaction) = output_transaction.take() {
                            transaction.commit()?;
                        }
                        return Err(no_callable_errors.join("\n"));
                    }
                    if !dry_run {
                        if let Some(bootstrap) = bootstrap {
                            bootstrap.write(&output_view, pyi)?;
                        }
                        if let Some(native_dlls) = native_dlls {
                            native_dlls.write(&output_view, pyi)?;
                        }
                    }
                    drop(com_view);
                    drop(output_view);
                    return receipt::finish(receipt, output_transaction, None);
                }
            }

            if lang == "py" && !dry_run {
                if is_namespace_mode {
                    clean_python_generated_output_view(&output_view)?;
                } else if !pyi {
                    remove_all_generated_python_stubs_view(&output_view)?;
                }
            }

            let has_winrt_roots = !classes.is_empty()
                || !requested_winrt_interfaces.is_empty()
                || !requested_winrt_enums.is_empty()
                || !requested_winrt_structs.is_empty();
            let mut implicit_interfaces = requested_winrt_interfaces;
            if !classes.is_empty() {
                if let Some(session) = get_metadata_session()? {
                    winui::add_implicit_classes_with_session(session, &mut classes)?;
                    winui::add_implicit_interfaces_with_session(
                        session,
                        &classes,
                        &mut implicit_interfaces,
                    )?;
                } else {
                    winui::add_implicit_classes(&winmd, &mut classes)?;
                    winui::add_implicit_interfaces(&winmd, &classes, &mut implicit_interfaces)?;
                }
            }
            let existing_python_identities = if lang == "py" && !dry_run && !is_namespace_mode {
                read_python_type_inventory_view(&output_view)?
                    .into_iter()
                    .map(|typ| typ.identity)
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let summary = generate_for_types_with_structs_session_view(
                if has_winrt_roots || is_namespace_mode {
                    get_metadata_session()?
                } else {
                    None
                },
                &winmd,
                &output_view,
                final_output_dir,
                classes,
                implicit_interfaces,
                requested_winrt_enums,
                requested_winrt_structs,
                dry_run,
                &lang,
                &import_name,
                pyi,
                raw_object_returns,
                effective_module_format,
                effective_runtime_classes,
                &doc_table,
                &existing_python_identities,
                receipt.as_mut(),
            )?;
            let total_classes = summary.total_classes;
            let total_interfaces = summary.total_interfaces;
            let total_enums = summary.total_enums;
            let total_structs = summary.total_structs;

            // Write (or append to) the index file for Python (JS barrels are
            // already emitted inside `generate_for_types_with_structs_session_view`).
            if !dry_run
                && lang == "py"
                && (!is_namespace_mode
                    || (total_classes + total_interfaces + total_enums + total_structs) > 0)
            {
                if let Some(py_index) = summary.python_index {
                    let ambiguous_owned;
                    let ambiguous = if let Some(session) = get_metadata_session()? {
                        session.ambiguous_named_type_names()
                    } else {
                        ambiguous_owned = meta::ambiguous_named_type_names(&winmd);
                        &ambiguous_owned
                    };
                    write_python_package_indexes_with_structs_view(
                        &output_view,
                        &py_index.classes,
                        &py_index.interfaces,
                        &py_index.enums,
                        &py_index.explicit_structs,
                        ambiguous,
                        pyi,
                        !is_namespace_mode,
                    )?;
                }
                record_python_supplemental_types_view(&output_view, &summary.shared_interfaces)?;
            }

            if is_namespace_mode {
                if dry_run {
                    if total_structs > 0 {
                        progress!(
                            "Done. {} class(es) + {} interface(s) + {} enum(s) + {} struct(s) validated (dry run)",
                            total_classes,
                            total_interfaces,
                            total_enums,
                            total_structs,
                        );
                    } else {
                        progress!(
                            "Done. {} class(es) + {} interface(s) + {} enum(s) validated (dry run)",
                            total_classes,
                            total_interfaces,
                            total_enums,
                        );
                    }
                } else if lang == "py" {
                    python_namespace_summary =
                        Some((total_classes, total_interfaces, total_enums, total_structs));
                } else if total_structs > 0 {
                    progress!(
                        "Done. {} class(es) + {} interface(s) + {} enum(s) + {} struct(s) generated in {}",
                        total_classes,
                        total_interfaces,
                        total_enums,
                        total_structs,
                        final_output_dir.display()
                    );
                } else {
                    progress!(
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
                    bootstrap.write(&output_view, pyi)?;
                }
                if let Some(native_dlls) = native_dlls {
                    native_dlls.write(&output_view, pyi)?;
                }
            }
            let mut emitted_wheel: Option<PathBuf> = None;
            if lang == "py" && !dry_run {
                emitted_wheel = finalize_python_packaging_and_wheel_view(
                    &output_view,
                    output_transaction.as_ref(),
                    final_output_dir,
                    emit_wheel,
                    true,
                    pyi,
                    false,
                    false,
                )?;
            }
            drop(output_view);
            receipt::finish(receipt, output_transaction, emitted_wheel.as_deref())?;
            if !preview && let Some(wheel_path) = emitted_wheel {
                progress!("Emitted wheel {}", wheel_path.display());
            }
            if let Some((classes, interfaces, enums, structs)) = python_namespace_summary {
                if structs > 0 {
                    progress!(
                        "Done. {classes} class(es) + {interfaces} interface(s) + {enums} enum(s) + {structs} struct(s) generated in {}",
                        final_output_dir.display()
                    );
                } else {
                    progress!(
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
    let summary = generate_for_types_with_structs_session_view(
        None,
        winmd,
        &OutputView::direct(output_dir),
        final_output_dir,
        classes,
        interfaces,
        enums,
        Vec::new(),
        dry_run,
        lang,
        runtime_import_name,
        pyi,
        false,
        javascript::JavaScriptModuleFormat::Cjs,
        javascript::JavaScriptRuntimeClassesMode::Eager,
        doc_table,
        existing_python_identities,
        None,
    )?;
    Ok((
        summary.total_classes,
        summary.total_interfaces,
        summary.total_enums,
        summary.shared_interfaces,
    ))
}

#[allow(clippy::too_many_arguments)]
fn generate_for_types_with_structs_session_view(
    session: Option<&meta::MetadataSession>,
    winmd: &str,
    output: &OutputView<'_>,
    final_output_dir: &Path,
    classes: Vec<meta::ClassMeta>,
    interfaces: Vec<meta::InterfaceMeta>,
    enums: Vec<TypeMeta>,
    structs: Vec<TypeMeta>,
    dry_run: bool,
    lang: &str,
    runtime_import_name: &str,
    pyi: bool,
    raw_object_returns: bool,
    module_format: javascript::JavaScriptModuleFormat,
    runtime_classes_mode: javascript::JavaScriptRuntimeClassesMode,
    doc_table: &DocTable,
    existing_python_identities: &[python::PythonTypeIdentity],
    receipt: Option<&mut receipt::Receipt>,
) -> Result<GeneratedTypesSummary, String> {
    let has_inputs =
        !classes.is_empty() || !interfaces.is_empty() || !enums.is_empty() || !structs.is_empty();
    let owned_session = if has_inputs && session.is_none() {
        meta::MetadataSession::try_open(winmd)?
    } else {
        None
    };
    let session = session.or(owned_session.as_ref());
    let mut all_classes = classes;
    let mut all_interfaces = interfaces;
    let mut all_enums = enums;
    let mut all_structs = structs;
    if has_inputs {
        let deps = resolve_dependencies_for_lang_with_session(
            session,
            winmd,
            &all_classes,
            &all_interfaces,
            &all_enums,
            &all_structs,
            lang,
        )?;
        all_classes.extend(deps.classes);
        all_interfaces.extend(deps.interfaces);
        all_enums.extend(deps.enums);
    }
    let (previous_javascript_inventory, cached_retained_struct_helpers) = if lang != "py" {
        if dry_run {
            check_javascript_layout_inventory_view(output)?;
        } else {
            ensure_javascript_layout_inventory_view(output)?;
        }
        read_javascript_type_inventory_view(output)?
    } else {
        (JavaScriptTypeInventory::default(), BTreeMap::new())
    };
    if lang != "py" && output.is_file(JAVASCRIPT_TYPE_INVENTORY) {
        let same_runtime = match previous_javascript_inventory.runtime_import.as_deref() {
            Some(previous) => previous == runtime_import_name,
            None => legacy_javascript_runtime_matches(output, runtime_import_name),
        };
        if !same_runtime {
            return Err(format!(
                "Existing JavaScript bindings in '{}' do not match requested --import-name {runtime_import_name:?}. Use the original --import-name or clean the output directory and regenerate.",
                output.logical_root().display()
            ));
        }
        if previous_javascript_inventory.module_format != module_format {
            return Err(format!(
                "Existing JavaScript bindings in '{}' use --module-format {}, which conflicts \
                 with requested --module-format {}. Pass --module-format {} to match the existing \
                 output, or clean the output directory and regenerate.",
                output.logical_root().display(),
                previous_javascript_inventory.module_format.as_str(),
                module_format.as_str(),
                previous_javascript_inventory.module_format.as_str(),
            ));
        }
        if previous_javascript_inventory.runtime_classes != runtime_classes_mode {
            return Err(format!(
                "Existing JavaScript bindings in '{}' use --runtime-classes {}, which conflicts \
                 with requested --runtime-classes {}. Pass --runtime-classes {} to match the \
                 existing output, or clean the output directory and regenerate.",
                output.logical_root().display(),
                previous_javascript_inventory.runtime_classes.as_str(),
                runtime_classes_mode.as_str(),
                previous_javascript_inventory.runtime_classes.as_str(),
            ));
        }
    }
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
        let mut context = javascript::create_javascript_projection_context_with_options(
            identities,
            previous_javascript_records.iter().cloned(),
            runtime_import_name,
            runtime_classes_mode,
        )?;
        let helper_records = previous_javascript_records
            .iter()
            .chain(current_javascript_records.iter())
            .map(|record| (record.identity.clone(), record.clone()))
            .collect::<BTreeMap<_, _>>();
        let merged_records = helper_records.into_values().collect::<Vec<_>>();
        context.configure_implementation_helpers(&merged_records);
        context.configure_runtime_classes(&merged_records);
        context.set_raw_object_returns(raw_object_returns);
        context.set_module_format(module_format);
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
        let retained_cache =
            (!previous_javascript_records.is_empty()).then_some(&cached_retained_struct_helpers);
        validate_generated_struct_helper_identities_with_plan_view(
            &context,
            output,
            &current_struct_helpers,
            None,
            retained_cache,
        )?;
        if !output.is_file(JAVASCRIPT_TYPE_INVENTORY) {
            ensure_uninventoried_javascript_targets_absent_view(&context, output)?;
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
                migrate_python_implementation_inventory_with_session_view(
                    session,
                    winmd,
                    output,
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
            if let Some(r) = receipt {
                r.python(
                    python_context.as_ref().unwrap(),
                    &python_type_identities_with_structs(
                        &all_classes,
                        &emittable_interfaces,
                        &all_enums,
                        &resolved_python_structs,
                    ),
                );
            }
            generate_py_files_with_precomputed_structs_view(
                python_context
                    .as_ref()
                    .expect("Python generation context must be available"),
                output,
                &all_classes,
                &python_interfaces,
                &all_enums,
                &all_structs,
                &python_shared,
                precomputed_py_structs,
                &shared_iids,
                pyi,
                raw_object_returns,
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
                write_python_package_indexes_view(
                    output,
                    &[],
                    &public_upgrades,
                    &[],
                    ambiguous,
                    pyi,
                    true,
                )?;
            }
        } else {
            let context = javascript_context.as_ref().expect("JavaScript context");
            ensure_non_self_reexporting_runtime_import(output, context.runtime_import_name())?;
            ensure_writable_runtime_module_files_view(output, module_format)?;
            let mut plan = generate_js_files_with_structs_view(
                context,
                output,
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
            write_retained_javascript_projected_aliases_view(
                context,
                output,
                &retained_javascript_renames,
            )?;
            let retained_cache = (!previous_javascript_records.is_empty())
                .then_some(&cached_retained_struct_helpers);
            validate_generated_struct_helper_identities_with_plan_view(
                context,
                output,
                &BTreeMap::new(),
                Some(&plan.modules),
                retained_cache,
            )?;
            let emitted_records = emitted_javascript_type_records_view(
                context,
                output,
                &previous_javascript_records,
                &current_javascript_records,
            )?;
            write_javascript_type_inventory_view(
                output,
                &emitted_records,
                module_format,
                runtime_classes_mode,
                context.runtime_import_name(),
            )?;
            write_runtime_classes_module_view(output, context, &emitted_records)?;
            if let Some(r) = receipt {
                r.javascript(context, &plan);
            }
            write_js_barrel_and_manifest_with_runtime_view(
                output,
                &mut plan,
                context.runtime_import_name(),
                module_format,
                runtime_classes_mode,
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

fn legacy_javascript_runtime_matches(output: &OutputView<'_>, runtime_import: &str) -> bool {
    // preview.25 predates the runtime re-export. Require at least one declaration
    // and check both when present, since either may reveal a different runtime.
    let has_runtime = output.exists("_runtime.d.ts");
    if has_runtime {
        let Ok(dts) = output.read_to_string("_runtime.d.ts") else {
            return false;
        };
        if dts.replace("\r\n", "\n") != package::render_winrt_runtime_dts(runtime_import) {
            return false;
        }
    }
    if !output.exists("lifetime.d.ts") {
        return has_runtime;
    }
    output.read_to_string("lifetime.d.ts").is_ok_and(|dts| {
        dts.lines().next()
            == javascript::lifetime::lifetime_module_dts(runtime_import)
                .lines()
                .next()
    })
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct JavaScriptTypeInventory {
    version: u32,
    runtime_import: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "javascript::JavaScriptModuleFormat::is_default"
    )]
    module_format: javascript::JavaScriptModuleFormat,
    #[serde(
        default,
        skip_serializing_if = "javascript::JavaScriptRuntimeClassesMode::is_default"
    )]
    runtime_classes: javascript::JavaScriptRuntimeClassesMode,
    records: Vec<javascript::JavaScriptTypeLayoutRecord>,
}

fn existing_javascript_module_format_view(
    output: &OutputView<'_>,
) -> Result<Option<javascript::JavaScriptModuleFormat>, String> {
    if !output.is_file(JAVASCRIPT_TYPE_INVENTORY) {
        return Ok(None);
    }
    let content = output
        .read_to_string(JAVASCRIPT_TYPE_INVENTORY)
        .map_err(|error| {
            format!(
                "Failed to read {}: {error}",
                output.display_path(JAVASCRIPT_TYPE_INVENTORY).display()
            )
        })?;
    let inventory = serde_json::from_str::<JavaScriptTypeInventory>(&content).map_err(|error| {
        format!(
            "Invalid JavaScript type inventory {}: {error}",
            output.display_path(JAVASCRIPT_TYPE_INVENTORY).display()
        )
    })?;
    if inventory.version != JAVASCRIPT_TYPE_INVENTORY_VERSION {
        return Err(format!(
            "Unsupported or invalid JavaScript type inventory in {}",
            output.display_path(JAVASCRIPT_TYPE_INVENTORY).display()
        ));
    }
    Ok(Some(inventory.module_format))
}

fn ensure_javascript_layout_inventory_view(output: &OutputView<'_>) -> Result<(), String> {
    if !output.is_dir("") {
        return Ok(());
    }
    check_javascript_layout_inventory_view(output)
}

fn check_javascript_layout_inventory_view(output: &OutputView<'_>) -> Result<(), String> {
    if !output.is_dir("") {
        return Ok(());
    }
    if output.is_file(JAVASCRIPT_TYPE_INVENTORY) {
        return Ok(());
    }
    fn contains_generated_implementation(output: &OutputView<'_>, current: &Path) -> bool {
        let Ok(entries) = output.read_dir(current) else {
            return false;
        };
        let at_root = current.as_os_str().is_empty();
        for entry in entries {
            if entry.is_link {
                continue;
            }
            if entry.is_dir {
                if at_root && (entry.file_name == "com" || entry.file_name == "win32") {
                    continue;
                }
                if contains_generated_implementation(output, &entry.relative_path) {
                    return true;
                }
                continue;
            }
            let Some(name) = entry.file_name.to_str() else {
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
                    | "_runtime.js"
                    | "_runtime.mjs"
                    | "_runtime.d.ts"
                    | "_runtime_classes.js"
                    | "_runtime_classes.d.ts"
                    | "_winappsdk.js"
                    | "_native_dlls.js"
                    | "package.json"
            ) {
                continue;
            }
            if (name.ends_with(".js") || name.ends_with(".d.ts"))
                && output
                    .read_to_string(&entry.relative_path)
                    .map(|content| content.starts_with("// Generated by dynwinrt-codegen"))
                    .unwrap_or(false)
            {
                return true;
            }
        }
        false
    }

    if contains_generated_implementation(output, Path::new("")) {
        return Err(format!(
            "Existing JavaScript bindings in '{}' use the legacy flat layout and cannot be \
             updated incrementally without type identities. Remove that generated directory \
             and regenerate it once to migrate to the namespace layout.",
            output.logical_root().display()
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
            record.implementation_helpers = javascript::class_implementation_helper_records(class);
            record.reserved_symbols =
                javascript::implementation_reserved_symbols(std::slice::from_ref(class), &[]);
            record.runtime_class = Some(javascript::JavaScriptRuntimeClassRecord {
                projectable: class
                    .default_interface
                    .as_ref()
                    .is_some_and(|di| !di.iid.is_empty()),
                is_sealed: class.is_sealed,
                ancestor_classes: class
                    .ancestor_classes
                    .iter()
                    .map(|ancestor| format!("{}.{}", ancestor.namespace, ancestor.name))
                    .collect(),
            });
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

#[cfg(test)]
fn read_javascript_type_inventory(output_dir: &Path) -> Result<JavaScriptTypeInventory, String> {
    Ok(read_javascript_type_inventory_view(&OutputView::direct(output_dir))?.0)
}

type RetainedStructHelperCache = BTreeMap<String, Vec<(String, String)>>;

fn read_javascript_type_inventory_view(
    output: &OutputView<'_>,
) -> Result<(JavaScriptTypeInventory, RetainedStructHelperCache), String> {
    if output.is_dir("") {
        if let Some(tx) = output.transaction() {
            // `OutputTransaction::begin` already scanned `final_dir` for all
            // links/reparse points; O(1) check avoids a redundant full-tree walk.
            if let Some(link) = tx.retained_links().first() {
                return Err(format!(
                    "Generated JavaScript output contains linked path '{}'",
                    output.display_path(&link.relative_path).display()
                ));
            }
        } else {
            let root = output.logical_root();
            if !output_contains_current_directory(&root)? {
                ensure_generated_tree_has_no_links(&root)?;
            }
        }
    }
    if !output.is_file(JAVASCRIPT_TYPE_INVENTORY) {
        return Ok((JavaScriptTypeInventory::default(), BTreeMap::new()));
    }
    let content = output
        .read_to_string(JAVASCRIPT_TYPE_INVENTORY)
        .map_err(|error| {
            format!(
                "Failed to read {}: {error}",
                output.display_path(JAVASCRIPT_TYPE_INVENTORY).display()
            )
        })?;
    let mut inventory =
        serde_json::from_str::<JavaScriptTypeInventory>(&content).map_err(|error| {
            format!(
                "Invalid JavaScript type inventory {}: {error}",
                output.display_path(JAVASCRIPT_TYPE_INVENTORY).display()
            )
        })?;
    if inventory.version != JAVASCRIPT_TYPE_INVENTORY_VERSION {
        return Err(format!(
            "Unsupported or invalid JavaScript type inventory in {}",
            output.display_path(JAVASCRIPT_TYPE_INVENTORY).display()
        ));
    }
    validate_javascript_type_layout_records(&inventory.records, &[])?;
    let cached_helpers = validate_javascript_inventory_files_view(
        output,
        &inventory.records,
        inventory.module_format,
        inventory.runtime_classes,
    )?;
    hydrate_legacy_javascript_helpers_view(
        output,
        &mut inventory.records,
        inventory.runtime_classes,
    )?;
    Ok((inventory, cached_helpers))
}

fn hydrate_legacy_javascript_helpers_view(
    output: &OutputView<'_>,
    records: &mut [javascript::JavaScriptTypeLayoutRecord],
    runtime_classes_mode: javascript::JavaScriptRuntimeClassesMode,
) -> Result<(), String> {
    if !output.is_file("index.d.ts") {
        return Ok(());
    }
    let index = output.read_to_string("index.d.ts").map_err(|error| {
        format!(
            "Failed to read {}: {error}",
            output.display_path("index.d.ts").display()
        )
    })?;
    let context = javascript::create_javascript_projection_context_with_options(
        records.iter().map(|record| record.identity.clone()),
        std::iter::empty::<javascript::JavaScriptTypeLayoutRecord>(),
        "@microsoft/dynwinrt",
        runtime_classes_mode,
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
                    output.display_path("index.d.ts").display()
                )
            })?;
            record.implementation_helpers.push(helper);
        }
    }
    for record in records.iter_mut().filter(|record| {
        record.identity.kind == javascript::JavaScriptTypeKind::Class
            && record.runtime_class.is_none()
    }) {
        let target = context
            .target_for_identity(&record.identity)
            .expect("inventory identity");
        let js_rel = format!("{}.js", target.canonical_module);
        let projectable = output
            .read_to_string(&js_rel)
            .map(|js| js.contains("static _fromNativeBorrowed("))
            .unwrap_or(false);
        record.runtime_class = Some(javascript::JavaScriptRuntimeClassRecord {
            projectable,
            is_sealed: true,
            ancestor_classes: Vec::new(),
        });
    }
    Ok(())
}

fn js_module_exports_implementation(
    content: &str,
    module_format: javascript::JavaScriptModuleFormat,
    kind: javascript::JavaScriptTypeKind,
    implementation_name: &str,
) -> bool {
    match module_format {
        javascript::JavaScriptModuleFormat::Cjs => match kind {
            javascript::JavaScriptTypeKind::Delegate => {
                content.contains(&format!("exports.IID_{implementation_name} ="))
            }
            javascript::JavaScriptTypeKind::Struct => {
                content.contains(&format!("exports.pack{implementation_name} ="))
            }
            _ => content.contains(&format!("exports.{implementation_name} =")),
        },
        javascript::JavaScriptModuleFormat::Esm => match kind {
            javascript::JavaScriptTypeKind::Delegate => {
                content.contains(&format!("export const IID_{implementation_name} ="))
            }
            javascript::JavaScriptTypeKind::Struct => {
                content.contains(&format!("export function pack{implementation_name}("))
            }
            _ => {
                content.contains(&format!("export class {implementation_name} "))
                    || content.contains(&format!("export const {implementation_name} ="))
                    || content.contains(&format!("export function {implementation_name}("))
            }
        },
    }
}

fn validate_javascript_inventory_files_view(
    output: &OutputView<'_>,
    records: &[javascript::JavaScriptTypeLayoutRecord],
    module_format: javascript::JavaScriptModuleFormat,
    runtime_classes_mode: javascript::JavaScriptRuntimeClassesMode,
) -> Result<RetainedStructHelperCache, String> {
    let context = javascript::create_javascript_projection_context_with_options(
        records.iter().map(|record| record.identity.clone()),
        records.iter().cloned(),
        "@microsoft/dynwinrt",
        runtime_classes_mode,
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
    let shared_output = output_contains_current_directory(&output.logical_root())?;
    let expected_namespace_roots = expected_canonical
        .iter()
        .filter_map(|module| module.split('/').next().map(str::to_string))
        .collect::<BTreeSet<_>>();
    let classic_com_modules = output
        .read_to_string("com/index.d.ts")
        .map(|index| {
            collect_com_index_modules(&index)
                .into_iter()
                .map(|module| format!("com/{module}"))
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();

    // Collect all candidate `.js` files once, then read + validate headers,
    // implementation exports, and struct helper identities in a single parallel pass.
    let mut js_candidates: Vec<(String, PathBuf)> = Vec::new();
    fn collect_js_candidates(
        output: &OutputView<'_>,
        current: &Path,
        candidates: &mut Vec<(String, PathBuf)>,
        shared_output: bool,
        expected_namespace_roots: &BTreeSet<String>,
        classic_com_modules: &BTreeSet<String>,
    ) {
        let Ok(entries) = output.read_dir(current) else {
            return;
        };
        let at_root = current.as_os_str().is_empty();
        for entry in entries {
            if entry.is_dir {
                if at_root
                    && entry.file_name.to_str().is_some_and(|name| {
                        matches!(name, "com" | "win32") && !expected_namespace_roots.contains(name)
                    })
                {
                    continue;
                }
                if shared_output
                    && at_root
                    && entry
                        .file_name
                        .to_str()
                        .is_none_or(|name| !expected_namespace_roots.contains(name))
                {
                    continue;
                }
                collect_js_candidates(
                    output,
                    &entry.relative_path,
                    candidates,
                    shared_output,
                    expected_namespace_roots,
                    classic_com_modules,
                );
                continue;
            }
            if !entry.is_file {
                continue;
            }
            let Some(name) = entry.file_name.to_str() else {
                continue;
            };
            if !name.ends_with(".js")
                || matches!(
                    name,
                    "index.js"
                        | "index.proxy.js"
                        | "index.getter.js"
                        | "lifetime.js"
                        | "_runtime.js"
                        | "_runtime_classes.js"
                        | "_winappsdk.js"
                        | "_native_dlls.js"
                )
            {
                continue;
            }
            let canonical = entry
                .relative_path
                .with_extension("")
                .to_string_lossy()
                .replace('\\', "/");
            if !classic_com_modules.contains(&canonical) {
                candidates.push((canonical, entry.relative_path));
            }
        }
    }
    collect_js_candidates(
        output,
        Path::new(""),
        &mut js_candidates,
        shared_output,
        &expected_namespace_roots,
        &classic_com_modules,
    );

    let records_by_identity = records
        .iter()
        .map(|record| (&record.identity, record))
        .collect::<HashMap<_, _>>();
    let expected_export_by_canonical: HashMap<&str, (javascript::JavaScriptTypeKind, &str)> =
        targets
            .iter()
            .map(|target| {
                let record = records_by_identity[&target.identity];
                (
                    target.canonical_module.as_str(),
                    (target.identity.kind, record.implementation_name.as_str()),
                )
            })
            .collect();

    struct ScannedJsModule {
        canonical: String,
        rel_path: PathBuf,
        is_generated: bool,
        export_present: bool,
        struct_helpers: Vec<(String, String)>,
    }

    let scanned = parallel_map_indexed(&js_candidates, |(canonical, rel_path)| {
        let Ok(content) = output.read_to_string(rel_path) else {
            return ScannedJsModule {
                canonical: canonical.clone(),
                rel_path: rel_path.clone(),
                is_generated: false,
                export_present: false,
                struct_helpers: Vec::new(),
            };
        };
        let is_generated = content.starts_with("// Generated by dynwinrt-codegen");
        if !is_generated {
            return ScannedJsModule {
                canonical: canonical.clone(),
                rel_path: rel_path.clone(),
                is_generated: false,
                export_present: false,
                struct_helpers: Vec::new(),
            };
        }
        let export_present = expected_export_by_canonical
            .get(canonical.as_str())
            .is_none_or(|(kind, impl_name)| {
                js_module_exports_implementation(&content, module_format, *kind, impl_name)
            });
        let struct_helpers = generated_struct_helper_identities(&content);
        ScannedJsModule {
            canonical: canonical.clone(),
            rel_path: rel_path.clone(),
            is_generated: true,
            export_present,
            struct_helpers,
        }
    });

    let mut actual_canonical = BTreeSet::new();
    let mut scan_by_canonical = HashMap::with_capacity(scanned.len());
    for item in scanned {
        if item.is_generated {
            actual_canonical.insert(item.canonical.clone());
            scan_by_canonical.insert(item.canonical.clone(), item);
        }
    }

    if actual_canonical != expected_canonical {
        let summarize =
            |values: BTreeSet<String>| values.into_iter().take(5).collect::<Vec<_>>().join(", ");
        return Err(format!(
            "JavaScript generated type inventory does not match '{}' (missing canonical: [{}]; \
             unexpected canonical: [{}])",
            output.logical_root().display(),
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

    let mut cached_helpers = BTreeMap::new();
    for target in &targets {
        for suffix in ["js", "d.ts"] {
            let rel = format!("{}.{suffix}", target.canonical_module);
            if !output.is_file(&rel) {
                return Err(format!(
                    "JavaScript generated type inventory references missing files for `{}.{}`",
                    target.identity.namespace, target.identity.name
                ));
            }
        }
        let record = records_by_identity[&target.identity];
        if let Some(scanned) = scan_by_canonical.remove(&target.canonical_module) {
            if !scanned.export_present {
                return Err(format!(
                    "JavaScript type inventory implementation `{}` is missing from '{}'",
                    record.implementation_name,
                    output.display_path(&scanned.rel_path).display()
                ));
            }
            if !scanned.struct_helpers.is_empty() {
                cached_helpers.insert(target.canonical_module.clone(), scanned.struct_helpers);
            }
        } else {
            let js_rel = format!("{}.js", target.canonical_module);
            let js = output.read_to_string(&js_rel).map_err(|error| {
                format!(
                    "Failed to read {}: {error}",
                    output.display_path(&js_rel).display()
                )
            })?;
            let (kind, impl_name) = &expected_export_by_canonical[target.canonical_module.as_str()];
            if !js_module_exports_implementation(&js, module_format, *kind, impl_name) {
                return Err(format!(
                    "JavaScript type inventory implementation `{}` is missing from '{}'",
                    record.implementation_name,
                    output.display_path(&js_rel).display()
                ));
            }
            let helpers = generated_struct_helper_identities(&js);
            if !helpers.is_empty() {
                cached_helpers.insert(target.canonical_module.clone(), helpers);
            }
        }
    }
    Ok(cached_helpers)
}

fn ensure_uninventoried_javascript_targets_absent_view(
    context: &javascript::JavaScriptProjectionContext,
    output: &OutputView<'_>,
) -> Result<(), String> {
    for target in context.output_targets() {
        for suffix in ["js", "d.ts"] {
            let rel = format!("{}.{suffix}", target.canonical_module);
            if output.exists(&rel) {
                return Err(format!(
                    "Existing JavaScript canonical module '{}' has no type inventory. Remove the \
                     incomplete generated output and regenerate it.",
                    output.display_path(&rel).display()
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

fn write_retained_javascript_projected_aliases_view(
    context: &javascript::JavaScriptProjectionContext,
    output: &OutputView<'_>,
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
        let js_rel = format!("{}.js", target.canonical_module);
        let dts_rel = format!("{}.d.ts", target.canonical_module);
        let mut js = output.read_to_string(&js_rel).map_err(|error| {
            format!(
                "Failed to read {}: {error}",
                output.display_path(&js_rel).display()
            )
        })?;
        let mut dts = output.read_to_string(&dts_rel).map_err(|error| {
            format!(
                "Failed to read {}: {error}",
                output.display_path(&dts_rel).display()
            )
        })?;
        let implementation = &record.implementation_name;
        let new = &target.projected_name;
        let module_format = context.module_format();
        if target.projected_name != record.implementation_name
            && record.identity.kind == javascript::JavaScriptTypeKind::Delegate
        {
            if !js_module_exports_implementation(
                &js,
                module_format,
                javascript::JavaScriptTypeKind::Delegate,
                implementation,
            ) {
                return Err(format!(
                    "Retained delegate module '{}' does not export IID_{implementation}",
                    output.display_path(&js_rel).display()
                ));
            }
            let js_alias = match module_format {
                javascript::JavaScriptModuleFormat::Cjs => format!(
                    "exports.IID_{new} = exports.IID_{implementation};\n\
                     exports.{new}_PARAM_TYPES = exports.{implementation}_PARAM_TYPES;\n"
                ),
                javascript::JavaScriptModuleFormat::Esm => format!(
                    "export {{ IID_{implementation} as IID_{new}, \
                     {implementation}_PARAM_TYPES as {new}_PARAM_TYPES }};\n"
                ),
            };
            append(&mut js, js_alias);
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
            if !js_module_exports_implementation(
                &js,
                module_format,
                javascript::JavaScriptTypeKind::Struct,
                implementation,
            ) {
                return Err(format!(
                    "Retained struct module '{}' does not export `pack{implementation}`",
                    output.display_path(&js_rel).display()
                ));
            }
            let js_alias = match module_format {
                javascript::JavaScriptModuleFormat::Cjs => format!(
                    "exports.pack{new} = exports.pack{implementation};\n\
                     exports.unpack{new} = exports.unpack{implementation};\n\
                     exports.{new}_Type = exports.{implementation}_Type;\n"
                ),
                javascript::JavaScriptModuleFormat::Esm => format!(
                    "export {{ pack{implementation} as pack{new}, \
                     unpack{implementation} as unpack{new}, \
                     {implementation}_Type as {new}_Type }};\n"
                ),
            };
            append(&mut js, js_alias);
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
            if !js_module_exports_implementation(
                &js,
                module_format,
                record.identity.kind,
                implementation,
            ) {
                return Err(format!(
                    "Retained JavaScript module '{}' does not export `{implementation}`",
                    output.display_path(&js_rel).display()
                ));
            }
            append(
                &mut dts,
                format!("export {{ {implementation} as {new} }};\n"),
            );
            match module_format {
                javascript::JavaScriptModuleFormat::Cjs => {
                    append(
                        &mut js,
                        format!("exports.{new} = exports.{implementation};\n"),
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
                javascript::JavaScriptModuleFormat::Esm => {
                    append(
                        &mut js,
                        format!("export {{ {implementation} as {new} }};\n"),
                    );
                    if js.contains(&format!("export const IID_{implementation} =")) {
                        append(
                            &mut js,
                            format!("export {{ IID_{implementation} as IID_{new} }};\n"),
                        );
                        append(
                            &mut dts,
                            format!("export {{ IID_{implementation} as IID_{new} }};\n"),
                        );
                    }
                }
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
                    let helper_alias = match module_format {
                        javascript::JavaScriptModuleFormat::Cjs => format!(
                            "exports.{} = exports.{};\n",
                            helper.name, previous.implementation_name
                        ),
                        javascript::JavaScriptModuleFormat::Esm => format!(
                            "export {{ {} as {} }};\n",
                            previous.implementation_name, helper.name
                        ),
                    };
                    append(&mut js, helper_alias);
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
        output.ensure_safe_destination(&js_rel)?;
        output.ensure_safe_destination(&dts_rel)?;
        output.write_str(&js_rel, &js)?;
        output.write_str(&dts_rel, &dts)?;
    }
    Ok(())
}

fn write_javascript_type_inventory_view(
    output: &OutputView<'_>,
    records: &[javascript::JavaScriptTypeLayoutRecord],
    module_format: javascript::JavaScriptModuleFormat,
    runtime_classes: javascript::JavaScriptRuntimeClassesMode,
    runtime_import: &str,
) -> Result<(), String> {
    let inventory = JavaScriptTypeInventory {
        version: JAVASCRIPT_TYPE_INVENTORY_VERSION,
        runtime_import: Some(runtime_import.to_owned()),
        module_format,
        runtime_classes,
        records: records.to_vec(),
    };
    let content = serde_json::to_string_pretty(&inventory)
        .map_err(|error| format!("Failed to serialize JavaScript type inventory: {error}"))?;
    output.ensure_safe_destination(JAVASCRIPT_TYPE_INVENTORY)?;
    output.write_str(JAVASCRIPT_TYPE_INVENTORY, &format!("{content}\n"))?;
    Ok(())
}

fn emitted_javascript_type_records_view(
    context: &javascript::JavaScriptProjectionContext,
    output: &OutputView<'_>,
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
    let mut runtime_class_by_identity: HashMap<
        &javascript::JavaScriptTypeIdentity,
        &javascript::JavaScriptRuntimeClassRecord,
    > = HashMap::new();
    for record in current.iter().chain(previous) {
        reserved_by_identity
            .entry(&record.identity)
            .or_insert(&record.reserved_symbols);
        if let Some(rc) = &record.runtime_class {
            runtime_class_by_identity
                .entry(&record.identity)
                .or_insert(rc);
        }
    }
    context
        .output_targets()
        .into_iter()
        .filter(|target| {
            output.is_file(format!("{}.js", target.canonical_module))
                && output.is_file(format!("{}.d.ts", target.canonical_module))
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
            record.helper_compatibility_aliases = context
                .helper_compatibility_aliases(&target.identity)
                .cloned()
                .unwrap_or_default();
            record.reserved_symbols = reserved_by_identity
                .get(&target.identity)
                .map(|symbols| (*symbols).clone())
                .unwrap_or_default();
            record.runtime_class = runtime_class_by_identity
                .get(&target.identity)
                .map(|rc| (*rc).clone());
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
            let trimmed = line.trim_start();
            let declaration = trimmed
                .strip_prefix("export const ")
                .or_else(|| trimmed.strip_prefix("const "))?;
            let (name, value) = declaration.split_once("_Type = DynWinRtType.structType('")?;
            let (identity, _) = value.split_once('\'')?;
            (!name.is_empty() && !identity.is_empty())
                .then(|| (name.to_string(), identity.to_string()))
        })
        .collect()
}

fn validate_generated_struct_helper_identities_with_plan_view(
    context: &javascript::JavaScriptProjectionContext,
    output: &OutputView<'_>,
    current: &BTreeMap<String, String>,
    in_memory_modules: Option<
        &BTreeMap<String, dynwinrt_codegen::codegen::projected::GeneratedModule>,
    >,
    cached_retained_helpers: Option<&RetainedStructHelperCache>,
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
        let helpers: Vec<(String, String)> = if let Some(js) = in_memory_modules
            .and_then(|modules| modules.get(&target.canonical_module))
            .and_then(|module| module.javascript.as_deref())
        {
            generated_struct_helper_identities(js)
        } else if let Some(cache) = cached_retained_helpers {
            cache
                .get(&target.canonical_module)
                .cloned()
                .unwrap_or_default()
        } else {
            let rel = format!("{}.js", target.canonical_module);
            if !output.is_file(&rel) {
                continue;
            }
            let content = output.read_to_string(&rel).map_err(|error| {
                format!(
                    "Failed to read {}: {error}",
                    output.display_path(&rel).display()
                )
            })?;
            generated_struct_helper_identities(&content)
        };
        for (name, identity) in helpers {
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

#[cfg(test)]
fn validate_generated_struct_helper_identities(
    context: &javascript::JavaScriptProjectionContext,
    output_dir: &Path,
) -> Result<(), String> {
    validate_generated_struct_helper_identities_with_plan_view(
        context,
        &OutputView::direct(output_dir),
        &BTreeMap::new(),
        None,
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

fn load_effective_generation_plan_view(
    context: &javascript::JavaScriptProjectionContext,
    output: &OutputView<'_>,
    regenerated_modules: &HashSet<String>,
) -> Result<dynwinrt_codegen::codegen::projected::GenerationPlan, String> {
    use dynwinrt_codegen::codegen::projected::{GeneratedModule, GenerationPlan};

    let mut plan = GenerationPlan::default();
    let mut retained_public_modules = BTreeSet::new();
    for target in context.output_targets() {
        if output.is_file(format!("{}.js", target.canonical_module))
            && output.is_file(format!("{}.d.ts", target.canonical_module))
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
    let mut indexed_modules = BTreeSet::new();
    if output.is_file("index.d.ts") {
        let index = output.read_to_string("index.d.ts").map_err(|error| {
            format!(
                "Failed to read {}: {error}",
                output.display_path("index.d.ts").display()
            )
        })?;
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
                    output.display_path("index.d.ts").display()
                )
            })?;
            // COM subpaths are planned independently from the `com/` manifest.
            if module.starts_with("com/") && !plan.modules.contains_key(&module) {
                continue;
            }
            indexed_modules.insert(module.clone());
            if module == "lifetime" || module == "_runtime_classes" {
                let retained = plan
                    .modules
                    .entry(module.clone())
                    .or_insert_with(|| GeneratedModule::retained(&module));
                if type_only {
                    retained.public_type_exports.extend(names);
                } else {
                    retained.public_exports.extend(names);
                }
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
            output.display_path("index.d.ts").display()
        ));
    }
    if let Some(module) = retained_public_modules.difference(&indexed_modules).next() {
        return Err(format!(
            "Retained JavaScript module `{module}` is missing root export metadata in {}",
            output.display_path("index.d.ts").display()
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
            let mut removed_native_struct = false;
            if target.collides {
                let removed_pack = module
                    .public_exports
                    .remove(&format!("pack{}", target.identity.name));
                let removed_unpack = module
                    .public_exports
                    .remove(&format!("unpack{}", target.identity.name));
                let removed_type = module.public_type_exports.remove(&target.identity.name);
                removed_native_struct = removed_pack
                    && removed_unpack
                    && removed_type
                    && target.previous_projected_name.as_deref()
                        == Some(target.identity.name.as_str());
            }
            let retained_struct_alias = removed_native_struct
                || target.compatibility_aliases.iter().any(|alias| {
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
                    output.display_path("index.d.ts").display()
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
        let removed_native = if target.collides {
            module.public_exports.remove(&target.identity.name)
        } else {
            false
        };
        let retained_projected_alias = (removed_native
            && target.previous_projected_name.as_deref() == Some(target.identity.name.as_str()))
            || target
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
                    output.display_path("index.d.ts").display()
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

fn write_generation_plan_modules_view(
    output: &OutputView<'_>,
    plan: &dynwinrt_codegen::codegen::projected::GenerationPlan,
) -> Result<(), String> {
    let mut verified_parents = HashSet::<PathBuf>::new();
    let mut tasks: Vec<(PathBuf, PathBuf, &str, &str)> = Vec::new();
    for module in plan.modules.values() {
        let (Some(js), Some(dts)) = (&module.javascript, &module.declarations) else {
            continue;
        };
        let js_rel = PathBuf::from(format!("{}.js", module.canonical_module));
        let dts_rel = PathBuf::from(format!("{}.d.ts", module.canonical_module));
        let parent = js_rel.parent().map(Path::to_path_buf).unwrap_or_default();
        if verified_parents.insert(parent) {
            output.ensure_safe_parent(&js_rel)?;
        }
        tasks.push((js_rel, dts_rel, js.as_str(), dts.as_str()));
    }
    let mut batch: Vec<(&Path, &str)> = Vec::with_capacity(tasks.len() * 2);
    for (js_rel, dts_rel, js, dts) in &tasks {
        batch.push((js_rel.as_path(), *js));
        batch.push((dts_rel.as_path(), *dts));
    }
    let check_existing = |rel: &Path| -> Result<(), String> {
        match output.symlink_metadata(rel) {
            Ok(metadata) if is_link_or_reparse_point(&metadata) => Err(format!(
                "Refusing to write generated JavaScript through linked file '{}'",
                output.display_path(rel).display()
            )),
            Ok(metadata) if metadata.is_file() => {
                if !output
                    .file_starts_with(rel, b"// Generated by dynwinrt-codegen")
                    .unwrap_or(false)
                {
                    return Err(format!(
                        "Refusing to overwrite non-generated JavaScript binding '{}'",
                        output.display_path(rel).display()
                    ));
                }
                Ok(())
            }
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!(
                "Failed to inspect generated JavaScript destination {}: {error}",
                output.display_path(rel).display()
            )),
        }
    };
    let check_results = parallel_map_indexed(&batch, |(rel, _)| check_existing(rel));
    for result in check_results {
        result?;
    }
    output.write_str_batch(&batch)?;
    if !tasks.is_empty() {
        let mut lines = String::new();
        for (js_rel, _, _, _) in &tasks {
            if !lines.is_empty() {
                lines.push('\n');
            }
            lines.push_str("Generated ");
            lines.push_str(&output.stage_path(js_rel).display().to_string());
        }
        progress!("{lines}");
    }
    Ok(())
}

fn prepare_javascript_projected_file(
    context: &javascript::JavaScriptProjectionContext,
    projected: &mut dynwinrt_codegen::codegen::projected::ProjectedFile,
) -> Result<(javascript::JavaScriptOutputTarget, Vec<Option<String>>), String> {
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
    let target = context.configure_projected_file(projected).ok_or_else(|| {
        format!(
            "JavaScript module layout does not contain projected type `{}`",
            projected.name
        )
    })?;
    Ok((target, dependencies))
}

fn render_javascript_projected_file(
    context: &javascript::JavaScriptProjectionContext,
    projected: &dynwinrt_codegen::codegen::projected::ProjectedFile,
    target: &javascript::JavaScriptOutputTarget,
    dependencies: &[Option<String>],
) -> dynwinrt_codegen::codegen::projected::GeneratedModule {
    use dynwinrt_codegen::codegen::projected::{GeneratedModule, PlannedImport};

    let public_exports = projected.public_exports();
    let public_type_exports = projected.public_type_exports();
    let internal_exports = projected.internal_exports();
    let module_format = context.module_format();
    let mut js = render_js::render_with_format(projected, module_format);
    let mut dts = render_dts::render(projected);
    let lifetime = javascript::root_relative_module(&target.canonical_module, "lifetime");
    let runtime_classes =
        javascript::root_relative_module(&target.canonical_module, "_runtime_classes");
    dts = dts.replace(
        "from './_runtime_classes.js'",
        &format!("from '{runtime_classes}.js'"),
    );
    match module_format {
        javascript::JavaScriptModuleFormat::Cjs => {
            js = js.replace(
                "require('./lifetime.js')",
                &format!("require('{lifetime}.js')"),
            );
            js = js.replace(
                "require('./_runtime_classes.js')",
                &format!("require('{runtime_classes}.js')"),
            );
        }
        javascript::JavaScriptModuleFormat::Esm => {
            js = js.replace("from './lifetime.js'", &format!("from '{lifetime}.js'"));
            js = js.replace(
                "from './_runtime_classes.js'",
                &format!("from '{runtime_classes}.js'"),
            );
        }
    }
    if target.collides {
        if target.identity.kind == javascript::JavaScriptTypeKind::Delegate {
            match module_format {
                javascript::JavaScriptModuleFormat::Cjs => js.push_str(&format!(
                    "exports.IID_{native} = exports.IID_{projected};\n\
                     exports.{native}_PARAM_TYPES = exports.{projected}_PARAM_TYPES;\n",
                    native = target.identity.name,
                    projected = target.projected_name,
                )),
                javascript::JavaScriptModuleFormat::Esm => js.push_str(&format!(
                    "export {{ IID_{projected} as IID_{native}, \
                     {projected}_PARAM_TYPES as {native}_PARAM_TYPES }};\n",
                    native = target.identity.name,
                    projected = target.projected_name,
                )),
            }
            dts.push_str(&format!(
                "\nexport {{ IID_{projected} as IID_{native}, \
                 {projected}_PARAM_TYPES as {native}_PARAM_TYPES }};\n\
                 export type {native} = {projected};\n",
                projected = target.projected_name,
                native = target.identity.name,
            ));
        } else if target.identity.kind == javascript::JavaScriptTypeKind::Struct {
            match module_format {
                javascript::JavaScriptModuleFormat::Cjs => js.push_str(&format!(
                    "exports.pack{native} = exports.pack{projected};\n\
                     exports.unpack{native} = exports.unpack{projected};\n\
                     exports.{native}_Type = exports.{projected}_Type;\n",
                    native = target.identity.name,
                    projected = target.projected_name,
                )),
                javascript::JavaScriptModuleFormat::Esm => js.push_str(&format!(
                    "export {{ pack{projected} as pack{native}, \
                     unpack{projected} as unpack{native}, \
                     {projected}_Type as {native}_Type }};\n",
                    native = target.identity.name,
                    projected = target.projected_name,
                )),
            }
            dts.push_str(&format!(
                "\nexport {{ pack{projected} as pack{native}, \
                 unpack{projected} as unpack{native}, \
                 {projected}_Type as {native}_Type }};\n\
                 export type {native} = {projected};\n",
                projected = target.projected_name,
                native = target.identity.name,
            ));
        } else {
            if js_module_exports_implementation(
                &js,
                module_format,
                target.identity.kind,
                &target.projected_name,
            ) {
                match module_format {
                    javascript::JavaScriptModuleFormat::Cjs => js.push_str(&format!(
                        "exports.{native} = {projected};\n",
                        native = target.identity.name,
                        projected = target.projected_name,
                    )),
                    javascript::JavaScriptModuleFormat::Esm => js.push_str(&format!(
                        "export {{ {projected} as {native} }};\n",
                        native = target.identity.name,
                        projected = target.projected_name,
                    )),
                }
            }
            let has_projected_iid = match module_format {
                javascript::JavaScriptModuleFormat::Cjs => {
                    js.contains(&format!("exports.IID_{} =", target.projected_name))
                }
                javascript::JavaScriptModuleFormat::Esm => {
                    js.contains(&format!("export const IID_{} =", target.projected_name))
                }
            };
            if has_projected_iid {
                match module_format {
                    javascript::JavaScriptModuleFormat::Cjs => js.push_str(&format!(
                        "exports.IID_{native} = exports.IID_{projected};\n",
                        native = target.identity.name,
                        projected = target.projected_name,
                    )),
                    javascript::JavaScriptModuleFormat::Esm => js.push_str(&format!(
                        "export {{ IID_{projected} as IID_{native} }};\n",
                        native = target.identity.name,
                        projected = target.projected_name,
                    )),
                }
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
            match module_format {
                javascript::JavaScriptModuleFormat::Cjs => js.push_str(&format!(
                    "exports.IID_{alias} = exports.IID_{projected};\n\
                     exports.{alias}_PARAM_TYPES = exports.{projected}_PARAM_TYPES;\n",
                    projected = target.projected_name,
                )),
                javascript::JavaScriptModuleFormat::Esm => js.push_str(&format!(
                    "export {{ IID_{projected} as IID_{alias}, \
                     {projected}_PARAM_TYPES as {alias}_PARAM_TYPES }};\n",
                    projected = target.projected_name,
                )),
            }
            dts.push_str(&format!(
                "\nexport {{ IID_{projected} as IID_{alias}, \
                 {projected}_PARAM_TYPES as {alias}_PARAM_TYPES }};\n\
                 export type {alias} = {projected};\n",
                projected = target.projected_name,
            ));
        } else if target.identity.kind == javascript::JavaScriptTypeKind::Struct {
            match module_format {
                javascript::JavaScriptModuleFormat::Cjs => js.push_str(&format!(
                    "exports.pack{alias} = exports.pack{projected};\n\
                     exports.unpack{alias} = exports.unpack{projected};\n\
                     exports.{alias}_Type = exports.{projected}_Type;\n",
                    projected = target.projected_name,
                )),
                javascript::JavaScriptModuleFormat::Esm => js.push_str(&format!(
                    "export {{ pack{projected} as pack{alias}, \
                     unpack{projected} as unpack{alias}, \
                     {projected}_Type as {alias}_Type }};\n",
                    projected = target.projected_name,
                )),
            }
            dts.push_str(&format!(
                "\nexport {{ pack{projected} as pack{alias}, \
                 unpack{projected} as unpack{alias}, \
                 {projected}_Type as {alias}_Type }};\n\
                 export type {alias} = {projected};\n",
                projected = target.projected_name,
            ));
        } else {
            if js_module_exports_implementation(
                &js,
                module_format,
                target.identity.kind,
                &target.projected_name,
            ) {
                match module_format {
                    javascript::JavaScriptModuleFormat::Cjs => js.push_str(&format!(
                        "exports.{alias} = {projected};\n",
                        projected = target.projected_name,
                    )),
                    javascript::JavaScriptModuleFormat::Esm => js.push_str(&format!(
                        "export {{ {projected} as {alias} }};\n",
                        projected = target.projected_name,
                    )),
                }
            }
            let has_projected_iid = match module_format {
                javascript::JavaScriptModuleFormat::Cjs => {
                    js.contains(&format!("exports.IID_{} =", target.projected_name))
                }
                javascript::JavaScriptModuleFormat::Esm => {
                    js.contains(&format!("export const IID_{} =", target.projected_name))
                }
            };
            if has_projected_iid {
                match module_format {
                    javascript::JavaScriptModuleFormat::Cjs => js.push_str(&format!(
                        "exports.IID_{alias} = exports.IID_{projected};\n",
                        projected = target.projected_name,
                    )),
                    javascript::JavaScriptModuleFormat::Esm => js.push_str(&format!(
                        "export {{ IID_{projected} as IID_{alias} }};\n",
                        projected = target.projected_name,
                    )),
                }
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
    if let Some(wp) = projected
        .classes
        .first()
        .and_then(|class| class.writable_props.as_ref())
        && let Some(aliases) = context
            .helper_compatibility_aliases(&target.identity)
            .and_then(|by_key| by_key.get("writable-props"))
    {
        for alias_wp in aliases {
            if alias_wp != &wp.name && !has_dts_export_named(&dts, alias_wp) {
                dts.push_str(&format!(
                    "export type {{ {wp_name} as {alias_wp} }};\n",
                    wp_name = wp.name,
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
            canonical_dependency: canonical_dependency.clone(),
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
    GeneratedModule {
        canonical_module: target.canonical_module.clone(),
        package_subpath: target.canonical_module.clone(),
        javascript: Some(js),
        declarations: Some(dts),
        imports,
        public_exports,
        public_type_exports,
        primary_export,
        primary_exports,
        primary_type_exports,
        internal_exports,
        compatibility_aliases: target.compatibility_aliases.clone(),
    }
}

fn has_dts_export_named(dts: &str, target: &str) -> bool {
    fn leading_ident(s: &str) -> &str {
        s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .next()
            .unwrap_or("")
    }
    for line in dts.lines() {
        let trimmed = line.trim();
        for prefix in [
            "export interface ",
            "export declare class ",
            "export declare const ",
            "export declare function ",
            "export declare namespace ",
            "export enum ",
            "export type ",
        ] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                if !rest.starts_with('{') && leading_ident(rest) == target {
                    return true;
                }
            }
        }
        let braces = trimmed
            .strip_prefix("export type {")
            .or_else(|| trimmed.strip_prefix("export {"))
            .and_then(|rest| rest.split('}').next());
        if let Some(inner) = braces {
            for item in inner.split(',') {
                let item = item.trim();
                let exported = item
                    .split_once(" as ")
                    .map_or(item, |(_, alias)| alias.trim());
                if exported == target {
                    return true;
                }
            }
        }
    }
    false
}

fn emit_javascript_projected_file(
    context: &javascript::JavaScriptProjectionContext,
    mut projected: dynwinrt_codegen::codegen::projected::ProjectedFile,
) -> Result<dynwinrt_codegen::codegen::projected::GeneratedModule, String> {
    let (target, dependencies) = prepare_javascript_projected_file(context, &mut projected)?;
    Ok(render_javascript_projected_file(
        context,
        &projected,
        &target,
        &dependencies,
    ))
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

fn write_generated_javascript_file_verified_parent_view(
    output: &OutputView<'_>,
    rel: &Path,
    content: &str,
) -> Result<(), String> {
    match output.symlink_metadata(rel) {
        Ok(metadata) if is_link_or_reparse_point(&metadata) => {
            return Err(format!(
                "Refusing to write generated JavaScript through linked file '{}'",
                output.display_path(rel).display()
            ));
        }
        Ok(metadata) if metadata.is_file() => {
            let existing = output.read_to_string(rel).ok();
            if !existing
                .as_deref()
                .is_some_and(|existing| existing.starts_with("// Generated by dynwinrt-codegen"))
            {
                return Err(format!(
                    "Refusing to overwrite non-generated JavaScript binding '{}'",
                    output.display_path(rel).display()
                ));
            }
            if existing.as_deref() == Some(content) && output.transaction().is_some() {
                // Exact match already exists in overlay (stage or base); invoke write_str
                // so any tombstone is cleared cleanly with zero unnecessary disk write.
                output.write_str(rel, content)?;
                return Ok(());
            }
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Failed to inspect generated JavaScript destination {}: {error}",
                output.display_path(rel).display()
            ));
        }
    }
    output.write_str(rel, content)?;
    Ok(())
}

pub(crate) fn write_generated_javascript_file_view(
    output: &OutputView<'_>,
    rel: &Path,
    content: &str,
) -> Result<(), String> {
    output.ensure_safe_parent(rel)?;
    write_generated_javascript_file_verified_parent_view(output, rel, content)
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
    generate_js_files_with_structs_view(
        context,
        &OutputView::direct(output_dir),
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
fn generate_js_files_with_structs_view(
    context: &javascript::JavaScriptProjectionContext,
    output: &OutputView<'_>,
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
    let mut plan = load_effective_generation_plan_view(context, output, &regenerated_modules)?;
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
    }

    let mut work_items: Vec<JsWorkItem<'_>> = Vec::new();
    let mut class_work_items: Vec<&meta::ClassMeta> = Vec::new();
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
        class_work_items.push(class);
        emitted_class_names.insert(class.name.clone());
    }

    // Configure closure-scoped shared standalone interface registrations,
    // shared required-interface prototype mixins, and enum type descriptors
    // strictly from modules emitted in THIS generation closure (never from
    // stale/retained prior-run modules).
    let mut closure_context = context.clone();
    closure_context.configure_shared_interface_registrations(work_items.iter().filter_map(
        |item| match item {
            JsWorkItem::Interface(iface) => Some(*iface),
            _ => None,
        },
    ));
    closure_context.configure_shared_enum_types(work_items.iter().filter_map(|item| match item {
        JsWorkItem::Enum(en) => Some(*en),
        _ => None,
    }));
    let context = &closure_context;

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
            JsWorkItem::Enum(en) => match project::project_enum_with_context(context, en) {
                Some(projected) => emit_javascript_projected_file(context, projected).map(Some),
                None => Ok(None),
            },
            JsWorkItem::Struct(structure) => {
                match project::project_struct(context, structure, known_types) {
                    Some(projected) => emit_javascript_projected_file(context, projected).map(Some),
                    None => Ok(None),
                }
            }
        },
    );
    for module in projected_modules {
        if let Some(module) = module? {
            plan.insert(module)?;
        }
    }

    let mut projected_classes = parallel_map_indexed_with_init(
        &class_work_items,
        || project::set_import_name(&runtime_import),
        |class| {
            project::project_class(
                context,
                class,
                known_types,
                delegate_type_names,
                shared_iids,
                delegate_sigs,
                delegate_sig_refs,
            )
        },
    );
    project::link_writable_props_inheritance(context, &class_work_items, &mut projected_classes);
    let prepared_classes = projected_classes
        .into_iter()
        .map(|mut projected| {
            let (target, dependencies) =
                prepare_javascript_projected_file(context, &mut projected)?;
            Ok::<_, String>((projected, target, dependencies))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let class_modules =
        parallel_map_indexed(&prepared_classes, |(projected, target, dependencies)| {
            render_javascript_projected_file(context, projected, target, dependencies)
        });
    for module in class_modules {
        plan.insert(module)?;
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
        let module_format = context.module_format();
        let mut stub_js = match module_format {
            javascript::JavaScriptModuleFormat::Cjs => format!(
                "// Generated by dynwinrt-codegen \u{2014} do not edit\n\
                 // Placeholder for a class whose default interface has no IID in\n\
                 // the loaded winmd graph. Any attempt to use it will throw.\n\
                 const __unavailable = () => {{ throw new Error(\"'{name}' has no default interface in the loaded winmd graph and cannot be constructed. Add its owning package to `additionalWinmds` / `additionalRefs`.\"); }};\n\
                 class {name} {{ constructor() {{ __unavailable(); }} }}\n\
                 exports.{name} = {name};\n",
                name = class.name,
            ),
            javascript::JavaScriptModuleFormat::Esm => format!(
                "// Generated by dynwinrt-codegen \u{2014} do not edit\n\
                 // Placeholder for a class whose default interface has no IID in\n\
                 // the loaded winmd graph. Any attempt to use it will throw.\n\
                 const __unavailable = () => {{ throw new Error(\"'{name}' has no default interface in the loaded winmd graph and cannot be constructed. Add its owning package to `additionalWinmds` / `additionalRefs`.\"); }};\n\
                 export class {name} {{ constructor() {{ __unavailable(); }} }}\n",
                name = class.name,
            ),
        };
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
            match module_format {
                javascript::JavaScriptModuleFormat::Cjs => stub_js.push_str(&format!(
                    "exports.{native} = {projected};\n",
                    native = target.identity.name,
                    projected = target.projected_name,
                )),
                javascript::JavaScriptModuleFormat::Esm => stub_js.push_str(&format!(
                    "export {{ {projected} as {native} }};\n",
                    native = target.identity.name,
                    projected = target.projected_name,
                )),
            }
            stub_dts.push_str(&format!(
                "export {{ {projected} as {native} }};\n",
                projected = target.projected_name,
                native = target.identity.name,
            ));
        }
        for alias in &target.compatibility_aliases {
            match module_format {
                javascript::JavaScriptModuleFormat::Cjs => stub_js.push_str(&format!(
                    "exports.{alias} = {projected};\n",
                    projected = target.projected_name,
                )),
                javascript::JavaScriptModuleFormat::Esm => stub_js.push_str(&format!(
                    "export {{ {projected} as {alias} }};\n",
                    projected = target.projected_name,
                )),
            }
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
    write_generation_plan_modules_view(output, &plan)?;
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
    write_js_barrel_and_manifest_with_runtime_view(
        &OutputView::direct(output_dir),
        plan,
        "@microsoft/dynwinrt",
        javascript::JavaScriptModuleFormat::Cjs,
        javascript::JavaScriptRuntimeClassesMode::Eager,
    )
}

fn write_js_barrel_and_manifest_with_runtime_view(
    output: &OutputView<'_>,
    plan: &mut dynwinrt_codegen::codegen::projected::GenerationPlan,
    runtime_import: &str,
    module_format: javascript::JavaScriptModuleFormat,
    runtime_classes_mode: javascript::JavaScriptRuntimeClassesMode,
) -> Result<(), String> {
    use dynwinrt_codegen::codegen::projected::GeneratedModule;

    write_lifetime_module_with_runtime_view(output, runtime_import, module_format, plan)?;
    write_runtime_module_with_format_view(output, runtime_import, module_format)?;
    if runtime_classes_mode == javascript::JavaScriptRuntimeClassesMode::OnDemand {
        let rc_mod = plan
            .modules
            .entry("_runtime_classes".into())
            .or_insert_with(|| GeneratedModule::retained("_runtime_classes"));
        rc_mod.public_exports.extend(
            ["registerRuntimeClass", "registerRuntimeClasses"]
                .into_iter()
                .map(str::to_string),
        );
        rc_mod.public_type_exports.extend(
            [
                "ProjectableRuntimeClass",
                "RuntimeClassLoader",
                "RuntimeClassEntry",
            ]
            .into_iter()
            .map(str::to_string),
        );
    }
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
    if output.exists(".index.ts") {
        output.ensure_safe_destination(".index.ts")?;
        output.remove_file(".index.ts")?;
    }

    // Remove the previous opt-in getter barrel name if it exists from older
    // generated output. `index.js` is now the getter barrel and
    // `index.proxy.js` is the explicit compatibility path.
    if output.exists("index.getter.js") {
        output.ensure_safe_destination("index.getter.js")?;
        output.remove_file("index.getter.js")?;
    }

    plan.validate_dependencies()?;
    let index_content = plan.render_root_index();

    match module_format {
        javascript::JavaScriptModuleFormat::Cjs => {
            let js_content = typescript::esm_index_to_cjs_static_getter(&index_content);
            output.ensure_safe_destination("index.js")?;
            output.write_str("index.js", &js_content)?;

            let mjs_content = typescript::esm_index_to_esm(&index_content);
            output.ensure_safe_destination("index.mjs")?;
            output.write_str("index.mjs", &mjs_content)?;

            let proxy_content = typescript::esm_index_to_cjs_lazy(&index_content);
            output.ensure_safe_destination("index.proxy.js")?;
            output.write_str("index.proxy.js", &proxy_content)?;
        }
        javascript::JavaScriptModuleFormat::Esm => {
            let js_content = typescript::esm_index_to_native_esm(&index_content);
            output.ensure_safe_destination("index.js")?;
            output.write_str("index.js", &js_content)?;
        }
    }

    output.ensure_safe_destination("index.d.ts")?;
    output.write_str("index.d.ts", &index_content)?;

    write_bindings_manifest_with_plan_view(output, Some(plan), module_format)?;

    progress!("Generated {}", output.stage_path("index.js").display());
    Ok(())
}

fn finalize_com_generation_view(output: &OutputView<'_>) -> Result<(), String> {
    write_bindings_manifest_view(output)
}

fn has_winrt_root_view(output: &OutputView<'_>) -> bool {
    ["index.mjs", "index.proxy.js", "lifetime.js"]
        .iter()
        .any(|name| output.is_file(name))
}

fn winrt_runtime_files(
    module_format: javascript::JavaScriptModuleFormat,
) -> &'static [&'static str] {
    match module_format {
        javascript::JavaScriptModuleFormat::Cjs => GENERATED_WINRT_RUNTIME_FILES,
        javascript::JavaScriptModuleFormat::Esm => GENERATED_WINRT_RUNTIME_FILES_ESM,
    }
}

fn has_winrt_runtime_view(
    output: &OutputView<'_>,
    module_format: javascript::JavaScriptModuleFormat,
) -> bool {
    winrt_runtime_files(module_format)
        .iter()
        .all(|name| output.is_file(name))
}

pub(crate) fn write_bindings_manifest_view(output: &OutputView<'_>) -> Result<(), String> {
    write_bindings_manifest_with_plan_view(output, None, javascript::JavaScriptModuleFormat::Cjs)
}

fn write_bindings_manifest_with_plan_view(
    output: &OutputView<'_>,
    plan: Option<&dynwinrt_codegen::codegen::projected::GenerationPlan>,
    module_format: javascript::JavaScriptModuleFormat,
) -> Result<(), String> {
    let has_winrt_root = has_winrt_root_view(output);
    let has_winrt_runtime = has_winrt_root && has_winrt_runtime_view(output, module_format);
    let winrt_subpath_names = if let Some(plan) = plan {
        plan.package_subpaths()
    } else if has_winrt_root {
        collect_subpath_names_from_dir_view(output)?
    } else {
        BTreeSet::new()
    };
    let content = match module_format {
        javascript::JavaScriptModuleFormat::Esm => {
            package::render_winrt_esm_package_json(&winrt_subpath_names, has_winrt_runtime)
        }
        javascript::JavaScriptModuleFormat::Cjs => {
            let has_com_output = has_com_output_view(&output.scoped("com"))?;
            let win32_namespaces = win32_output::namespace_paths(output)?;
            package::render_bindings_package_json_with_win32(
                &package::BindingsPackageManifestInput {
                    has_winrt_root,
                    has_winrt_runtime,
                    has_com_output,
                    winrt_subpath_names: &winrt_subpath_names,
                },
                &win32_namespaces,
            )
        }
    };
    output.ensure_safe_destination("package.json")?;
    output.write_str("package.json", &content)?;
    Ok(())
}

#[cfg(test)]
fn write_lifetime_module(output_dir: &Path) -> Result<(), String> {
    write_lifetime_module_with_runtime_view(
        &OutputView::direct(output_dir),
        "@microsoft/dynwinrt",
        javascript::JavaScriptModuleFormat::Cjs,
        &Default::default(),
    )
}

fn write_runtime_classes_module_view(
    output: &OutputView<'_>,
    context: &javascript::JavaScriptProjectionContext,
    records: &[javascript::JavaScriptTypeLayoutRecord],
) -> Result<(), String> {
    let content = javascript::runtime_classes::render_runtime_classes_module_with_options(
        context,
        records,
        context.module_format(),
        context.runtime_classes_mode(),
    );
    output.ensure_safe_destination("_runtime_classes.js")?;
    output
        .write_str("_runtime_classes.js", &content)
        .map_err(|e| format!("Failed to write _runtime_classes.js: {e}"))?;
    if context.runtime_classes_mode() == javascript::JavaScriptRuntimeClassesMode::OnDemand {
        output.ensure_safe_destination("_runtime_classes.d.ts")?;
        output
            .write_str(
                "_runtime_classes.d.ts",
                &javascript::runtime_classes::runtime_classes_module_dts(
                    context.runtime_import_name(),
                ),
            )
            .map_err(|e| format!("Failed to write _runtime_classes.d.ts: {e}"))?;
    }
    Ok(())
}

fn write_lifetime_module_with_runtime_view(
    output: &OutputView<'_>,
    runtime_import: &str,
    module_format: javascript::JavaScriptModuleFormat,
    plan: &dynwinrt_codegen::codegen::projected::GenerationPlan,
) -> Result<(), String> {
    output.ensure_safe_destination("lifetime.js")?;
    output.ensure_safe_destination("lifetime.d.ts")?;
    let shim;
    let js = if javascript::lifetime::support_subpath(runtime_import).is_some() {
        let mut capabilities = javascript::lifetime::SupportCapabilities::default();
        for (name, module) in &plan.modules {
            if matches!(name.as_str(), "lifetime" | "_runtime_classes") {
                continue;
            }
            if let Some(js) = &module.javascript {
                capabilities.include_module(js);
            } else {
                let retained = output
                    .read_to_string(format!("{name}.js"))
                    .map_err(|e| format!("Failed to read retained module {name}.js: {e}"))?;
                capabilities.include_module(&retained);
            }
        }
        shim = capabilities.shim(module_format);
        &shim
    } else {
        javascript::lifetime::lifetime_module_js(module_format)
    };
    output
        .write_str("lifetime.js", js)
        .map_err(|e| format!("Failed to write lifetime.js: {e}"))?;
    output
        .write_str(
            "lifetime.d.ts",
            &javascript::lifetime::lifetime_module_dts(runtime_import),
        )
        .map_err(|e| format!("Failed to write lifetime.d.ts: {e}"))?;
    Ok(())
}

const GENERATED_WINRT_RUNTIME_FILES: &[&str] = &["_runtime.js", "_runtime.mjs", "_runtime.d.ts"];
const GENERATED_WINRT_RUNTIME_FILES_ESM: &[&str] = &["_runtime.js", "_runtime.d.ts"];
const SELF_REEXPORT_RUNTIME_NAMES: &[&str] = &[
    "_runtime",
    "_runtime.js",
    "_runtime.mjs",
    "_runtime.cjs",
    "_runtime.d.ts",
];

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(component);
                }
            }
            other => normalized.push(other),
        }
    }
    normalized
}

fn paths_match_for_host(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        let strip_verbatim = |p: &Path| {
            let s = p.to_string_lossy();
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_ascii_lowercase()
        };
        strip_verbatim(left) == strip_verbatim(right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn ensure_non_self_reexporting_runtime_import(
    output: &OutputView<'_>,
    runtime_import: &str,
) -> Result<(), String> {
    let trimmed = runtime_import.trim();
    let spec = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    if spec.eq_ignore_ascii_case("@winapp/bindings/runtime") {
        return Err(format!(
            "Refusing to emit generated ./runtime subpath that self-reexports --import-name {runtime_import:?}; choose a distinct runtime module path or package name"
        ));
    }

    let normalized_spec = spec.replace('\\', "/");
    let candidate_path = if let Some(rest) = normalized_spec.strip_prefix("file:///") {
        #[cfg(windows)]
        {
            Some(PathBuf::from(rest))
        }
        #[cfg(not(windows))]
        {
            Some(PathBuf::from(format!("/{rest}")))
        }
    } else if normalized_spec.starts_with("./")
        || normalized_spec.starts_with("../")
        || normalized_spec == "."
        || normalized_spec == ".."
    {
        Some(PathBuf::from(&normalized_spec))
    } else {
        let path = Path::new(&normalized_spec);
        path.is_absolute().then(|| path.to_path_buf())
    };

    let Some(candidate_path) = candidate_path else {
        return Ok(());
    };

    let logical_root = if output.logical_root().is_absolute() {
        normalize_lexical_path(&output.logical_root())
    } else if let Ok(cwd) = std::env::current_dir() {
        normalize_lexical_path(&cwd.join(output.logical_root()))
    } else {
        normalize_lexical_path(&output.logical_root())
    };
    let mut base_roots = vec![logical_root.clone()];
    if let Ok(canonical_root) = fs::canonicalize(output.logical_root()) {
        let canonical_root = normalize_lexical_path(&canonical_root);
        if !base_roots
            .iter()
            .any(|root| paths_match_for_host(root, &canonical_root))
        {
            base_roots.push(canonical_root);
        }
    }

    for base_root in &base_roots {
        let resolved = if candidate_path.is_absolute() {
            normalize_lexical_path(&candidate_path)
        } else {
            normalize_lexical_path(&base_root.join(&candidate_path))
        };
        for target in SELF_REEXPORT_RUNTIME_NAMES {
            if paths_match_for_host(&resolved, &base_root.join(target)) {
                return Err(format!(
                    "Refusing to emit generated ./runtime subpath that self-reexports --import-name {runtime_import:?}; choose a distinct runtime module path or package name"
                ));
            }
        }
    }
    Ok(())
}

fn ensure_writable_runtime_module_files_view(
    output: &OutputView<'_>,
    module_format: javascript::JavaScriptModuleFormat,
) -> Result<(), String> {
    for name in winrt_runtime_files(module_format) {
        let rel = Path::new(name);
        output.ensure_safe_destination(rel)?;
        match output.symlink_metadata(rel) {
            Ok(metadata) if is_link_or_reparse_point(&metadata) => {
                return Err(format!(
                    "Refusing to write generated JavaScript through linked file '{}'",
                    output.display_path(rel).display()
                ));
            }
            Ok(metadata) if metadata.is_file() => {
                let existing = output.read_to_string(rel).ok();
                if !existing
                    .as_deref()
                    .is_some_and(|text| text.starts_with("// Generated by dynwinrt-codegen"))
                {
                    return Err(format!(
                        "Refusing to overwrite non-generated JavaScript binding '{}'",
                        output.display_path(rel).display()
                    ));
                }
            }
            Ok(metadata) if metadata.is_dir() => {
                return Err(format!(
                    "Refusing to overwrite directory '{}' with generated runtime subpath file",
                    output.display_path(rel).display()
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "Failed to inspect generated JavaScript destination {}: {error}",
                    output.display_path(rel).display()
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
fn write_runtime_module_with_runtime_view(
    output: &OutputView<'_>,
    runtime_import: &str,
) -> Result<(), String> {
    write_runtime_module_with_format_view(
        output,
        runtime_import,
        javascript::JavaScriptModuleFormat::Cjs,
    )
}

fn write_runtime_module_with_format_view(
    output: &OutputView<'_>,
    runtime_import: &str,
    module_format: javascript::JavaScriptModuleFormat,
) -> Result<(), String> {
    ensure_non_self_reexporting_runtime_import(output, runtime_import)?;
    ensure_writable_runtime_module_files_view(output, module_format)?;
    match module_format {
        javascript::JavaScriptModuleFormat::Cjs => {
            write_generated_javascript_file_view(
                output,
                Path::new("_runtime.js"),
                &package::render_winrt_runtime_js(runtime_import),
            )
            .map_err(|e| format!("Failed to write _runtime.js: {e}"))?;
            write_generated_javascript_file_view(
                output,
                Path::new("_runtime.mjs"),
                &package::render_winrt_runtime_mjs(runtime_import),
            )
            .map_err(|e| format!("Failed to write _runtime.mjs: {e}"))?;
        }
        javascript::JavaScriptModuleFormat::Esm => {
            write_generated_javascript_file_view(
                output,
                Path::new("_runtime.js"),
                &package::render_winrt_runtime_mjs(runtime_import),
            )
            .map_err(|e| format!("Failed to write _runtime.js: {e}"))?;
        }
    }
    write_generated_javascript_file_view(
        output,
        Path::new("_runtime.d.ts"),
        &package::render_winrt_runtime_dts(runtime_import),
    )
    .map_err(|e| format!("Failed to write _runtime.d.ts: {e}"))?;
    Ok(())
}

/// Enumerate generated `.js` modules recursively and return package subpaths
/// without extensions. Excludes root/nested barrels and the domain-specific
/// Classic COM tree, which is added separately.
fn collect_subpath_names_from_dir_view(
    output: &OutputView<'_>,
) -> Result<BTreeSet<String>, String> {
    const BARREL_STEMS: &[&str] = &["index", "index.getter", "index.proxy", "_runtime"];
    if output.is_file(JAVASCRIPT_TYPE_INVENTORY) {
        let inventory = read_javascript_type_inventory_view(output)?.0;
        let context = javascript::create_javascript_projection_context_with_options(
            inventory
                .records
                .iter()
                .map(|record| record.identity.clone()),
            inventory.records.iter().cloned(),
            "@microsoft/dynwinrt",
            inventory.runtime_classes,
        )?;
        let mut names = context
            .output_targets()
            .into_iter()
            .map(|target| target.canonical_module.clone())
            .collect::<BTreeSet<_>>();
        if output.is_file("_runtime_classes.d.ts") {
            names.insert("_runtime_classes".into());
        }
        if output.is_file("lifetime.js") {
            names.insert("lifetime".into());
        }
        return Ok(names);
    }

    // Legacy flat output has no identity inventory. Only inspect generated
    // root files; never recurse into an application tree or dependencies when
    // `--output .` is used.
    let mut names = BTreeSet::new();
    let entries = output.read_dir("")?;
    for entry in entries {
        if entry.is_link || !entry.is_file {
            continue;
        }
        let Some(fname) = entry.file_name.to_str() else {
            continue;
        };
        let Some(stem) = fname.strip_suffix(".js") else {
            continue;
        };
        if BARREL_STEMS.iter().any(|barrel| stem == *barrel) {
            continue;
        }
        let generated = output
            .read_to_string(&entry.relative_path)
            .map(|content| content.starts_with("// Generated by dynwinrt-codegen"))
            .unwrap_or(false);
        if generated || stem == "lifetime" {
            names.insert(stem.into());
        }
    }
    Ok(names)
}

#[cfg(test)]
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
    generate_py_files_with_precomputed_structs_view(
        context,
        &OutputView::direct(output_dir),
        all_classes,
        all_interfaces,
        all_enums,
        &[],
        shared_interfaces,
        None,
        shared_iids,
        pyi,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn generate_py_files_with_precomputed_structs_view(
    context: &python::PythonProjectionContext,
    output: &OutputView<'_>,
    all_classes: &[meta::ClassMeta],
    all_interfaces: &[meta::InterfaceMeta],
    all_enums: &[TypeMeta],
    all_structs: &[TypeMeta],
    shared_interfaces: &[meta::InterfaceMeta],
    precomputed_structs: Option<&[TypeMeta]>,
    shared_iids: &HashSet<String>,
    pyi: bool,
    raw_object_returns: bool,
) -> Result<(), String> {
    use dynwinrt_codegen::codegen::python_stub;

    let previous = read_python_type_inventory_view(output)?;
    let layout = python_output_layout_view(output)?;
    let pkg_prefix = layout.package_prefix();
    output.ensure_safe_parent(pkg_prefix.join("__init__.py"))?;
    let pkg_view = output.scoped(&pkg_prefix);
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
    configured.set_raw_object_returns(raw_object_returns);
    configured.register_unsealed_classes(all_classes);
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
                !pkg_view.is_file(format!(
                    "{}.pyi",
                    context.implementation_module(&typ.identity)
                ))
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
    reconcile_retained_python_helpers_view(
        context,
        &pkg_view,
        &previous,
        &types,
        &current_identities,
        pyi,
    )?;

    let requires_composable_overrides = types.iter().any(|typ| typ.composable_overrides);
    pkg_view.write_str(
        "_runtime.py",
        &python::generate_runtime_support_module_with_composable_overrides(
            requires_composable_overrides,
        ),
    )?;
    let mut runtime_class_entries: Vec<(String, String, String)> = types
        .iter()
        .filter(|typ| typ.kind == "class" && typ.projectable)
        .filter_map(|typ| {
            let namespace = typ.identity.namespace()?;
            let name = typ.identity.definition_name()?;
            Some((
                format!("{namespace}.{name}"),
                context.implementation_module(&typ.identity),
                context.projected_name(&typ.identity),
            ))
        })
        .collect();
    runtime_class_entries.sort();
    runtime_class_entries.dedup();
    pkg_view.write_str(
        "_runtime_classes.py",
        &python::generate_runtime_classes_module(&runtime_class_entries),
    )?;
    if pyi {
        pkg_view.write_str(
            "_runtime.pyi",
            &python_stub::generate_runtime_support_stub(),
        )?;
        pkg_view.write_str(
            "_runtime_classes.pyi",
            &python::generate_runtime_classes_stub(),
        )?;
        pkg_view.write_str(
            "_typing.pyi",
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
            let rel = format!("{module}.py");
            let stage_path = pkg_view.stage_path(&rel);
            let mut files = vec![(rel, code)];
            if let Some(stub) = stub {
                files.push((format!("{module}.pyi"), stub));
            }
            (files, Some(stage_path))
        }
        PyModuleTask::Enum { en, module } => {
            let mut files = Vec::new();
            let mut written = None;
            if let Some(code) = python::generate_enum(context, en) {
                let rel = format!("{module}.py");
                written = Some(pkg_view.stage_path(&rel));
                files.push((rel, code));
            }
            if pyi && let Some(stub) = python_stub::generate_enum_stub(context, en) {
                files.push((format!("{module}.pyi"), stub));
            }
            (files, written)
        }
        PyModuleTask::Interface { iface, module } => {
            let code = python::generate_interface(context, iface);
            let rel = format!("{module}.py");
            let stage_path = pkg_view.stage_path(&rel);
            let mut files = vec![(rel, code)];
            if pyi {
                let stub = python_stub::generate_interface_stub(context, iface);
                files.push((format!("{module}.pyi"), stub));
            }
            (files, Some(stage_path))
        }
        PyModuleTask::Struct { typ, module } => {
            let mut files = Vec::new();
            let mut written = None;
            if let Some(code) = python::generate_struct(context, typ) {
                let rel = format!("{module}.py");
                written = Some(pkg_view.stage_path(&rel));
                files.push((rel, code));
            }
            if pyi && let Some(stub) = python_stub::generate_struct_stub(context, typ) {
                files.push((format!("{module}.pyi"), stub));
            }
            (files, written)
        }
    });
    let mut pending_writes: Vec<(String, String)> = Vec::with_capacity(results.len() * 2);
    let mut generated_paths = Vec::with_capacity(results.len());
    for (files, path) in results {
        pending_writes.extend(files);
        if let Some(path) = path {
            generated_paths.push(path);
        }
    }
    pkg_view.write_str_batch(&pending_writes)?;
    if !generated_paths.is_empty() {
        let mut lines = String::new();
        for filepath in &generated_paths {
            if !lines.is_empty() {
                lines.push('\n');
            }
            lines.push_str("Generated ");
            lines.push_str(&filepath.display().to_string());
        }
        progress!("{lines}");
    }
    if pyi {
        write_python_implementation_pair_types_view(&pkg_view, &types)?;
        pkg_view.write_str("py.typed", "")?;
    }
    reconcile_python_implementation_root_exports_view(context, &pkg_view, &previous, &types, pyi)?;
    write_python_type_inventory_view(output, &types)?;
    Ok(())
}

fn write_python_implementation_pair_types_view(
    pkg_view: &OutputView<'_>,
    types: &[PythonGeneratedType],
) -> Result<(), String> {
    let modules = types
        .iter()
        .filter_map(|typ| typ.implementation.as_ref())
        .filter(|item| item.pair_eligible)
        .map(|item| item.module.clone())
        .collect::<BTreeSet<_>>();
    pkg_view.write_str(
        "_implementation_types.pyi",
        &dynwinrt_codegen::codegen::python_stub::generate_implementation_pair_types(
            &modules.into_iter().collect::<Vec<_>>(),
        ),
    )?;
    Ok(())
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    projectable: bool,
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

fn migrate_python_implementation_inventory_with_session_view(
    session: Option<&meta::MetadataSession>,
    winmd: &str,
    output: &OutputView<'_>,
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    supplemental: &[meta::InterfaceMeta],
) -> Result<Vec<(meta::InterfaceMeta, bool)>, String> {
    let mut types = read_python_type_inventory_view(output)?;
    let layout = python_output_layout_view(output)?;
    let pkg_view = output.scoped(layout.package_prefix());
    let class_names = classes
        .iter()
        .map(|class| (class.namespace.clone(), class.name.clone()))
        .collect();
    types.retain(|typ| !python_type_shadowed_by_class(&typ.identity, &class_names));
    if !types.iter().any(|typ| typ.schema_version == 1) {
        return Ok(Vec::new());
    }
    let owned_session = if session.is_none() {
        meta::MetadataSession::try_open(winmd)?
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
            session.parse_interfaces(namespace)?
        } else {
            meta::parse_interfaces(winmd, namespace)?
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
            session.parse_class(ns, name)?
        } else {
            meta::parse_class(winmd, ns, name)?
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
                    .replace('.', "/");
                let public = pkg_view.is_file(format!("{facade}.py"));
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
    write_python_type_inventory_view(output, &types)?;
    Ok(upgrades)
}

fn reconcile_retained_python_helpers_view(
    context: &python::PythonProjectionContext,
    pkg_view: &OutputView<'_>,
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
            let rel = format!("{}.{}", item.module, extension);
            let mut source = pkg_view.read_to_string(&rel).map_err(|error| {
                format!(
                    "Failed to read {}: {error}",
                    pkg_view.display_path(&rel).display()
                )
            })?;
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
            pkg_view.write_str(&rel, &source)?;
        }
        if !item.pair_eligible && !item.is_delegate() {
            continue;
        }
        let namespace = typ.identity.namespace().expect("named interface");
        let segments = python::python_namespace_segments(namespace);
        let mut directory_rel = PathBuf::new();
        for segment in &segments {
            directory_rel.push(segment);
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
        write_python_facade_view(
            context,
            pkg_view,
            &directory_rel,
            &segments,
            &typ.identity,
            &item.interface_export,
            &implementation_index,
            "py",
            &mut runtime_exports,
        )?;
        let mut stub_exports = Vec::new();
        if pyi {
            write_python_facade_view(
                context,
                pkg_view,
                &directory_rel,
                &segments,
                &typ.identity,
                &item.interface_export,
                &implementation_index,
                "pyi",
                &mut stub_exports,
            )?;
        }
        write_python_lazy_root_index_view(
            pkg_view,
            &directory_rel.join("__init__.py"),
            &format!("{GENERATED_PYTHON_HEADER}{}", runtime_exports.join("\n")),
            true,
            &HashSet::new(),
        )?;
        if pyi {
            write_python_index_view(
                pkg_view,
                &directory_rel.join("__init__.pyi"),
                &format!("{GENERATED_PYTHON_HEADER}{}", stub_exports.join("\n")),
                true,
                &HashSet::new(),
            )?;
        }
    }
    Ok(())
}

fn reconcile_python_implementation_root_exports_view(
    context: &python::PythonProjectionContext,
    pkg_view: &OutputView<'_>,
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
        let rel = format!("__init__.{extension}");
        let existing = if pkg_view.is_file(&rel) {
            pkg_view.read_to_string(&rel).map_err(|error| {
                format!(
                    "Failed to read {}: {error}",
                    pkg_view.display_path(&rel).display()
                )
            })?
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
        pkg_view.write_str(&rel, &content)?;
    }
    Ok(())
}

#[cfg(test)]
fn write_python_package_indexes(
    output_dir: &Path,
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
    ambiguous_named_types: &HashSet<String>,
    pyi: bool,
    append: bool,
) -> Result<(), String> {
    write_python_package_indexes_with_structs_view(
        &OutputView::direct(output_dir),
        classes,
        interfaces,
        enums,
        &[],
        ambiguous_named_types,
        pyi,
        append,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_python_package_indexes_view(
    output: &OutputView<'_>,
    classes: &[meta::ClassMeta],
    interfaces: &[meta::InterfaceMeta],
    enums: &[TypeMeta],
    ambiguous_named_types: &HashSet<String>,
    pyi: bool,
    append: bool,
) -> Result<(), String> {
    write_python_package_indexes_with_structs_view(
        output,
        classes,
        interfaces,
        enums,
        &[],
        ambiguous_named_types,
        pyi,
        append,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_python_package_indexes_with_structs_view(
    output: &OutputView<'_>,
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
        read_python_type_inventory_view(output)?
    } else {
        Vec::new()
    };
    let layout = python_output_layout_view(output)?;
    let pkg_prefix = layout.package_prefix();
    output.ensure_safe_parent(pkg_prefix.join("__init__.py"))?;
    let pkg_view = output.scoped(&pkg_prefix);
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
    write_python_lazy_root_index_with_composable_overrides_view(
        &pkg_view,
        Path::new("__init__.py"),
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
        write_python_index_view(
            &pkg_view,
            Path::new("__init__.pyi"),
            &root_stub,
            append,
            &suppressed_root_names,
        )?;
        pkg_view.write_str("py.typed", "")?;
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
        let mut package_dir_rel = PathBuf::new();
        for segment in &segments {
            package_dir_rel.push(segment);
            pkg_view.create_dir_all(&package_dir_rel)?;
            let runtime_init = package_dir_rel.join("__init__.py");
            if !pkg_view.exists(&runtime_init) {
                pkg_view.write_str(&runtime_init, GENERATED_PYTHON_HEADER)?;
            }
            if pyi {
                let stub_init = package_dir_rel.join("__init__.pyi");
                if !pkg_view.exists(&stub_init) {
                    pkg_view.write_str(&stub_init, GENERATED_PYTHON_HEADER)?;
                }
            }
        }
        group_entries.push((namespace, package_dir_rel, segments, group));
    }

    // Phase B: plan all facade files and final `__init__` updates across all
    // namespace groups, then write every independent file in parallel.
    let mut pending_writes: Vec<(PathBuf, String)> = Vec::new();
    let planned_groups = parallel_map_indexed(
        &group_entries,
        |(_namespace, package_dir_rel, segments, group)| {
            plan_python_namespace_group_writes_view(
                &context,
                &pkg_view,
                package_dir_rel,
                segments,
                group,
                pyi,
                append,
            )
        },
    );
    for result in planned_groups {
        pending_writes.extend(result?);
    }
    pkg_view.write_str_batch(&pending_writes)?;
    write_python_type_inventory_view(output, &all_types)?;
    Ok(())
}

fn plan_python_namespace_group_writes_view(
    context: &python::PythonProjectionContext,
    pkg_view: &OutputView<'_>,
    package_dir_rel: &Path,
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
        let runtime =
            python::generate_facade_index_lines(context, std::slice::from_ref(class), &[], &[]);
        writes.push(build_python_facade(
            context,
            package_dir_rel,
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
                package_dir_rel,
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
        let runtime =
            python::generate_facade_index_lines(context, &[], std::slice::from_ref(interface), &[]);
        writes.push(build_python_facade(
            context,
            package_dir_rel,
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
                package_dir_rel,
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
        let runtime =
            python::generate_facade_index_lines(context, &[], &[], std::slice::from_ref(typ));
        writes.push(build_python_facade(
            context,
            package_dir_rel,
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
                package_dir_rel,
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
        let runtime =
            python::generate_struct_facade_index_lines(context, std::slice::from_ref(typ));
        if runtime.lines().any(|line| line.starts_with("from .")) {
            writes.push(build_python_facade(
                context,
                package_dir_rel,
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
                    package_dir_rel,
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
    let runtime_init_rel = package_dir_rel.join("__init__.py");
    let existing_runtime = if append && pkg_view.exists(&runtime_init_rel) {
        pkg_view.read_to_string(&runtime_init_rel).map_err(|e| {
            format!(
                "Failed to read {}: {}",
                pkg_view.display_path(&runtime_init_rel).display(),
                e
            )
        })?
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
    writes.push((runtime_init_rel, runtime_content));
    if pyi {
        let stub_index = format!("{}{}", GENERATED_PYTHON_HEADER, stub_exports.join("\n"));
        let stub_init_rel = package_dir_rel.join("__init__.pyi");
        let stub_content = if append && pkg_view.exists(&stub_init_rel) {
            let existing = pkg_view.read_to_string(&stub_init_rel).map_err(|e| {
                format!(
                    "Failed to read {}: {}",
                    pkg_view.display_path(&stub_init_rel).display(),
                    e
                )
            })?;
            merge_python_indexes(&existing, &stub_index, &suppressed_root_names)
        } else {
            merge_python_indexes(GENERATED_PYTHON_HEADER, &stub_index, &suppressed_root_names)
        };
        writes.push((stub_init_rel, stub_content));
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
    let exports = exports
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
        .join(", ");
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

#[allow(clippy::too_many_arguments)]
fn write_python_facade_view(
    context: &python::PythonProjectionContext,
    pkg_view: &OutputView<'_>,
    package_dir_rel: &Path,
    namespace_segments: &[String],
    identity: &python::PythonTypeIdentity,
    type_name: &str,
    implementation_index: &str,
    extension: &str,
    package_exports: &mut Vec<String>,
) -> Result<(), String> {
    let (rel, facade) = build_python_facade(
        context,
        package_dir_rel,
        namespace_segments,
        identity,
        type_name,
        implementation_index,
        extension,
        package_exports,
    )?;
    pkg_view.write_str(&rel, &facade)?;
    Ok(())
}

fn write_python_index_view(
    pkg_view: &OutputView<'_>,
    rel: &Path,
    generated: &str,
    append: bool,
    suppressed_names: &HashSet<String>,
) -> Result<(), String> {
    let content = if append && pkg_view.exists(rel) {
        let existing = pkg_view.read_to_string(rel).map_err(|e| {
            format!(
                "Failed to read {}: {}",
                pkg_view.display_path(rel).display(),
                e
            )
        })?;
        merge_python_indexes(&existing, generated, suppressed_names)
    } else {
        merge_python_indexes(GENERATED_PYTHON_HEADER, generated, suppressed_names)
    };
    pkg_view.write_str(rel, &content)?;
    Ok(())
}

fn write_python_lazy_root_index_view(
    pkg_view: &OutputView<'_>,
    rel: &Path,
    generated: &str,
    append: bool,
    suppressed_names: &HashSet<String>,
) -> Result<(), String> {
    write_python_lazy_root_index_with_composable_overrides_view(
        pkg_view,
        rel,
        generated,
        append,
        suppressed_names,
        false,
    )
}

fn write_python_lazy_root_index_with_composable_overrides_view(
    pkg_view: &OutputView<'_>,
    rel: &Path,
    generated: &str,
    append: bool,
    suppressed_names: &HashSet<String>,
    require_composable_overrides: bool,
) -> Result<(), String> {
    let existing = if append && pkg_view.exists(rel) {
        pkg_view.read_to_string(rel).map_err(|e| {
            format!(
                "Failed to read {}: {}",
                pkg_view.display_path(rel).display(),
                e
            )
        })?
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
    pkg_view.write_str(rel, &content)?;
    Ok(())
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
    let required_caps: Vec<&str> = package::PYTHON_REQUIRED_RUNTIME_CAPABILITIES
        .iter()
        .copied()
        .chain(
            (require_composable_overrides || retain_composable)
                .then_some(package::PYTHON_COMPOSABLE_OVERRIDES_CAPABILITY),
        )
        .collect();
    python::render_lazy_index_with_contract(
        &exports,
        Some((
            package::PYTHON_RUNTIME_ABI_VERSION,
            package::PYTHON_RUNTIME_ABI_MAX_EXCLUSIVE,
            &required_caps,
        )),
    )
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
        projectable: python::has_native_projector(class),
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
        projectable: false,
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
            projectable: false,
            implementation: None,
        })
    }));
    types.extend(structs.iter().map(|typ| PythonGeneratedType {
        kind: "struct".into(),
        identity: typ.type_identity(),
        schema_version: 2,
        composable_overrides: false,
        projectable: false,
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

#[cfg(test)]
fn read_python_type_inventory(output_dir: &Path) -> Result<Vec<PythonGeneratedType>, String> {
    read_python_type_inventory_view(&OutputView::direct(output_dir))
}

fn read_python_type_inventory_view(
    output: &OutputView<'_>,
) -> Result<Vec<PythonGeneratedType>, String> {
    if !output.is_file(PYTHON_TYPE_INVENTORY) {
        return Ok(Vec::new());
    }
    output
        .read_to_string(PYTHON_TYPE_INVENTORY)
        .map_err(|e| {
            format!(
                "Failed to read {}: {}",
                output.display_path(PYTHON_TYPE_INVENTORY).display(),
                e
            )
        })?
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

fn write_python_type_inventory_view(
    output: &OutputView<'_>,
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
    output.write_str(PYTHON_TYPE_INVENTORY, &format!("{}\n", lines.join("\n")))?;
    Ok(())
}

fn record_python_supplemental_types_view(
    output: &OutputView<'_>,
    interfaces: &[meta::InterfaceMeta],
) -> Result<(), String> {
    if interfaces.is_empty() {
        return Ok(());
    }
    let existing = read_python_type_inventory_view(output)?;
    let types =
        merge_python_generated_types(python_generated_types(&[], interfaces, &[]), existing);
    write_python_type_inventory_view(output, &types)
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
    Ok(current.starts_with(resolved_output_dir(output_dir, &current)?))
}

fn resolved_output_dir(output_dir: &Path, current: &Path) -> Result<PathBuf, String> {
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
    Ok(output)
}

fn write_python_pyinstaller_hooks_view(
    output: &OutputView<'_>,
    final_output_dir: &Path,
) -> Result<(), String> {
    let layout = PythonOutputLayout::new(&output.logical_root(), final_output_dir)?;
    let pkg_prefix = layout.package_prefix();
    if !output.is_dir(&pkg_prefix) {
        return Ok(());
    }
    let import_name = &layout.import_name;
    let distribution_name = import_name.replace('_', "-");
    let hook_dir_rel = pkg_prefix.join("_pyinstaller");
    output.ensure_safe_parent(hook_dir_rel.join("__init__.py"))?;
    let expected_hook = format!("hook-{import_name}.py");
    if output.is_dir(&hook_dir_rel) {
        for entry in output.read_dir(&hook_dir_rel)? {
            let name = entry.file_name.to_string_lossy();
            if name.starts_with("hook-") && name.ends_with(".py") && name != expected_hook {
                if entry.is_file
                    && output
                        .read_to_string(&entry.relative_path)
                        .map(|content| content.starts_with(GENERATED_PYTHON_HEADER))
                        .unwrap_or(false)
                {
                    output.remove_file(&entry.relative_path).map_err(|error| {
                        format!(
                            "Failed to remove stale hook {}: {error}",
                            output.display_path(&entry.relative_path).display()
                        )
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
    output.write_str(hook_dir_rel.join("__init__.py"), &init_content)?;
    output.write_str(hook_dir_rel.join(&expected_hook), &hook_content)?;
    Ok(())
}

fn effective_python_platform_tags_view(output: &OutputView<'_>) -> Result<Vec<String>, String> {
    let winappsdk_tags = winappsdk_output::python_platform_tags(output)?;
    let native_tags = native_dll_output::python_platform_tags(output)?;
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

fn python_distribution_metadata_view(
    output: &OutputView<'_>,
    final_output_dir: &Path,
) -> Result<package::PythonDistributionMetadata, String> {
    let layout = PythonOutputLayout::new(&output.logical_root(), final_output_dir)?;
    let import_name = &layout.import_name;
    let distribution_name = import_name.replace('_', "-");
    let version = env!("CARGO_PKG_VERSION");
    let pkg_prefix = layout.package_prefix();
    let include_com_package = is_manifest_owned_py_com_dir_view(output, Path::new("com"));
    let include_win32_package = is_manifest_owned_py_win32_dir_view(output, Path::new("win32"));
    let has_winrt_package = output.is_file(pkg_prefix.join("__init__.py"))
        || (!include_com_package && !include_win32_package);
    if has_winrt_package && include_com_package {
        python_wheel::check_mixed_com_collision(output, &pkg_prefix, import_name)?;
    }
    if has_winrt_package && include_win32_package {
        python_wheel::check_mixed_win32_collision(output, &pkg_prefix, import_name)?;
    }
    let namespace_packages = if has_winrt_package && output.is_dir(&pkg_prefix) {
        collect_python_namespace_packages_view(&output.scoped(&pkg_prefix))?
    } else {
        Vec::new()
    };
    let winappsdk = output.is_file(winappsdk_output::MANIFEST);
    if winappsdk && !has_winrt_package {
        return Err(
            "Windows App SDK bootstrap packaging requires a WinRT package in src/<import_name>/"
                .into(),
        );
    }
    let platform_tags = effective_python_platform_tags_view(output)?;
    let metadata = package::PythonDistributionMetadata::with_all_packages(
        &package::PythonPackageManifestInput {
            distribution_name: &distribution_name,
            import_name,
            package_version: version,
            runtime_version: version,
            namespace_packages: &namespace_packages,
        },
        winappsdk,
        &platform_tags,
        has_winrt_package,
        include_com_package,
        include_win32_package,
    );
    metadata.top_level_packages()?;
    Ok(metadata)
}

#[allow(clippy::too_many_arguments)]
fn finalize_python_packaging_and_wheel_view(
    output_view: &OutputView<'_>,
    output_transaction: Option<&OutputTransaction>,
    final_output_dir: &Path,
    emit_wheel: bool,
    write_winrt_inventory: bool,
    pyi: bool,
    mark_com_owns_root_manifest: bool,
    mark_win32_owns_root_manifest: bool,
) -> Result<Option<PathBuf>, String> {
    let layout = PythonOutputLayout::new(&output_view.logical_root(), final_output_dir)?;
    if output_view.is_file(layout.package_prefix().join("__init__.py")) {
        write_python_pyinstaller_hooks_view(output_view, final_output_dir)?;
    }
    write_python_package_manifest_view(output_view, final_output_dir)?;
    if mark_com_owns_root_manifest {
        com_output_py::mark_py_com_owns_root_manifest_view(&output_view.scoped("com"))?;
    }
    if mark_win32_owns_root_manifest {
        win32_output_py::mark_py_win32_owns_root_manifest_view(&output_view.scoped("win32"))?;
    }
    let previous_emitted_wheel = read_python_emitted_wheel_view(output_view)?;
    let mut recorded_emitted_wheel = previous_emitted_wheel.clone();
    let mut emitted_wheel = None;
    if emit_wheel {
        let metadata = python_distribution_metadata_view(output_view, final_output_dir)?;
        if let Some(transaction) = output_transaction {
            let src_key = com::windows_relative_path_key("src")?;
            let pkg_key = com::windows_relative_path_key(&format!("src/{}", metadata.import_name))?;
            let com_key = com::windows_relative_path_key("com")?;
            let win32_key = com::windows_relative_path_key("win32")?;
            let dist_key = com::windows_relative_path_key("dist")?;
            for link in transaction.retained_links() {
                let in_winrt = metadata.has_winrt_package
                    && (link.windows_key == src_key
                        || link.windows_key == pkg_key
                        || link.windows_key.starts_with(&format!("{pkg_key}/")));
                let in_com = metadata.include_com_package
                    && (link.windows_key == com_key
                        || link.windows_key.starts_with(&format!("{com_key}/")));
                let in_win32 = metadata.include_win32_package
                    && (link.windows_key == win32_key
                        || link.windows_key.starts_with(&format!("{win32_key}/")));
                let in_dist = link.windows_key == dist_key
                    || link.windows_key.starts_with(&format!("{dist_key}/"));
                if in_winrt || in_com || in_win32 || in_dist {
                    return Err(format!(
                        "Refusing to emit wheel with linked entry '{}' under packaged source or dist directory",
                        link.display_path
                    ));
                }
            }
        }
        let wheel_rel =
            python_wheel::emit_wheel(output_view, &metadata, previous_emitted_wheel.as_deref())?;
        if let Some(name) = wheel_rel.file_name().and_then(|n| n.to_str()) {
            recorded_emitted_wheel = Some(name.to_string());
        }
        emitted_wheel = Some(final_output_dir.join(&wheel_rel));
    }
    write_python_generator_metadata_view(output_view, recorded_emitted_wheel)?;
    if write_winrt_inventory {
        let all_freshly_written =
            output_transaction.is_some_and(|transaction| !transaction.had_existing_output);
        let files = write_python_generated_inventory_with_freshness_view(
            output_view,
            pyi,
            all_freshly_written,
        )?;
        python_output_paths::warn(final_output_dir, &files)?;
    }
    Ok(emitted_wheel)
}

fn cleanup_legacy_python_packaging_files_view(output: &OutputView<'_>) -> Result<(), String> {
    let legacy_paths = ["setup.cfg", "MANIFEST.in", "src/_dynwinrt_build/wheel.py"];
    let mut removed_legacy_wheel_hook = false;
    for rel in legacy_paths {
        let rel_path = Path::new(rel);
        let metadata = match output.symlink_metadata(rel_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "Failed to inspect {}: {error}",
                    output.display_path(rel_path).display()
                ));
            }
        };
        if is_link_or_reparse_point(&metadata) || !metadata.is_file() {
            continue;
        }
        let tracked = python_inventory_contains_view(output, rel_path)?;
        if !tracked {
            continue;
        }
        let content = output.read_to_string(rel_path).map_err(|error| {
            format!(
                "Failed to read {}: {error}",
                output.display_path(rel_path).display()
            )
        })?;
        if content.starts_with(GENERATED_PYTHON_HEADER) {
            output.remove_file(rel_path).map_err(|error| {
                format!(
                    "Failed to remove legacy generated {}: {error}",
                    output.display_path(rel_path).display()
                )
            })?;
            if rel == "src/_dynwinrt_build/wheel.py" {
                removed_legacy_wheel_hook = true;
            }
        }
    }
    if removed_legacy_wheel_hook {
        let _ = output.remove_dir_if_empty("src/_dynwinrt_build");
    }
    Ok(())
}

#[cfg(test)]
fn write_python_package_manifest(output_dir: &Path, final_output_dir: &Path) -> Result<(), String> {
    write_python_package_manifest_view(&OutputView::direct(output_dir), final_output_dir)
}

fn com_manifest_owns_root_manifest_view(output: &OutputView<'_>) -> Result<bool, String> {
    let com_view = output.scoped("com");
    Ok(com_output_py::read_py_com_manifest_view(&com_view)?
        .is_some_and(|manifest| manifest.owns_root_manifest))
}

fn win32_manifest_owns_root_manifest_view(output: &OutputView<'_>) -> Result<bool, String> {
    let win32_view = output.scoped("win32");
    Ok(win32_output_py::read_py_win32_manifest_view(&win32_view)?
        .is_some_and(|manifest| manifest.owns_root_manifest))
}

fn is_generated_python_manifest_owned_view(
    output: &OutputView<'_>,
    relative_path: &Path,
) -> Result<bool, String> {
    if python_inventory_contains_view(output, relative_path)? {
        return Ok(true);
    }
    Ok(com_manifest_owns_root_manifest_view(output)?
        || win32_manifest_owns_root_manifest_view(output)?)
}

fn write_python_package_manifest_view(
    output: &OutputView<'_>,
    final_output_dir: &Path,
) -> Result<(), String> {
    for name in ["pyproject.toml", "_dynwinrt_build.py"] {
        if output.exists(name) && !is_generated_python_manifest_owned_view(output, Path::new(name))?
        {
            return Err(format!(
                "Refusing to overwrite existing non-generated manifest '{}'",
                final_output_dir.join(name).display()
            ));
        }
    }
    cleanup_legacy_python_packaging_files_view(output)?;
    let metadata = python_distribution_metadata_view(output, final_output_dir)?;
    let manifest = metadata.render_pyproject();
    let backend = package::render_python_build_backend();
    output.write_str("pyproject.toml", &manifest)?;
    output.write_str("_dynwinrt_build.py", &backend)?;
    Ok(())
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

pub(crate) fn python_output_layout_view(
    output: &OutputView<'_>,
) -> Result<PythonOutputLayout, String> {
    let root = output.logical_root();
    match output.read_to_string(PYTHON_GENERATOR_METADATA) {
        Ok(content) => {
            let metadata: PythonGeneratorMetadata =
                serde_json::from_str(&content).map_err(|error| {
                    format!(
                        "Invalid {}: {error}",
                        output.display_path(PYTHON_GENERATOR_METADATA).display()
                    )
                })?;
            let layout = metadata.layout.ok_or_else(|| {
                python_regeneration_error(&root, "Python output predates the src package layout")
            })?;
            if layout.version != 1
                || layout.import_name.is_empty()
                || normalize_python_package_name(&layout.import_name) != layout.import_name
            {
                return Err(python_regeneration_error(
                    &root,
                    "Invalid Python src package layout",
                ));
            }
            Ok(PythonOutputLayout {
                project_root: root,
                import_name: layout.import_name,
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            PythonOutputLayout::new(&root, &root)
        }
        Err(error) => Err(format!(
            "Failed to read {}: {error}",
            output.display_path(PYTHON_GENERATOR_METADATA).display()
        )),
    }
}

fn python_output_layout(output_dir: &Path) -> Result<PythonOutputLayout, String> {
    python_output_layout_view(&OutputView::direct(output_dir))
}

fn prepare_python_output_layout_view(
    output: &OutputView<'_>,
    final_output: &Path,
) -> Result<(), String> {
    let layout = PythonOutputLayout::new(&output.logical_root(), final_output)?;
    if output.is_file(PYTHON_GENERATOR_METADATA) {
        let previous = python_output_layout_view(output)?;
        if previous.import_name != layout.import_name
            && (output.is_file(PYTHON_GENERATED_INVENTORY)
                || output.is_dir(previous.package_prefix()))
        {
            // Validate retained resources before relocating their ownership records.
            winappsdk_output::prepare(output, "py", "dynwinrt", None)?;
            native_dll_output::prepare(output, "py", "dynwinrt", None)?;
            let content = output
                .read_to_string(PYTHON_GENERATED_INVENTORY)
                .map_err(|error| {
                    format!(
                        "Failed to read {}: {error}",
                        output.display_path(PYTHON_GENERATED_INVENTORY).display()
                    )
                })?;
            let mut relocated = Vec::new();
            let mut moves = Vec::new();
            for line in content.lines() {
                let relative = Path::new(line);
                if !is_safe_relative_path(relative) {
                    return Err(format!("Invalid generated inventory path: {line}"));
                }
                if let Ok(suffix) = relative.strip_prefix(previous.package_prefix()) {
                    let target = layout.package_prefix().join(suffix);
                    if !is_generator_owned_python_source_file_view(output, relative)?
                        || output.exists(&target)
                    {
                        return Err(format!(
                            "Cannot relocate generated Python file `{line}` to '{}': source is not owned or destination already exists",
                            target.display()
                        ));
                    }
                    output.ensure_safe_destination(&target)?;
                    moves.push((relative.to_path_buf(), target.clone()));
                    relocated.push(target);
                } else {
                    relocated.push(relative.to_path_buf());
                }
            }
            for (source, target) in &moves {
                output.rename_file(source, target)?;
            }
            winappsdk_output::relocate_python_package(output, &previous, &layout)?;
            native_dll_output::relocate_python_package(output, &previous, &layout)?;
            output.write_str(
                PYTHON_GENERATED_INVENTORY,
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
                output.remove_dir_if_empty(&relative).map_err(|error| {
                    format!(
                        "Failed to remove old package directory {}: {error}",
                        output.display_path(&relative).display()
                    )
                })?;
            }
        }
    }
    output.create_dir_all("")?;
    write_python_layout_metadata_view(output, &layout)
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

fn read_python_emitted_wheel_view(output: &OutputView<'_>) -> Result<Option<String>, String> {
    match output.read_to_string(PYTHON_GENERATOR_METADATA) {
        Ok(content) => {
            let metadata: PythonGeneratorMetadata =
                serde_json::from_str(&content).map_err(|error| {
                    format!(
                        "Invalid {}: {error}",
                        output.display_path(PYTHON_GENERATOR_METADATA).display()
                    )
                })?;
            if let Some(ref name) = metadata.emitted_wheel
                && !python_wheel::is_safe_wheel_filename(name)
            {
                return Err(python_regeneration_error(
                    &output.logical_root(),
                    &format!("Invalid recorded emitted_wheel filename {name:?}"),
                ));
            }
            Ok(metadata.emitted_wheel)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "Failed to read {}: {error}",
            output.display_path(PYTHON_GENERATOR_METADATA).display()
        )),
    }
}

fn write_python_generator_metadata_view(
    output: &OutputView<'_>,
    emitted_wheel: Option<String>,
) -> Result<(), String> {
    write_python_layout_metadata_with_wheel_view(
        output,
        &python_output_layout_view(output)?,
        emitted_wheel,
    )
}

#[cfg(test)]
fn write_python_layout_metadata(layout: &PythonOutputLayout) -> Result<(), String> {
    write_python_layout_metadata_view(&OutputView::direct(&layout.project_root), layout)
}

fn write_python_layout_metadata_view(
    output: &OutputView<'_>,
    layout: &PythonOutputLayout,
) -> Result<(), String> {
    let preserved_wheel = read_python_emitted_wheel_view(output)?;
    write_python_layout_metadata_with_wheel_view(output, layout, preserved_wheel)
}

fn write_python_layout_metadata_with_wheel_view(
    output: &OutputView<'_>,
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
    output.write_str(PYTHON_GENERATOR_METADATA, &format!("{content}\n"))?;
    Ok(())
}

fn python_inventory_contains_view(
    output: &OutputView<'_>,
    relative_path: &Path,
) -> Result<bool, String> {
    if !output.is_file(PYTHON_GENERATED_INVENTORY) {
        return Ok(false);
    }
    Ok(output
        .read_to_string(PYTHON_GENERATED_INVENTORY)
        .map_err(|e| {
            format!(
                "Failed to read {}: {}",
                output.display_path(PYTHON_GENERATED_INVENTORY).display(),
                e
            )
        })?
        .lines()
        .map(Path::new)
        .any(|path| path == relative_path))
}

#[cfg(test)]
fn remove_all_generated_python_stubs(output_dir: &Path) -> Result<(), String> {
    remove_all_generated_python_stubs_view(&OutputView::direct(output_dir))
}

fn remove_all_generated_python_stubs_view(output: &OutputView<'_>) -> Result<(), String> {
    if output.is_file(PYTHON_GENERATED_INVENTORY) {
        for relative in output
            .read_to_string(PYTHON_GENERATED_INVENTORY)
            .map_err(|e| {
                format!(
                    "Failed to read {}: {}",
                    output.display_path(PYTHON_GENERATED_INVENTORY).display(),
                    e
                )
            })?
            .lines()
            .map(PathBuf::from)
        {
            if !is_safe_relative_path(&relative) {
                return Err(format!(
                    "Invalid path `{}` in {}",
                    relative.display(),
                    output.display_path(PYTHON_GENERATED_INVENTORY).display()
                ));
            }
            let is_stub = relative
                .extension()
                .is_some_and(|extension| extension == "pyi")
                || relative.file_name().is_some_and(|name| name == "py.typed");
            if is_stub
                && output.is_file(&relative)
                && is_generator_owned_python_source_file_view(output, &relative)?
            {
                output.remove_file(&relative).map_err(|e| {
                    format!(
                        "Failed to remove {}: {}",
                        output.display_path(&relative).display(),
                        e
                    )
                })?;
            }
        }
        return Ok(());
    }

    fn visit(output: &OutputView<'_>, current: &Path) -> Result<(), String> {
        for entry in output.read_dir(current)? {
            if entry.is_dir {
                if is_generated_python_namespace_view(output, &entry.relative_path)? {
                    visit(output, &entry.relative_path)?;
                }
            } else if entry.is_file
                && entry
                    .relative_path
                    .extension()
                    .is_some_and(|extension| extension == "pyi")
            {
                let generated = output
                    .read_to_string(&entry.relative_path)
                    .map_err(|e| {
                        format!(
                            "Failed to inspect {}: {}",
                            output.display_path(&entry.relative_path).display(),
                            e
                        )
                    })?
                    .starts_with("# Generated by dynwinrt-codegen");
                if generated {
                    output.remove_file(&entry.relative_path).map_err(|e| {
                        format!(
                            "Failed to remove {}: {}",
                            output.display_path(&entry.relative_path).display(),
                            e
                        )
                    })?;
                }
            }
        }
        Ok(())
    }
    if output.is_dir("") {
        visit(output, Path::new(""))?;
    }
    let pkg_prefix = python_output_layout_view(output)?.package_prefix();
    if output.is_dir(&pkg_prefix) {
        visit(output, &pkg_prefix)?;
    }
    Ok(())
}

#[cfg(test)]
fn clean_python_generated_output(output_dir: &Path) -> Result<(), String> {
    clean_python_generated_output_view(&OutputView::direct(output_dir))
}

fn clean_python_generated_output_view(output: &OutputView<'_>) -> Result<(), String> {
    let files = if output.is_file(PYTHON_GENERATED_INVENTORY) {
        output
            .read_to_string(PYTHON_GENERATED_INVENTORY)
            .map_err(|e| {
                format!(
                    "Failed to read {}: {}",
                    output.display_path(PYTHON_GENERATED_INVENTORY).display(),
                    e
                )
            })?
            .lines()
            .map(PathBuf::from)
            .collect::<Vec<_>>()
    } else {
        collect_generated_python_files_with_utf8_trust_view(output, false, false, false)?
    };

    let files = files
        .into_iter()
        .map(|relative| {
            if !is_safe_relative_path(&relative) {
                return Err(format!(
                    "Invalid path `{}` in {}",
                    relative.display(),
                    output.display_path(PYTHON_GENERATED_INVENTORY).display()
                ));
            }
            let owned = is_generator_owned_python_source_file_view(output, &relative)?;
            Ok((relative, owned))
        })
        .collect::<Result<Vec<_>, String>>()?;

    let mut parent_dirs = HashSet::new();
    for (relative, owned) in files {
        if !owned || relative == Path::new(PYTHON_GENERATOR_METADATA) {
            continue;
        }
        if output.is_file(&relative) {
            output.remove_file(&relative).map_err(|e| {
                format!(
                    "Failed to remove stale {}: {}",
                    output.display_path(&relative).display(),
                    e
                )
            })?;
        }
        if let Some(parent) = relative.parent()
            && !parent.as_os_str().is_empty()
        {
            parent_dirs.insert(parent.to_path_buf());
        }
    }
    if output.is_file(PYTHON_GENERATED_INVENTORY) {
        output.remove_file(PYTHON_GENERATED_INVENTORY)?;
    }
    if output.is_file(PYTHON_TYPE_INVENTORY) {
        output.remove_file(PYTHON_TYPE_INVENTORY)?;
    }

    let mut parent_dirs = parent_dirs.into_iter().collect::<Vec<_>>();
    parent_dirs.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for relative in parent_dirs {
        if output.is_dir(&relative) {
            output.remove_dir_if_empty(&relative).map_err(|error| {
                format!(
                    "Failed to remove stale package directory {}: {}",
                    output.display_path(&relative).display(),
                    error
                )
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
fn write_python_generated_inventory(output_dir: &Path, pyi: bool) -> Result<Vec<PathBuf>, String> {
    write_python_generated_inventory_with_freshness_view(
        &OutputView::direct(output_dir),
        pyi,
        false,
    )
}

fn write_python_generated_inventory_with_freshness_view(
    output: &OutputView<'_>,
    pyi: bool,
    trust_fresh_utf8: bool,
) -> Result<Vec<PathBuf>, String> {
    let files =
        collect_generated_python_files_with_utf8_trust_view(output, true, pyi, trust_fresh_utf8)?;
    let content = files
        .iter()
        .map(|path| path.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n");
    output.write_str(PYTHON_GENERATED_INVENTORY, &format!("{content}\n"))?;
    Ok(files)
}

fn collect_generated_python_files(
    output_dir: &Path,
    include_root_manifest: bool,
    include_root_marker: bool,
) -> Result<Vec<PathBuf>, String> {
    collect_generated_python_files_with_utf8_trust_view(
        &OutputView::direct(output_dir),
        include_root_manifest,
        include_root_marker,
        false,
    )
}

fn collect_generated_python_files_with_utf8_trust_view(
    output: &OutputView<'_>,
    include_root_manifest: bool,
    include_root_marker: bool,
    trust_fresh_utf8: bool,
) -> Result<Vec<PathBuf>, String> {
    fn visit(
        output: &OutputView<'_>,
        current: &Path,
        package_prefix: &Path,
        include_root_manifest: bool,
        include_root_marker: bool,
        files: &mut Vec<PathBuf>,
        header_candidates: &mut Vec<PathBuf>,
    ) -> Result<(), String> {
        let at_root = current.as_os_str().is_empty();
        for entry in output.read_dir(current)? {
            if entry.is_dir {
                if entry.relative_path == package_prefix
                    || is_generated_python_namespace_view(output, &entry.relative_path)?
                    || (at_root && entry.file_name == "src")
                {
                    visit(
                        output,
                        &entry.relative_path,
                        package_prefix,
                        include_root_manifest,
                        include_root_marker,
                        files,
                        header_candidates,
                    )?;
                }
                continue;
            }
            if !entry.is_file || entry.file_name == PYTHON_GENERATED_INVENTORY {
                continue;
            }

            match entry.file_name.to_str() {
                Some("py.typed") => {
                    if include_root_marker && (at_root || current == package_prefix) {
                        files.push(entry.relative_path);
                    }
                }
                Some("pyproject.toml" | "_dynwinrt_build.py") => {
                    if include_root_manifest && at_root {
                        files.push(entry.relative_path);
                    }
                }
                Some(PYTHON_GENERATOR_METADATA) => {
                    if include_root_manifest && at_root {
                        files.push(entry.relative_path);
                    }
                }
                Some(name) if name.ends_with(".py") || name.ends_with(".pyi") => {
                    header_candidates.push(entry.relative_path);
                }
                _ => {}
            }
        }
        Ok(())
    }

    let mut files = Vec::new();
    let mut header_candidates = Vec::new();
    if output.is_dir("") {
        visit(
            output,
            Path::new(""),
            &python_output_layout_view(output)?.package_prefix(),
            include_root_manifest,
            include_root_marker,
            &mut files,
            &mut header_candidates,
        )?;
    }
    let prefix = "# Generated by dynwinrt-codegen";
    let header_checks = parallel_map_indexed(&header_candidates, |rel| {
        let matched = if trust_fresh_utf8 {
            output
                .file_starts_with(rel, prefix.as_bytes())
                .map_err(|e| {
                    format!(
                        "Failed to inspect {}: {}",
                        output.display_path(rel).display(),
                        e
                    )
                })?
        } else {
            output
                .read_to_string(rel)
                .map_err(|e| {
                    format!(
                        "Failed to inspect {}: {}",
                        output.display_path(rel).display(),
                        e
                    )
                })?
                .starts_with(prefix)
        };
        Ok::<Option<PathBuf>, String>(matched.then(|| rel.clone()))
    });
    for checked in header_checks {
        if let Some(rel) = checked? {
            files.push(rel);
        }
    }
    files.extend(winappsdk_output::owned_files(output)?);
    files.extend(native_dll_output::owned_files(output)?);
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

fn is_manifest_owned_py_com_dir_view(output: &OutputView<'_>, rel_dir: &Path) -> bool {
    rel_dir
        .parent()
        .is_none_or(|parent| parent.as_os_str().is_empty())
        && rel_dir
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("com"))
        && output.is_file(rel_dir.join(com_output_py::COM_PY_MANIFEST_FILE))
}

fn is_manifest_owned_py_win32_dir_view(output: &OutputView<'_>, rel_dir: &Path) -> bool {
    rel_dir
        .parent()
        .is_none_or(|parent| parent.as_os_str().is_empty())
        && rel_dir
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("win32"))
        && output.is_file(rel_dir.join(win32_output_py::WIN32_PY_MANIFEST_FILE))
}

fn is_generated_python_namespace_view(
    output: &OutputView<'_>,
    rel_dir: &Path,
) -> Result<bool, String> {
    if is_manifest_owned_py_com_dir_view(output, rel_dir)
        || is_manifest_owned_py_win32_dir_view(output, rel_dir)
    {
        return Ok(false);
    }
    let init = rel_dir.join("__init__.py");
    if !output.is_file(&init) {
        return Ok(false);
    }
    Ok(output
        .read_to_string(&init)
        .map_err(|error| {
            format!(
                "Failed to inspect {}: {error}",
                output.display_path(&init).display()
            )
        })?
        .starts_with(GENERATED_PYTHON_HEADER))
}

fn is_generator_owned_python_source_file_view(
    output: &OutputView<'_>,
    relative: &Path,
) -> Result<bool, String> {
    if !is_safe_relative_path(relative) {
        return Ok(false);
    }
    if !output.is_file(relative) {
        return Ok(false);
    }
    if winappsdk_output::owns(output, relative)? || native_dll_output::owns(output, relative)? {
        return Ok(true);
    }
    let package_prefix = python_output_layout_view(output)?.package_prefix();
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
        return Ok(output
            .read_to_string(relative)
            .map_err(|error| {
                format!(
                    "Failed to inspect {}: {error}",
                    output.display_path(relative).display()
                )
            })?
            .starts_with(GENERATED_PYTHON_HEADER));
    }
    if !relative
        .extension()
        .is_some_and(|extension| extension == "py" || extension == "pyi")
        || !output
            .read_to_string(relative)
            .map_err(|error| {
                format!(
                    "Failed to inspect {}: {error}",
                    output.display_path(relative).display()
                )
            })?
            .starts_with(GENERATED_PYTHON_HEADER)
    {
        return Ok(false);
    }
    let Some(parent) = parent else {
        return Ok(true);
    };
    let mut current = PathBuf::new();
    for component in parent.components() {
        let std::path::Component::Normal(component) = component else {
            return Ok(false);
        };
        current.push(component);
        if current == Path::new("src") || current == package_prefix {
            continue;
        }
        if !is_generated_python_namespace_view(output, &current)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn collect_python_namespace_packages_view(
    pkg_view: &OutputView<'_>,
) -> Result<Vec<String>, String> {
    fn visit(
        pkg_view: &OutputView<'_>,
        current: &Path,
        packages: &mut Vec<String>,
    ) -> Result<(), String> {
        for entry in pkg_view.read_dir(current)? {
            if !entry.is_dir {
                continue;
            }
            if !is_generated_python_namespace_view(pkg_view, &entry.relative_path)? {
                continue;
            }
            packages.push(
                entry
                    .relative_path
                    .components()
                    .map(|component| component.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("."),
            );
            visit(pkg_view, &entry.relative_path, packages)?;
        }
        Ok(())
    }

    let mut packages = Vec::new();
    visit(pkg_view, Path::new(""), &mut packages)?;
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

fn print_capabilities(target: PackageTarget, json: bool) {
    let capabilities = [
        "generate",
        "lang.js",
        "lang.py",
        "python.emit-wheel",
        "python.runtime-abi-contract",
        "python.winappsdk-bootstrap-config",
        "python.native-dll-bundle",
        "javascript.winappsdk-bootstrap-config",
        "javascript.native-dll-bundle",
        "javascript.module-format",
        "javascript.runtime-classes",
        "input.winmd",
        "input.ref",
        "input.winmd-list",
        "input.ref-list",
        "input.spec",
        "selector.namespace-class",
        "selector.multi-namespace",
        "selector.target",
        "input.spec.winmds",
        "search",
        "inspect",
        "capabilities.json",
        "generate.json",
        "skill",
    ]
    .into_iter()
    .filter(|&name| match target {
        PackageTarget::Workspace => true,
        PackageTarget::NpmJs => name != "lang.py" && !name.starts_with("python."),
        PackageTarget::PypiPy => name != "lang.js" && !name.starts_with("javascript."),
    })
    .collect::<Vec<_>>();
    if json {
        println!(
            "{}",
            serde_json::json!({
                "schemaVersion": 1,
                "codegenVersion": cli_version(),
                "capabilities": capabilities,
                "runtimeAbi": {
                    "jsWinrtSupportVersion": javascript::lifetime::WINRT_SUPPORT_VERSION,
                    "pyRuntimeAbiVersion": package::PYTHON_RUNTIME_ABI_VERSION,
                    "win32JsManifestVersion": win32_output::WIN32_MANIFEST_VERSION,
                    "win32PyManifestVersion": win32_output_py::WIN32_PY_MANIFEST_VERSION,
                },
            })
        );
    } else {
        for capability in capabilities {
            println!("{}", capability);
        }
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

    #[test]
    fn language_help_reports_the_package_default_without_overriding_spec() {
        let default = if cfg!(feature = "package-py") {
            "py"
        } else {
            "js"
        };
        for command in [
            "generate",
            "search",
            "inspect",
            "com-census",
            "com-capability-census",
        ] {
            let help = Cli::try_parse_from(["dynwinrt-codegen", command, "--help"])
                .err()
                .unwrap();
            assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
            assert!(
                help.to_string().contains(&format!("[default: {default}]")),
                "{command}"
            );
        }
        let cli = Cli::try_parse_from(["dynwinrt-codegen", "generate", "--spec", "targets.json"])
            .unwrap();
        let Commands::Generate { language, .. } = cli.command else {
            unreachable!()
        };
        assert!(language.lang.is_none());
    }

    #[test]
    fn metadata_flags_mix_repeated_and_semicolon_separated_values() {
        for mut args in [
            vec!["generate", "--ref", "x;;y;", "--ref", "z"],
            vec!["search", "Uri"],
            vec!["inspect", "Windows.Foundation.Uri"],
            vec!["com-census"],
            vec!["win32-census"],
            vec!["com-capability-census", "--output-dir", "reports"],
        ] {
            args.insert(0, "dynwinrt-codegen");
            if args[1].ends_with("-census") {
                assert_eq!(
                    Cli::try_parse_from(&args).err().unwrap().kind(),
                    clap::error::ErrorKind::MissingRequiredArgument
                );
            }
            args.extend(["--winmd", "a;b;;", "--winmd", ";c"]);
            let winmd = match Cli::try_parse_from(args).unwrap().command {
                Commands::Generate {
                    winmd, ref_winmd, ..
                } => {
                    assert_eq!(split_paths(&ref_winmd).collect::<Vec<_>>(), ["x", "y", "z"]);
                    winmd
                }
                Commands::Search { winmd, .. }
                | Commands::Inspect { winmd, .. }
                | Commands::ComCensus { winmd, .. }
                | Commands::Win32Census { winmd, .. }
                | Commands::ComCapabilityCensus { winmd, .. } => winmd,
                _ => unreachable!(),
            };
            assert_eq!(split_paths(&winmd).collect::<Vec<_>>(), ["a", "b", "c"]);
        }
    }

    #[test]
    fn capability_census_accepts_both_output_spellings() {
        for flag in ["--output-dir", "--output"] {
            let cli = Cli::try_parse_from([
                "dynwinrt-codegen",
                "com-capability-census",
                "--winmd",
                "Windows.Win32.winmd",
                flag,
                "reports",
            ])
            .unwrap();
            let Commands::ComCapabilityCensus { output_dir, .. } = cli.command else {
                panic!("expected capability census")
            };
            assert_eq!(output_dir, "reports");
        }
    }

    #[test]
    fn targets_use_batch_deduplication_and_reject_empty_segments() {
        let targets = parse_targets(&["A.B:C,D".into(), "E.F".into(), "A.B:C".into()]).unwrap();
        let BatchSelection::Explicit {
            namespaces,
            classes,
            ..
        } = spec_selection(&targets, "--target").unwrap()
        else {
            panic!("expected explicit batch")
        };
        assert_eq!(namespaces, ["E.F"]);
        assert_eq!(
            classes,
            [("A.B".into(), "C".into()), ("A.B".into(), "D".into())]
        );
        for invalid in [
            "", ":Uri", "A..B", "A:", "A:B,", "A:,B", "A:B,,C", "A:B:C", "A:B.C",
        ] {
            assert!(
                parse_targets(&[invalid.into()])
                    .unwrap_err()
                    .contains("--target")
            );
        }
    }

    fn ensure_javascript_layout_inventory(output_dir: &Path) -> Result<(), String> {
        ensure_javascript_layout_inventory_view(&OutputView::direct(output_dir))
    }

    fn check_javascript_layout_inventory(output_dir: &Path) -> Result<(), String> {
        check_javascript_layout_inventory_view(&OutputView::direct(output_dir))
    }

    fn ensure_uninventoried_javascript_targets_absent(
        context: &javascript::JavaScriptProjectionContext,
        output_dir: &Path,
    ) -> Result<(), String> {
        ensure_uninventoried_javascript_targets_absent_view(
            context,
            &OutputView::direct(output_dir),
        )
    }

    fn write_retained_javascript_projected_aliases(
        context: &javascript::JavaScriptProjectionContext,
        output_dir: &Path,
        renamed: &[javascript::JavaScriptTypeLayoutRecord],
    ) -> Result<(), String> {
        write_retained_javascript_projected_aliases_view(
            context,
            &OutputView::direct(output_dir),
            renamed,
        )
    }

    fn write_javascript_type_inventory(
        output_dir: &Path,
        records: &[javascript::JavaScriptTypeLayoutRecord],
    ) -> Result<(), String> {
        write_javascript_type_inventory_view(
            &OutputView::direct(output_dir),
            records,
            javascript::JavaScriptModuleFormat::Cjs,
            javascript::JavaScriptRuntimeClassesMode::Eager,
            "@microsoft/dynwinrt",
        )
    }

    fn emitted_javascript_type_records(
        context: &javascript::JavaScriptProjectionContext,
        output_dir: &Path,
        previous: &[javascript::JavaScriptTypeLayoutRecord],
        current: &[javascript::JavaScriptTypeLayoutRecord],
    ) -> Result<Vec<javascript::JavaScriptTypeLayoutRecord>, String> {
        emitted_javascript_type_records_view(
            context,
            &OutputView::direct(output_dir),
            previous,
            current,
        )
    }

    fn load_effective_generation_plan(
        context: &javascript::JavaScriptProjectionContext,
        output_dir: &Path,
        regenerated_modules: &HashSet<String>,
    ) -> Result<dynwinrt_codegen::codegen::projected::GenerationPlan, String> {
        load_effective_generation_plan_view(
            context,
            &OutputView::direct(output_dir),
            regenerated_modules,
        )
    }

    fn write_generated_javascript_file(
        output_dir: &Path,
        path: &Path,
        content: &str,
    ) -> Result<(), String> {
        let view = OutputView::direct(output_dir);
        let rel = view.to_relative(path)?;
        write_generated_javascript_file_view(&view, &rel, content)
    }

    fn write_python_type_inventory(
        output_dir: &Path,
        types: &[PythonGeneratedType],
    ) -> Result<(), String> {
        write_python_type_inventory_view(&OutputView::direct(output_dir), types)
    }

    fn record_python_supplemental_types(
        output_dir: &Path,
        interfaces: &[meta::InterfaceMeta],
    ) -> Result<(), String> {
        record_python_supplemental_types_view(&OutputView::direct(output_dir), interfaces)
    }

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
            if let Some(rest) = line.strip_prefix("export interface ") {
                let name = rest
                    .split(|c: char| c.is_whitespace() || c == '{')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| panic!("invalid exported interface declaration: {line}"));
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
                    format!(
                        "interface:{}",
                        declaration.join("\n").replace(name, "$TYPE")
                    ),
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
                .strip_prefix("export type {")
                .and_then(|rest| rest.strip_suffix("};"))
            {
                for alias in rest.split(',') {
                    let alias = alias.trim();
                    let (source, exported) = alias.split_once(" as ").unwrap_or((alias, alias));
                    assert!(
                        aliases
                            .insert(exported.to_string(), (source.to_string(), true))
                            .is_none(),
                        "duplicate type alias for `{exported}`"
                    );
                }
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
            if type_only || declaration.starts_with("interface:") {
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
        let mut context = javascript::create_javascript_projection_context_with_records(
            previous_records
                .iter()
                .chain(&current_records)
                .map(|record| record.identity.clone()),
            previous_records.iter().cloned(),
            "@microsoft/dynwinrt",
        )?;
        let merged_records = previous_records
            .iter()
            .chain(current_records.iter())
            .map(|record| (record.identity.clone(), record.clone()))
            .collect::<BTreeMap<_, _>>()
            .into_values()
            .collect::<Vec<_>>();
        context.configure_implementation_helpers(&merged_records);
        context.configure_runtime_classes(&merged_records);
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
    fn runtime_subpath_refuses_to_overwrite_non_generated_files() {
        for filename in ["_runtime.js", "_runtime.mjs", "_runtime.d.ts"] {
            let output = test_directory(&format!("manual-runtime-{}", filename.replace('.', "-")));
            fs::create_dir_all(&output).unwrap();
            let user_content = "// user-authored module\nmodule.exports = { custom: true };\n";
            fs::write(output.join(filename), user_content).unwrap();

            let view = OutputView::direct(&output);
            let error = write_runtime_module_with_runtime_view(&view, "@microsoft/dynwinrt")
                .expect_err("non-generated _runtime file must not be overwritten");
            assert!(
                error.contains("Refusing to overwrite non-generated"),
                "{error}"
            );
            assert_eq!(
                fs::read_to_string(output.join(filename)).unwrap(),
                user_content
            );
            for other in ["_runtime.js", "_runtime.mjs", "_runtime.d.ts"] {
                if other != filename {
                    assert!(
                        !output.join(other).exists(),
                        "pre-check must prevent partial writes of {other} when {filename} is user-authored"
                    );
                }
            }
            fs::remove_dir_all(output).unwrap();
        }
    }

    #[test]
    fn runtime_subpath_rejects_self_reexporting_import_names() {
        let output = test_directory("self-reexport-runtime");
        fs::create_dir_all(&output).unwrap();
        let leaf = output.file_name().unwrap().to_string_lossy().to_string();
        let abs_runtime = output
            .join("_runtime.js")
            .to_string_lossy()
            .replace('\\', "/");
        let view = OutputView::direct(&output);

        for self_spec in [
            "./_runtime",
            "./_runtime.js",
            "./_runtime.mjs",
            "./_runtime.cjs",
            "./_runtime.d.ts",
            "././_runtime.js",
            "./sub/../_runtime.js",
            &format!("../{leaf}/_runtime.js"),
            &abs_runtime,
            "@winapp/bindings/runtime",
        ] {
            let error = write_runtime_module_with_runtime_view(&view, self_spec)
                .expect_err(&format!("expected self-reexport {self_spec:?} to fail"));
            assert!(error.contains("self-reexports"), "{self_spec}: {error}");
            for emitted in ["_runtime.js", "_runtime.mjs", "_runtime.d.ts"] {
                assert!(
                    !output.join(emitted).exists(),
                    "failed self-reexport {self_spec:?} must not emit {emitted}"
                );
            }
        }

        // Distinct relative and package specifiers (including legacy ./runtime.js) must succeed.
        for valid_spec in [
            "./runtime.js",
            "../_runtime.js",
            "./mock-runtime.js",
            "@microsoft/dynwinrt",
        ] {
            write_runtime_module_with_runtime_view(&view, valid_spec)
                .unwrap_or_else(|e| panic!("valid runtime import {valid_spec:?} failed: {e}"));
        }
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn esm_runtime_subpath_enforces_guards_and_emits_pure_esm() {
        for filename in ["_runtime.js", "_runtime.d.ts"] {
            let output = test_directory(&format!(
                "manual-esm-runtime-{}",
                filename.replace('.', "-")
            ));
            fs::create_dir_all(&output).unwrap();
            let user_content = "// user-authored esm module\nexport const custom = true;\n";
            fs::write(output.join(filename), user_content).unwrap();

            let view = OutputView::direct(&output);
            let error = write_runtime_module_with_format_view(
                &view,
                "@microsoft/dynwinrt",
                javascript::JavaScriptModuleFormat::Esm,
            )
            .expect_err("non-generated ESM _runtime file must not be overwritten");
            assert!(
                error.contains("Refusing to overwrite non-generated"),
                "{error}"
            );
            assert_eq!(
                fs::read_to_string(output.join(filename)).unwrap(),
                user_content
            );
            fs::remove_dir_all(output).unwrap();
        }

        let output = test_directory("esm-runtime-subpath");
        fs::create_dir_all(&output).unwrap();
        let view = OutputView::direct(&output);
        let self_err = write_runtime_module_with_format_view(
            &view,
            "./_runtime.js",
            javascript::JavaScriptModuleFormat::Esm,
        )
        .expect_err("self-reexporting ESM runtime import must fail");
        assert!(self_err.contains("self-reexports"), "{self_err}");
        assert!(!output.join("_runtime.js").exists());
        assert!(!output.join("_runtime.d.ts").exists());

        write_runtime_module_with_format_view(
            &view,
            "@microsoft/dynwinrt",
            javascript::JavaScriptModuleFormat::Esm,
        )
        .unwrap();
        let runtime_js = fs::read_to_string(output.join("_runtime.js")).unwrap();
        let runtime_dts = fs::read_to_string(output.join("_runtime.d.ts")).unwrap();
        assert!(
            runtime_js.contains("export * from \"@microsoft/dynwinrt\";"),
            "{runtime_js}"
        );
        assert!(!runtime_js.contains("require("), "{runtime_js}");
        assert!(
            runtime_dts.contains("export * from \"@microsoft/dynwinrt\";"),
            "{runtime_dts}"
        );
        assert!(!output.join("_runtime.mjs").exists());
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn manifest_only_rewrite_omits_runtime_export_for_legacy_winrt_output() {
        let output = test_directory("legacy-winrt-manifest-rewrite");
        fs::create_dir_all(output.join("windows/foundation")).unwrap();
        fs::write(
            output.join("lifetime.js"),
            "// legacy lifetime without _runtime.*\n",
        )
        .unwrap();
        fs::write(
            output.join("windows/foundation/Uri.js"),
            "// Generated by dynwinrt-codegen — do not edit\n",
        )
        .unwrap();

        let view = OutputView::direct(&output);
        write_bindings_manifest_view(&view).unwrap();
        let legacy_pkg: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(output.join("package.json")).unwrap())
                .unwrap();
        let legacy_exports = legacy_pkg["exports"].as_object().unwrap();
        assert!(legacy_exports.contains_key("."));
        assert!(legacy_exports.contains_key("./proxy"));
        assert!(
            !legacy_exports.contains_key("./runtime"),
            "legacy WinRT output without _runtime.* must not advertise ./runtime: {legacy_pkg}"
        );

        // Once generated _runtime.* files exist, manifest rewrite advertises ./runtime.
        write_runtime_module_with_runtime_view(&view, "@microsoft/dynwinrt").unwrap();
        write_bindings_manifest_view(&view).unwrap();
        let upgraded_pkg: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(output.join("package.json")).unwrap())
                .unwrap();
        assert_eq!(
            upgraded_pkg["exports"]["./runtime"],
            serde_json::json!({
                "types": "./_runtime.d.ts",
                "import": "./_runtime.mjs",
                "require": "./_runtime.js"
            })
        );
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
    fn incremental_javascript_first_collision_promotes_retained_non_colliding_class() {
        let mut windows_target = synthetic_javascript_class(
            "Windows.UI.Composition",
            "11111111-1111-1111-1111-111111111111",
        );
        windows_target.name = "CompositionTarget".into();
        windows_target.full_name = "Windows.UI.Composition.CompositionTarget".into();
        windows_target.default_interface.as_mut().unwrap().name = "ICompositionTarget".into();

        let mut xaml_target = synthetic_javascript_class(
            "Microsoft.UI.Xaml.Media",
            "22222222-2222-2222-2222-222222222222",
        );
        xaml_target.name = "CompositionTarget".into();
        xaml_target.full_name = "Microsoft.UI.Xaml.Media.CompositionTarget".into();
        xaml_target.default_interface.as_mut().unwrap().name = "IXamlCompositionTarget".into();

        let unrelated =
            synthetic_javascript_class("Contoso", "33333333-3333-3333-3333-333333333333");

        let output = test_directory("javascript-first-collision-retained-class");

        // Pass 1: single non-colliding CompositionTarget
        assert!(
            generate_test_javascript_stage(&output, std::slice::from_ref(&windows_target))
                .unwrap()
                .is_empty()
        );
        let pass1_index = fs::read_to_string(output.join("index.d.ts")).unwrap();
        assert!(
            pass1_index.contains(
                "export { CompositionTarget } from './windows/ui/composition/CompositionTarget.js';"
            ),
            "{pass1_index}"
        );

        // Pass 2: introduce cross-namespace short-name collision on retained module
        let renames =
            generate_test_javascript_stage(&output, std::slice::from_ref(&xaml_target)).unwrap();
        assert_eq!(renames.len(), 1);
        assert_eq!(renames[0].identity.namespace, "Windows.UI.Composition");
        assert_eq!(renames[0].projected_name, "CompositionTarget");

        let retained_js =
            fs::read_to_string(output.join("windows/ui/composition/CompositionTarget.js")).unwrap();
        let retained_dts =
            fs::read_to_string(output.join("windows/ui/composition/CompositionTarget.d.ts"))
                .unwrap();
        assert!(
            retained_js.contains("exports.CompositionTarget = CompositionTarget;")
                && retained_js.contains(
                    "exports.UICompositionCompositionTarget = exports.CompositionTarget;"
                ),
            "{retained_js}"
        );
        assert!(
            retained_dts
                .contains("export { CompositionTarget as UICompositionCompositionTarget };"),
            "{retained_dts}"
        );

        let new_js =
            fs::read_to_string(output.join("microsoft/ui/xaml/media/CompositionTarget.js"))
                .unwrap();
        let new_dts =
            fs::read_to_string(output.join("microsoft/ui/xaml/media/CompositionTarget.d.ts"))
                .unwrap();
        assert!(
            new_js.contains("exports.CompositionTarget = XamlMediaCompositionTarget;"),
            "{new_js}"
        );
        assert!(
            new_dts.contains("export { XamlMediaCompositionTarget as CompositionTarget };"),
            "{new_dts}"
        );

        let pass2_index = fs::read_to_string(output.join("index.d.ts")).unwrap();
        assert!(
            pass2_index.contains(
                "export { UICompositionCompositionTarget } from './windows/ui/composition/CompositionTarget.js';"
            ),
            "{pass2_index}"
        );
        assert!(
            pass2_index.contains(
                "export { XamlMediaCompositionTarget } from './microsoft/ui/xaml/media/CompositionTarget.js';"
            ),
            "{pass2_index}"
        );
        assert!(
            !pass2_index.contains("export { CompositionTarget }"),
            "root barrel must not re-export ambiguous short name:\n{pass2_index}"
        );

        // Pass 3: subsequent incremental pass must validate retained inventory cleanly
        assert!(
            generate_test_javascript_stage(&output, std::slice::from_ref(&unrelated))
                .unwrap()
                .is_empty()
        );
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn incremental_javascript_first_collision_promotes_retained_non_colliding_struct() {
        let contoso_point = javascript::JavaScriptTypeIdentity::new(
            "Contoso",
            "Point",
            javascript::JavaScriptTypeKind::Struct,
        );
        let windows_point = javascript::JavaScriptTypeIdentity::new(
            "Windows.Foundation",
            "Point",
            javascript::JavaScriptTypeKind::Struct,
        );
        let previous = javascript::JavaScriptTypeLayoutRecord::new(
            contoso_point.clone(),
            "Point",
            "struct(Contoso.Point)",
        );
        let context = javascript::create_javascript_projection_context_with_records(
            [contoso_point, windows_point],
            [previous.clone()],
            "@microsoft/dynwinrt",
        )
        .unwrap();

        let output = test_directory("javascript-first-collision-retained-struct");
        let js = output.join("contoso/Point.js");
        let dts = output.join("contoso/Point.d.ts");
        fs::create_dir_all(js.parent().unwrap()).unwrap();
        fs::write(
            &js,
            "// Generated by dynwinrt-codegen — do not edit\n\
             exports.packPoint = packPoint;\n\
             exports.unpackPoint = unpackPoint;\n\
             exports.Point_Type = Point_Type;\n",
        )
        .unwrap();
        fs::write(
            &dts,
            "// Generated by dynwinrt-codegen — do not edit\n\
             export interface Point { x: number; }\n\
             export declare function packPoint(v: Point): unknown;\n\
             export declare function unpackPoint(v: unknown): Point;\n\
             export declare const Point_Type: unknown;\n",
        )
        .unwrap();
        fs::write(
            output.join("index.d.ts"),
            "// Generated by dynwinrt-codegen — do not edit\n\
             export { packPoint, unpackPoint } from './contoso/Point.js';\n\
             export type { Point } from './contoso/Point.js';\n",
        )
        .unwrap();

        let plan = load_effective_generation_plan(&context, &output, &HashSet::new()).unwrap();
        write_retained_javascript_projected_aliases(&context, &output, &[previous]).unwrap();

        let retained = &plan.modules["contoso/Point"];
        assert_eq!(
            retained.public_exports,
            ["packContosoPoint", "unpackContosoPoint"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );
        assert_eq!(
            retained.public_type_exports,
            ["ContosoPoint"].into_iter().map(str::to_string).collect()
        );
        assert!(
            fs::read_to_string(&js)
                .unwrap()
                .contains("exports.packContosoPoint = exports.packPoint;")
        );
        assert!(
            fs::read_to_string(&dts)
                .unwrap()
                .contains("export type ContosoPoint = Point;")
        );
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn retained_non_colliding_struct_missing_type_export_fails_closed() {
        let contoso_point = javascript::JavaScriptTypeIdentity::new(
            "Contoso",
            "Point",
            javascript::JavaScriptTypeKind::Struct,
        );
        let windows_point = javascript::JavaScriptTypeIdentity::new(
            "Windows.Foundation",
            "Point",
            javascript::JavaScriptTypeKind::Struct,
        );
        let previous = javascript::JavaScriptTypeLayoutRecord::new(
            contoso_point.clone(),
            "Point",
            "struct(Contoso.Point)",
        );
        let context = javascript::create_javascript_projection_context_with_records(
            [contoso_point, windows_point],
            [previous],
            "@microsoft/dynwinrt",
        )
        .unwrap();

        let output = test_directory("javascript-tampered-struct-missing-type");
        let js = output.join("contoso/Point.js");
        let dts = output.join("contoso/Point.d.ts");
        fs::create_dir_all(js.parent().unwrap()).unwrap();
        fs::write(
            &js,
            "// Generated by dynwinrt-codegen — do not edit\n\
             exports.packPoint = packPoint;\n\
             exports.unpackPoint = unpackPoint;\n\
             exports.Point_Type = Point_Type;\n",
        )
        .unwrap();
        fs::write(
            &dts,
            "// Generated by dynwinrt-codegen — do not edit\n\
             export interface Point { x: number; }\n",
        )
        .unwrap();
        // Missing `export type { Point }` in index.d.ts must fail closed rather than promoting.
        fs::write(
            output.join("index.d.ts"),
            "// Generated by dynwinrt-codegen — do not edit\n\
             export { packPoint, unpackPoint } from './contoso/Point.js';\n",
        )
        .unwrap();

        let err = load_effective_generation_plan(&context, &output, &HashSet::new())
            .err()
            .expect("retained struct missing type export in index.d.ts must fail closed");
        assert!(err.contains("does not export `packContosoPoint`"), "{err}");
        fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn retained_already_colliding_module_with_tampered_native_index_fails_closed() {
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
        let previous = javascript::JavaScriptTypeLayoutRecord::new(
            windows.clone(),
            "FoundationWidget",
            "type",
        );
        let context = javascript::create_javascript_projection_context_with_records(
            [windows, contoso],
            [previous],
            "@microsoft/dynwinrt",
        )
        .unwrap();
        let output = test_directory("javascript-tampered-native-index");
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
            "// Generated by dynwinrt-codegen — do not edit\nexport declare class FoundationWidget {}\n",
        )
        .unwrap();
        // Tampered index exports bare `Widget` even though previous_projected_name was already `FoundationWidget`.
        fs::write(
            output.join("index.d.ts"),
            "// Generated by dynwinrt-codegen — do not edit\n\
             export { Widget } from './windows/foundation/Widget.js';\n",
        )
        .unwrap();

        let err = load_effective_generation_plan(&context, &output, &HashSet::new())
            .err()
            .expect("tampered index for already-colliding retained module must fail closed");
        assert!(
            err.contains("does not export its projected type `FoundationWidget`"),
            "{err}"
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
            phase_one_root
                .matches(&format!("export {{ {phase_one_projected_name} }}"))
                .count(),
            1,
            "{phase_one_root}"
        );
        assert_eq!(
            phase_one_root
                .matches(&format!(
                    "export type {{ {phase_one_projected_name}WritableProps }}"
                ))
                .count(),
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
        expected_windows_dts.push_str(
            "export type { FoundationWidgetWritableProps as WindowsFoundationWidgetClassWritableProps };\n",
        );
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
                "./runtime": {
                    "types": "./_runtime.d.ts",
                    "import": "./_runtime.mjs",
                    "require": "./_runtime.js"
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
            "_runtime.js",
            "_runtime.mjs",
            "_runtime.d.ts",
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
            combined.contains("def _get_Example_Left_IValue_interface():"),
            "{combined}"
        );
        assert!(
            combined.contains("def _get_Example_Right_IValue_interface():"),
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
        let previous_schema = com::UNSAFE_SUPPORT_SCHEMA_VERSION - 1;
        fs::write(
            unsafe_dir.join("support.json"),
            format!("{{\"schemaVersion\":{previous_schema},\"interfaces\":[]}}\n"),
        )
        .unwrap();

        let error = prepare_generated_unsafe_package(&output, &[]).unwrap_err();
        assert!(
            error.contains(&format!(
                "Unsupported generated unsafe support schema {previous_schema}"
            )) && error.contains(&format!("expected {}", com::UNSAFE_SUPPORT_SCHEMA_VERSION)),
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
        assert_eq!(transaction.view().read_to_string("state").unwrap(), "old");
        assert!(!transaction.stage_dir().join("state").exists());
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
        assert_eq!(transaction.view().read_to_string("state").unwrap(), "new");
        assert!(!transaction.stage_dir().join("state").exists());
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
        assert!(foundation_index.contains("if TYPE_CHECKING:"));
        assert!(foundation_index.contains("def __getattr__(name: str) -> object:"));
        assert!(
            !foundation_index
                .lines()
                .any(|line| line.starts_with("from .point import"))
        );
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
        let view = transaction.view();
        assert!(view.is_file("existing.py"));
        assert!(!transaction.stage_dir().join("existing.py").exists());
        for relative in &user_directories {
            assert!(view.is_file(relative.join("cached.py")));
            assert!(
                !transaction
                    .stage_dir()
                    .join(relative)
                    .join("cached.py")
                    .exists()
            );
        }
        drop(view);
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
        assert!(root_runtime.contains("if TYPE_CHECKING:"));
        assert!(root_runtime.contains("def __getattr__(name: str) -> object:"));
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
        assert!(merged.contains("from typing import TYPE_CHECKING"));
        assert!(merged.contains("\"First\": (\".contoso__first\", \"First\")"));
        assert!(merged.contains("\"Second\": (\".contoso__second\", \"Second\")"));
        assert!(merged.contains("\"Shared\": (\".contoso__second\", \"Shared\")"));
        assert_eq!(merged.matches("\"Shared\": (").count(), 1);
        assert!(
            !merged
                .lines()
                .any(|line| line.starts_with("from .contoso__first import")),
            "eager top-level import must not remain:\n{merged}"
        );
        assert!(
            merged.contains("if TYPE_CHECKING:\n    from .contoso__first import First as First")
        );
        assert!(merged.contains("else:\n    def __getattr__(name: str) -> object:"));
        assert!(merged.contains("def __dir__() -> list[str]:"));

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
    fn python_collector_excludes_com_only_when_com_manifest_is_present() {
        // Without com/.dynwinrt-com-py-manifest.json, a pure-WinRT `com/`
        // generated namespace directory must remain tracked by the WinRT collector.
        let pure_winrt = test_directory("pure-winrt-com-ns");
        let com_dir = pure_winrt.join("com");
        fs::create_dir_all(&com_dir).unwrap();
        fs::write(com_dir.join("__init__.py"), GENERATED_PYTHON_HEADER).unwrap();
        fs::write(
            com_dir.join("widget.py"),
            format!("{GENERATED_PYTHON_HEADER}class Widget: ...\n"),
        )
        .unwrap();

        let pure_files = collect_generated_python_files(&pure_winrt, false, false).unwrap();
        assert!(
            pure_files
                .iter()
                .any(|p| p == &Path::new("com").join("widget.py")),
            "pure-WinRT com/ namespace must NOT be excluded without COM manifest: {pure_files:?}"
        );

        // Once com/.dynwinrt-com-py-manifest.json exists, the collector skips
        // the Classic COM package directory.
        fs::write(
            com_dir.join(com_output_py::COM_PY_MANIFEST_FILE),
            "{\"version\":1,\"pyi\":true,\"owns_py_typed\":true,\"roots\":{}}\n",
        )
        .unwrap();
        let with_com = collect_generated_python_files(&pure_winrt, false, false).unwrap();
        assert!(
            !with_com.iter().any(|p| p.starts_with("com")),
            "recognized Classic COM com/ package must be excluded from WinRT inventory: {with_com:?}"
        );
    }

    #[test]
    fn winrt_stub_removal_and_cleanup_preserve_manifest_owned_com_and_clean_pure_winrt_com() {
        // 1. Manifest-owned Classic COM under `com/` MUST be preserved by both
        // `remove_all_generated_python_stubs` and `clean_python_generated_output`
        // (even without a prior WinRT inventory file).
        let with_com = test_directory("winrt-cleanup-preserves-com");
        let com_nested = with_com.join("com/windows/win32/system/com");
        fs::create_dir_all(&com_nested).unwrap();
        let com_manifest = with_com
            .join("com")
            .join(com_output_py::COM_PY_MANIFEST_FILE);
        fs::write(
            &com_manifest,
            "{\"version\":1,\"pyi\":true,\"owns_py_typed\":true,\"roots\":{}}\n",
        )
        .unwrap();
        fs::write(with_com.join("com/__init__.py"), GENERATED_PYTHON_HEADER).unwrap();
        fs::write(with_com.join("com/__init__.pyi"), GENERATED_PYTHON_HEADER).unwrap();
        fs::write(with_com.join("com/py.typed"), "").unwrap();
        fs::write(
            with_com.join("com/_com_runtime.pyi"),
            GENERATED_PYTHON_HEADER,
        )
        .unwrap();
        fs::write(
            com_nested.join("i_sequential_stream.py"),
            GENERATED_PYTHON_HEADER,
        )
        .unwrap();
        fs::write(
            com_nested.join("i_sequential_stream.pyi"),
            GENERATED_PYTHON_HEADER,
        )
        .unwrap();

        // Also seed a WinRT stub at root to confirm WinRT cleanup still works.
        fs::write(
            with_com.join("winrt_only.pyi"),
            format!("{GENERATED_PYTHON_HEADER}class WinRT: ...\n"),
        )
        .unwrap();

        remove_all_generated_python_stubs(&with_com).unwrap();
        assert!(!with_com.join("winrt_only.pyi").exists());
        assert!(com_manifest.is_file());
        assert!(with_com.join("com/py.typed").is_file());
        assert!(with_com.join("com/__init__.pyi").is_file());
        assert!(with_com.join("com/_com_runtime.pyi").is_file());
        assert!(com_nested.join("i_sequential_stream.pyi").is_file());

        clean_python_generated_output(&with_com).unwrap();
        assert!(com_manifest.is_file());
        assert!(with_com.join("com/py.typed").is_file());
        assert!(with_com.join("com/__init__.py").is_file());
        assert!(with_com.join("com/__init__.pyi").is_file());
        assert!(with_com.join("com/_com_runtime.pyi").is_file());
        assert!(com_nested.join("i_sequential_stream.py").is_file());
        assert!(com_nested.join("i_sequential_stream.pyi").is_file());

        // 2. Pure-WinRT `com/` namespace (NO COM manifest) MUST still be cleaned
        // by both `remove_all_generated_python_stubs` and `clean_python_generated_output`.
        let pure_winrt = test_directory("winrt-cleanup-cleans-pure-com");
        let pure_com = pure_winrt.join("com");
        fs::create_dir_all(&pure_com).unwrap();
        fs::write(pure_com.join("__init__.py"), GENERATED_PYTHON_HEADER).unwrap();
        fs::write(pure_com.join("__init__.pyi"), GENERATED_PYTHON_HEADER).unwrap();
        fs::write(
            pure_com.join("widget.py"),
            format!("{GENERATED_PYTHON_HEADER}class Widget: ...\n"),
        )
        .unwrap();
        fs::write(
            pure_com.join("widget.pyi"),
            format!("{GENERATED_PYTHON_HEADER}class Widget: ...\n"),
        )
        .unwrap();

        remove_all_generated_python_stubs(&pure_winrt).unwrap();
        assert!(!pure_com.join("__init__.pyi").exists());
        assert!(!pure_com.join("widget.pyi").exists());
        assert!(pure_com.join("widget.py").is_file());

        clean_python_generated_output(&pure_winrt).unwrap();
        assert!(!pure_com.join("__init__.py").exists());
        assert!(!pure_com.join("widget.py").exists());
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
