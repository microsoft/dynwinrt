# Release notes

`RELEASE_NOTES.md` is the checked-in description staged from the tagged commit
for a public release. Keep published version notes intact; draft later changes
in `UNRELEASED.md`, which is not staged by the release pipeline. Before the
next release, promote applicable draft entries into `RELEASE_NOTES.md` under
the new literal release heading: file-based notes do not expand Azure DevOps
variables.

Before each public release:

1. Update `RELEASE_NOTES.md` for that release, including the heading, promoted
   draft entries and any version-specific installation commands. Remove
   promoted entries from `UNRELEASED.md`.
2. Merge the release preparation to `main`.
3. Tag that exact `main` commit.

Do not edit `.pipelines/release.yml` for each release. The Azure DevOps Build
job checks out the tagged commit and copies `RELEASE_NOTES.md` into
`$(Build.ArtifactStagingDirectory)/release-notes`. It publishes that entire
directory as the `release-notes` pipeline artifact, not the Markdown file
alone, so the 1ES-generated `_manifest` SBOM is included with the notes.
The GitHub release job declares this artifact
in `templateContext.inputs` and reads
`$(Pipeline.Workspace)/release-notes/RELEASE_NOTES.md`, without checking out
source. This preserves the tagged notes while complying with the 1ES
restriction on checkout in release jobs. The automatic changelog remains
enabled and is appended after the checked-in notes.
The pipeline stages only `RELEASE_NOTES.md`, not `UNRELEASED.md`; rerunning a
published tag uses the notes at that tag. Check the version heading against
the tag during release preparation: the validator checks the artifact wiring
and nonempty notes, not the heading's version.

Build CI and the release pipeline both run `validate_release_notes.ps1` and
`test_validate_release_notes.ps1` to check the notes file, release task inputs,
the Build staging step and artifact producer, the release job's artifact input, and the absence
of release-job source checkout. These checks do not create a tag or publish a
release.

Both scripts derive their default repository root from their own location,
independent of the working directory or an agent's temporary wrapper script.
The regression suite exercises the dot-sourced invocation used by
`PowerShell@2`, including Windows PowerShell 5.1 on Windows. An explicitly
supplied `-RepositoryRoot` is still honored.

The release job's 1ES SBOM validation remains enabled. Local configuration
tests check the staging and publication paths; hosted 1ES execution is needed
to verify SBOM generation and validation.

## Single-direction release flow

Tag pushes (`v*`) drive a single-direction, fully authenticated handoff from
GitHub Actions to Azure Pipelines:

1. **GitHub Actions (`.github/workflows/python-release.yml`)** builds and tests
   all 16 x64 and ARM64 Python wheels (using native `windows-latest` and
   `windows-11-vs2026-arm` runners), verifies the complete wheel set in
   `assemble-release`, and publishes the GitHub Release atomically with
   `GITHUB_TOKEN` without waiting for Azure Pipelines: it creates a `--draft`
   release with `eng/release/RELEASE_NOTES.md`, uploads all 16 wheels with
   `--clobber`, verifies all 16 uploaded wheel assets against the tagged commit,
   and then flips the release to published (`--draft=false`). Reruns reuse the
   existing release after verifying `targetCommitish`, refresh only the 16
   `.whl` assets, and leave any `.tgz` assets untouched.
2. **Azure Pipelines (`.pipelines/release.yml`)** runs strictly downstream with
   no unauthenticated `api.github.com` polling:
   - `Build` compiles the x64/ARM64 npm packages and stages `RELEASE_NOTES.md`
     into the `release-notes` pipeline artifact.
   - `Collect_Python` verifies locally via git that tag `v$(version)` resolves
     to `$(Build.SourceVersion)`, then downloads the published wheels through
     authenticated `DownloadGitHubRelease@0` (`github-service-connection`) with
     bounded retries and verifies the full 16-wheel set via
     `verify_python_release.py release-set` before publishing `python-packages`.
   - `Release_GitHub` (`dependsOn: [Build, Collect_Python]`) edits the GitHub
     Release via `GitHubRelease@1` (`action: 'edit'`,
     `assetUploadMode: 'replace'`) to attach the `.tgz` tarballs, apply the
     staged `RELEASE_NOTES.md` artifact, and append the changelog while
     preserving all 16 Python wheels.
   - `Release_Npm` and `Release_PyPI` publish the npm and PyPI packages via
     `EsrpRelease@11` once `Build` and `Collect_Python` succeed.

## Python setup

In `.pipelines/release.yml`, `Collect_Python` sets the approved package mirror
through task-scoped `PIP_INDEX_URL` on `UsePythonVersion@0`. This configures the
pip upgrade performed by the downloaded Python installer on a cold tool cache.
The `--index-url` on the later wheel-verification command cannot configure the
earlier setup task. `eng/ci/test_ci.py` checks the task's mirror configuration
without installing Python or running a release.

## ESRP task runner

All npm and PyPI publishers use `EsrpRelease@11`, whose installed task uses the
`Node20_1` handler. The `@10` task uses Node16 and is blocked before execution by
the agent's end-of-life Node policy. The upgrade preserves the existing task
inputs and does not change that policy or the Node version used by shipped
packages. `eng/ci/test_ci.py` checks all three publisher task versions without
invoking ESRP.
