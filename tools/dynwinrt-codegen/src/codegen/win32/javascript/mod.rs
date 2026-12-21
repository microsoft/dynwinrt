// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript / TypeScript Flat Win32 code generation backend.

pub mod ir;
pub(crate) mod project;
pub(crate) mod render;

pub use ir::{OmittedFunction, ProjectionResult};
pub use render::{GeneratedOutput, abi_runtime_import, public_runtime_import};
