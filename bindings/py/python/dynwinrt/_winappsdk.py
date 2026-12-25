# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Configuration discovery for the explicit Windows App SDK initializer."""

from enum import IntFlag
import hashlib
from importlib import import_module as _import_module
import os
from pathlib import Path
import re
import sys
import sysconfig
from typing import TYPE_CHECKING, Literal, NamedTuple, Sequence

if TYPE_CHECKING:
    from importlib.metadata import EntryPoints

from dynwinrt import WinAppSDKContext

_native = _import_module("dynwinrt.dynwinrt")

_ENVIRONMENT = "WINAPPSDK_BOOTSTRAP_DLL_PATH"
_GROUP = "dynwinrt.winappsdk"
_DLL = "Microsoft.WindowsAppRuntime.Bootstrap.dll"
_MISSING = object()


def entry_points(*, group: str) -> "EntryPoints":
    # Defer importlib.metadata until discovery so importing dynwinrt never
    # eagerly imports socket/_socket (which triggers WSAStartup on CPython 3.11-3.12).
    from importlib.metadata import entry_points as _entry_points

    return _entry_points(group=group)


class _Configuration(NamedTuple):
    source: str
    root: Path
    major: int
    minor: int
    digests: tuple[tuple[str, str], ...]

    @property
    def identity(self) -> tuple[int, int, tuple[tuple[str, str], ...]]:
        return self.major, self.minor, self.digests


def _configuration(source: str, value: object) -> _Configuration:
    def invalid(reason: str) -> ValueError:
        return ValueError(f"Invalid Windows App SDK configuration from {source}: {reason}")

    if not isinstance(value, tuple) or len(value) != 2:
        raise invalid("provider must return (package_directory, configuration)")
    root, config = value
    if not isinstance(root, str) or not Path(root).is_absolute():
        raise invalid("package_directory must be an absolute path")
    if not isinstance(config, dict) or set(config) != {"schema_version", "major", "minor", "dlls"}:
        raise invalid("unexpected configuration fields")
    if type(config["schema_version"]) is not int or config["schema_version"] != 1:
        raise invalid("unsupported schema_version")
    for name in ("major", "minor"):
        number = config[name]
        if type(number) is not int or not 0 <= number <= 65535:
            raise invalid(f"{name} must be an integer between 0 and 65535")
    dlls = config["dlls"]
    if not isinstance(dlls, dict) or not dlls or not set(dlls) <= {"x64", "arm64"}:
        raise invalid("x64 and/or arm64 DLL digests are required")
    digests = []
    for architecture in sorted(dlls):
        digest = dlls[architecture]
        if not isinstance(digest, str) or not re.fullmatch("[0-9a-f]{64}", digest):
            raise invalid(f"invalid {architecture} SHA-256 digest")
        digests.append((architecture, digest))
    return _Configuration(
        source, Path(root), config["major"], config["minor"], tuple(digests)
    )


def _discover() -> _Configuration:
    configurations = []
    for provider in sorted(entry_points(group=_GROUP), key=lambda item: (item.name, item.value)):
        distribution = provider.dist
        source = (
            f"{distribution.metadata['Name']}=={distribution.version} ({provider.value})"
            if distribution is not None
            else f"{provider.name} ({provider.value})"
        )
        get_config = provider.load()
        if not callable(get_config):
            raise TypeError(f"Windows App SDK configuration provider {source} is not callable")
        configurations.append(_configuration(source, get_config()))
    if not configurations:
        raise RuntimeError(
            "No generated Windows App SDK configuration is installed. Install the generated "
            "bindings package (ordinary or editable), or pass major, minor and "
            "bootstrap_dll_path explicitly to init_winappsdk()."
        )
    first = configurations[0]
    if any(item.identity != first.identity for item in configurations[1:]):
        sources = "; ".join(
            f"{item.source}: {item.major}.{item.minor}" for item in configurations
        )
        raise RuntimeError(
            f"Conflicting generated Windows App SDK configurations: {sources}. "
            "Use one consistent SDK bundle or pass explicit initialization arguments."
        )
    return first


def _explicit_path(value: str | os.PathLike[str]) -> str:
    path = os.fspath(value)
    if not isinstance(path, str) or not path.strip() or "\0" in path:
        raise ValueError("Windows App SDK bootstrap_dll_path must be a nonempty path without NUL")
    resolved = Path(path).resolve()
    if not resolved.is_file():
        raise FileNotFoundError(f"Windows App SDK bootstrap DLL not found: {resolved}")
    return str(resolved)


def _host_architecture() -> str:
    platform = sysconfig.get_platform().lower().replace("_", "-")
    architecture = {"win-amd64": "x64", "win-arm64": "arm64"}.get(platform)
    if architecture is None:
        raise RuntimeError(
            f"Unsupported Python platform {platform!r} for Windows App SDK; "
            "use Windows x64 or ARM64 Python."
        )
    return architecture


_SDK_VERSION = re.compile(
    r"(?:microsoft\.windowsappsdk(?:\.[a-z][\w-]*)*\.)?"
    r"(\d+)\.(\d+)\.(\d+)(?:\.(\d+))?"
    r"(?:-([a-z0-9-]+(?:\.[a-z0-9-]+)*))?(?:\+[a-z0-9-]+(?:\.[a-z0-9-]+)*)?",
    re.IGNORECASE | re.ASCII,
)


def _version_key(match: re.Match[str]) -> tuple[tuple[int, ...], bool, list[tuple[int, int | str]]]:
    numbers = tuple(int(value or 0) for value in match.groups()[:4])
    tag = match[5]
    identifiers: list[tuple[int, int | str]] = [
        (0, int(part)) if part.isdigit() else (1, part) for part in tag.split(".")
    ] if tag else []
    return numbers, not tag, identifiers


def _directories(root: Path) -> list[Path]:
    try:
        return sorted((p for p in root.iterdir() if p.is_dir()), key=lambda p: p.name)
    except (FileNotFoundError, NotADirectoryError, PermissionError):
        return []


def find_winappsdk_bootstrap_dll(
    *,
    major: int | None = None,
    minor: int | None = None,
    arch: Literal["x64", "arm64"] | None = None,
    search_roots: Sequence[str | os.PathLike[str]] = (),
) -> str | None:
    """Locate a candidate without loading it; filters require a versioned path."""
    architecture = _host_architecture() if arch is None else arch
    if architecture not in ("x64", "arm64"):
        raise ValueError("arch must be x64 or arm64")
    for number in (major, minor):
        if number is not None and (type(number) is not int or not 0 <= number <= 65535):
            raise ValueError("major and minor must be integers between 0 and 65535")
    if isinstance(search_roots, (str, bytes)):
        raise TypeError("search_roots must be a sequence of paths")
    roots = [os.fspath(root) for root in search_roots]
    if any(not root.strip() or "\0" in root for root in roots):
        raise ValueError("search_roots must contain nonempty paths without NUL")

    native = Path("runtimes", f"win-{architecture}", "native", _DLL)

    def candidate(file: Path) -> str | None:
        if not file.is_file():
            return None
        parent = file.absolute().parent
        target = parent.parent.name if parent.name.lower() == "native" else parent.name
        match = re.fullmatch(r"(?:win-)?(x64|arm64|x86|arm)", target, re.I)
        if match and match[1].lower() != architecture:
            return None
        if major is not None or minor is not None:
            if not file.absolute().match(str(native)):
                return None
            package = parent.parents[2]
            if not any(
                name.lower().startswith("microsoft.windowsappsdk")
                for name in (package.name, package.parent.name)
            ):
                return None
            version = _SDK_VERSION.fullmatch(package.name)
            if not version or (major is not None and int(version[1]) != major) or (
                minor is not None and int(version[2]) != minor
            ):
                return None
        return str(file.resolve())

    def packages(*caches: Path) -> str | None:
        best = None
        result = None
        for cache in caches:
            for package in _directories(cache):
                if not package.name.lower().startswith("microsoft.windowsappsdk"):
                    continue
                # winapp can restore <id>.<version> rather than NuGet's <id>/<version>.
                versions = [package] if _SDK_VERSION.fullmatch(package.name) else _directories(package)
                for directory in versions:
                    version = _SDK_VERSION.fullmatch(directory.name)
                    if version is None:
                        continue
                    key = _version_key(version)
                    if best is None or key > best:
                        if path := candidate(directory / native):
                            best, result = key, path
        return result

    override = os.environ.get(_ENVIRONMENT)
    if override and (path := candidate(Path(override))):
        return path
    for value in roots:
        root = Path(value)
        path = (
            (candidate(root) if root.name.lower() == _DLL.lower() else None)
            or candidate(root / _DLL)
            or candidate(root / ".winapp" / "bin" / architecture / _DLL)
            or packages(root / ".winapp" / "packages")
            or candidate(root / native)
            or packages(root)
        )
        if path:
            return path
    executable = Path(sys.executable).parent
    app = Path(sys.argv[0]).absolute().parent if sys.argv and sys.argv[0] else executable
    for root in dict.fromkeys((Path.cwd(), app, executable)):
        path = candidate(root / ".winapp" / "bin" / architecture / _DLL) or packages(root / ".winapp" / "packages")
        if path:
            return path
    if path := candidate(executable / _DLL):
        return path
    nuget = os.environ.get("NUGET_PACKAGES")
    try:
        home = Path.home()
    except RuntimeError:
        return packages(Path(nuget)) if nuget else None
    return packages(home / ".winapp" / "packages", Path(nuget) if nuget else home / ".nuget" / "packages")


def _resource_path(config: _Configuration) -> str:
    architecture = _host_architecture()
    expected = dict(config.digests).get(architecture)
    if expected is None:
        raise RuntimeError(
            f"Windows App SDK configuration from {config.source} has no {architecture} DLL. "
            "Install or generate bindings for the running interpreter architecture."
        )
    path = config.root / "_native" / "winappsdk" / architecture / _DLL
    if not path.is_file():
        meipass = getattr(sys, "_MEIPASS", None)
        if meipass is not None:
            frozen_path = (
                Path(meipass)
                / config.root.name
                / "_native"
                / "winappsdk"
                / architecture
                / _DLL
            )
            if frozen_path.is_file():
                path = frozen_path
    try:
        data = path.read_bytes()
    except FileNotFoundError as error:
        raise FileNotFoundError(
            f"Generated Windows App SDK bootstrap DLL is missing: {path} ({config.source}). "
            "Reinstall the complete generated bindings package."
        ) from error
    digest = hashlib.sha256(data).hexdigest()
    if digest != expected:
        raise ValueError(
            f"Windows App SDK bootstrap DLL digest mismatch: {path} ({config.source}). "
            "Reinstall the complete generated bindings package."
        )
    return str(path.resolve())


class WinAppSDKInitializeOptions(IntFlag):
    """Option flags for ``MddBootstrapInitialize2``."""

    NONE = 0x0000
    ON_ERROR_DEBUG_BREAK = 0x0001
    ON_ERROR_DEBUG_BREAK_IF_DEBUGGER_ATTACHED = 0x0002
    ON_ERROR_FAIL_FAST = 0x0004
    ON_NO_MATCH_SHOW_UI = 0x0008
    ON_PACKAGE_IDENTITY_NOOP = 0x0010


def init_winappsdk(
    major=_MISSING,
    minor=_MISSING,
    *,
    version_tag: str | None = None,
    min_version: int | str | tuple[int, int, int, int] | None = None,
    options: int = 0,
    bootstrap_dll_path: str | os.PathLike[str] | None = None,
) -> WinAppSDKContext:
    """Initialize explicitly, or discover a consistent installed generated SDK bundle.

    This does not initialize COM or install the Runtime. Bare calls keep the
    runtime active even if the returned ``WinAppSDKContext`` is discarded; use
    ``with init_winappsdk(...) as ctx:`` or ``ctx.shutdown()`` /
    ``shutdown_winappsdk()`` for explicit shutdown.
    Matching calls share Bootstrap but have independent leases. Conflicting
    settings raise ValueError until shutdown_winappsdk() ends all leases.
    Two-version calls without a path reuse the active DLL selection.
    """
    if not isinstance(options, int) or isinstance(options, bool):
        raise TypeError(
            "options must be an integer or WinAppSDKInitializeOptions flag, not "
            f"{type(options).__name__}"
        )
    extra: dict[str, object] = {}
    if version_tag is not None:
        extra["version_tag"] = version_tag
    if min_version is not None:
        extra["min_version"] = min_version
    if options != 0:
        extra["options"] = options

    if major is not _MISSING or minor is not _MISSING:
        if major is _MISSING or minor is _MISSING:
            raise TypeError("init_winappsdk() requires both major and minor, or neither")
        if bootstrap_dll_path is None:
            return _native.init_winappsdk(major, minor, **extra)
        return _native.init_winappsdk(
            major, minor, bootstrap_dll_path=_explicit_path(bootstrap_dll_path), **extra
        )

    config = _discover()
    override = (
        bootstrap_dll_path
        if bootstrap_dll_path is not None
        else os.environ.get(_ENVIRONMENT)
    )
    path = _explicit_path(override) if override is not None else _resource_path(config)
    return _native.init_winappsdk(config.major, config.minor, bootstrap_dll_path=path, **extra)
