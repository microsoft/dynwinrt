// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

pub mod codegen;
mod com_activation_registry;
pub mod com_metadata;
mod contract_registry;
pub mod discovery;
mod documented_nulls;
pub mod meta;
#[doc(hidden)]
pub mod parallel;
#[cfg(test)]
mod test_metadata;
pub mod types;
mod win32_contracts;
pub mod win32_metadata;
pub mod xml_doc;
