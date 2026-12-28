// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{env, fs, io::ErrorKind, path::PathBuf};

fn main() {
    pyo3_build_config::use_pyo3_cfgs();

    // PyO3 links individual symbols via raw-dylib on Windows, but does not
    // declare PyWeakref_IsDead yet. Use the same interpreter DLL (including t).
    let python = pyo3_build_config::get();
    if python.version().minor >= 14 {
        let lib = python.lib_name().expect("CPython DLL name");
        let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
        fs::write(
            out.join("weakref.rs"),
            format!(
                r#"#[link(name = {lib:?}, kind = "raw-dylib")]
                unsafe extern "C" {{
                    fn PyWeakref_IsDead(reference: *mut ffi::PyObject) -> std::ffi::c_int;
                }}"#
            ),
        )
        .expect("declare CPython weakref probe");
    }

    // Mixed maturin packages do not copy the root native stub automatically.
    // Keep it authoritative and preserve the wheel's existing root stub shape.
    println!("cargo:rerun-if-changed=dynwinrt.pyi");
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let source = fs::read(root.join("dynwinrt.pyi")).expect("read the native Python stub");
    // In an sdist maturin places Python sources at the workspace/archive root
    // while retaining this crate at bindings/py.
    let package = [root.clone(), root.join("..").join("..")]
        .into_iter()
        .map(|path| path.join("python").join("dynwinrt"))
        .find(|path| path.join("_implementation.py").is_file())
        .expect("find the packaged Python source directory");
    let destination = package.join("__init__.pyi");
    println!("cargo:rerun-if-changed={}", destination.display());
    let needs_update = match fs::read(&destination) {
        Ok(existing) => existing != source,
        Err(error) if error.kind() == ErrorKind::NotFound => true,
        Err(error) => panic!(
            "read packaged Python stub {}: {error}",
            destination.display()
        ),
    };
    if needs_update {
        fs::write(destination, source).expect("stage the packaged Python stub");
    }
}
