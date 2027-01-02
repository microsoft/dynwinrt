# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import base64
import copy
from fnmatch import fnmatchcase
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import tomllib
import unittest
import zipfile

import yaml

from classify_changes import classify, documentation_diff
from eng.release.python.verify_python_release import release_wheels, verify_abi3_extension


ROOT = Path(__file__).resolve().parents[2]
CI = ROOT / "eng" / "ci"
WORKFLOW = yaml.safe_load((ROOT / ".github" / "workflows" / "build.yml").read_text(encoding="utf-8"))
JOBS = WORKFLOW["jobs"]
HEAVY = {
    "test-rust-core",
    "test-rust-codegen-lib",
    "test-rust-codegen-tests",
    "test-census",
    "test-native-collections",
    "build-codegen-x64",
    "build-bindings-x64",
    "build-js-test-hooks",
    "build-arm64",
    "build-python-arm64",
    "e2e-runtime",
    "e2e-python-codegen",
    "e2e-native",
    "e2e-arm64",
}
GATES = {"test", "e2e", "dynwinrt", "dynwinrt-codegen", "ci-success"}


def powershell(script, *arguments, env=None):
    return subprocess.run(
        ["pwsh", "-NoProfile", "-File", str(script), *map(str, arguments)],
        cwd=ROOT, env=env, text=True, encoding="utf-8", capture_output=True,
    )


class ClassificationTests(unittest.TestCase):
    def test_markdown_paths_default_to_lightweight(self):
        for path in (
            "README.md", "new/directory/new.md", "docs/guides/new-guide.md",
            "samples/new/README.md", "bindings/js/README.md", "bindings/py/README.md",
            "tools/dynwinrt-codegen/npm/README.md", "tools/dynwinrt-codegen/python/README.md",
            "eng/release/RELEASE_NOTES.md", "docs/status/TODO.md",
            "docs/status/generated/classic-com-named-types.md", "docs/status/future-report.md",
            "docs/UPPER.MD", "docs/Mixed.mD", "docs/with spaces.md", "docs/with\nnewline.md",
        ):
            for status in ("A", "M", "D"):
                with self.subTest(path=path, status=status):
                    self.assertTrue(documentation_diff(f"{status}\0{path}\0".encode()))
        self.assertTrue(documentation_diff(b"M\0README.md\0A\0future/new.md\0"))

    def test_non_markdown_and_mixed_changes_need_full_validation(self):
        for path in (
            "docs/status/generated/classic-com-capability-summary.json",
            "docs/status/generated/classic-com-interface-support.csv",
            "contracts/schema/contract.schema.json", "tests/e2e/e2e_specs.schema.json",
            "eng/ci/classify_changes.py", ".github/workflows/build.yml",
            "samples/js/ocr/main.ts", "samples/js/ocr/package.json", "crates/dynwinrt/src/lib.rs",
            "future/unknown.data", "docs/guide.markdown", "docs/guide.mdx", "README.md.bak",
            "notesmd", "",
        ):
            with self.subTest(path=path):
                self.assertFalse(documentation_diff(f"A\0{path}\0".encode()))
                self.assertFalse(documentation_diff(f"M\0README.md\0M\0{path}\0".encode()))

    def test_deletions_renames_unknown_status_and_empty_diff(self):
        self.assertTrue(documentation_diff(b"D\0README.md\0"))
        self.assertTrue(documentation_diff(b"R100\0README.md\0samples/js/README.md\0"))
        self.assertTrue(documentation_diff(b"R075\0old/guide.MD\0new/guide.md\0"))
        self.assertFalse(documentation_diff(b"R100\0src/main.rs\0README.md\0"))
        self.assertFalse(documentation_diff(b"R100\0README.md\0src/main.rs\0"))
        self.assertFalse(documentation_diff(b"D\0src/main.rs\0A\0README.md\0"))
        for status in ("T", "U", "X", "C100", "R", "R101", "R1000", "R-1"):
            with self.subTest(status=status):
                self.assertFalse(documentation_diff(f"{status}\0README.md\0new.md\0".encode()))
        self.assertFalse(documentation_diff(b""))
        for malformed in (b"M\0README.md", b"R100\0README.md\0", b"M\0"):
            with self.subTest(diff=malformed), self.assertRaises(ValueError):
                documentation_diff(malformed)

    def test_entire_pr_history_and_missing_history(self):
        with tempfile.TemporaryDirectory(prefix="dynwinrt-ci-git-") as directory:
            repo = Path(directory)

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=repo).decode().strip()

            git("init", "--quiet")
            git("config", "user.name", "CI test")
            git("config", "user.email", "ci@example.invalid")
            (repo / "README.md").write_text("base\n")
            (repo / "code.rs").write_text("base\n")
            git("add", ".")
            git("commit", "--quiet", "-m", "base")
            base = git("rev-parse", "HEAD")
            (repo / "code.rs").write_text("changed\n")
            git("commit", "--quiet", "-am", "code in earlier PR commit")
            (repo / "README.md").write_text("docs in latest commit\n")
            git("commit", "--quiet", "-am", "docs")
            event = {"pull_request": {"base": {"sha": base}, "head": {"sha": git("rev-parse", "HEAD")}}}
            self.assertFalse(classify("pull_request", event, repo))
            # The latest commit alone is docs-only, but the full PR above is not.
            event["pull_request"]["base"]["sha"] = git("rev-parse", "HEAD~1")
            self.assertTrue(classify("pull_request", event, repo))
            (repo / "new").mkdir()
            (repo / "new" / "guide.MD").write_text("new Markdown\n")
            git("add", ".")
            git("commit", "--quiet", "-m", "new Markdown directory")
            event["pull_request"]["head"]["sha"] = git("rev-parse", "HEAD")
            self.assertTrue(classify("pull_request", event, repo))
            event["pull_request"]["base"]["sha"] = base
            self.assertFalse(classify("pull_request", event, repo))
            self.assertFalse(classify("push", event, repo))
            self.assertFalse(classify("workflow_dispatch", event, repo))
            event["pull_request"]["head"]["sha"] = "f" * 40
            with self.assertRaises(subprocess.CalledProcessError):
                classify("pull_request", event, repo)
            event["pull_request"]["head"]["sha"] = "--help"
            with self.assertRaises(ValueError):
                classify("pull_request", event, repo)


class PackageSourceTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="dynwinrt-ci-source-")
        self.addCleanup(self.temporary.cleanup)
        self.repo = Path(self.temporary.name)
        for relative in (
            "bindings/py/Cargo.toml", "bindings/py/pyproject.toml", "bindings/py/README.md",
            "tools/dynwinrt-codegen/Cargo.toml", "tools/dynwinrt-codegen/pyproject.toml",
            "tools/dynwinrt-codegen/python/README.md",
            "tools/dynwinrt-codegen/src/codegen/package.rs",
            "eng/release/python/verify_python_release.py",
        ):
            target = self.repo / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / relative, target)
        steps = [
            step for step in JOBS["format"]["steps"]
            if step.get("name") == "Validate Python package source metadata"
        ]
        self.assertEqual(len(steps), 1)
        self.assertNotIn("if", JOBS["format"])
        self.assertNotIn("if", steps[0])
        self.assertEqual(steps[0]["shell"], "pwsh")
        script = self.repo / "step.ps1"
        script.write_text(
            "$ErrorActionPreference = 'Stop'\n"
            + steps[0]["run"]
            + "\nif (Test-Path -LiteralPath variable:\\LASTEXITCODE) { exit $LASTEXITCODE }\n",
            encoding="utf-8",
        )
        quoted_script = str(script).replace("'", "''")
        self.command = f". '{quoted_script}'"

    def run_step(self):
        return subprocess.run(
            ["pwsh", "-NoLogo", "-NoProfile", "-NonInteractive", "-Command", self.command],
            cwd=self.repo, text=True, encoding="utf-8", capture_output=True,
        )

    def test_source_step_succeeds_in_github_wrapper(self):
        result = self.run_step()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("source metadata OK:", result.stdout)

    def test_metadata_failure_reaches_github_wrapper(self):
        manifest = self.repo / "bindings" / "py" / "Cargo.toml"
        original = manifest.read_text(encoding="utf-8")
        version = next(line for line in original.splitlines() if line.startswith("version = "))
        manifest.write_text(original.replace(version, 'version = "999.0.0"', 1), encoding="utf-8")
        result = self.run_step()
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("Runtime and codegen Cargo versions must match", result.stdout + result.stderr)

    def test_missing_empty_and_invalid_readmes_fail_in_github_wrapper(self):
        for relative in ("bindings/py/README.md", "tools/dynwinrt-codegen/python/README.md"):
            readme = self.repo / relative
            original = readme.read_bytes()
            for contents in (None, "", "# Unrelated package\n"):
                with self.subTest(readme=relative, contents=contents):
                    try:
                        if contents is None:
                            readme.unlink()
                        else:
                            readme.write_text(contents, encoding="utf-8")
                        result = self.run_step()
                        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                        self.assertIn("Package README", result.stdout + result.stderr)
                    finally:
                        readme.write_bytes(original)


class WindowsCorpusTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="dynwinrt-ci-corpus-")
        self.addCleanup(self.temporary.cleanup)
        self.repo = Path(self.temporary.name)
        self.relative_pin = Path("tools/dynwinrt-codegen/tests/windows_sdk_corpus.json")
        self.pin = json.loads((ROOT / self.relative_pin).read_text(encoding="utf-8"))
        self.payload = b"test metadata bytes"
        self.pin["sha256"] = hashlib.sha256(self.payload).hexdigest()
        destination = self.repo / self.relative_pin
        destination.parent.mkdir(parents=True)
        destination.write_text(json.dumps(self.pin), encoding="utf-8")
        self.script = self.repo / "eng/ci/restore-windows-metadata.ps1"
        self.script.parent.mkdir(parents=True)
        shutil.copyfile(CI / "restore-windows-metadata.ps1", self.script)
        self.output = self.repo / "packages"
        self.winmd = (
            self.output / f"{self.pin['package']}.{self.pin['version']}"
            / self.pin["relative_path"]
        )
        self.nuget = self.repo / "nuget.ps1"
        self.nuget.write_text(
            "param([string]$Command, [string]$Id, [string]$Version, "
            "[string]$OutputDirectory, [switch]$DirectDownload, [switch]$NonInteractive)\n"
            "if ($Command -ne 'install' -or -not $DirectDownload -or -not $NonInteractive) { exit 2 }\n"
            f"if ($Id -ne '{self.pin['package']}' -or $Version -ne '{self.pin['version']}') {{ exit 3 }}\n"
            "$package = Join-Path $OutputDirectory \"$Id.$Version\"\n"
            f"$path = Join-Path $package '{self.pin['relative_path']}'\n"
            "New-Item -ItemType Directory -Path (Split-Path -Parent $path) -Force | Out-Null\n"
            "[IO.File]::WriteAllBytes($path, [Text.Encoding]::UTF8.GetBytes('test metadata bytes'))\n"
            "exit 0\n",
            encoding="utf-8",
        )

    def restore(self):
        return powershell(
            self.script, "-OutputDirectory", self.output, "-NuGet", self.nuget,
        )

    def test_restore_verifies_content_and_reuses_only_verified_existing_input(self):
        result = self.restore()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        returned = Path(result.stdout.strip().splitlines()[-1])
        self.assertTrue(returned.is_absolute())
        self.assertTrue(returned.samefile(self.winmd), f"{returned} != {self.winmd}")
        self.assertEqual(self.winmd.read_bytes(), self.payload)
        self.nuget.unlink()
        result = self.restore()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_modified_input_and_failed_restore_are_errors(self):
        self.winmd.parent.mkdir(parents=True)
        self.winmd.write_bytes(b"rolling SDK changed in-place")
        result = self.restore()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("metadata hash mismatch", result.stdout + result.stderr)
        self.assertEqual(self.winmd.read_bytes(), b"rolling SDK changed in-place")
        self.winmd.unlink()
        self.nuget.write_text("exit 7\n", encoding="utf-8")
        result = self.restore()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Failed to restore", result.stdout + result.stderr)

    def test_build_and_coverage_share_the_pinned_corpus_input(self):
        coverage = yaml.safe_load(
            (ROOT / ".github/workflows/coverage.yml").read_text(encoding="utf-8")
        )
        triggers = coverage.get("on", coverage.get(True))
        self.assertIn(
            "eng/ci/restore-windows-metadata.ps1", triggers["pull_request"]["paths"]
        )
        for job in (
            JOBS["test-rust-codegen-lib"],
            JOBS["test-rust-codegen-tests"],
            coverage["jobs"]["coverage-rust-codegen-lib"],
            coverage["jobs"]["coverage-rust-codegen-tests"],
            coverage["jobs"]["coverage-python"],
            coverage["jobs"]["coverage-js"],
        ):
            step, = [
                step for step in job["steps"]
                if step.get("name") == "Restore pinned Windows SDK corpus"
            ]
            self.assertIn(r".\eng\ci\restore-windows-metadata.ps1", step["run"])
            self.assertIn("DYNWINRT_WINDOWS_WINMD=$winmd", step["run"])
            self.assertNotIn("Sort-Object", step["run"])


class WorkflowTests(unittest.TestCase):
    def ancestors(self, job):
        needs = JOBS[job].get("needs", [])
        if isinstance(needs, str):
            needs = [needs]
        return set(needs).union(*(self.ancestors(parent) for parent in needs))

    def test_graph_and_parallel_consumers(self):
        self.assertEqual(WORKFLOW["permissions"], {"contents": "read"})
        self.assertEqual(
            WORKFLOW["concurrency"],
            {
                "group": "build-${{ github.ref }}",
                "cancel-in-progress": "${{ github.event_name == 'pull_request' }}",
            },
        )
        # PyYAML uses YAML 1.1: an unquoted "on" key is represented by True.
        triggers = WORKFLOW.get("on", WORKFLOW.get(True))
        self.assertEqual(set(triggers), {"push", "pull_request"})
        self.assertNotIn("paths-ignore", triggers["pull_request"])
        self.assertEqual(JOBS["changes"]["steps"][0]["with"]["fetch-depth"], 0)
        for job in HEAVY:
            self.assertEqual(JOBS[job]["if"], "needs.changes.outputs.docs_only == 'false'")
        for parallel in (
            "test-rust-core",
            "test-rust-codegen-lib",
            "test-rust-codegen-tests",
            "test-native-collections",
            "build-codegen-x64",
            "build-bindings-x64",
            "build-js-test-hooks",
            "build-arm64",
            "build-python-arm64",
        ):
            self.assertEqual(set(JOBS[parallel]["needs"]), {"changes"})
        self.assertEqual(set(JOBS["test-census"]["needs"]), {"changes", "build-codegen-x64"})
        for gate in ("test", "e2e", "ci-success"):
            self.assertIn("format", JOBS[gate]["needs"])
        for consumer in ("e2e-runtime", "e2e-python-codegen", "e2e-native"):
            self.assertTrue(self.ancestors(consumer).isdisjoint({
                "test",
                "test-rust-core",
                "test-rust-codegen-lib",
                "test-rust-codegen-tests",
                "test-census",
                "test-native-collections",
                "build-arm64",
                "build-python-arm64",
            }))
        self.assertEqual(set(JOBS["e2e-arm64"]["needs"]), {"changes", "build-arm64", "build-python-arm64"})
        self.assertTrue(self.ancestors("e2e-arm64").isdisjoint({
            "test",
            "test-rust-core",
            "test-rust-codegen-lib",
            "test-rust-codegen-tests",
            "test-census",
            "test-native-collections",
            "build-codegen-x64",
            "build-bindings-x64",
            "build-js-test-hooks",
        }))
        for final in ("dynwinrt", "dynwinrt-codegen"):
            self.assertTrue(
                {"test", "test-native-collections", "e2e", "build-arm64", "build-python-arm64", "e2e-arm64"}
                <= self.ancestors(final)
            )
        self.assertEqual(set(JOBS["ci-success"]["needs"]), set(JOBS) - {"ci-success"})

    def test_build_python_arm64_produces_verified_native_arm64_wheel(self):
        job = JOBS["build-python-arm64"]
        self.assertEqual(job["runs-on"], "windows-11-arm")
        self.assertEqual(job["if"], "needs.changes.outputs.docs_only == 'false'")
        self.assertEqual(set(job["needs"]), {"changes"})
        for config in (job, *job["steps"]):
            self.assertNotIn("continue-on-error", config)

        steps = job["steps"]
        host_guard, = [
            step for step in steps
            if step.get("name") == "Verify native ARM64 host"
        ]
        self.assertEqual(host_guard["shell"], "pwsh")
        self.assertIn("OSArchitecture", host_guard["run"])
        self.assertIn("Arm64", host_guard["run"])
        with tempfile.TemporaryDirectory(prefix="dynwinrt-ci-arm64-py-build-host-") as directory:
            guard_script = Path(directory) / "guard.ps1"
            guard_script.write_text(host_guard["run"], encoding="utf-8")
            harness = Path(directory) / "check.ps1"
            harness.write_text(
                "param([string]$Step)\n"
                "$ErrorActionPreference = 'Stop'\n"
                "$isArm64 = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -eq 'Arm64'\n"
                "$passed = $true\n"
                "try { & $Step } catch { $passed = $false }\n"
                "if ($passed -ne $isArm64) { throw 'Native ARM64 Python build host guard did not match host architecture' }\n",
                encoding="utf-8",
            )
            result = powershell(harness, guard_script)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        toolchain, = [
            step for step in steps
            if step.get("uses", "").startswith("dtolnay/rust-toolchain@")
        ]
        self.assertEqual(toolchain["with"]["targets"], "aarch64-pc-windows-msvc")

        rust_cache, = [
            step for step in steps
            if step.get("uses", "").startswith("Swatinem/rust-cache@")
        ]
        self.assertEqual(rust_cache["with"]["shared-key"], "rust-release-arm64-python")

        python_step, = [
            step for step in steps
            if step.get("uses", "").startswith("actions/setup-python@")
        ]
        self.assertEqual(python_step["with"]["python-version"], "3.12")
        self.assertEqual(python_step["with"]["architecture"], "arm64")
        self.assertEqual(python_step["with"]["cache"], "pip")

        python_guard, = [
            step for step in steps
            if step.get("name") == "Verify native ARM64 Python runtime"
        ]
        self.assertEqual(python_guard["shell"], "pwsh")
        self.assertIn("platform.machine().lower() in ('arm64', 'aarch64')", python_guard["run"])
        self.assertIn("struct.calcsize('P') == 8", python_guard["run"])
        self.assertIn("sys.version_info[:2] == (3, 12)", python_guard["run"])

        build_step, = [
            step for step in steps
            if step.get("name") == "Build production ARM64 Python binding"
        ]
        self.assertEqual(build_step["working-directory"], "bindings/py")
        self.assertEqual(build_step["shell"], "pwsh")
        self.assertIn('python -m pip install "maturin>=1.11,<2" --quiet', build_step["run"])
        self.assertIn(
            "python -m maturin build --release --locked --quiet --interpreter python --target aarch64-pc-windows-msvc",
            build_step["run"],
        )
        self.assertIn(r"--out ..\..\artifacts\python-arm64\payload", build_step["run"])
        self.assertIn("$wheels.Count -ne 1", build_step["run"])
        self.assertIn(r"..\..\eng\ci\artifact.ps1 -Mode Write -Path ..\..\artifacts\python-arm64", build_step["run"])
        self.assertIn("-Kind python -Architecture arm64 -Profile release -PythonAbi cp312", build_step["run"])

        upload, = [
            step for step in steps
            if step.get("uses", "").startswith("actions/upload-artifact@")
        ]
        self.assertEqual(upload["with"]["name"], "ci-python-arm64")
        self.assertEqual(upload["with"]["path"], r"artifacts\python-arm64")
        self.assertEqual(upload["with"]["if-no-files-found"], "error")
        self.assertEqual(upload["with"]["retention-days"], 7)

        for gate in ("e2e", "ci-success"):
            self.assertIn("build-python-arm64", JOBS[gate]["needs"])
            gate_step, = [
                step for step in JOBS[gate]["steps"]
                if "assert-success.ps1" in step.get("run", "")
            ]
            self.assertIn("build-python-arm64", gate_step["env"]["REQUIRED_JOBS"].split(","))
            self.assertIn("build-python-arm64", gate_step["env"]["DOCS_SKIPPABLE_JOBS"].split(","))

    def test_e2e_arm64_executes_prebuilt_artifacts_on_native_arm64_host(self):
        job = JOBS["e2e-arm64"]
        self.assertEqual(job["runs-on"], "windows-11-arm")
        self.assertEqual(job["if"], "needs.changes.outputs.docs_only == 'false'")
        self.assertEqual(set(job["needs"]), {"changes", "build-arm64", "build-python-arm64"})
        for config in (job, *job["steps"]):
            self.assertNotIn("continue-on-error", config)

        steps = job["steps"]
        self.assertFalse(any(step.get("uses", "").startswith("dtolnay/rust-toolchain@") for step in steps))
        commands = "\n".join(step.get("run", "") for step in steps)
        self.assertNotIn("cargo", commands)

        host_guard, = [
            step for step in steps
            if step.get("name") == "Verify native ARM64 host"
        ]
        self.assertEqual(host_guard["shell"], "pwsh")
        self.assertIn("OSArchitecture", host_guard["run"])
        self.assertIn("Arm64", host_guard["run"])
        with tempfile.TemporaryDirectory(prefix="dynwinrt-ci-arm64-e2e-host-") as directory:
            guard_script = Path(directory) / "guard.ps1"
            guard_script.write_text(host_guard["run"], encoding="utf-8")
            harness = Path(directory) / "check.ps1"
            harness.write_text(
                "param([string]$Step)\n"
                "$ErrorActionPreference = 'Stop'\n"
                "$isArm64 = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -eq 'Arm64'\n"
                "$passed = $true\n"
                "try { & $Step } catch { $passed = $false }\n"
                "if ($passed -ne $isArm64) { throw 'Native ARM64 E2E host guard did not match host architecture' }\n",
                encoding="utf-8",
            )
            result = powershell(harness, guard_script)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        node_step, = [
            step for step in steps
            if step.get("uses", "").startswith("actions/setup-node@")
        ]
        self.assertEqual(node_step["with"]["node-version"], 24)
        self.assertEqual(node_step["with"]["architecture"], "arm64")

        node_guard, = [
            step for step in steps
            if step.get("name") == "Verify native ARM64 Node.js runtime"
        ]
        self.assertIn("process.arch !== 'arm64'", node_guard["run"])

        python_step, = [
            step for step in steps
            if step.get("uses", "").startswith("actions/setup-python@")
        ]
        self.assertEqual(python_step["with"]["python-version"], "3.12")
        self.assertEqual(python_step["with"]["architecture"], "arm64")
        self.assertEqual(python_step["with"]["cache"], "pip")

        python_guard, = [
            step for step in steps
            if step.get("name") == "Verify native ARM64 Python runtime"
        ]
        self.assertEqual(python_guard["shell"], "pwsh")
        self.assertIn("platform.machine().lower() in ('arm64', 'aarch64')", python_guard["run"])
        self.assertIn("struct.calcsize('P') == 8", python_guard["run"])
        self.assertIn("sys.version_info[:2] == (3, 12)", python_guard["run"])

        downloads = [
            step["with"]["name"]
            for step in steps
            if step.get("uses", "").startswith("actions/download-artifact@")
        ]
        self.assertCountEqual(downloads, ["ci-codegen-arm64", "ci-js-arm64", "ci-python-arm64"])

        verify_step, = [
            step for step in steps
            if step.get("name") == "Verify production ARM64 input artifacts"
        ]
        self.assertIn(
            r".\eng\ci\artifact.ps1 -Mode Verify -Path artifacts\codegen-arm64 -Kind codegen -Architecture arm64",
            verify_step["run"],
        )
        self.assertIn(
            r".\eng\ci\artifact.ps1 -Mode Verify -Path artifacts\js-arm64 -Kind js -Architecture arm64",
            verify_step["run"],
        )
        self.assertIn(
            r".\eng\ci\artifact.ps1 -Mode Verify -Path artifacts\python-arm64 -Kind python -Architecture arm64 -Profile release -PythonAbi cp312",
            verify_step["run"],
        )
        self.assertIn(r"Copy-Item artifacts\js-arm64\payload bindings\js\dist -Recurse", verify_step["run"])
        self.assertIn(r"node bindings\js\scripts\verify-runtime-artifact.mjs bindings\js\dist", verify_step["run"])

        pyright_index = next(
            index for index, step in enumerate(steps)
            if step.get("name") == "Configure pyright for E2E type checks"
        )
        py_test_index = next(
            index for index, step in enumerate(steps)
            if step.get("name") == "Test Python binding"
        )
        e2e_index = next(
            index for index, step in enumerate(steps)
            if step.get("name") == "Run ARM64 E2E tests"
        )
        self.assertLess(pyright_index, py_test_index)
        self.assertLess(py_test_index, e2e_index)
        pyright_run = steps[pyright_index]["run"]
        self.assertIn('"DYNWINRT_PYRIGHT=$pyright" >> $env:GITHUB_ENV', pyright_run)
        self.assertIn('"DYNWINRT_REQUIRE_PYRIGHT=1" >> $env:GITHUB_ENV', pyright_run)

        py_install, = [
            step for step in steps
            if step.get("name") == "Install prebuilt Python binding"
        ]
        self.assertIn(r"python -m venv bindings\py\.venv", py_install["run"])
        self.assertIn('pytest "mypy>=1.13,<2" "coverage>=7.15,<8"', py_install["run"])
        self.assertIn(r"artifacts\python-arm64\payload", py_install["run"])
        self.assertIn("--no-deps --no-index", py_install["run"])

        py_test = steps[py_test_index]
        self.assertEqual(py_test["shell"], "pwsh")
        self.assertIn(r".\bindings\py\.venv\Scripts\python.exe -m pytest bindings\py\tests -q", py_test["run"])
        self.assertIn(
            r".\bindings\py\.venv\Scripts\python.exe bindings\py\tests\run_stubtest.py dynwinrt --allowlist bindings\py\stubtest_allowlist.txt --ignore-disjoint-bases",
            py_test["run"],
        )

        self.assertIn("npm ci --no-audit --no-fund", commands)
        self.assertIn("npm test", commands)
        self.assertIn("npm run test:collection-factories", commands)
        self.assertIn(
            r".\tests\e2e\e2e_test.ps1 -SkipBuild -Codegen $env:DYNWINRT_CODEGEN -Lang ts,com,win32,py,com-py,win32-py",
            commands,
        )

        for gate in ("e2e", "ci-success"):
            self.assertIn("e2e-arm64", JOBS[gate]["needs"])
            gate_step, = [
                step for step in JOBS[gate]["steps"]
                if "assert-success.ps1" in step.get("run", "")
            ]
            self.assertIn("e2e-arm64", gate_step["env"]["REQUIRED_JOBS"].split(","))
            self.assertIn("e2e-arm64", gate_step["env"]["DOCS_SKIPPABLE_JOBS"].split(","))

    def test_native_collections_execute_every_supported_target_on_native_hosts(self):
        job = JOBS["test-native-collections"]
        self.assertEqual(set(job["needs"]), {"changes"})
        self.assertEqual(job["runs-on"], "${{ matrix.runner }}")
        self.assertFalse(job["strategy"]["fail-fast"])
        targets = job["strategy"]["matrix"]["include"]
        self.assertEqual(len(targets), 3)
        self.assertEqual(
            {item["target"]: (item["runner"], item["host"]) for item in targets},
            {
                "x86_64-pc-windows-msvc": ("windows-latest", "X64"),
                "i686-pc-windows-msvc": ("windows-latest", "X64"),
                "aarch64-pc-windows-msvc": ("windows-11-arm", "Arm64"),
            },
        )
        self.assertEqual(job["env"]["COLLECTION_TEST_TARGET"], "${{ matrix.target }}")
        self.assertEqual(job["env"]["COLLECTION_TEST_HOST"], "${{ matrix.host }}")
        toolchain, = [
            step for step in job["steps"]
            if step.get("uses", "").startswith("dtolnay/rust-toolchain@")
        ]
        self.assertEqual(toolchain["with"]["targets"], "${{ matrix.target }}")
        execution, = [
            step for step in job["steps"]
            if step.get("name") == "Execute optimized collection and callback regressions"
        ]
        self.assertEqual(execution["shell"], "pwsh")
        self.assertIn("$PSNativeCommandUseErrorActionPreference = $true", execution["run"])
        self.assertIn(
            "cargo test --locked --release -p dynwinrt --target $env:COLLECTION_TEST_TARGET --lib --",
            execution["run"],
        )
        for selected in ("vector::", "collection_element::", "collection_vtables::", "native_callback::", "map::"):
            self.assertIn(selected, execution["run"])
        self.assertNotIn("--no-run", execution["run"])
        for config in (job, *job["steps"]):
            self.assertNotIn("continue-on-error", config)
        self.assertIn("test-native-collections", JOBS["test"]["needs"])

    def test_native_collection_host_guard_rejects_an_emulated_host(self):
        guard, = [
            step for step in JOBS["test-native-collections"]["steps"]
            if step.get("name") == "Verify native collection test host"
        ]
        self.assertEqual(guard["shell"], "pwsh")
        with tempfile.TemporaryDirectory(prefix="dynwinrt-ci-collection-host-") as directory:
            step = Path(directory) / "guard.ps1"
            step.write_text(guard["run"], encoding="utf-8")
            harness = Path(directory) / "check.ps1"
            harness.write_text(
                "param([string]$Step)\n"
                "$ErrorActionPreference = 'Stop'\n"
                "$hostArchitecture = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()\n"
                "$env:COLLECTION_TEST_TARGET = 'test-target'\n"
                "foreach ($expected in @($true, $false)) {\n"
                "  $env:COLLECTION_TEST_HOST = if ($expected) { $hostArchitecture } "
                "elseif ($hostArchitecture -eq 'Arm64') { 'X64' } else { 'Arm64' }\n"
                "  $passed = $true\n"
                "  try { & $Step } catch { $passed = $false }\n"
                "  if ($passed -ne $expected) { throw 'Native collection host guard admitted the wrong host' }\n"
                "}\n",
                encoding="utf-8",
            )
            result = powershell(harness, step)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_pr_workflows_trigger_on_main_and_dev_integration_branches(self):
        expected = {
            "build.yml": {
                "pull_request_branches": ["main", "dev/**"],
                "push": {"branches": ["main"], "tags": ["v*"]},
            },
            "coverage.yml": {
                "pull_request_branches": ["main", "dev/**"],
                "push": {"branches": ["main"]},
            },
            "python-release.yml": {
                "pull_request_branches": ["main", "dev/**"],
                "push": {"tags": ["v*"]},
            },
        }
        pr_workflows = {}
        for workflow_path in sorted((ROOT / ".github" / "workflows").iterdir()):
            if workflow_path.suffix not in {".yml", ".yaml"}:
                continue
            workflow = yaml.safe_load(workflow_path.read_text(encoding="utf-8"))
            # PyYAML uses YAML 1.1: an unquoted "on" key is represented by True.
            triggers = workflow.get("on", workflow.get(True))
            if (
                triggers == "pull_request"
                or (isinstance(triggers, list) and "pull_request" in triggers)
                or (isinstance(triggers, dict) and "pull_request" in triggers)
            ):
                pr_workflows[workflow_path.name] = triggers
        self.assertEqual(set(pr_workflows), set(expected))
        for name, spec in expected.items():
            with self.subTest(workflow=name):
                triggers = pr_workflows[name]
                self.assertIsInstance(triggers, dict)
                pr = triggers["pull_request"]
                self.assertIsInstance(pr, dict)
                self.assertEqual(pr["branches"], spec["pull_request_branches"])
                self.assertNotIn("branches-ignore", pr)
                self.assertEqual(triggers["push"], spec["push"])

    def test_current_run_artifacts_and_no_consumer_rebuilds(self):
        uploads = {}
        for job, config in JOBS.items():
            for step in config["steps"]:
                action = step.get("uses", "")
                if action.startswith("actions/upload-artifact@"):
                    name = step["with"]["name"]
                    self.assertNotIn(name, uploads)
                    self.assertEqual(step["with"]["if-no-files-found"], "error")
                    uploads[name] = job
        for job, config in JOBS.items():
            for step in config["steps"]:
                if step.get("uses", "").startswith("actions/download-artifact@"):
                    inputs = step["with"]
                    self.assertEqual(set(inputs), {"name", "path"})
                    producer = uploads[inputs["name"]]
                    # Never download an artifact in the same job that uploaded it (Artifacts v4 eventual consistency).
                    self.assertIn(producer, self.ancestors(job))
        self.assertEqual(uploads["dynwinrt"], "dynwinrt")
        self.assertEqual(uploads["dynwinrt-codegen"], "dynwinrt-codegen")
        self.assertEqual(uploads["classic-com-capability-report"], "test-census")
        ci_success_downloads = [
            step["with"]["name"]
            for step in JOBS["ci-success"]["steps"]
            if step.get("uses", "").startswith("actions/download-artifact@")
        ]
        self.assertEqual(ci_success_downloads, ["dynwinrt"])
        for job in ("test-census", "e2e-runtime", "e2e-python-codegen", "e2e-native", "e2e-arm64", "dynwinrt", "dynwinrt-codegen"):
            commands = "\n".join(step.get("run", "") for step in JOBS[job]["steps"])
            for forbidden in ("cargo build", "cargo run", "napi build", "maturin build", "npm run test:tsfn",
                              "npm run test:generated-unsafe", "npm run test:native-completion",
                              "npm run test:borrowed-copy"):
                self.assertNotIn(forbidden, commands)
        py_codegen_steps = JOBS["e2e-python-codegen"]["steps"]
        py_codegen = "\n".join(step.get("run", "") for step in py_codegen_steps)
        self.assertIn("cargo test -p dynwinrt-codegen --test winrt_py -- `", py_codegen)
        self.assertIn("implementation_naming::", py_codegen)
        self.assertIn("python_overload_legacy_compat::", py_codegen)
        self.assertIn("python_released_implementation::", py_codegen)
        pyright_index = next(
            index for index, step in enumerate(py_codegen_steps)
            if step.get("name") == "Configure pyright for E2E type checks"
        )
        first_cargo_test_index = next(
            index for index, step in enumerate(py_codegen_steps)
            if "cargo test" in step.get("run", "")
        )
        self.assertLess(pyright_index, first_cargo_test_index)
        pyright_run = py_codegen_steps[pyright_index]["run"]
        self.assertIn('"DYNWINRT_PYRIGHT=$pyright" >> $env:GITHUB_ENV', pyright_run)
        self.assertIn('"DYNWINRT_REQUIRE_PYRIGHT=1" >> $env:GITHUB_ENV', pyright_run)

    def test_coverage_pr_paths_exclude_markdown_but_keep_code_and_workflow(self):
        coverage = yaml.safe_load(
            (ROOT / ".github/workflows/coverage.yml").read_text(encoding="utf-8")
        )
        triggers = coverage.get("on", coverage.get(True))
        patterns = triggers["pull_request"]["paths"]
        for path, expected in (
            ("bindings/js/README.md", False),
            ("bindings/py/README.md", False),
            ("tools/dynwinrt-codegen/python/README.MD", False),
            ("tests/e2e/guide.mD", False),
            ("bindings/js/src/lib.rs", True),
            ("bindings/py/src/lib.rs", True),
            ("tools/dynwinrt-codegen/src/main.rs", True),
            (".github/workflows/coverage.yml", True),
        ):
            with self.subTest(path=path):
                # Actions uses the last matching include or exclude for each path.
                included = False
                for pattern in patterns:
                    if fnmatchcase(path, pattern.removeprefix("!")):
                        included = not pattern.startswith("!")
                self.assertEqual(included, expected)

    def test_coverage_workflow_parallel_collectors_and_gate_contract(self):
        coverage = yaml.safe_load(
            (ROOT / ".github/workflows/coverage.yml").read_text(encoding="utf-8")
        )
        self.assertEqual(coverage["permissions"], {"contents": "read"})
        self.assertEqual(
            coverage["concurrency"],
            {
                "group": "coverage-${{ github.ref }}",
                "cancel-in-progress": "${{ github.event_name == 'pull_request' }}",
            },
        )
        cov_jobs = coverage["jobs"]
        expected_collectors = {
            "coverage-rust-core",
            "coverage-rust-codegen-lib",
            "coverage-rust-codegen-tests",
            "coverage-python",
            "coverage-js",
        }
        self.assertEqual(set(cov_jobs), expected_collectors | {"coverage"})
        gate = cov_jobs["coverage"]
        self.assertEqual(gate["if"], "${{ always() }}")
        self.assertEqual(gate["permissions"], {"contents": "read", "pull-requests": "write"})
        self.assertEqual(set(gate["needs"]), expected_collectors)
        for collector in expected_collectors:
            self.assertNotIn("needs", cov_jobs[collector])
            self.assertNotIn("permissions", cov_jobs[collector])
            uploads = [
                step for step in cov_jobs[collector]["steps"]
                if step.get("uses", "").startswith("actions/upload-artifact@")
            ]
            self.assertEqual(len(uploads), 1)
            self.assertTrue(uploads[0]["with"]["name"].startswith("coverage-part-"))
            self.assertEqual(uploads[0]["if"], "always()")
        codegen_test_steps = cov_jobs["coverage-rust-codegen-tests"]["steps"]
        node_index = next(
            index for index, step in enumerate(codegen_test_steps)
            if step.get("uses", "").startswith("actions/setup-node@")
        )
        self.assertEqual(codegen_test_steps[node_index]["with"]["node-version"], 24)
        compiler_index = next(
            index for index, step in enumerate(codegen_test_steps)
            if step.get("name") == "Configure declaration test compilers"
        )
        collect_index = next(
            index for index, step in enumerate(codegen_test_steps)
            if "-Phase RustCodegenTests" in step.get("run", "")
        )
        self.assertLess(node_index, compiler_index)
        self.assertLess(compiler_index, collect_index)
        compiler_run = codegen_test_steps[compiler_index]["run"]
        for expected_env in (
            '"DYNWINRT_TSC=$tsc" >> $env:GITHUB_ENV',
            '"DYNWINRT_REQUIRE_TSC=1" >> $env:GITHUB_ENV',
            '"DYNWINRT_PYRIGHT=$pyright" >> $env:GITHUB_ENV',
            '"DYNWINRT_REQUIRE_PYRIGHT=1" >> $env:GITHUB_ENV',
            '"DYNWINRT_REQUIRE_MYPY=1" >> $env:GITHUB_ENV',
        ):
            self.assertIn(expected_env, compiler_run)
        js_collect_step, = [
            step for step in cov_jobs["coverage-js"]["steps"]
            if "-Phase JavaScript" in step.get("run", "")
        ]
        self.assertIn("-RequireCom", js_collect_step["run"])
        merge_step, = [
            step for step in gate["steps"]
            if step.get("id") == "coverage"
        ]
        self.assertIn("-Phase Report", merge_step["run"])
        self.assertIn("-RequiredPhases RustCore,RustCodegenLib,RustCodegenTests,Python,JavaScript", merge_step["run"])
        self.assertIn("-RequireCom", merge_step["run"])
        self.assertIn("COLLECTOR_NEEDS", merge_step["env"])
        final_uploads = [
            step for step in gate["steps"]
            if step.get("uses", "").startswith("actions/upload-artifact@")
        ]
        self.assertEqual([u["with"]["name"] for u in final_uploads], ["mixed-language-coverage"])

    def test_python_release_pr_concurrency_and_shared_cache(self):
        workflow = yaml.safe_load(
            (ROOT / ".github/workflows/python-release.yml").read_text(encoding="utf-8")
        )
        self.assertEqual(
            workflow["concurrency"],
            {
                "group": "python-release-${{ github.ref }}",
                "cancel-in-progress": "${{ github.event_name == 'pull_request' }}",
            },
        )
        for arch in ("x64", "arm64"):
            cache_step, = [
                step for step in workflow["jobs"][f"runtime-{arch}"]["steps"]
                if step.get("uses", "").startswith("Swatinem/rust-cache@")
            ]
            self.assertEqual(cache_step["with"]["shared-key"], f"rust-py-release-{arch}")
            self.assertEqual(cache_step["with"]["save-if"], "${{ matrix.abi_tag == 'abi3' }}")
        codegen_cache, = [
            step for step in workflow["jobs"]["codegen-x64"]["steps"]
            if step.get("uses", "").startswith("Swatinem/rust-cache@")
        ]
        self.assertEqual(codegen_cache["with"]["shared-key"], "rust-release-x64-codegen")
        self.assertEqual(codegen_cache["with"]["save-if"], "${{ github.event_name != 'pull_request' }}")

    def test_python_release_builds_one_stable_wheel_per_arch_and_tests_every_minor(self):
        jobs = yaml.safe_load(
            (ROOT / ".github/workflows/python-release.yml").read_text(encoding="utf-8")
        )["jobs"]
        expected = set()
        for arch, platform in (("x64", "win_amd64"), ("arm64", "win_arm64")):
            build = jobs[f"runtime-{arch}"]
            consume = jobs[f"consume-runtime-{arch}"]
            builds = build["strategy"]["matrix"]["include"]
            consumers = consume["strategy"]["matrix"]["include"]
            self.assertCountEqual(
                [(row["python"], row["python_tag"], row["abi_tag"]) for row in builds],
                [("3.11", "cp311", "abi3"), ("3.14t", "cp314", "cp314t"), ("3.15t", "cp315", "cp315t")],
            )
            self.assertCountEqual(
                [(row["python"], row["abi_tag"]) for row in consumers],
                [(f"3.{minor}", "abi3") for minor in range(11, 16)]
                + [("3.14t", "cp314t"), ("3.15t", "cp315t")],
            )
            artifact = "python-runtime-${{ matrix.abi_tag }}-" + arch
            for job, action in ((build, "upload"), (consume, "download")):
                self.assertIn(artifact, [
                    step["with"]["name"] for step in job["steps"]
                    if step.get("uses", "").startswith(f"actions/{action}-artifact@")
                ])
            for row in builds:
                expected.add(f"dynwinrt-0.1.0rc1-{row['python_tag']}-{row['abi_tag']}-{platform}.whl")
            expected.add(f"dynwinrt_codegen-0.1.0rc1-py3-none-{platform}.whl")
        self.assertCountEqual([wheel[0] for wheel in release_wheels("0.1.0-preview.1")], expected)

    def test_abi3_extension_requires_matching_machine_unversioned_filename_and_python_import(self):
        def verify(*dlls, name="dynwinrt/dynwinrt.pyd", machine=0x8664, platform="win_amd64"):
            image = bytearray(1024)
            image[:2] = b"MZ"
            struct.pack_into("<I", image, 0x3C, 64)
            struct.pack_into("<4sHH12xH", image, 64, b"PE\0\0", machine, 1, 240)
            struct.pack_into("<H", image, 88, 0x20B)
            struct.pack_into("<I8xII", image, 88 + 108, 16, 0x1000, 20 * (len(dlls) + 1))
            struct.pack_into("<III", image, 88 + 240 + 12, 0x1000, 512, 512)
            for i, dll in enumerate(dlls):
                offset = 128 + i * 32
                struct.pack_into("<I", image, 512 + i * 20 + 12, 0x1000 + offset)
                struct.pack_into("<32s", image, 512 + offset, dll)
            with zipfile.ZipFile(io.BytesIO(), "w") as archive:
                archive.writestr(name, image)
                verify_abi3_extension(archive, platform)

        verify(b"KERNEL32.dll", b"Python3.DLL")
        verify(b"python3.dll", machine=0xAA64, platform="win_arm64")
        with self.assertRaisesRegex(AssertionError, "PE machine 0x8664 for win_arm64"):
            verify(b"python3.dll", platform="win_arm64")
        with self.assertRaisesRegex(AssertionError, "abi3 extension"):
            verify(b"python3.dll", name="dynwinrt/dynwinrt.cp313-win_amd64.pyd")
        for imports in [
            (b"kernel32.dll",), (b"python313.dll",),
            (b"python3.dll", b"Python313.dll"), (b"python3.dll", b"Python314t.dll"),
        ]:
            with self.subTest(imports=imports), self.assertRaisesRegex(AssertionError, "abi3 Python imports"):
                verify(*imports)

    def test_python_codegen_wheel_check_uses_normalized_pep440_version(self):
        workflow = yaml.safe_load(
            (ROOT / ".github/workflows/python-release.yml").read_text(encoding="utf-8")
        )
        self.assertEqual(
            workflow["jobs"]["validate"]["outputs"]["python_version"],
            "${{ steps.version.outputs.python_version }}",
        )
        for architecture in ("x64", "arm64"):
            step, = [
                step for step in workflow["jobs"][f"consume-codegen-{architecture}"]["steps"]
                if "test_python_codegen_wheel.ps1" in step.get("run", "")
            ]
            run = step["run"]
            self.assertIn("-Version '${{ needs.validate.outputs.version }}'", run)
            self.assertIn("-PythonPackageVersion '${{ needs.validate.outputs.python_version }}'", run)
            self.assertIn(f"-Architecture {architecture}", run)

        with tempfile.TemporaryDirectory(prefix="dynwinrt-ci-codegen-wheel-") as directory:
            temp_root = Path(directory)
            script = temp_root / "eng" / "release" / "python" / "test_python_codegen_wheel.ps1"
            script.parent.mkdir(parents=True)
            shutil.copyfile(ROOT / "eng" / "release" / "python" / "test_python_codegen_wheel.ps1", script)

            def write_wheel(wheel_dir, pep440_version, dep_floor_override=None):
                wheel_dir.mkdir(parents=True, exist_ok=True)
                fake_codegen = (
                    "import os, pathlib, sys\n"
                    f"WHEEL_VERSION = {pep440_version!r}\n"
                    f"DEP_FLOOR_OVERRIDE = {dep_floor_override!r}\n"
                    "def main():\n"
                    "    args = sys.argv[1:]\n"
                    "    if args == ['--version']:\n"
                    "        return print('dynwinrt-codegen', os.environ['DYNWINRT_TEST_CARGO_VERSION'])\n"
                    "    if args == ['capabilities']:\n"
                    "        return print('generate\\nlang.py')\n"
                    "    lang = args[args.index('--lang') + 1] if '--lang' in args else 'py'\n"
                    "    if lang == 'js':\n"
                    "        sys.exit('Use npm install -D @microsoft/dynwinrt-codegen')\n"
                    "    out = pathlib.Path(args[args.index('--output') + 1])\n"
                    "    out.mkdir(parents=True, exist_ok=True)\n"
                    "    if lang == 'py':\n"
                    "        pkg = out / 'src' / 'generated_py'\n"
                    "        pkg.mkdir(parents=True, exist_ok=True)\n"
                    "        (pkg / 'uri.py').write_text(f'# wheel={WHEEL_VERSION}\\n', encoding='utf-8')\n"
                    "        (pkg / 'uri.pyi').write_text('', encoding='utf-8')\n"
                    "        (out / '_dynwinrt_build.py').write_text('', encoding='utf-8')\n"
                    "        cargo_ver = os.environ['DYNWINRT_TEST_CARGO_VERSION']\n"
                    "        floor = DEP_FLOOR_OVERRIDE or os.environ['DYNWINRT_TEST_DEP_FLOOR']\n"
                    "        (out / 'pyproject.toml').write_text(\n"
                    "            '[build-system]\\n'\n"
                    "            'requires = []\\n'\n"
                    "            'build-backend = \"_dynwinrt_build\"\\n'\n"
                    "            'backend-path = [\".\"]\\n\\n'\n"
                    "            '[project]\\n'\n"
                    "            'name = \"generated-py\"\\n'\n"
                    "            f'version = \"{cargo_ver}\"\\n'\n"
                    "            f'dependencies = [\"dynwinrt>={floor},<0.2.0\"]\\n',\n"
                    "            encoding='utf-8',\n"
                    "        )\n"
                )
                dist_info = f"dynwinrt_codegen-{pep440_version}.dist-info"
                wheel_path = wheel_dir / f"dynwinrt_codegen-{pep440_version}-py3-none-any.whl"
                with zipfile.ZipFile(wheel_path, "w") as archive:
                    archive.writestr("_fake_codegen.py", fake_codegen)
                    archive.writestr(
                        f"{dist_info}/METADATA",
                        f"Metadata-Version: 2.1\nName: dynwinrt-codegen\nVersion: {pep440_version}\n",
                    )
                    archive.writestr(
                        f"{dist_info}/WHEEL",
                        "Wheel-Version: 1.0\nGenerator: test\nRoot-Is-Purelib: true\nTag: py3-none-any\n",
                    )
                    archive.writestr(
                        f"{dist_info}/entry_points.txt",
                        "[console_scripts]\ndynwinrt-codegen = _fake_codegen:main\n",
                    )
                    archive.writestr(f"{dist_info}/RECORD", "")

            public_wheels = temp_root / "wheels-public"
            write_wheel(public_wheels, "0.1.0rc25")

            # Include a higher-sorting sibling local wheel (+build.2) with a
            # distinguishable output so a public-only ==0.1.0rc25 pin would
            # select +build.2 instead of the requested +build.1 wheel.
            local_wheels = temp_root / "wheels-local"
            write_wheel(local_wheels, "0.1.0rc25+build.1")
            write_wheel(local_wheels, "0.1.0rc25+build.2", dep_floor_override="9.9.9")

            for wheel_dir, cargo_version, pep440_version, dep_floor, expect_ok in (
                (public_wheels, "0.1.0-preview.25", "0.1.0rc25", "0.1.0rc25", True),
                (public_wheels, "0.1.0-preview.25", "0.1.0rc25", "0.1.0-preview.25", False),
                (local_wheels, "0.1.0-preview.25+build.1", "0.1.0rc25+build.1", "0.1.0rc25", True),
            ):
                with self.subTest(
                    version=cargo_version,
                    python_version=pep440_version,
                    dep_floor=dep_floor,
                ):
                    env = {
                        **os.environ,
                        "DYNWINRT_TEST_CARGO_VERSION": cargo_version,
                        "DYNWINRT_TEST_DEP_FLOOR": dep_floor,
                    }
                    result = powershell(
                        script,
                        "-Python", sys.executable,
                        "-WheelDirectory", wheel_dir,
                        "-Version", cargo_version,
                        "-PythonPackageVersion", pep440_version,
                        "-Architecture", "x64",
                        env=env,
                    )
                    if expect_ok:
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                        uri_py = (
                            temp_root / ".python-release" / "codegen-x64"
                            / "generated_py" / "src" / "generated_py" / "uri.py"
                        )
                        self.assertEqual(
                            uri_py.read_text(encoding="utf-8"),
                            f"# wheel={pep440_version}\n",
                        )
                    else:
                        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                        self.assertIn("dynwinrt>=0.1.0rc25", result.stdout + result.stderr)
                        self.assertIn("PythonPackageVersion=0.1.0rc25", result.stdout + result.stderr)

    def test_release_notes_validated_in_lightweight_lane(self):
        steps = [
            step for step in JOBS["format"]["steps"]
            if step.get("name") == "Validate checked-in release notes"
        ]
        self.assertEqual(len(steps), 1)
        self.assertNotIn("if", JOBS["format"])
        self.assertNotIn("if", steps[0])
        self.assertEqual(steps[0]["shell"], "pwsh")
        self.assertEqual(steps[0]["run"].splitlines(), [
            r".\eng\release\validate_release_notes.ps1",
            r".\eng\release\test_validate_release_notes.ps1",
        ])

    def test_all_workflow_actions_are_pinned_to_full_commit_sha(self):
        sha_pattern = re.compile(r"^[0-9a-f]{40}$")
        workflow_files = sorted((ROOT / ".github" / "workflows").glob("*.yml"))
        self.assertTrue(workflow_files)
        checked = 0
        for workflow_path in workflow_files:
            workflow = yaml.safe_load(workflow_path.read_text(encoding="utf-8"))
            for job_name, job in workflow.get("jobs", {}).items():
                refs = []
                if isinstance(job.get("uses"), str):
                    refs.append(job["uses"])
                for step in job.get("steps", []):
                    if isinstance(step.get("uses"), str):
                        refs.append(step["uses"])
                for uses in refs:
                    if uses.startswith("./"):
                        continue
                    checked += 1
                    self.assertIn("@", uses, f"{workflow_path.name}:{job_name} uses {uses!r}")
                    _, ref = uses.rsplit("@", 1)
                    self.assertRegex(
                        ref,
                        sha_pattern,
                        f"{workflow_path.name}:{job_name} has unpinned action {uses!r}",
                    )
        self.assertGreater(checked, 0)

    def test_gate_truth_tables_execute_the_real_gate(self):
        # Run the entire matrix in one PowerShell process, not hundreds of shells.
        cases = []
        for job in GATES:
            config = JOBS[job]
            self.assertEqual(config["if"], "${{ always() }}")
            gate_index, gate = next(
                (index, step) for index, step in enumerate(config["steps"])
                if "assert-success.ps1" in step.get("run", "")
            )
            env = gate["env"]
            required = env["REQUIRED_JOBS"].split(",")
            skipped = env["DOCS_SKIPPABLE_JOBS"].split(",")
            self.assertEqual(set(required), set(config["needs"]))
            self.assertEqual(set(skipped), HEAVY & set(required))
            self.assertEqual(env["DOCS_ONLY"], "${{ needs.changes.outputs.docs_only }}")
            if job in {"dynwinrt", "dynwinrt-codegen", "ci-success"}:
                for step in config["steps"][gate_index + 1:]:
                    self.assertEqual(step["if"], "needs.changes.outputs.docs_only == 'false'")
            for docs in (False, True):
                needs = {name: {"result": "skipped" if docs and name in skipped else "success"} for name in required}
                needs["changes"]["outputs"] = {"docs_only": str(docs).lower()}
                case = {"needs": needs, "required": required, "skipped": skipped, "docs": str(docs).lower(), "ok": True}
                cases.append(case)
                for dependency in required:
                    for result in ("success", "failure", "cancelled", "skipped", ""):
                        if result == needs[dependency]["result"]:
                            continue
                        broken = copy.deepcopy(case)
                        broken["needs"][dependency]["result"] = result
                        broken["ok"] = False
                        cases.append(broken)
                missing = copy.deepcopy(case)
                del missing["needs"][required[-1]]
                missing["ok"] = False
                cases.append(missing)
                unknown = copy.deepcopy(case)
                unknown["needs"]["unexpected"] = {"result": "success"}
                unknown["ok"] = False
                cases.append(unknown)
                inconsistent = copy.deepcopy(case)
                inconsistent["needs"]["changes"]["outputs"]["docs_only"] = str(not docs).lower()
                inconsistent["ok"] = False
                cases.append(inconsistent)
        with tempfile.TemporaryDirectory(prefix="dynwinrt-ci-gates-") as directory:
            cases_path = Path(directory) / "cases.json"
            cases_path.write_text(json.dumps(cases))
            harness = Path(directory) / "gates.ps1"
            harness.write_text(
                'param([string]$Gate, [string]$Cases)\n'
                '$ErrorActionPreference = "Stop"\n'
                '$index = 0\n'
                'foreach ($case in (Get-Content $Cases -Raw | ConvertFrom-Json)) {\n'
                '  $passed = $true\n'
                '  try {\n'
                '    & $Gate -NeedsJson ($case.needs | ConvertTo-Json -Depth 5 -Compress) '
                '-RequiredJobs $case.required -DocsOnly $case.docs -SkippableJobs $case.skipped | Out-Null\n'
                '  } catch { $passed = $false }\n'
                '  if ($passed -ne $case.ok) { throw "Gate truth-table case ${index}: expected $($case.ok)" }\n'
                '  $index++\n'
                '}\n',
                encoding="utf-8",
            )
            result = powershell(harness, CI / "assert-success.ps1", cases_path)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


class ReleasePipelineTests(unittest.TestCase):
    @staticmethod
    def load_release_pipeline():
        raw = (ROOT / ".pipelines" / "release.yml").read_text(encoding="utf-8")
        return raw, yaml.safe_load(raw)

    @staticmethod
    def all_stages(pipeline):
        stages = []
        for entry in pipeline["extends"]["parameters"]["stages"]:
            if "stage" in entry:
                stages.append(entry)
            else:
                for conditional in entry.values():
                    stages.extend(conditional)
        return stages

    @staticmethod
    def stage_dependencies(stage):
        deps = stage.get("dependsOn", [])
        return [deps] if isinstance(deps, str) else list(deps)

    def test_python_setup_uses_approved_package_index(self):
        _, pipeline = self.load_release_pipeline()
        collect = next(stage for stage in self.all_stages(pipeline)
                       if stage.get("stage") == "Collect_Python")
        job = next(job for job in collect["jobs"] if job["job"] == "collect_python")
        setup = [step for step in job["steps"] if step.get("task") == "UsePythonVersion@0"]
        self.assertEqual(len(setup), 1)
        self.assertEqual(setup[0]["inputs"]["versionSpec"], "3.12")
        self.assertEqual(
            setup[0].get("env", {}).get("PIP_INDEX_URL"),
            "https://packagefeedproxy.microsoft.io/pypi/simple/",
        )

    def test_esrp_publishers_use_node20_task_version(self):
        _, pipeline = self.load_release_pipeline()
        publishers = []
        for stage in self.all_stages(pipeline):
            for job in stage["jobs"]:
                for step in job["steps"]:
                    if step.get("task", "").startswith("EsrpRelease@"):
                        publishers.append((job["job"], step["task"]))
        self.assertCountEqual(publishers, [
            ("publish_npm", "EsrpRelease@11"),
            ("publish_python_runtime", "EsrpRelease@11"),
            ("publish_python_codegen", "EsrpRelease@11"),
        ])

    def test_no_unauthenticated_github_api_calls_or_wait_loops(self):
        raw_ado, pipeline = self.load_release_pipeline()
        self.assertNotIn("api.github.com", raw_ado)
        self.assertNotIn("Invoke-RestMethod", raw_ado)
        stage_names = [stage["stage"] for stage in self.all_stages(pipeline)]
        self.assertNotIn("Wait_Python", stage_names)

        gha = yaml.safe_load(
            (ROOT / ".github" / "workflows" / "python-release.yml").read_text(encoding="utf-8")
        )
        release_steps = gha["jobs"]["github-release"]["steps"]
        release_commands = "\n".join(step.get("run", "") for step in release_steps)
        self.assertNotIn("Waiting for the JavaScript release", release_commands)
        self.assertNotIn("Start-Sleep", release_commands)

    def test_ado_release_pipeline_single_direction_and_authenticated(self):
        _, pipeline = self.load_release_pipeline()
        stages = {stage["stage"]: stage for stage in self.all_stages(pipeline)}
        self.assertEqual(
            set(stages),
            {"Build", "Collect_Python", "Release_GitHub", "Release_Npm", "Release_PyPI"},
        )
        self.assertEqual(self.stage_dependencies(stages["Collect_Python"]), ["Build"])
        self.assertEqual(self.stage_dependencies(stages["Release_GitHub"]), ["Build", "Collect_Python"])
        self.assertEqual(self.stage_dependencies(stages["Release_Npm"]), ["Build", "Collect_Python"])
        self.assertEqual(
            self.stage_dependencies(stages["Release_PyPI"]),
            ["Build", "Collect_Python", "Release_Npm"],
        )

        # Build: full git history + tags for ancestor stable-release changelog comparison
        build_job, = stages["Build"]["jobs"]
        build_checkout = build_job["steps"][0]
        self.assertEqual(build_checkout.get("checkout"), "self")
        self.assertEqual(build_checkout.get("fetchDepth"), 0)
        self.assertIs(build_checkout.get("fetchTags"), True)

        # Collect_Python: tag verification, Python setup, bounded authenticated download loop, final verify, publish
        collect = stages["Collect_Python"]
        self.assertEqual(collect["variables"]["WheelsReady"], "false")
        collect_job, = collect["jobs"]
        self.assertEqual(collect_job["job"], "collect_python")
        self.assertGreaterEqual(collect_job.get("timeoutInMinutes", 0), 90)
        steps = collect_job["steps"]

        checkout_step = steps[0]
        self.assertEqual(checkout_step.get("checkout"), "self")
        self.assertIs(checkout_step.get("fetchTags"), True)

        tag_verify_index, tag_verify_step = next(
            (idx, step) for idx, step in enumerate(steps)
            if step.get("displayName") == "Verify release tag commit"
        )
        self.assertIn("git rev-parse --verify", tag_verify_step["inputs"]["script"])
        self.assertIn("refs/tags/${tag}^{commit}", tag_verify_step["inputs"]["script"])
        self.assertIn("$(Build.SourceVersion)", tag_verify_step["inputs"]["script"])

        python_setup_index = next(
            idx for idx, step in enumerate(steps)
            if step.get("task") == "UsePythonVersion@0"
        )
        loop_index, loop_entry = next(
            (idx, step) for idx, step in enumerate(steps)
            if any(key.startswith("${{ each ") for key in step)
        )
        final_verify_index, final_verify_step = next(
            (idx, step) for idx, step in enumerate(steps)
            if step.get("displayName") == "Verify complete Python release set"
        )
        publish_index, publish_step = next(
            (idx, step) for idx, step in enumerate(steps)
            if step.get("task") == "1ES.PublishPipelineArtifact@1"
        )
        self.assertLess(tag_verify_index, python_setup_index)
        self.assertLess(python_setup_index, loop_index)
        self.assertLess(loop_index, final_verify_index)
        self.assertLess(final_verify_index, publish_index)

        (loop_key, loop_steps), = loop_entry.items()
        split_match = re.search(r"split\('([^']+)',\s*','\)", loop_key)
        self.assertIsNotNone(split_match, f"Unexpected retry loop expression: {loop_key}")
        attempts = split_match.group(1).split(",")
        self.assertEqual(attempts, [str(n) for n in range(1, 16)])

        download_step, = [
            step for step in loop_steps if step.get("task") == "DownloadGitHubRelease@0"
        ]
        self.assertEqual(
            download_step.get("condition"),
            "and(succeeded(), ne(variables['WheelsReady'], 'true'))",
        )
        self.assertEqual(download_step.get("continueOnError"), "${{ ne(attempt, '15') }}")
        self.assertEqual(download_step["inputs"], {
            "connection": "github-service-connection",
            "userRepository": "microsoft/dynwinrt",
            "defaultVersionType": "specificTag",
            "version": "v$(version)",
            "itemPattern": "*.whl",
            "downloadPath": "$(Pipeline.Workspace)/python-packages",
        })

        prepare_step, = [
            step for step in loop_steps
            if "Prepare Python download directory" in step.get("displayName", "")
        ]
        self.assertEqual(
            prepare_step.get("condition"),
            "and(succeeded(), ne(variables['WheelsReady'], 'true'))",
        )
        self.assertIn("Remove-Item", prepare_step["inputs"]["script"])

        check_step, = [
            step for step in loop_steps
            if "Check downloaded Python wheels" in step.get("displayName", "")
        ]
        self.assertEqual(
            check_step.get("condition"),
            "and(succeeded(), ne(variables['WheelsReady'], 'true'))",
        )
        check_script = check_step["inputs"]["script"]
        self.assertIn("$wheels.Count -eq 8", check_script)
        self.assertIn("verify_python_release.py release-set", check_script)
        self.assertIn("##vso[task.setvariable variable=WheelsReady]true", check_script)
        self.assertIn("Start-Sleep -Seconds 240", check_script)
        self.assertIn("'15'", check_script)

        final_script = final_verify_step["inputs"]["script"]
        self.assertIn("$(WheelsReady)", final_script)
        self.assertIn("verify_python_release.py release-set", final_script)
        self.assertEqual(publish_step["inputs"]["artifactName"], "python-packages")
        self.assertEqual(publish_step["inputs"]["targetPath"], "$(Pipeline.Workspace)/python-packages")

        # Release_GitHub: edit existing release with assetUploadMode: replace and explicit stable-tag changelog baseline
        self.assertEqual(
            stages["Release_GitHub"]["variables"]["changeLogCompareToReleaseTag"],
            "$[ stageDependencies.Build.Build.outputs['SetMeta.changeLogCompareToReleaseTag'] ]",
        )
        gh_job, = stages["Release_GitHub"]["jobs"]
        self.assertEqual(gh_job["templateContext"]["type"], "releaseJob")
        self.assertIs(gh_job["templateContext"]["isProduction"], True)
        self.assertFalse(any("checkout" in step for step in gh_job["steps"]))
        gh_task, = [step for step in gh_job["steps"] if step.get("task") == "GitHubRelease@1"]
        self.assertEqual(gh_task["inputs"], {
            "gitHubConnection": "github-service-connection",
            "repositoryName": "microsoft/dynwinrt",
            "action": "edit",
            "target": "$(Build.SourceVersion)",
            "tagSource": "userSpecifiedTag",
            "tag": "v$(version)",
            "title": "v$(version)",
            "releaseNotesSource": "filePath",
            "releaseNotesFilePath": "$(Pipeline.Workspace)/release-notes/RELEASE_NOTES.md",
            "assets": "$(Pipeline.Workspace)/npm-packages/*.tgz",
            "assetUploadMode": "replace",
            "isDraft": False,
            "isPreRelease": "$(isPrerelease)",
            "changeLogCompareToRelease": "lastNonDraftReleaseByTag",
            "changeLogCompareToReleaseTag": "$(changeLogCompareToReleaseTag)",
            "addChangeLog": True,
        })

    def test_set_meta_changelog_tag_pattern_for_prerelease_and_stable_releases(self):
        _, pipeline = self.load_release_pipeline()
        build_stage = next(stage for stage in self.all_stages(pipeline)
                           if stage.get("stage") == "Build")
        set_meta, = [
            step for step in build_stage["jobs"][0]["steps"]
            if step.get("name") == "SetMeta"
        ]
        script_template = set_meta["inputs"]["script"]
        shell = (
            str(Path(os.environ.get("SystemRoot", r"C:\Windows"))
                / "System32" / "WindowsPowerShell" / "v1.0" / "powershell.exe")
            if os.name == "nt" else "pwsh"
        )
        node = shutil.which("node")

        def js_is_tag_matching(candidate, pattern):
            py_match = bool(re.search(f"^{pattern}$", candidate))
            if node:
                result = subprocess.run(
                    [node, "-e",
                     "const [c, p] = process.argv.slice(1); console.log(new RegExp('^' + p + '$').test(c) ? '1' : '0')",
                     candidate, pattern],
                    text=True, encoding="utf-8", capture_output=True, check=True,
                )
                js_match = result.stdout.strip() == "1"
                self.assertEqual(js_match, py_match, f"Python/JS regex mismatch for {candidate!r} vs {pattern!r}")
                return js_match
            return py_match

        with tempfile.TemporaryDirectory(prefix="dynwinrt-ci-setmeta-") as directory:
            repo = Path(directory) / "repo"
            repo.mkdir()
            (repo / "bindings" / "js").mkdir(parents=True)
            (repo / "tools" / "dynwinrt-codegen" / "npm").mkdir(parents=True)
            (repo / "bindings" / "js" / "package.json").write_text('{"name":"a","version":"0.0.0"}\n', encoding="utf-8")
            (repo / "tools" / "dynwinrt-codegen" / "npm" / "package.json").write_text(
                '{"name":"b","version":"0.0.0"}\n', encoding="utf-8"
            )

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=repo, text=True).strip()

            git("init", "--quiet")
            git("config", "user.name", "CI test")
            git("config", "user.email", "ci@example.invalid")
            git("add", ".")
            git("commit", "--quiet", "-m", "initial")
            c1 = git("rev-parse", "HEAD")
            git("tag", "v0.1.0-preview.26")

            (repo / "marker.txt").write_text("1\n", encoding="utf-8")
            git("add", "marker.txt")
            git("commit", "--quiet", "-m", "first stable")
            c2 = git("rev-parse", "HEAD")
            git("tag", "v0.1.0")

            (repo / "marker.txt").write_text("2\n", encoding="utf-8")
            git("commit", "--quiet", "-am", "second preview")
            c3 = git("rev-parse", "HEAD")
            git("tag", "v0.2.0-preview.1")

            (repo / "marker.txt").write_text("3\n", encoding="utf-8")
            git("commit", "--quiet", "-am", "second stable")
            c4 = git("rev-parse", "HEAD")
            git("tag", "v0.2.0")

            (repo / "marker.txt").write_text("4\n", encoding="utf-8")
            git("commit", "--quiet", "-am", "third stable")
            c5 = git("rev-parse", "HEAD")
            git("tag", "v0.3.0")
            git("tag", "-a", "v0.3.0+samehead", "-m", "second stable tag on HEAD")

            def run_set_meta(tag_name, commit_sha):
                git("checkout", "--quiet", "--force", commit_sha)
                rendered = script_template.replace("$(Build.SourceBranchName)", tag_name)
                script_path = Path(directory) / "set_meta.ps1"
                script_path.write_text(rendered, encoding="utf-8")
                result = subprocess.run(
                    [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                     "-File", str(script_path)],
                    cwd=repo, text=True, encoding="utf-8", capture_output=True,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                outputs = {}
                for line in result.stdout.splitlines():
                    match = re.match(r"^##vso\[task\.setvariable variable=([^;]+);isOutput=true\](.*)$", line.strip())
                    if match:
                        outputs[match.group(1)] = match.group(2)
                return outputs

            # 1. Prerelease before any stable release -> no match (falls back to initial commit)
            out = run_set_meta("v0.1.0-preview.26", c1)
            self.assertEqual(out["isPrerelease"], "true")
            pattern = out["changeLogCompareToReleaseTag"]
            for candidate in ("v0.1.0-preview.26", "v0.1.0", "v0.2.0"):
                self.assertFalse(js_is_tag_matching(candidate, pattern))

            # 2. First stable release -> excludes itself and previews (falls back to initial commit)
            out = run_set_meta("v0.1.0", c2)
            self.assertEqual(out["isPrerelease"], "false")
            pattern = out["changeLogCompareToReleaseTag"]
            for candidate in ("v0.1.0", "v0.1.0-preview.26", "v0.2.0"):
                self.assertFalse(js_is_tag_matching(candidate, pattern))

            # 3. Prerelease after first stable -> matches v0.1.0, excludes itself and other previews
            out = run_set_meta("v0.2.0-preview.1", c3)
            self.assertEqual(out["isPrerelease"], "true")
            pattern = out["changeLogCompareToReleaseTag"]
            self.assertTrue(js_is_tag_matching("v0.1.0", pattern))
            for candidate in ("v0.2.0-preview.1", "v0.1.0-preview.26", "v0.2.0"):
                self.assertFalse(js_is_tag_matching(candidate, pattern))

            # 4. Second stable release -> matches v0.1.0, excludes v0.2.0 itself and previews
            out = run_set_meta("v0.2.0", c4)
            self.assertEqual(out["isPrerelease"], "false")
            pattern = out["changeLogCompareToReleaseTag"]
            self.assertTrue(js_is_tag_matching("v0.1.0", pattern))
            for candidate in ("v0.2.0", "v0.2.0-preview.1", "v0.1.0-preview.26"):
                self.assertFalse(js_is_tag_matching(candidate, pattern))

            # 5. Third stable release -> grouped alternation matches strict ancestors v0.2.0 and v0.1.0,
            #    and excludes both v0.3.0 and any other stable tag pointing to HEAD (v0.3.0+samehead)
            out = run_set_meta("v0.3.0", c5)
            self.assertEqual(out["isPrerelease"], "false")
            pattern = out["changeLogCompareToReleaseTag"]
            self.assertTrue(js_is_tag_matching("v0.2.0", pattern))
            self.assertTrue(js_is_tag_matching("v0.1.0", pattern))
            for candidate in ("v0.3.0", "v0.3.0+samehead", "v0.2.0-preview.1", "v0.1.0-preview.26", "prefix-v0.1.0"):
                self.assertFalse(js_is_tag_matching(candidate, pattern))

            # 6. Rerunning older stable v0.1.0 when v0.2.0/v0.3.0 exist -> still excludes unmerged newer tags
            out = run_set_meta("v0.1.0", c2)
            pattern = out["changeLogCompareToReleaseTag"]
            for candidate in ("v0.1.0", "v0.2.0", "v0.3.0"):
                self.assertFalse(js_is_tag_matching(candidate, pattern))

    def test_cargo_feed_configured_for_build_and_collect_python_sbom(self):
        _, pipeline = self.load_release_pipeline()
        stages = {stage["stage"]: stage for stage in self.all_stages(pipeline)}
        expected_feed = "sparse+https://pkgs.dev.azure.com/microsoft/pde-oss/_packaging/dynwinrt-cargo/Cargo/index/"
        script_rel = "eng/release/configure_cargo_feed.ps1"
        script_path = ROOT / script_rel
        self.assertTrue(script_path.is_file(), f"Missing {script_rel}")

        for stage_name, job_name in (("Build", "Build"), ("Collect_Python", "collect_python")):
            with self.subTest(stage=stage_name):
                job = next(j for j in stages[stage_name]["jobs"] if j["job"] == job_name)
                steps = job["steps"]
                cargo_steps = [
                    (idx, step) for idx, step in enumerate(steps)
                    if step.get("displayName") == "Configure Cargo for Azure Artifacts feed"
                ]
                self.assertEqual(len(cargo_steps), 1)
                cargo_index, cargo_step = cargo_steps[0]
                self.assertEqual(cargo_step.get("task"), "PowerShell@2")
                self.assertEqual(cargo_step.get("inputs"), {
                    "targetType": "filePath",
                    "filePath": script_rel,
                })
                self.assertEqual(cargo_step.get("env"), {
                    "SYSTEM_ACCESSTOKEN": "$(System.AccessToken)",
                })
                self.assertNotIn("condition", cargo_step)
                self.assertNotIn("continueOnError", cargo_step)
                self.assertNotEqual(cargo_step.get("enabled"), False)

                publish_indices = [
                    idx for idx, step in enumerate(steps)
                    if step.get("task") == "1ES.PublishPipelineArtifact@1"
                ]
                self.assertTrue(publish_indices)
                self.assertLess(cargo_index, min(publish_indices))
                if stage_name == "Build":
                    first_cargo_build = next(
                        idx for idx, step in enumerate(steps)
                        if "cargo build" in step.get("inputs", {}).get("script", "")
                    )
                    self.assertLess(cargo_index, first_cargo_build)
                else:
                    final_verify_index = next(
                        idx for idx, step in enumerate(steps)
                        if step.get("displayName") == "Verify complete Python release set"
                    )
                    self.assertLess(final_verify_index, cargo_index)

        shells = ["pwsh"]
        if os.name == "nt":
            win_ps = (
                Path(os.environ.get("SystemRoot", r"C:\Windows"))
                / "System32" / "WindowsPowerShell" / "v1.0" / "powershell.exe"
            )
            if win_ps.is_file():
                shells.append(str(win_ps))

        for shell in shells:
            with self.subTest(shell=shell), tempfile.TemporaryDirectory(prefix="dynwinrt-ci-cargo-feed-") as directory:
                root = Path(directory)
                fake_repo = root / "repo"
                copied_script = fake_repo / "eng" / "release" / "configure_cargo_feed.ps1"
                copied_script.parent.mkdir(parents=True)
                shutil.copyfile(script_path, copied_script)
                agent_temp = root / "agent temp"
                agent_temp.mkdir()
                wrapper = agent_temp / "wrapper.ps1"
                wrapper.write_text(
                    "param([string]$Target)\n"
                    "$ErrorActionPreference = 'Stop'\n"
                    "Set-Location -LiteralPath $PSScriptRoot\n"
                    ". $Target\n",
                    encoding="utf-8",
                )

                # 1. Dot-sourced agent wrapper invocation with default USERPROFILE\.cargo
                user_profile = root / "userprofile"
                user_profile.mkdir()
                secret = "test-ado-access-token-12345"
                expected_auth = "Basic " + base64.b64encode(f"PAT:{secret}".encode("utf-8")).decode("ascii")
                env = {
                    **os.environ,
                    "USERPROFILE": str(user_profile),
                    "SYSTEM_ACCESSTOKEN": secret,
                }
                env.pop("CARGO_HOME", None)
                res = subprocess.run(
                    [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                     "-File", str(wrapper), "-Target", str(copied_script)],
                    cwd=agent_temp, env=env, text=True, encoding="utf-8", capture_output=True,
                )
                self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
                self.assertNotIn(secret, res.stdout + res.stderr)
                self.assertNotIn(expected_auth, res.stdout + res.stderr)

                project_cfg = tomllib.loads((fake_repo / ".cargo" / "config.toml").read_text(encoding="utf-8"))
                self.assertEqual(project_cfg["registry"]["global-credential-providers"], ["cargo:token"])
                self.assertEqual(project_cfg["registries"]["dynwinrt-cargo"]["index"], expected_feed)
                self.assertEqual(project_cfg["registries"]["dynwinrt-cargo"]["credential-provider"], "cargo:token")
                self.assertEqual(project_cfg["source"]["crates-io"]["replace-with"], "dynwinrt-cargo")
                self.assertEqual(project_cfg["source"]["dynwinrt-cargo"]["registry"], expected_feed)

                self.assertFalse((user_profile / ".cargo" / "config.toml").exists())
                user_creds = tomllib.loads((user_profile / ".cargo" / "credentials.toml").read_text(encoding="utf-8"))
                self.assertEqual(user_creds["registries"]["dynwinrt-cargo"]["token"], expected_auth)

                # 2. Explicit CARGO_HOME preserves pre-existing config.toml & unrelated credentials,
                #    replaces any stale dynwinrt-cargo token, and does NOT touch USERPROFILE\.cargo
                custom_cargo_home = root / "custom-cargo-home"
                custom_cargo_home.mkdir()
                existing_home_config = '[http]\nproxy = "http://proxy.internal:8080"\n'
                (custom_cargo_home / "config.toml").write_text(existing_home_config, encoding="utf-8")
                (custom_cargo_home / "credentials.toml").write_text(
                    '[registry]\n'
                    'token = "crates-io-token"\n\n'
                    '[registries.dynwinrt-cargo]\n'
                    'token = "stale-token"\n\n'
                    '[registries.other-feed]\n'
                    'token = "other-feed-token"\n',
                    encoding="utf-8",
                )
                unused_profile = root / "unused-userprofile"
                unused_profile.mkdir()
                repo2 = root / "repo2"
                repo2.mkdir()
                env2 = {
                    **os.environ,
                    "USERPROFILE": str(unused_profile),
                    "CARGO_HOME": str(custom_cargo_home),
                    "SYSTEM_ACCESSTOKEN": secret,
                }
                res2 = subprocess.run(
                    [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                     "-File", str(script_path), "-RepositoryRoot", str(repo2)],
                    cwd=agent_temp, env=env2, text=True, encoding="utf-8", capture_output=True,
                )
                self.assertEqual(res2.returncode, 0, res2.stdout + res2.stderr)
                self.assertEqual(
                    (custom_cargo_home / "config.toml").read_text(encoding="utf-8"),
                    existing_home_config,
                )
                custom_creds = tomllib.loads((custom_cargo_home / "credentials.toml").read_text(encoding="utf-8"))
                self.assertEqual(custom_creds["registry"]["token"], "crates-io-token")
                self.assertEqual(custom_creds["registries"]["other-feed"]["token"], "other-feed-token")
                self.assertEqual(custom_creds["registries"]["dynwinrt-cargo"]["token"], expected_auth)
                self.assertFalse((unused_profile / ".cargo").exists())

                # 3. Quoted dotted table headers (basic/literal/escaped) are replaced cleanly into valid TOML
                for header_case, header_line in (
                    ("double-quoted-left", '["registries".dynwinrt-cargo]'),
                    ("single-quoted-both", "['registries'.'dynwinrt-cargo'] # comment"),
                    ("escaped-basic", r'[registries."dynwinrt\u002dcargo"]'),
                ):
                    with self.subTest(quoted_header=header_case):
                        q_home = root / f"quoted-home-{header_case}"
                        q_home.mkdir()
                        (q_home / "credentials.toml").write_text(
                            '[registry]\n'
                            'token = "crates-io-token"\n\n'
                            f'{header_line}\n'
                            'token = "stale-quoted-token"\n\n'
                            '[registries.other-feed]\n'
                            'token = "other-feed-token"\n',
                            encoding="utf-8",
                        )
                        q_repo = root / f"quoted-repo-{header_case}"
                        q_repo.mkdir()
                        q_env = {
                            **os.environ,
                            "USERPROFILE": str(unused_profile),
                            "CARGO_HOME": str(q_home),
                            "SYSTEM_ACCESSTOKEN": secret,
                        }
                        q_res = subprocess.run(
                            [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                             "-File", str(script_path), "-RepositoryRoot", str(q_repo)],
                            cwd=agent_temp, env=q_env, text=True, encoding="utf-8", capture_output=True,
                        )
                        self.assertEqual(q_res.returncode, 0, q_res.stdout + q_res.stderr)
                        q_creds = tomllib.loads((q_home / "credentials.toml").read_text(encoding="utf-8"))
                        self.assertEqual(q_creds["registry"]["token"], "crates-io-token")
                        self.assertEqual(q_creds["registries"]["other-feed"]["token"], "other-feed-token")
                        self.assertEqual(q_creds["registries"]["dynwinrt-cargo"]["token"], expected_auth)

                # 4. Unsupported inline/dotted/multiline forms, malformed assignments/headers, or conflicting
                #    array-of-tables headers fail closed without modifying files
                for bad_toml_case, bad_toml in (
                    ("inline-registries", 'registries = { dynwinrt-cargo = { token = "old" } }\n'),
                    ("registries-inline-entry", '[registries]\ndynwinrt-cargo = { token = "old" }\n'),
                    ("top-level-dotted", 'registries.dynwinrt-cargo.token = "old"\n'),
                    ("malformed-header", '[registries."unclosed]\ntoken = "old"\n'),
                    (
                        "multiline-string-in-other-feed",
                        '[registries.other-feed]\ntoken = """first\n[registries.dynwinrt-cargo]\nkeep me\n"""\n',
                    ),
                    ("unterminated-string-in-registry", '[registry]\ntoken = "unterminated\n'),
                    ("array-of-tables-target", '[[registries.dynwinrt-cargo]]\ntoken = "old"\n'),
                ):
                    with self.subTest(unsupported_creds=bad_toml_case):
                        u_home = root / f"unsupported-home-{bad_toml_case}"
                        u_home.mkdir()
                        u_creds_file = u_home / "credentials.toml"
                        u_creds_file.write_text(bad_toml, encoding="utf-8")
                        u_repo = root / f"unsupported-repo-{bad_toml_case}"
                        u_repo.mkdir()
                        u_env = {
                            **os.environ,
                            "USERPROFILE": str(unused_profile),
                            "CARGO_HOME": str(u_home),
                            "SYSTEM_ACCESSTOKEN": secret,
                        }
                        u_res = subprocess.run(
                            [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                             "-File", str(script_path), "-RepositoryRoot", str(u_repo)],
                            cwd=agent_temp, env=u_env, text=True, encoding="utf-8", capture_output=True,
                        )
                        self.assertNotEqual(u_res.returncode, 0)
                        self.assertEqual(u_creds_file.read_text(encoding="utf-8"), bad_toml)
                        self.assertFalse((u_repo / ".cargo").exists())

                # 5. Missing, whitespace, or unexpanded $(System.AccessToken) fails closed without writing files
                for bad_token_case, bad_token in (
                    ("missing", None),
                    ("whitespace", "   "),
                    ("unexpanded", "$(System.AccessToken)"),
                ):
                    with self.subTest(bad_token=bad_token_case):
                        repo3 = root / f"repo3-{bad_token_case}"
                        repo3.mkdir()
                        user_profile3 = root / f"userprofile3-{bad_token_case}"
                        user_profile3.mkdir()
                        env3 = {**os.environ, "USERPROFILE": str(user_profile3)}
                        env3.pop("CARGO_HOME", None)
                        if bad_token is None:
                            env3.pop("SYSTEM_ACCESSTOKEN", None)
                        else:
                            env3["SYSTEM_ACCESSTOKEN"] = bad_token
                        res3 = subprocess.run(
                            [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                             "-File", str(script_path), "-RepositoryRoot", str(repo3)],
                            cwd=agent_temp, env=env3, text=True, encoding="utf-8", capture_output=True,
                        )
                        self.assertNotEqual(res3.returncode, 0)
                        self.assertFalse((repo3 / ".cargo").exists())
                        self.assertFalse((user_profile3 / ".cargo").exists())

    def test_collect_python_tag_verification_under_windows_powershell(self):
        _, pipeline = self.load_release_pipeline()
        collect = next(stage for stage in self.all_stages(pipeline)
                       if stage.get("stage") == "Collect_Python")
        step, = [
            step for step in collect["jobs"][0]["steps"]
            if step.get("displayName") == "Verify release tag commit"
        ]
        script_template = step["inputs"]["script"]
        shell = (
            str(Path(os.environ.get("SystemRoot", r"C:\Windows"))
                / "System32" / "WindowsPowerShell" / "v1.0" / "powershell.exe")
            if os.name == "nt" else "pwsh"
        )
        with tempfile.TemporaryDirectory(prefix="dynwinrt-ci-ado-tag-") as directory:
            repo = Path(directory) / "repo"
            repo.mkdir()

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=repo, text=True).strip()

            git("init", "--quiet")
            git("config", "user.name", "CI test")
            git("config", "user.email", "ci@example.invalid")
            (repo / "file.txt").write_text("v1\n", encoding="utf-8")
            git("add", ".")
            git("commit", "--quiet", "-m", "first")
            commit1 = git("rev-parse", "HEAD")
            git("tag", "v0.1.0-preview.26")
            (repo / "file.txt").write_text("v2\n", encoding="utf-8")
            git("commit", "--quiet", "-am", "second")
            commit2 = git("rev-parse", "HEAD")
            git("tag", "-a", "v0.1.0", "-m", "annotated tag")

            def run_case(version, source_version, checkout_ref):
                git("checkout", "--quiet", checkout_ref)
                rendered = (
                    script_template
                    .replace("$(version)", version)
                    .replace("$(Build.SourceVersion)", source_version)
                )
                script_path = Path(directory) / "verify_tag.ps1"
                script_path.write_text(rendered, encoding="utf-8")
                return subprocess.run(
                    [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                     "-File", str(script_path)],
                    cwd=repo, text=True, encoding="utf-8", capture_output=True,
                )

            ok_light = run_case("0.1.0-preview.26", commit1, commit1)
            self.assertEqual(ok_light.returncode, 0, ok_light.stdout + ok_light.stderr)

            ok_annotated = run_case("0.1.0", commit2, commit2)
            self.assertEqual(ok_annotated.returncode, 0, ok_annotated.stdout + ok_annotated.stderr)

            bad_mismatch = run_case("0.1.0-preview.26", commit2, commit2)
            self.assertNotEqual(bad_mismatch.returncode, 0)
            self.assertIn("resolves to", bad_mismatch.stdout + bad_mismatch.stderr)

            bad_missing = run_case("9.9.9", commit2, commit2)
            self.assertNotEqual(bad_missing.returncode, 0)
            self.assertIn("Failed to resolve tag", bad_missing.stdout + bad_missing.stderr)

    def test_python_release_github_release_publishes_atomically(self):
        workflow = yaml.safe_load(
            (ROOT / ".github" / "workflows" / "python-release.yml").read_text(encoding="utf-8")
        )
        job = workflow["jobs"]["github-release"]
        self.assertEqual(job["if"], "github.event_name == 'push' && github.ref_type == 'tag'")
        self.assertEqual(job["needs"], ["validate", "assemble-release"])
        self.assertEqual(job["permissions"], {"contents": "write"})
        checkout_steps = [
            step for step in job["steps"]
            if step.get("uses", "").startswith("actions/checkout@")
        ]
        self.assertEqual(len(checkout_steps), 1)
        self.assertEqual(
            checkout_steps[0]["uses"],
            "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
        )
        publish_step, = [
            step for step in job["steps"]
            if step.get("name") == "Publish Python wheels to GitHub release atomically"
        ]
        self.assertEqual(publish_step["shell"], "pwsh")
        step_script = publish_step["run"]

        fake_gh_py = (
            "import hashlib, json, os, pathlib, sys\n"
            "state_path = pathlib.Path(os.environ['FAKE_GH_STATE'])\n"
            "state = json.loads(state_path.read_text(encoding='utf-8'))\n"
            "args = sys.argv[1:]\n"
            "state['calls'].append(args)\n"
            "def save():\n"
            "    state_path.write_text(json.dumps(state), encoding='utf-8')\n"
            "if args[:2] == ['release', 'view']:\n"
            "    if state.get('view_error'):\n"
            "        save()\n"
            "        print(state['view_error'], file=sys.stderr)\n"
            "        sys.exit(1)\n"
            "    if state['release'] is None:\n"
            "        save()\n"
            "        print('release not found', file=sys.stderr)\n"
            "        sys.exit(1)\n"
            "    save()\n"
            "    print(json.dumps(state['release']))\n"
            "    sys.exit(0)\n"
            "if args[:2] == ['release', 'create']:\n"
            "    assert state['release'] is None, 'release already exists'\n"
            "    tag = args[2]\n"
            "    target = args[args.index('--target') + 1]\n"
            "    notes_file = args[args.index('--notes-file') + 1]\n"
            "    assert pathlib.Path(notes_file).is_file()\n"
            "    state['release'] = {\n"
            "        'tagName': tag,\n"
            "        'targetCommitish': target,\n"
            "        'isDraft': '--draft' in args,\n"
            "        'isPrerelease': '--prerelease' in args,\n"
            "        'assets': [],\n"
            "    }\n"
            "    save()\n"
            "    sys.exit(0)\n"
            "if args[:2] == ['release', 'upload']:\n"
            "    assert state['release'] is not None, 'cannot upload without release'\n"
            "    clobber = '--clobber' in args\n"
            "    files = []\n"
            "    idx = 3\n"
            "    while idx < len(args):\n"
            "        if args[idx] == '--repo':\n"
            "            idx += 2\n"
            "        elif args[idx] == '--clobber':\n"
            "            idx += 1\n"
            "        else:\n"
            "            files.append(args[idx])\n"
            "            idx += 1\n"
            "    assert len(files) > 0, 'release upload requires at least one file'\n"
            "    drop = set(state.get('drop_uploaded_assets', []))\n"
            "    assets = {a['name']: a for a in state['release']['assets']}\n"
            "    # Model real gh --clobber: delete matching assets BEFORE uploading replacements.\n"
            "    for f in files:\n"
            "        path = pathlib.Path(f)\n"
            "        name = path.name\n"
            "        if name in assets:\n"
            "            if not clobber:\n"
            "                save()\n"
            "                print(f'asset {name} already exists', file=sys.stderr)\n"
            "                sys.exit(1)\n"
            "            del assets[name]\n"
            "            state.setdefault('deleted_assets', []).append(name)\n"
            "        if name in drop:\n"
            "            continue\n"
            "        data = path.read_bytes()\n"
            "        assets[name] = {\n"
            "            'name': name,\n"
            "            'state': 'uploaded',\n"
            "            'size': len(data),\n"
            "            'digest': 'sha256:' + hashlib.sha256(data).hexdigest(),\n"
            "        }\n"
            "    state['release']['assets'] = list(assets.values())\n"
            "    save()\n"
            "    sys.exit(0)\n"
            "if args[:2] == ['release', 'edit']:\n"
            "    assert state['release'] is not None, 'cannot edit without release'\n"
            "    if '--draft=false' in args:\n"
            "        state['release']['isDraft'] = False\n"
            "    if '--prerelease=true' in args:\n"
            "        state['release']['isPrerelease'] = True\n"
            "    elif '--prerelease=false' in args:\n"
            "        state['release']['isPrerelease'] = False\n"
            "    save()\n"
            "    sys.exit(0)\n"
            "raise SystemExit(f'Unexpected gh args: {args}')\n"
        )

        with tempfile.TemporaryDirectory(prefix="dynwinrt-ci-gh-release-") as directory:
            root = Path(directory)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            (bin_dir / "fake_gh.py").write_text(fake_gh_py, encoding="utf-8")
            (bin_dir / "gh.cmd").write_text(
                f'@"{sys.executable}" "{bin_dir / "fake_gh.py"}" %*\r\n',
                encoding="utf-8",
            )
            script_path = root / "publish.ps1"
            script_path.write_text(step_script, encoding="utf-8")

            repo = root / "repo"
            repo.mkdir()
            notes = repo / "eng" / "release" / "RELEASE_NOTES.md"
            notes.parent.mkdir(parents=True)
            notes.write_text("## Release notes\n", encoding="utf-8")
            local_asset_records = []
            for name, package, *_ in release_wheels("0.1.0"):
                kind = "runtime" if package == "dynwinrt" else "codegen"
                p = repo / "dist" / kind / name
                p.parent.mkdir(parents=True, exist_ok=True)
                payload = name.encode("utf-8")
                p.write_bytes(payload)
                local_asset_records.append({
                    "name": p.name,
                    "state": "uploaded",
                    "size": len(payload),
                    "digest": "sha256:" + hashlib.sha256(payload).hexdigest(),
                })
            tgz_assets = [
                {"name": "microsoft-dynwinrt-0.1.0-preview.26.tgz", "state": "uploaded", "size": 100, "digest": "sha256:" + "a" * 64},
                {"name": "microsoft-dynwinrt-codegen-0.1.0-preview.26.tgz", "state": "uploaded", "size": 200, "digest": "sha256:" + "b" * 64},
            ]

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=repo, text=True).strip()

            git("init", "--quiet")
            git("config", "user.name", "CI test")
            git("config", "user.email", "ci@example.invalid")
            git("add", "eng/release/RELEASE_NOTES.md")
            git("commit", "--quiet", "-m", "release")
            sha = git("rev-parse", "HEAD")
            git("tag", "v0.1.0-preview.26")
            git("tag", "v0.1.0")

            def run_publish(version, initial_state):
                state_path = root / "gh_state.json"
                state_path.write_text(json.dumps(initial_state), encoding="utf-8")
                env = {
                    **os.environ,
                    "PATH": f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}",
                    "FAKE_GH_STATE": str(state_path),
                    "GH_TOKEN": "test-token",
                    "GH_REPO": "microsoft/dynwinrt",
                    "TAG": f"v{version}",
                    "VERSION": version,
                    "COMMIT_SHA": sha,
                }
                result = subprocess.run(
                    ["pwsh", "-NoLogo", "-NoProfile", "-NonInteractive", "-File", str(script_path)],
                    cwd=repo, env=env, text=True, encoding="utf-8", capture_output=True,
                )
                return result, json.loads(state_path.read_text(encoding="utf-8"))

            # 1. Fresh prerelease publishes atomically: create --draft -> upload -> verify -> edit --draft=false
            res, state = run_publish("0.1.0-preview.26", {"release": None, "calls": []})
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
            self.assertEqual([c[:2] for c in state["calls"]], [
                ["release", "view"],
                ["release", "create"],
                ["release", "upload"],
                ["release", "view"],
                ["release", "edit"],
            ])
            create_args = state["calls"][1]
            self.assertIn("--draft", create_args)
            self.assertIn("--verify-tag", create_args)
            self.assertIn("--prerelease", create_args)
            self.assertFalse(state["release"]["isDraft"])
            self.assertTrue(state["release"]["isPrerelease"])
            self.assertEqual(len(state["release"]["assets"]), 8)

            # 2. Fresh stable release omits --prerelease on create and passes --prerelease=false on edit
            res, state = run_publish("0.1.0", {"release": None, "calls": []})
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
            self.assertNotIn("--prerelease", state["calls"][1])
            self.assertIn("--prerelease=false", state["calls"][4])
            self.assertFalse(state["release"]["isDraft"])
            self.assertFalse(state["release"]["isPrerelease"])

            # 3. Repair partially populated draft release (including corrupt stale wheel replaced via --clobber)
            corrupt_draft_wheel = {
                **local_asset_records[0],
                "size": 1,
                "digest": "sha256:" + "0" * 64,
            }
            partial_draft = {
                "tagName": "v0.1.0-preview.26",
                "targetCommitish": sha,
                "isDraft": True,
                "isPrerelease": True,
                "assets": [corrupt_draft_wheel, *copy.deepcopy(local_asset_records[1:4])],
            }
            res, state = run_publish("0.1.0-preview.26", {"release": partial_draft, "calls": []})
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
            self.assertEqual([c[:2] for c in state["calls"]], [
                ["release", "view"],
                ["release", "upload"],
                ["release", "view"],
                ["release", "edit"],
            ])
            self.assertIn("--clobber", state["calls"][1])
            self.assertIn(local_asset_records[0]["name"], state.get("deleted_assets", []))
            self.assertFalse(state["release"]["isDraft"])
            repaired_by_name = {a["name"]: a for a in state["release"]["assets"]}
            self.assertEqual(len(repaired_by_name), 8)
            self.assertEqual(repaired_by_name[local_asset_records[0]["name"]]["digest"], local_asset_records[0]["digest"])

            # 4. Strict no-op on already-published release containing all matching wheels + .tgz
            complete_published = {
                "tagName": "v0.1.0-preview.26",
                "targetCommitish": sha,
                "isDraft": False,
                "isPrerelease": True,
                "assets": [*copy.deepcopy(local_asset_records), *copy.deepcopy(tgz_assets)],
            }
            res, state = run_publish("0.1.0-preview.26", {"release": complete_published, "calls": []})
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
            self.assertEqual([c[:2] for c in state["calls"]], [["release", "view"]])
            self.assertEqual(state.get("deleted_assets", []), [])
            asset_names = {a["name"] for a in state["release"]["assets"]}
            self.assertIn("microsoft-dynwinrt-0.1.0-preview.26.tgz", asset_names)
            self.assertIn("microsoft-dynwinrt-codegen-0.1.0-preview.26.tgz", asset_names)
            self.assertEqual(len(asset_names), 10)

            # 5. Published release missing 1 or 2 wheels uploads ONLY missing wheels without --clobber and skips edit
            for missing_count in (1, 2):
                partial_published = {
                    "tagName": "v0.1.0-preview.26",
                    "targetCommitish": sha,
                    "isDraft": False,
                    "isPrerelease": True,
                    "assets": [*copy.deepcopy(local_asset_records[:-missing_count]), *copy.deepcopy(tgz_assets)],
                }
                res, state = run_publish("0.1.0-preview.26", {"release": partial_published, "calls": []})
                self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
                self.assertEqual([c[:2] for c in state["calls"]], [
                    ["release", "view"],
                    ["release", "upload"],
                    ["release", "view"],
                ])
                upload_args = state["calls"][1]
                self.assertNotIn("--clobber", upload_args)
                uploaded_basenames = sorted(
                    Path(arg).name for arg in upload_args[3:] if arg.endswith(".whl")
                )
                expected_missing = sorted(a["name"] for a in local_asset_records[-missing_count:])
                self.assertEqual(uploaded_basenames, expected_missing)
                self.assertEqual(state.get("deleted_assets", []), [])
                self.assertEqual(len(state["release"]["assets"]), 10)

            # 6. Fail-closed rejection on already-published release with mismatched wheel digest (zero mutation)
            mismatched_digest = copy.deepcopy(local_asset_records)
            mismatched_digest[0]["digest"] = "sha256:" + "f" * 64
            bad_published_digest = {
                "tagName": "v0.1.0-preview.26",
                "targetCommitish": sha,
                "isDraft": False,
                "isPrerelease": True,
                "assets": [*mismatched_digest, *copy.deepcopy(tgz_assets)],
            }
            res, state = run_publish("0.1.0-preview.26", {"release": bad_published_digest, "calls": []})
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("digest mismatch", res.stdout + res.stderr)
            self.assertEqual([c[:2] for c in state["calls"]], [["release", "view"]])
            self.assertEqual(state.get("deleted_assets", []), [])

            # 7. Fail-closed rejection on published release with missing/null/empty digest (even with matching size),
            #    mismatched size, or unexpected wheel (zero mutation)
            for digest_case, mutator in (
                ("null", lambda asset: asset.__setitem__("digest", None)),
                ("empty", lambda asset: asset.__setitem__("digest", "")),
                ("absent", lambda asset: asset.pop("digest", None)),
            ):
                with self.subTest(missing_digest=digest_case):
                    missing_digest_assets = copy.deepcopy(local_asset_records)
                    mutator(missing_digest_assets[0])
                    res, state = run_publish("0.1.0-preview.26", {
                        "release": {
                            "tagName": "v0.1.0-preview.26",
                            "targetCommitish": sha,
                            "isDraft": False,
                            "isPrerelease": True,
                            "assets": [*missing_digest_assets, *copy.deepcopy(tgz_assets)],
                        },
                        "calls": [],
                    })
                    self.assertNotEqual(res.returncode, 0)
                    plain_output = re.sub(r"\x1b\[[0-9;]*m", "", res.stdout + res.stderr)
                    normalized_output = re.sub(r"\s*\|\s*", " ", plain_output)
                    normalized_output = re.sub(r"\s+", " ", normalized_output)
                    self.assertIn("missing required SHA-256 digest", normalized_output)
                    self.assertEqual([c[:2] for c in state["calls"]], [["release", "view"]])
                    self.assertEqual(state.get("deleted_assets", []), [])

            mismatched_size = copy.deepcopy(local_asset_records)
            mismatched_size[0]["size"] += 1
            res, state = run_publish("0.1.0-preview.26", {
                "release": {
                    "tagName": "v0.1.0-preview.26",
                    "targetCommitish": sha,
                    "isDraft": False,
                    "isPrerelease": True,
                    "assets": mismatched_size,
                },
                "calls": [],
            })
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("size mismatch", res.stdout + res.stderr)
            self.assertEqual([c[:2] for c in state["calls"]], [["release", "view"]])

            unexpected_wheel = copy.deepcopy(local_asset_records)
            unexpected_wheel.append({"name": "unexpected-0.1.0-py3-none-any.whl", "state": "uploaded", "size": 5})
            res, state = run_publish("0.1.0-preview.26", {
                "release": {
                    "tagName": "v0.1.0-preview.26",
                    "targetCommitish": sha,
                    "isDraft": False,
                    "isPrerelease": True,
                    "assets": unexpected_wheel,
                },
                "calls": [],
            })
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("Unexpected wheel asset", res.stdout + res.stderr)
            self.assertEqual([c[:2] for c in state["calls"]], [["release", "view"]])

            # 8. Mismatched targetCommitish fails closed before upload/edit
            wrong_target = {
                "tagName": "v0.1.0-preview.26",
                "targetCommitish": "0" * 40,
                "isDraft": True,
                "isPrerelease": True,
                "assets": [],
            }
            res, state = run_publish("0.1.0-preview.26", {"release": wrong_target, "calls": []})
            self.assertNotEqual(res.returncode, 0)
            self.assertEqual([c[:2] for c in state["calls"]], [["release", "view"]])

            # 9. Missing uploaded wheel prevents flipping draft -> published
            res, state = run_publish("0.1.0-preview.26", {
                "release": None,
                "calls": [],
                "drop_uploaded_assets": ["dynwinrt_codegen-0.1.0-py3-none-win_arm64.whl"],
            })
            self.assertNotEqual(res.returncode, 0)
            self.assertTrue(state["release"]["isDraft"])
            self.assertNotIn(["release", "edit"], [c[:2] for c in state["calls"]])

            # 10. Non-not-found gh view error fails closed without attempting create
            res, state = run_publish("0.1.0-preview.26", {
                "release": None,
                "calls": [],
                "view_error": "HTTP 502: Bad Gateway",
            })
            self.assertNotEqual(res.returncode, 0)
            self.assertEqual([c[:2] for c in state["calls"]], [["release", "view"]])


class NativeImportGateTests(unittest.TestCase):
    def test_prebuilt_python_gate_uses_node_and_installed_no_hooks_extension(self):
        for job_name in ("e2e-runtime", "e2e-arm64"):
            with self.subTest(job=job_name):
                steps = JOBS[job_name]["steps"]
                node = next(index for index, step in enumerate(steps)
                            if step.get("uses", "").startswith("actions/setup-node@"))
                gate = next(index for index, step in enumerate(steps)
                            if step.get("name") == "Check prebuilt Python native imports")
                install = next(index for index, step in enumerate(steps)
                               if step.get("name") == "Install prebuilt Python binding")
                self.assertLess(node, gate)
                self.assertLess(install, gate)
                self.assertEqual(steps[node]["with"]["node-version"], 24)
                self.assertIn(r"site-packages\dynwinrt", steps[gate]["run"])
                self.assertIn("-Filter *.pyd", steps[gate]["run"])
                self.assertIn(r"bindings\js\scripts\check-ui-helper-imports.mjs", steps[gate]["run"])
                self.assertNotIn("test-hooks", steps[gate]["run"])

    def test_shipping_runtime_wheels_use_the_same_gate_without_rebuilding(self):
        workflow = yaml.safe_load(
            (ROOT / ".github" / "workflows" / "python-release.yml").read_text(encoding="utf-8")
        )
        for architecture in ("x64", "arm64"):
            steps = workflow["jobs"][f"consume-runtime-{architecture}"]["steps"]
            node = next(index for index, step in enumerate(steps)
                        if step.get("uses", "").startswith("actions/setup-node@"))
            consumer = next(index for index, step in enumerate(steps)
                            if "test_python_runtime_wheel.ps1" in step.get("run", ""))
            self.assertLess(node, consumer)
            self.assertEqual(steps[node]["with"]["node-version"], 24)
        script = (ROOT / "eng" / "release" / "python" / "test_python_runtime_wheel.ps1").read_text(
            encoding="utf-8"
        )
        self.assertIn(r"venv\Lib\site-packages\dynwinrt", script)
        self.assertIn(r"bindings\js\scripts\check-ui-helper-imports.mjs", script)
        self.assertLess(script.index("check-ui-helper-imports.mjs"), script.index("$env:PATH ="))
        self.assertNotIn("maturin", script)
        self.assertNotIn("cargo", script)


class ArtifactTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="dynwinrt-ci-artifact-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.env = {**os.environ, "GITHUB_SHA": "1" * 40, "GITHUB_RUN_ID": "12345"}

    def invoke(self, mode, path, kind="js", arch="x64", *extra, ok=True):
        result = powershell(
            CI / "artifact.ps1", "-Mode", mode, "-Path", path, "-Kind", kind,
            "-Architecture", arch, *extra, env=self.env,
        )
        self.assertEqual(result.returncode == 0, ok, result.stdout + result.stderr)

    def payload(self, name, arch="x64", kind="js"):
        artifact = self.root / name
        payload = artifact / "payload"
        payload.mkdir(parents=True)
        native = payload / ("dynwinrt-codegen.exe" if kind == "codegen" else f"dynwinrt.win32-{arch}-msvc.node")
        image = bytearray(128)
        struct.pack_into("<H", image, 0, 0x5A4D)
        struct.pack_into("<I", image, 0x3C, 64)
        struct.pack_into("<IH", image, 64, 0x4550, 0x8664 if arch == "x64" else 0xAA64)
        native.write_bytes(image)
        if kind == "js":
            (payload / "index.js").write_text("same architecture-independent sidecar\n")
        return artifact

    def test_identity_hashes_architecture_and_missing_files_fail_closed(self):
        artifact = self.payload("js")
        self.invoke("Write", artifact)
        self.invoke("Verify", artifact)
        original = (artifact / "manifest.json").read_bytes()
        for key, value in (
            ("commit", "2" * 40), ("run", "other-run"), ("kind", "codegen"),
            ("version", "9.9.9"), ("target", "aarch64-pc-windows-msvc"),
            ("profile", "coverage"), ("features", "test-hooks"), ("pythonAbi", "cp313"),
        ):
            with self.subTest(key=key):
                manifest = json.loads(original)
                manifest[key] = value
                (artifact / "manifest.json").write_text(json.dumps(manifest))
                self.invoke("Verify", artifact, ok=False)
        (artifact / "manifest.json").write_bytes(original)
        sidecar = artifact / "payload" / "index.js"
        sidecar.write_text("tampered\n")
        self.invoke("Verify", artifact, ok=False)
        sidecar.unlink()
        self.invoke("Verify", artifact, ok=False)
        (artifact / "manifest.json").unlink()
        self.invoke("Verify", artifact, ok=False)
        self.invoke("Verify", self.root / "missing", ok=False)
        wrong_arch = self.payload("bad-architecture")
        shutil.copyfile(
            self.payload("arm64", arch="arm64") / "payload" / "dynwinrt.win32-arm64-msvc.node",
            wrong_arch / "payload" / "dynwinrt.win32-x64-msvc.node",
        )
        self.invoke("Write", wrong_arch, ok=False)

    def test_exact_python_wheel_and_codegen_contracts(self):
        python = self.root / "python"
        (python / "payload").mkdir(parents=True)
        version = next(
            line.split('"')[1] for line in (ROOT / "bindings" / "py" / "Cargo.toml").read_text().splitlines()
            if line.startswith("version = ")
        )
        wheel = python / "payload" / f"dynwinrt-{version}-cp312-cp312-win_amd64.whl"
        wheel.write_bytes(b"wheel fixture; pip performs wheel validation during consumption")
        args = ("-Profile", "dev", "-PythonAbi", "cp312")
        self.invoke("Write", python, "python", "x64", *args)
        self.invoke("Verify", python, "python", "x64", *args)
        wheel.rename(wheel.with_name(wheel.name.replace("cp312", "cp313")))
        self.invoke("Verify", python, "python", "x64", *args, ok=False)

        python_arm64 = self.root / "python-arm64"
        (python_arm64 / "payload").mkdir(parents=True)
        arm64_wheel = python_arm64 / "payload" / f"dynwinrt-{version}-cp312-cp312-win_arm64.whl"
        arm64_wheel.write_bytes(b"arm64 wheel fixture; pip performs wheel validation during consumption")
        arm64_args = ("-Profile", "release", "-PythonAbi", "cp312")
        self.invoke("Write", python_arm64, "python", "arm64", *arm64_args)
        self.invoke("Verify", python_arm64, "python", "arm64", *arm64_args)
        self.invoke("Verify", python_arm64, "python", "arm64", "-Profile", "dev", "-PythonAbi", "cp312", ok=False)
        self.invoke("Verify", python_arm64, "python", "x64", *arm64_args, ok=False)
        wrong_platform = self.root / "python-arm64-wrong-platform"
        (wrong_platform / "payload").mkdir(parents=True)
        (wrong_platform / "payload" / f"dynwinrt-{version}-cp312-cp312-win_amd64.whl").write_bytes(b"wrong platform")
        self.invoke("Write", wrong_platform, "python", "arm64", *arm64_args, ok=False)

        codegen = self.payload("codegen", kind="codegen")
        self.invoke("Write", codegen, "codegen")
        self.invoke("Verify", codegen, "codegen")

    def test_merge_requires_identical_sidecars_and_production_features(self):
        x64 = self.payload("x64")
        arm64 = self.payload("arm64", arch="arm64")
        for path, arch in ((x64, "x64"), (arm64, "arm64")):
            self.invoke("Write", path, arch=arch)
        output = self.root / "assembled"

        def merge(ok):
            result = powershell(
                CI / "merge-runtime-artifacts.ps1", "-X64", x64, "-Arm64", arm64,
                "-Output", output, env=self.env,
            )
            self.assertEqual(result.returncode == 0, ok, result.stdout + result.stderr)

        merge(True)
        self.assertEqual({file.name for file in output.iterdir()}, {
            "index.js", "dynwinrt.win32-x64-msvc.node", "dynwinrt.win32-arm64-msvc.node",
        })
        merge(False)
        shutil.rmtree(output)
        (arm64 / "payload" / "index.js").write_text("different, but correctly hashed\n")
        (arm64 / "manifest.json").unlink()
        self.invoke("Write", arm64, arch="arm64")
        merge(False)
        self.assertFalse(output.exists())
        (arm64 / "manifest.json").unlink()
        self.invoke("Write", arm64, "js", "arm64", "-Features", "test-hooks")
        merge(False)


if __name__ == "__main__":
    unittest.main()
