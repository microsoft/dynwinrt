// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Emit `package.json` for a generated bindings package containing WinRT,
//! Classic COM, and flat Win32 domains.

use std::collections::BTreeSet;

pub struct PackageManifestInput<'a> {
    pub subpath_names: &'a BTreeSet<String>,
}

pub struct BindingsPackageManifestInput<'a> {
    pub has_winrt_root: bool,
    pub has_com_output: bool,
    pub winrt_subpath_names: &'a BTreeSet<String>,
}

pub struct PythonPackageManifestInput<'a> {
    pub distribution_name: &'a str,
    pub import_name: &'a str,
    pub package_version: &'a str,
    pub runtime_version: &'a str,
    pub namespace_packages: &'a [String],
}

/// Preserve the existing WinRT-only renderer API and byte-for-byte output.
pub fn render_package_json(input: &PackageManifestInput<'_>) -> String {
    render_bindings_package_json(&BindingsPackageManifestInput {
        has_winrt_root: true,
        has_com_output: false,
        winrt_subpath_names: input.subpath_names,
    })
}

pub fn render_bindings_package_json(input: &BindingsPackageManifestInput<'_>) -> String {
    render_bindings_package_json_with_win32(input, &BTreeSet::new())
}

pub fn render_bindings_package_json_with_win32(
    input: &BindingsPackageManifestInput<'_>,
    win32_namespaces: &BTreeSet<String>,
) -> String {
    if input.has_winrt_root {
        render_winrt_package(input, win32_namespaces)
    } else {
        render_native_package(input.has_com_output, win32_namespaces)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PythonPackageBundleOptions {
    pub winappsdk: bool,
    pub native_dlls: bool,
}

pub fn render_python_pyproject(input: &PythonPackageManifestInput<'_>) -> String {
    render_python_pyproject_with_bundles(input, PythonPackageBundleOptions::default())
}

pub fn render_python_pyproject_with_winappsdk(
    input: &PythonPackageManifestInput<'_>,
    winappsdk: bool,
) -> String {
    render_python_pyproject_with_bundles(
        input,
        PythonPackageBundleOptions {
            winappsdk,
            native_dlls: false,
        },
    )
}

pub fn render_python_pyproject_with_bundles(
    input: &PythonPackageManifestInput<'_>,
    bundles: PythonPackageBundleOptions,
) -> String {
    let has_native_wheel = bundles.winappsdk || bundles.native_dlls;
    let mut packages = vec![format!("\"{}\"", input.import_name)];
    packages.extend(
        input
            .namespace_packages
            .iter()
            .map(|namespace| format!("\"{}.{}\"", input.import_name, namespace)),
    );
    let mut resources = String::new();
    if bundles.winappsdk {
        resources.push_str(
            ", \"_winappsdk.json\", \"_native/winappsdk/*/*.dll\", \"_native/winappsdk/*.txt\"",
        );
    }
    if bundles.native_dlls {
        resources.push_str(", \"_native_dlls.json\", \"_native/components/*/*.dll\"");
    }
    let mut package_data = vec![format!(
        "\"{}\" = [\"py.typed\", \"*.pyi\"{resources}]",
        input.import_name
    )];
    package_data.extend(input.namespace_packages.iter().map(|namespace| {
        if namespace == "_pyinstaller" {
            format!(
                "\"{}.{}\" = [\"*.pyi\", \"hook-*.py\"]",
                input.import_name, namespace
            )
        } else {
            format!("\"{}.{}\" = [\"*.pyi\"]", input.import_name, namespace)
        }
    }));
    let build_requirements = if has_native_wheel {
        "\"setuptools>=68\", \"wheel>=0.43\""
    } else {
        "\"setuptools>=68\""
    };
    let mut entry_points = String::new();
    if bundles.winappsdk {
        entry_points.push_str(&format!(
            "[project.entry-points.\"dynwinrt.winappsdk\"]\n\
             configuration = \"{}._winappsdk:get_config\"\n\n",
            input.import_name
        ));
    }
    entry_points.push_str(&format!(
        "[project.entry-points.pyinstaller40]\n\
         hook-dirs = \"{}._pyinstaller:get_hook_dirs\"\n\n",
        input.import_name
    ));
    let build_commands = if has_native_wheel {
        "[tool.setuptools.cmdclass]\n\
         bdist_wheel = \"_dynwinrt_build.wheel.BootstrapWheel\"\n\n"
    } else {
        ""
    };
    let explicit_package_data = if has_native_wheel {
        "include-package-data = false\n"
    } else {
        ""
    };
    format!(
        "[build-system]\n\
         requires = [{build_requirements}]\n\
         build-backend = \"setuptools.build_meta\"\n\
         \n\
         [project]\n\
         name = \"{distribution_name}\"\n\
         version = \"{package_version}\"\n\
         requires-python = \">=3.11,<3.16\"\n\
         dependencies = [\"dynwinrt=={runtime_version}\"]\n\
         \n\
         {entry_points}\
         [tool.setuptools]\n\
         {explicit_package_data}\
         packages = [{packages}]\n\
         package-dir = {{ \"\" = \"src\" }}\n\
         \n\
         {build_commands}\
         [tool.setuptools.package-data]\n\
         {package_data}\n",
        distribution_name = input.distribution_name,
        packages = packages.join(", "),
        package_data = package_data.join("\n"),
        package_version = input.package_version,
        runtime_version = input.runtime_version,
    )
}

pub fn render_python_setup_cfg(build_cache_key: &str) -> String {
    format!(
        "# Generated by dynwinrt-codegen — do not edit\n\
         [build]\n\
         build_base = .b/{build_cache_key}\n\
         \n\
         [bdist_wheel]\n\
         bdist_dir = .b/{build_cache_key}/w\n"
    )
}

fn render_winrt_package(
    input: &BindingsPackageManifestInput<'_>,
    win32_namespaces: &BTreeSet<String>,
) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"name\": \"@winapp/bindings\",\n");
    out.push_str("  \"type\": \"commonjs\",\n");
    out.push_str("  \"sideEffects\": false,\n");
    out.push_str("  \"main\": \"./index.js\",\n");
    out.push_str("  \"types\": \"./index.d.ts\",\n");
    out.push_str("  \"exports\": {\n");

    out.push_str("    \".\": {\n");
    out.push_str("      \"types\": \"./index.d.ts\",\n");
    out.push_str("      \"import\": \"./index.mjs\",\n");
    out.push_str("      \"require\": \"./index.js\"\n");
    out.push_str("    },\n");

    out.push_str("    \"./proxy\": {\n");
    out.push_str("      \"types\": \"./index.d.ts\",\n");
    out.push_str("      \"require\": \"./index.proxy.js\"\n");
    out.push_str("    }");

    for name in input.winrt_subpath_names {
        out.push_str(",\n");
        out.push_str(&format!("    \"./{}\": {{\n", name));
        out.push_str(&format!("      \"types\": \"./{}.d.ts\",\n", name));
        out.push_str(&format!("      \"default\": \"./{}.js\"\n", name));
        out.push_str("    }");
    }

    append_com_exports(&mut out, input.has_com_output, true);
    append_win32_exports(&mut out, win32_namespaces, true);
    out.push_str("\n  }\n");
    out.push_str("}\n");
    out
}

fn render_native_package(has_com_output: bool, win32_namespaces: &BTreeSet<String>) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"name\": \"@winapp/bindings\",\n");
    out.push_str("  \"type\": \"commonjs\",\n");
    out.push_str("  \"sideEffects\": false,\n");
    out.push_str("  \"exports\": {\n");
    append_com_exports(&mut out, has_com_output, false);
    append_win32_exports(&mut out, win32_namespaces, has_com_output);
    out.push_str("\n  }\n");
    out.push_str("}\n");
    out
}

fn append_com_exports(out: &mut String, include_com: bool, has_previous: bool) {
    if !include_com {
        return;
    }

    if has_previous {
        out.push_str(",\n");
    }
    out.push_str("    \"./com\": {\n");
    out.push_str("      \"types\": \"./com/index.d.ts\",\n");
    out.push_str("      \"import\": \"./com/index.mjs\",\n");
    out.push_str("      \"require\": \"./com/index.js\"\n");
    out.push_str("    },\n");
    out.push_str("    \"./com/*\": {\n");
    out.push_str("      \"types\": \"./com/*.d.ts\",\n");
    out.push_str("      \"import\": \"./com/*.js\",\n");
    out.push_str("      \"require\": \"./com/*.js\"\n");
    out.push_str("    }");
}

fn append_win32_exports(out: &mut String, namespaces: &BTreeSet<String>, has_previous: bool) {
    if namespaces.is_empty() {
        return;
    }
    if has_previous {
        out.push_str(",\n");
    }
    out.push_str("    \"./win32\": {\n");
    out.push_str("      \"types\": \"./win32/index.d.ts\",\n");
    out.push_str("      \"import\": \"./win32/index.mjs\",\n");
    out.push_str("      \"require\": \"./win32/index.js\"\n");
    out.push_str("    },\n");
    out.push_str("    \"./win32/*\": {\n");
    out.push_str("      \"types\": \"./win32/*.d.ts\",\n");
    out.push_str("      \"import\": \"./win32/*.js\",\n");
    out.push_str("      \"require\": \"./win32/*.js\"\n");
    out.push_str("    }");
    for namespace in namespaces {
        out.push_str(&format!(",\n    \"./win32/{namespace}\": {{\n"));
        out.push_str(&format!(
            "      \"types\": \"./win32/{namespace}/index.d.ts\",\n"
        ));
        out.push_str(&format!(
            "      \"import\": \"./win32/{namespace}/index.mjs\",\n"
        ));
        out.push_str(&format!(
            "      \"require\": \"./win32/{namespace}/index.js\"\n"
        ));
        out.push_str("    }");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_bindings_produces_root_only() {
        let names: BTreeSet<String> = BTreeSet::new();
        let out = render_package_json(&PackageManifestInput {
            subpath_names: &names,
        });
        assert!(
            out.contains("\"name\": \"@winapp/bindings\""),
            "should set package name"
        );
        assert!(
            out.contains("\"type\": \"commonjs\""),
            "should set commonjs"
        );
        assert!(
            out.contains("\"sideEffects\": false"),
            "should set sideEffects: false"
        );
        assert!(out.contains("\"./index.mjs\""), "should point ESM at .mjs");
        assert!(out.contains("\"./index.js\""), "should point CJS at .js");
        assert!(
            out.contains("\"./index.proxy.js\""),
            "should expose proxy barrel"
        );
        assert!(!out.contains("    },\n  }"), "must not emit trailing comma");
    }

    #[test]
    fn subpath_exports_are_alphabetical() {
        let mut names: BTreeSet<String> = BTreeSet::new();
        names.insert("Uri".into());
        names.insert("AppWindow".into());
        names.insert("LanguageModel".into());
        let out = render_package_json(&PackageManifestInput {
            subpath_names: &names,
        });
        let a = out.find("\"./AppWindow\"").expect("AppWindow present");
        let l = out
            .find("\"./LanguageModel\"")
            .expect("LanguageModel present");
        let u = out.find("\"./Uri\"").expect("Uri present");
        assert!(a < l && l < u, "subpaths must be alphabetically ordered");
        for name in ["AppWindow", "LanguageModel", "Uri"] {
            assert!(
                out.contains(&format!("\"./{}.js\"", name)),
                "subpath {} must reference its .js",
                name
            );
            assert!(
                out.contains(&format!("\"./{}.d.ts\"", name)),
                "subpath {} must reference its .d.ts",
                name
            );
        }
    }

    #[test]
    fn mixed_package_keeps_duplicate_names_in_separate_domains() {
        let winrt = BTreeSet::from(["Uri".to_string()]);
        let out = render_bindings_package_json(&BindingsPackageManifestInput {
            has_winrt_root: true,
            has_com_output: true,
            winrt_subpath_names: &winrt,
        });

        assert!(out.contains("\"./Uri\""));
        assert!(out.contains("\"./com\""));
        assert!(out.contains("\"./com/*\""));
        assert!(out.contains("\"types\": \"./com/*.d.ts\""));
        assert!(out.contains("\"import\": \"./com/*.js\""));
        assert!(out.contains("\"require\": \"./com/index.js\""));
        assert!(out.contains("\"require\": \"./com/*.js\""));
    }

    #[test]
    fn win32_package_preserves_root_isolation_and_namespace_exports() {
        let namespaces = BTreeSet::from(["windows/win32/system/registry".to_string()]);
        for has_winrt_root in [false, true] {
            for has_com_output in [false, true] {
                let names = BTreeSet::from(["windows/foundation/Uri".to_string()]);
                let input = BindingsPackageManifestInput {
                    has_winrt_root,
                    has_com_output,
                    winrt_subpath_names: &names,
                };
                let output = render_bindings_package_json_with_win32(&input, &namespaces);
                let output: serde_json::Value = serde_json::from_str(&output).unwrap();
                let exports = output["exports"].as_object().unwrap();
                assert_eq!(exports.contains_key("."), has_winrt_root);
                assert_eq!(exports.contains_key("./com"), has_com_output);
                assert!(exports.contains_key("./win32"));
                assert_eq!(
                    exports["./win32/windows/win32/system/registry"]["import"],
                    "./win32/windows/win32/system/registry/index.mjs"
                );
                if has_winrt_root {
                    let baseline: serde_json::Value =
                        serde_json::from_str(&render_bindings_package_json(&input)).unwrap();
                    for (key, value) in baseline["exports"].as_object().unwrap() {
                        assert_eq!(&exports[key], value);
                    }
                }
            }
        }
    }

    #[test]
    fn com_only_package_exposes_only_explicit_com_subpaths() {
        let module = "windows/win32/ui/shell/ITaskbarList3";
        let winrt = BTreeSet::new();
        let out = render_bindings_package_json(&BindingsPackageManifestInput {
            has_winrt_root: false,
            has_com_output: true,
            winrt_subpath_names: &winrt,
        });

        assert!(out.contains("\"type\": \"commonjs\""));
        assert!(!out.contains("\"main\""));
        assert!(!out.contains("\n  \"types\":"));
        assert!(!out.contains("\".\":"));
        assert!(!out.contains(&format!("\"./{module}\"")));
        assert!(out.contains("\"import\": \"./com/index.mjs\""));
        assert!(out.contains("\"require\": \"./com/index.js\""));
        assert!(out.contains("\"./com/*\""));
    }

    #[test]
    fn python_manifest_pins_runtime_and_typed_package_data() {
        let out = render_python_pyproject(&PythonPackageManifestInput {
            distribution_name: "contoso-winrt",
            import_name: "contoso_winrt",
            package_version: "1.2.3",
            runtime_version: "0.4.5",
            namespace_packages: &[
                "_pyinstaller".into(),
                "windows".into(),
                "windows.foundation".into(),
            ],
        });

        assert!(out.contains("name = \"contoso-winrt\""));
        assert!(out.contains("requires-python = \">=3.11,<3.16\""));
        assert!(out.contains(
            "packages = [\"contoso_winrt\", \"contoso_winrt._pyinstaller\", \
             \"contoso_winrt.windows\", \"contoso_winrt.windows.foundation\"]"
        ));
        assert!(out.contains("dependencies = [\"dynwinrt==0.4.5\"]"));
        assert!(out.contains("[project.entry-points.pyinstaller40]"));
        assert!(out.contains("hook-dirs = \"contoso_winrt._pyinstaller:get_hook_dirs\""));
        assert!(out.contains("package-dir = { \"\" = \"src\" }"));
        assert!(out.contains("\"contoso_winrt\" = [\"py.typed\", \"*.pyi\"]"));
        assert!(out.contains("\"contoso_winrt._pyinstaller\" = [\"*.pyi\", \"hook-*.py\"]"));
        assert!(out.contains("\"contoso_winrt.windows\" = [\"*.pyi\"]"));
        assert!(out.contains("\"contoso_winrt.windows.foundation\" = [\"*.pyi\"]"));
        assert!(!out.contains("**/*.pyi"));
    }

    #[test]
    fn python_manifest_bundles_native_component_dlls() {
        let out = render_python_pyproject_with_bundles(
            &PythonPackageManifestInput {
                distribution_name: "contoso-winrt",
                import_name: "contoso_winrt",
                package_version: "1.2.3",
                runtime_version: "0.4.5",
                namespace_packages: &["_pyinstaller".into()],
            },
            PythonPackageBundleOptions {
                winappsdk: false,
                native_dlls: true,
            },
        );

        assert!(out.contains("\"wheel>=0.43\""));
        assert!(out.contains("include-package-data = false"));
        assert!(out.contains("bdist_wheel = \"_dynwinrt_build.wheel.BootstrapWheel\""));
        assert!(out.contains("\"_native_dlls.json\", \"_native/components/*/*.dll\""));
        assert!(!out.contains("_winappsdk.json"));
    }

    #[test]
    fn python_build_cache_is_layout_scoped() {
        let out = render_python_setup_cfg("0123456789abcdef");

        assert!(out.contains("build_base = .b/0123456789abcdef"));
        assert!(out.contains("[bdist_wheel]\nbdist_dir = .b/0123456789abcdef/w"));
        assert!(!out.contains("build-base"));
        assert!(!out.contains("bdist-dir"));
    }
}
