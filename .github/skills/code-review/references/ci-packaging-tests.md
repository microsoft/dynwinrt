# Tests, CI and packaging

## Could the test pass without the fix?

- Run the focused selector and confirm the intended cases executed. Check
  filters, skips, feature flags, artifact paths and versions. A successful
  command with zero selected tests is not evidence. When feasible, run the
  same probe on the parent and head with identical inputs.
- Identify the last real boundary exercised. Source assertions check emitted
  text; a fake method can check argument selection but not native conversion,
  ownership or dispatch. For a native claim use the real runtime with an SDK
  call or an ABI-complete fixture. Verify the actual slot, payload and caller
  state. Use [strict consumer checks](codegen-and-compat.md) for declarations.
- Match the full vtable prefix, calling convention and signature even for
  slots expected never to run. Do not register placeholder methods under a
  real IID in a shared process. Isolate conflicting registrations, cold imports
  and uninitialized COM apartments in subprocesses; a fresh thread can still
  see the process MTA.
- For races, control the ordering with gates and bounded waits. Contrast
  already-completed work with work completed after attachment. Assert caller
  settlement and resource state, not a fixed callback count or elapsed sleep.
  Serialize checks that share process-wide subsystem or capacity counters.

## Does the CI configuration exercise that path?

- Match runs to the reviewed SHA. Inspect the actual failing step, logs and
  artifact provenance. Distinguish missing infrastructure, a product failure
  and a harness that never reached the assertion. Do not infer a flaky test
  from a single passing retry.
- Where a test supports both codegen-only and installed-runtime jobs, run
  the affected modes separately. A missing or incompatible wheel under
  `DYNWINRT_REQUIRE_IMPLEMENTATION_RUNTIME=1` must fail, not select a stub.
  Check stub imports against generated helpers; a successful root import
  may defer failure until first use.
- Verify explicit SDK and tool overrides fail visibly when invalid. Follow
  `DYNWINRT_TEST_PYTHON`, `DYNWINRT_TSC`, `DYNWINRT_PYRIGHT`, metadata paths
  and `DYNWINRT_REQUIRE_*` from job setup to the child process. Check step
  scope vs `GITHUB_ENV`, `.cmd` vs executable resolution and hidden network
  dependencies. In PowerShell, inspect the intended exit code before clearing
  an expected negative result; do not mask an unrelated failure.
- For interacting changes, run the narrow shared consumer or CI job on the
  individual revisions and their local combination. Include changes to
  generated imports, fixtures, packaging and job filters even if Git reports
  no conflicting files. Do not merge or publish branches to test this.

## Will the package README work on npm or PyPI?

- Treat `bindings/js/README.md`, `bindings/py/README.md` and
  `tools/dynwinrt-codegen/{npm,python}/README.md` as package landing pages.
  Aim for roughly 150–250 lines, not a minimum. Keep installation, a runnable
  quick start, entry points, support and links easy to find.
- Flag deep reference sections, API matrices, edge cases and migrations added
  to these pages. Link to the [Node.js](../../../../docs/guides/node/runtime-reference.md)
  or [Python](../../../../docs/guides/python/runtime-reference.md) runtime reference
  or a focused guide under `docs/` instead.
- Flag relative repository links: `../` and `./` resolve against the registry,
  not the checkout. Require `https://github.com/microsoft/dynwinrt/blob/main/...`
  file URLs. Check each path and heading anchor, including inbound links when
  moving a section.

## Is the artifact the one users install?

- Trace versions from Cargo through PEP 440 wheel names, `METADATA` and
  `Requires-Dist` (no `+local` in ordered lower bounds). Install the built
  artifact away from the source tree and exercise the relevant export.
  Compare documented setup, runtime capabilities and actual behavior.
- Check `eng/ci/classify_changes.py`, target selection, artifact merging and
  release verification for new paths. Production `.node` and `.pyd` builds
  must exclude `test-hooks`. Check ordinary and delay imports against the
  [DLL policy](../../../../docs/architecture/lazy-system-helpers.md), including
  `LOAD_LIBRARY_SEARCH_SYSTEM32` for lazy helpers. Use `npm run test:imports`,
  `verify-runtime-artifact.mjs` or `check-ui-helper-imports.mjs` as applicable.
- Check untrusted lengths, offsets, CLI arguments and output paths before
  allocation, command execution or file access.
  Preflight manifests before writes or cleanup, including symlinks, reparse
  points and Windows long paths. Verify switching stub modes or combining
  domains in one output removes only obsolete generated files, never user
  files. Check failure leaves the previous package usable.
