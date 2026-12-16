// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[path = "../common/mod.rs"]
mod common;
#[path = "../support/mod.rs"]
mod support;

// Partial runtime doubles exercise projection code, not native capability checks.
fn mock_winrt_support(package: &std::path::Path, esm: bool) {
    use dynwinrt_codegen::codegen::winrt::javascript::lifetime::{
        LIFETIME_MODULE_ESM_JS, LIFETIME_MODULE_JS,
    };
    use std::fs;
    fs::create_dir_all(package).unwrap();
    let path = package.join("package.json");
    let mut manifest: serde_json::Value = if path.is_file() {
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap()
    } else {
        serde_json::json!({})
    };
    manifest["exports"]["."] = "./index.js".into();
    manifest["exports"]["./winrt-support/v1"] = "./support.js".into();
    fs::write(path, manifest.to_string()).unwrap();
    let (embedded, factory) = if esm {
        (
            LIFETIME_MODULE_ESM_JS,
            "import * as helpers from './helpers.js'; export function createWinrtSupport() { return helpers; }",
        )
    } else {
        (
            LIFETIME_MODULE_JS,
            "exports.createWinrtSupport = () => require('./helpers.js');",
        )
    };
    fs::write(package.join("helpers.js"), embedded).unwrap();
    fs::write(package.join("support.js"), factory).unwrap();
}

mod collection_factory;
mod composable_factory;
mod delegate_dependency_closure;
mod delegate_overload;
mod delegate_root_selection;
mod element_factory;
mod enum_underlying;
mod generic_ancestor;
mod ibuffer_projection;
mod ireference_struct_field;
mod javascript_bundle_dedup;
mod javascript_dedup_and_bundler;
mod javascript_dts_regression;
mod javascript_esm_treeshake;
mod javascript_interface_input;
mod javascript_p0_regressions;
mod javascript_progress_promise;
mod javascript_wave3_ergonomics;
mod javascript_wave4_ergonomics;
mod javascript_wave6_ergonomics;
mod javascript_writable_props;
mod lifetime_scope;
mod memory_buffer_projection;
#[cfg(windows)]
mod native_teardown;
mod nullable_collection_input;
mod nullable_return;
mod observable_map;
mod observable_vector;
mod snapshot;
mod tsc_check;
mod union_array_declaration;
mod winrt_implementation;
mod winrt_raw_signature;
