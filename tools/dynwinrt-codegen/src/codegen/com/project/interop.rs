// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

pub(super) fn resolve_projected_default_iid(
    winmd_paths: &str,
    session: Option<&crate::com_metadata::ComMetadataSession>,
    simple_class_name: &str,
) -> Result<Option<(String, String, String)>, String> {
    if let Some(session) = session {
        return crate::com_metadata::find_runtime_class_default_iid_with_com_session(
            session,
            winmd_paths,
            simple_class_name,
        );
    }
    if !winmd_paths.is_empty() {
        if let Some(result) =
            crate::com_metadata::find_runtime_class_default_iid(winmd_paths, simple_class_name)?
        {
            return Ok(Some(result));
        }
    }
    let Some(sdk_winmd) = crate::com_metadata::discover_newest_windows_winmd() else {
        return Ok(None);
    };
    if winmd_paths
        .split(';')
        .any(|path| path.eq_ignore_ascii_case(&sdk_winmd))
    {
        return Ok(None);
    }
    crate::com_metadata::find_runtime_class_default_iid(&sdk_winmd, simple_class_name)
}
