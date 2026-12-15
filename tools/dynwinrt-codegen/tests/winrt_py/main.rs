// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[path = "../common/mod.rs"]
mod common;
#[path = "../support/mod.rs"]
mod support;

mod implementation_naming;
mod metadata_fail_closed_cli;
mod python_as_interface;
mod python_collection_helper_collision;
mod python_collection_member_collision;
mod python_collection_projection;
mod python_constructor_boundary;
mod python_constructor_diagnostics;
mod python_consumer_typing;
mod python_context_manager_typing;
mod python_delegate_callback;
mod python_dispatcher_scheduling;
mod python_generator_version;
mod python_generic_marker;
mod python_identity_cache;
mod python_inheritance_typing;
mod python_interface_constructor_iid;
mod python_interface_dispatch;
mod python_json_native_null;
mod python_numeric_overload_dispatch;
mod python_output_path;
mod python_overload_legacy_compat;
mod python_overload_normalization;
mod python_p6_fast_paths;
mod python_packaging_and_contract;
mod python_property_name_collision;
mod python_raw_lifetime;
mod python_released_implementation;
mod python_snapshots;
mod python_stub_nullability;
mod python_symbol_mapping;
mod python_wave3_ergonomics;
mod python_wave6_ergonomics;
mod python_write_only_property;
mod python_xml_nullability;
