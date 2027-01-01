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

Tag pushes (`v*`, assumed immutable once pushed) drive a single-direction,
fully authenticated handoff from GitHub Actions to Azure Pipelines:

1. **GitHub Actions (`.github/workflows/python-release.yml`)** builds and tests
   eight Python wheels on native x64 and ARM64 runners. Each architecture
   builds one `cp311-abi3` runtime with `--features abi3`, two free-threaded
   runtimes (`cp314t`, `cp315t`) without that feature, and one standalone
   codegen wheel. Standard CPython 3.11 through 3.15 each consume the same
   stable ABI wheel for their architecture. The verifier checks that each
   `abi3` wheel contains `dynwinrt/dynwinrt.pyd` for the tagged architecture
   and imports `python3.dll` rather than a version-specific Python DLL.
   The workflow verifies the set in
   `assemble-release`, and publishes the GitHub Release with `GITHUB_TOKEN`
   without waiting for Azure Pipelines. Initial publication is atomic with
   respect to downstream REST tag lookups: it creates a `--draft` release with
   `eng/release/RELEASE_NOTES.md`, uploads all eight wheels with `--clobber`,
   verifies every `.whl` asset's state, size, and SHA-256 digest against the
   tagged commit, and then flips the release to published (`--draft=false`).
   Reruns on an existing draft repair it with `--clobber` before publishing.
   Reruns on an already-published release verify `targetCommitish`, sizes, and
   SHA-256 digests without `--clobber`: if all eight wheels match, the step is a
   strict no-op (preserving `.tgz` assets and release notes untouched); if only
   a subset is missing and all existing `.whl` assets match, it uploads only
   the missing wheels without `--clobber`; if any existing `.whl` asset is
   unexpected, incomplete, or mismatched, it fails closed without mutating the
   published release.
2. **Azure Pipelines (`.pipelines/release.yml`)** runs strictly downstream with
   no unauthenticated `api.github.com` polling:
   - `Build` checks out the tagged commit (`fetchDepth: 0`, `fetchTags: true`),
     compiles the x64/ARM64 npm packages, stages `RELEASE_NOTES.md` into the
     `release-notes` pipeline artifact, and computes the merged ancestor stable
     release tag pattern (`changeLogCompareToReleaseTag`) so `GitHubRelease@1`
     compares against the true previous stable release rather than comparing a
     newly published stable release against itself.
   - `Collect_Python` verifies locally via git that tag `v$(version)` resolves
     to `$(Build.SourceVersion)`, then downloads the published wheels through
     authenticated `DownloadGitHubRelease@0` (`github-service-connection`) with
     bounded retries and verifies the full eight-wheel set via
     `verify_python_release.py release-set` before publishing `python-packages`.
   - `Release_GitHub` (`dependsOn: [Build, Collect_Python]`) edits the GitHub
     Release via `GitHubRelease@1` (`action: 'edit'`,
     `assetUploadMode: 'replace'`, `changeLogCompareToRelease: 'lastNonDraftReleaseByTag'`)
     to attach the `.tgz` tarballs, apply the staged `RELEASE_NOTES.md`
     artifact, and append the changelog while preserving all eight Python wheels.
   - `Release_Npm` and `Release_PyPI` publish the npm and PyPI packages via
     `EsrpRelease@11` once `Build` and `Collect_Python` succeed.

## Python setup

In `.pipelines/release.yml`, `Collect_Python` sets the approved package mirror
through task-scoped `PIP_INDEX_URL` on `UsePythonVersion@0`. This configures the
pip upgrade performed by the downloaded Python installer on a cold tool cache.
The `--index-url` on the later wheel-verification command cannot configure the
earlier setup task. `eng/ci/test_ci.py` checks the task's mirror configuration
without installing Python or running a release.

Both `Build` and `Collect_Python` also invoke
`eng/release/configure_cargo_feed.ps1` with `SYSTEM_ACCESSTOKEN: $(System.AccessToken)`
before `1ES.PublishPipelineArtifact@1`. Because `Collect_Python` checks out the
Rust workspace, 1ES SBOM generation (`RustSbom`) invokes preinstalled
`cargo.exe`; configuring the internal `dynwinrt-cargo` Azure Artifacts feed
prevents a 30-minute timeout against `index.crates.io` under 1ES Network
Isolation that would otherwise omit `_manifest` from `python-packages` and fail
SBOM validation in `Release_PyPI`.

## ESRP task runner

All npm and PyPI publishers use `EsrpRelease@11`, whose installed task uses the
`Node20_1` handler. The `@10` task uses Node16 and is blocked before execution by
the agent's end-of-life Node policy. The upgrade preserves the existing task
inputs and does not change that policy or the Node version used by shipped
packages. `eng/ci/test_ci.py` checks all three publisher task versions without
invoking ESRP.
