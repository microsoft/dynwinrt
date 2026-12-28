// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{ProjectionResult, PyProjectionResult};

/// Compare native identities, not host-specific spellings or export order.
pub fn verify_host_parity(js: &ProjectionResult, py: &PyProjectionResult) -> Result<(), String> {
    let (j, p) = (&js.projected, &py.projected);
    let context = format!(
        "Win32 JS/Python parity mismatch in {}.{}",
        j.namespace, j.class_name
    );
    if j.namespace != p.namespace || j.class_name != p.class_name {
        return Err(format!(
            "{context}: Python projected {}.{}",
            p.namespace, p.class_name
        ));
    }
    for (item, left, right) in [
        ("POD structs", j.pod_structs.len(), p.pod_structs.len()),
        ("constants", j.constants.len(), p.constants.len()),
        ("enums", j.enums.len(), p.enums.len()),
    ] {
        if left != right {
            return Err(format!("{context}: {item} (JS {left}, Python {right})"));
        }
    }
    if j.enums != p.enums {
        return Err(format!("{context}: enum definitions differ"));
    }
    compare(
        &context,
        "synchronous plan or parameter count",
        j.functions.iter().map(|f| {
            (
                f.metadata_name.as_str(),
                (&f.runtime, f.parameters.len(), f.subsystem),
            )
        }),
        p.functions.iter().map(|f| {
            (
                f.metadata_name.as_str(),
                (&f.runtime, f.parameters.len(), f.subsystem),
            )
        }),
    )?;
    compare(
        &context,
        "async operation",
        j.async_functions
            .iter()
            .map(|f| (f.metadata_name.as_str(), f.kind)),
        p.async_functions
            .iter()
            .map(|f| (f.metadata_name.as_str(), f.kind)),
    )?;
    // Each enumeration kind pins a unique metadata name and entry point.
    compare(
        &context,
        "enumeration snapshot",
        j.enumerations
            .iter()
            .map(|f| (f.kind.entry_point(), (f.kind, &f.rect))),
        p.enumerations
            .iter()
            .map(|f| (f.kind.entry_point(), (f.kind, &f.rect))),
    )?;
    compare(
        &context,
        "omission",
        js.omitted
            .iter()
            .map(|o| (o.identity.as_str(), (o.code, &o.reason))),
        py.omitted
            .iter()
            .map(|o| (o.identity.as_str(), (o.code, &o.reason))),
    )
}

fn compare<'a, T: PartialEq>(
    context: &str,
    item: &str,
    js: impl Iterator<Item = (&'a str, T)>,
    py: impl Iterator<Item = (&'a str, T)>,
) -> Result<(), String> {
    // Keep duplicate identities (notably architecture collisions) visible.
    let mut js: Vec<_> = js.collect();
    let mut py: Vec<_> = py.collect();
    js.sort_by_key(|(name, _)| *name);
    py.sort_by_key(|(name, _)| *name);
    for index in 0..js.len().max(py.len()) {
        let (left, right) = (js.get(index), py.get(index));
        if left != right {
            return Err(format!(
                "{context}: {item} differs (JS {}, Python {})",
                left.map_or("<missing>", |f| f.0),
                right.map_or("<missing>", |f| f.0)
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::win32::{project_apis, project_apis_py, test_support::*};
    use crate::win32_metadata::{RawDirection, RawScalar};

    #[test]
    fn parity_ignores_host_order_but_rejects_plan_identity_and_omission_drift() {
        let mut rejected = synthetic_function("Unsupported");
        rejected.variadic = true;
        let mut two = synthetic_function("Two");
        two.parameters
            .push(parameter("n", scalar(RawScalar::U32), RawDirection::In));
        let raw = apis(vec![synthetic_function("One"), two, rejected]);
        let js = project_apis(&raw);
        let mut py = project_apis_py(&raw);
        py.projected.functions.reverse();
        verify_host_parity(&js, &py).unwrap();

        let mut changed = py.clone();
        changed.projected.functions[0].runtime.capture_last_error = true;
        let error = verify_host_parity(&js, &changed).unwrap_err();
        assert!(
            error.contains("Tests.Apis") && error.contains("Two"),
            "{error}"
        );
        let mut changed = py.clone();
        changed.projected.functions[0].parameters.clear();
        assert!(
            verify_host_parity(&js, &changed)
                .unwrap_err()
                .contains("Two")
        );
        let mut changed = py.clone();
        changed.projected.functions[0].metadata_name = "Three".into();
        assert!(
            verify_host_parity(&js, &changed)
                .unwrap_err()
                .contains("Three")
        );
        let mut changed = py.clone();
        changed.omitted[0].reason = "different reason".into();
        assert!(
            verify_host_parity(&js, &changed)
                .unwrap_err()
                .contains("Unsupported")
        );
        py.projected.functions.pop();
        assert!(
            verify_host_parity(&js, &py)
                .unwrap_err()
                .contains("synchronous")
        );
    }
}
