// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python Flat Win32 code generation backend (`.py` + `.pyi`).

pub mod ir;
pub(crate) mod naming;
pub(crate) mod project;
pub(crate) mod render;
pub(crate) mod stubs;

#[cfg(test)]
mod tests;

use crate::win32_metadata::RawApis;

pub use ir::{OmittedFunction, PyProjectedApis, PyProjectionResult};
pub use naming::py_module_segment;
pub use render::GeneratedPyOutput;

pub fn project_apis(raw: &RawApis) -> PyProjectionResult {
    project::project_apis(raw)
}

pub fn generate_apis_files(raw: &RawApis) -> (GeneratedPyOutput, Vec<OmittedFunction>) {
    let projection = project::project_apis(raw);
    let output = render_apis(&projection.projected);
    (output, projection.omitted)
}

pub(crate) fn render_apis(apis: &PyProjectedApis) -> GeneratedPyOutput {
    GeneratedPyOutput {
        py: render::render_py(apis),
        pyi: stubs::render_pyi(apis),
        exports: render::export_names(apis),
    }
}
