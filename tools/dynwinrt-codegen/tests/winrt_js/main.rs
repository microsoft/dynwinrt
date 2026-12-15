// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[path = "../common/mod.rs"]
mod common;
#[path = "../support/mod.rs"]
mod support;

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
