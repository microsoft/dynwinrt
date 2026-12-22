# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

from importlib.resources import files
from pathlib import Path


def test_agent_context_matches_repository():
    root = Path(__file__).resolve().parents[3]
    docs = root / "docs" / "agent-context"
    package = root / "bindings" / "py" / "python" / "dynwinrt" / "_agent_context"
    resources = files("dynwinrt._agent_context")
    paths = {
        "llms.txt",
        "skills/dynwinrt/SKILL.md",
        "skills/dynwinrt/references/winrt.md",
        "skills/dynwinrt/references/com.md",
        "skills/dynwinrt/references/win32.md",
        "skills/dynwinrt/references/errors.md",
        "skills/dynwinrt/references/desktop-agent.md",
    }
    for directory in (docs, package):
        assert {
            path.relative_to(directory).as_posix()
            for path in directory.rglob("*")
            if path.suffix in {".md", ".txt"}
        } == paths
    for path in sorted(paths):
        expected = (docs / path).read_bytes()
        assert (package / path).read_bytes() == expected, path
        assert resources.joinpath(*path.split("/")).read_bytes() == expected, path
