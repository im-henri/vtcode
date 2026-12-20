#!/usr/bin/env python3
"""Local checks and portable releases. Python 3.11+; Linux releases use containers."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
import zipfile

import linux_abi
import linux_release


ROOT = Path(__file__).resolve().parents[1]
TARGETS = {"win32": "x86_64-pc-windows-msvc", "linux": "x86_64-unknown-linux-gnu"}
ACP_FILTERS = ("acp_chat_sdk_", "close_agent_sdk", "agent_settings_official_echo", "chat_files_official_sdk")


class Failure(Exception):
    pass


# The updater downloads this file name (src/update/manifest.rs).
UPDATE_FILE = "vtcode-update.json"
MODEL_FILE = "vtcomplete_inline_model.bin"
MAX_MODEL_BYTES = 256 * 1024 * 1024
# Only exists in builds that accept a test update server (src/update/source.rs).
UPDATE_TEST_MARKER = b"VTCODE_UPDATE_TEST_SERVER"


def configure_output():
    # PowerShell redirects can otherwise leave Python using the Windows ANSI code page.
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8", errors="replace")


def run(args, *, env=None, cwd=ROOT, capture=False, log=None, lines=None):
    """Run a command. With log, also copy its output there and, with lines, collect it."""
    args = [str(arg) for arg in args]
    print("+ " + shlex.join(args), flush=True)
    started = time.monotonic()
    try:
        if log is None:
            result = subprocess.run(args, cwd=cwd, env=env, text=True,
                                    encoding="utf-8", errors="replace", capture_output=capture)
            if result.returncode and capture:
                print(result.stdout, file=sys.stderr)
                print(result.stderr, file=sys.stderr)
            result.check_returncode()
            return result.stdout.strip() if capture else None
        with subprocess.Popen(args, cwd=cwd, env=env, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace") as process:
            for line in process.stdout:
                print(line, end="", flush=True)
                log.write(line)
                if lines is not None:
                    lines.append(line)
            if process.wait():
                raise subprocess.CalledProcessError(process.returncode, args)
    finally:
        # Slow steps are easy to spot in the log without measuring separately.
        seconds = time.monotonic() - started
        if seconds >= 10:
            print(f"  ({args[0]} took {int(seconds // 60)}m{int(seconds % 60):02d}s)", flush=True)


def digest(stream):
    return hashlib.file_digest(stream, "sha256").hexdigest()


def file_digest(path):
    with path.open("rb") as stream:
        return digest(stream)


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")


# Names a snapshot that linux-release writes beside an exact copy of the sources.
# The copy has no Git data: Git through the WSL mount of a Windows checkout took
# minutes for every check.
SOURCE_SNAPSHOT_ENV = "VTCODE_SOURCE_SNAPSHOT"


def source_files():
    """Tracked and unignored untracked files, the set that the fingerprint covers."""
    paths = subprocess.check_output(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"], cwd=ROOT
    ).split(b"\0")
    return [os.fsdecode(name) for name in sorted(set(paths) - {b""})]


def source_fingerprint(names):
    fingerprint = hashlib.sha256()
    for name in sorted(os.fsencode(name) for name in names):
        path = ROOT / os.fsdecode(name)
        fingerprint.update(name + b"\0")
        fingerprint.update((file_digest(path) if path.is_file() else "missing").encode() + b"\0")
    return fingerprint.hexdigest()


def source_state():
    snapshot = os.environ.get(SOURCE_SNAPSHOT_ENV)
    if snapshot:
        recorded = json.loads(Path(snapshot).read_text(encoding="utf-8"))
        state = {key: recorded[key] for key in source_state_keys()}
        # Hash the copy itself, so it can only stand for the checkout it came from.
        if source_fingerprint(recorded["files"]) != state["sourceFingerprint"]:
            raise Failure("The source copy differs from the checkout it was made from.")
        return state
    revision = run(["git", "rev-parse", "HEAD"], capture=True)
    dirty = bool(run(["git", "status", "--porcelain", "--untracked-files=all"], capture=True))
    return {"sourceRevision": revision, "sourceDirty": dirty, "sourceFingerprint": source_fingerprint(source_files())}


def source_snapshot():
    """State, file list and Unix modes for an exact copy of this checkout."""
    state = source_state()
    names = source_files()
    modes = {}
    for entry in subprocess.check_output(["git", "ls-files", "--stage", "-z"], cwd=ROOT).split(b"\0"):
        if entry:
            info, name = entry.split(b"\t", 1)
            modes[os.fsdecode(name)] = 0o755 if info.startswith(b"100755") else 0o644
    return {**state, "files": names, "modes": {name: modes.get(name, 0o644) for name in names}}


def check_release_tag(version, state):
    tag = subprocess.run(["git", "rev-parse", "--verify", f"refs/tags/v{version}^{{commit}}"],
                         cwd=ROOT, capture_output=True, text=True)
    if tag.returncode == 0 and tag.stdout.strip() != state["sourceRevision"]:
        raise Failure(f"v{version} already points to another commit. Bump Cargo.toml and Cargo.lock first.")


def environment(glibc=None):
    env = os.environ.copy()
    env.setdefault("CARGO_BUILD_JOBS", linux_release.DEFAULT_JOBS)
    env.setdefault("RUST_TEST_THREADS", linux_release.DEFAULT_JOBS)
    env.update(PYTHONUTF8="1", PYTHONIOENCODING="utf-8")
    # A WSL checkout can share sources with Windows without sharing native objects.
    if sys.platform == "linux":
        env.setdefault("CARGO_TARGET_DIR", str(ROOT / "target" / "local-linux"))
    env.pop("VTCODE_GLIBC_BASELINE", None)
    if glibc:
        if sys.platform != "linux":
            raise Failure("--glibc is only valid for native Linux checks and releases.")
        actual = run(["getconf", "GNU_LIBC_VERSION"], capture=True)
        if actual != f"glibc {glibc}":
            raise Failure(f"Requested glibc {glibc}, but this environment has {actual}. Use linux-release.")
        env["VTCODE_GLIBC_BASELINE"] = glibc
        env["CARGO_TARGET_DIR"] = str(Path(env["CARGO_TARGET_DIR"]) / f"glibc-{glibc}")
        env.update(LIBGIT2_NO_PKG_CONFIG="1", LIBZ_SYS_STATIC="1", PCRE2_SYS_STATIC="1")
    return env


def python_path(env=None):
    env = os.environ if env is None else env
    override = env.get("VTCODE_ACP_TEST_PYTHON")
    if override:
        # Resolving a Unix venv's python symlink would select the base interpreter
        # and lose the packages installed in that venv.
        return Path(override).expanduser().absolute()
    folder = ROOT / ".venv" / f"local-ci-{sys.platform}"
    if env.get("VTCODE_GLIBC_BASELINE"):
        folder = folder.with_name(f"{folder.name}-glibc-{env['VTCODE_GLIBC_BASELINE']}")
    return folder / ("Scripts/python.exe" if sys.platform == "win32" else "bin/python")


def setup(glibc=None):
    env = environment(glibc)
    channel = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
    installed = run(["rustup", "toolchain", "list"], capture=True)
    components = ["clippy", "rustfmt", "rust-analyzer", "rust-src"]
    if not any(line.startswith(channel + "-") for line in installed.splitlines()):
        run(["rustup", "toolchain", "install", channel, "--profile", "minimal",
             *[arg for component in components for arg in ("--component", component)]])
    else:
        installed_components = run(["rustup", "component", "list", "--installed"], capture=True)
        missing = [name for name in components if not any(
            line == name or line.startswith(name + "-") for line in installed_components.splitlines())]
        if missing:
            run(["rustup", "component", "add", *missing])
    python = python_path(env)
    if not python.is_file():
        if os.environ.get("VTCODE_ACP_TEST_PYTHON"):
            raise Failure(f"VTCODE_ACP_TEST_PYTHON does not exist: {python}")
        run([sys.executable, "-m", "venv", python.parent.parent])
    run([python, "-m", "pip", "install", "-r", ROOT / "tests/fixtures/requirements.txt"], env=env)
    print("Setup complete. Run: python scripts/local.py test")


def context(glibc=None):
    if sys.platform not in TARGETS:
        raise Failure("Use native x86_64 Windows (MSVC) or Linux (including WSL).")
    env = environment(glibc)
    rustc = run(["rustc", "-vV"], env=env, capture=True)
    target = re.search(r"(?m)^host: (.+)$", rustc).group(1)
    if target != TARGETS[sys.platform] or env.get("CARGO_BUILD_TARGET", target) != target:
        raise Failure(f"Build natively for {TARGETS[sys.platform]}; detected {target}.")
    metadata = json.loads(run(["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"], env=env, capture=True))
    package = next(package for package in metadata["packages"] if package["name"] == "vtcode")
    return env, target, package["version"], Path(metadata["target_directory"]), rustc


def check_commands(target, *, lint=True, rerun=True):
    """The checks. Releases leave out lint: it changes nothing that ships, takes two
    more compiles of the whole program, and runs in CI and `local.py test`."""
    commands = [
        ["python", "-m", "unittest", "discover", "-s", "scripts/tests"],
        ["cargo", "test", "--locked"] + (["--no-fail-fast"] if rerun else []),
        ["cargo", "test", "--manifest-path", "extension-api/Cargo.toml"],
        *([["cargo", "clippy", "--locked", "--all-targets"]] if lint else []),
        ["cargo", "test", "--locked", "--test", "acp_integration", "--", "--ignored", "--test-threads=1"],
    ]
    commands.extend(["cargo", "test", "--locked", "--bin", "vtcode", name,
                     "--", "--ignored", "--test-threads=1"] for name in ACP_FILTERS)
    if target == TARGETS["linux"]:
        commands.append(["cargo", "test", "--locked", "--bin", "vtcode",
                         "rust_analyzer_linux_feature_round_trip", "--", "--ignored", "--test-threads=1"])
    return commands


def check_python(env):
    python = python_path(env)
    if not python.is_file():
        raise Failure("ACP test Python is missing. Run: python scripts/local.py setup")
    code = ("import importlib.metadata as m, json; "
            "print(json.dumps({d.metadata['Name'].lower().replace('_', '-'): d.version for d in m.distributions()}))")
    installed = json.loads(run([python, "-c", code], env=env, capture=True))
    for line in (ROOT / "tests/fixtures/requirements.txt").read_text().splitlines():
        if line.strip() and not line.startswith("#"):
            name, version = line.split("==")
            if installed.get(name) != version:
                raise Failure(f"ACP tests require {line}. Run: python scripts/local.py setup")
    env["VTCODE_ACP_TEST_PYTHON"] = str(python)


# A timing-sensitive test can fail under the load of the whole suite for
# reasons unrelated to the change. Failed tests are rerun together, as in the
# suite; those that fail again run one at a time on a single thread, so nothing
# else slows them down. This costs seconds instead of repeating the suite.
MAX_RERUN_TESTS = 50
MAX_ALONE_TESTS = 10


def failed_names(lines):
    """Names from one libtest run's failure summary, or None if it has no result line."""
    names, in_summary, finished = [], False, False
    for line in lines:
        line = line.rstrip("\r\n")
        if line == "failures:":
            # The second such heading lists the names; the first one, their output.
            names, in_summary = [], True
        elif in_summary and re.fullmatch(r"    \S+", line):
            names.append(line.strip())
        elif line.startswith("test result: "):
            finished, in_summary = True, False
    return names if finished else None


def failed_tests(lines):
    """(test program, test name) for every failure, or None if any can't be rerun."""
    failures, program, output = [], None, []
    programs = results = 0

    def finish():
        names = failed_names(output)
        if names:
            # Doc tests have no program of their own to rerun.
            if program is None:
                return False
            failures.extend((program, name) for name in names)
        return True

    for line in lines:
        running = re.match(r"\s+Running .* \((.+)\)\r?$", line)
        if running or re.match(r"\s+Doc-tests ", line):
            if not finish():
                return None
            programs += 1
            program, output = (Path(running.group(1)) if running else None), []
            continue
        output.append(line)
        if line.startswith("test result: "):
            results += 1
            if line.startswith("test result: FAILED") and not failed_names(output):
                return None
    if not finish():
        return None
    # A program that crashed has no result line, and its tests were never reported.
    if programs != results or not failures:
        return None
    return failures


def rerun_failures(command, lines, env, log):
    """Rerun failed tests: together first, then those failing again alone.

    Returns {"rerun": names, "passedAlone": names}, or None if the failure stands."""
    failures = failed_tests(lines)
    if command[:2] != ["cargo", "test"] or not failures or len(failures) > MAX_RERUN_TESTS:
        return None
    options = command[command.index("--") + 1:] if "--" in command else []
    groups = {}
    for program, name in failures:
        groups.setdefault(program, []).append(name)
    again = []
    for program, names in groups.items():
        print(f"Rerunning {len(names)} failed test(s) together, as in the suite.", flush=True)
        output = []
        try:
            run([ROOT / program, "--exact", *names, *options], env=env, log=log, lines=output)
        except subprocess.CalledProcessError:
            failed = failed_names(output)
            if not failed:
                return None
            again.extend((program, name) for name in failed)
    if len(again) > MAX_ALONE_TESTS:
        return None
    alone = [option for option in options if not option.startswith("--test-threads")]
    for program, name in again:
        print(f"Rerunning {name} alone on one thread.", flush=True)
        try:
            run([ROOT / program, "--exact", name, "--test-threads=1", *alone], env=env, log=log)
        except subprocess.CalledProcessError:
            return None
    return {"rerun": [name for _, name in failures], "passedAlone": [name for _, name in again]}


def test(ctx, state=None, lint=True):
    """Run every check. A caller that passes state checks the sources again itself."""
    env, target, _, build, rustc = ctx
    check_python(env)
    report_dir = build / "local-ci" / target
    report_dir.mkdir(parents=True, exist_ok=True)
    report_path = report_dir / "validation.json"
    report_path.unlink(missing_ok=True)
    recheck = state is None
    state = source_state() if recheck else state
    report = {"formatVersion": 1, "target": target, "rustc": rustc, **state, "passed": False, "checks": []}
    if env.get("VTCODE_GLIBC_BASELINE"):
        report["glibcBaseline"] = env["VTCODE_GLIBC_BASELINE"]
    write_json(report_path, report)
    with (report_dir / "test.log").open("w", encoding="utf-8") as log:
        for command in check_commands(target, lint=lint):
            started = time.monotonic()
            executable_command = [sys.executable, *command[1:]] if command[0] == "python" else command
            lines, reruns = [], {}
            try:
                run(executable_command, env=env, log=log, lines=lines)
            except subprocess.CalledProcessError:
                reruns = rerun_failures(command, lines, env, log)
                if reruns is None:
                    raise
            check = {"command": command, "exitCode": 0, "seconds": round(time.monotonic() - started, 2)}
            # Record every rerun, so the release notes can name them.
            check.update({key: names for key, names in reruns.items() if names})
            report["checks"].append(check)
            write_json(report_path, report)
    if recheck and source_state() != state:
        raise Failure("Sources changed during testing. Run the checks again.")
    report["passed"] = True
    write_json(report_path, report)
    print(f"All checks passed. Report: {report_path}")
    return report


def reuse_tests(ctx):
    env, target, _, build, rustc = ctx
    check_python(env)
    path = build / "local-ci" / target / "validation.json"
    if not path.is_file():
        raise Failure("No test report. Run test first, or release without --reuse-tests.")
    report = json.loads(path.read_text(encoding="utf-8"))
    if (not report.get("passed") or report.get("target") != target or report.get("rustc") != rustc
            or report.get("glibcBaseline") != env.get("VTCODE_GLIBC_BASELINE")
            or any(report.get(key) != value for key, value in source_state().items())
            or not recorded_checks_match(report, target)
            or any(check.get("exitCode") != 0 for check in report["checks"])):
        raise Failure("Test report is stale or incomplete. Run test again, or omit --reuse-tests.")
    return report


def release_environment(env):
    env = env.copy()
    mappings = [(str(Path.home()), "/build/user"), (str(ROOT), "/build/vtcode")]
    flags = (env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f") if env.get("CARGO_ENCODED_RUSTFLAGS")
             else env.get("RUSTFLAGS", "").split())
    native = ["/experimental:deterministic"] if sys.platform == "win32" else []
    for directory, replacement in mappings:
        for prefix in dict.fromkeys((directory, directory.replace("\\", "/"))):
            flags.append(f"--remap-path-prefix={prefix}={replacement}")
            native.append(f"/pathmap:{prefix}={replacement}" if sys.platform == "win32"
                          else f"-ffile-prefix-map={prefix}={replacement}")
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)
    env["CC_SHELL_ESCAPED_FLAGS"] = "1"
    target = TARGETS[sys.platform].replace("-", "_")
    for name in ("CFLAGS", "CXXFLAGS"):
        key = f"{name}_{target}"
        env[key] = " ".join(filter(None, [env.get(key, env.get(name, "")), shlex.join(native)]))
    return env


def copy_assets(package):
    for asset in ("grammars", "themes"):
        for source in sorted((ROOT / asset).rglob("*")):
            relative = source.relative_to(ROOT)
            if any(part in (".cache", "__pycache__", ".DS_Store") for part in relative.parts):
                continue
            if source.is_file():
                destination = package / relative
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(source, destination)
    for relative in ("README.md", "LICENSE", "THIRD_PARTY_NOTICES.md", "vendor/crossterm/LICENSE"):
        destination = package / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / relative, destination)


def model_asset(path):
    if not path.is_file():
        raise Failure(f"Missing VTComplete model asset: {path.name}")
    size = path.stat().st_size
    if not 1 <= size <= MAX_MODEL_BYTES:
        raise Failure("Unexpected VTComplete model size.")
    return {"size": size, "sha256": file_digest(path)}


def bundled_grammar_paths(data):
    try:
        index = json.loads(data)
        grammars = index["grammars"]
        if index["version"] != 1 or not isinstance(grammars, dict) or not grammars:
            raise ValueError("invalid catalog")
        if any(not isinstance(name, str) or not name or "/" in name or "\\" in name
               or name in (".", "..") for name in grammars):
            raise ValueError("invalid grammar name")
        return {f"grammars/bundled/{name}.json" for name in grammars}
    except (KeyError, TypeError, ValueError) as error:
        raise Failure("Missing or invalid bundled grammar catalog.") from error


def check_payload(package, binary):
    if len(list((package / "grammars").rglob("*.tmLanguage.json"))) < 3:
        raise Failure("Missing shipped grammars.")
    if not list((package / "themes").glob("*.json")):
        raise Failure("Missing shipped themes.")
    try:
        bundled = bundled_grammar_paths((package / "grammars/bundled/index.json").read_bytes())
    except OSError as error:
        raise Failure("Missing bundled grammar catalog.") from error
    if any(not (package / name).is_file() or (package / name).stat().st_size == 0 for name in bundled):
        raise Failure("Missing bundled grammar source.")
    for relative in (binary, "grammars/.cache/textmate-registry.json.gz", "grammars/.cache/source.fingerprint"):
        data = (package / relative).read_bytes()
        if not data:
            raise Failure(f"Empty payload: {relative}")
        if UPDATE_TEST_MARKER in data:
            raise Failure(f"{relative} was built with the update-test feature.")
        for directory in (str(ROOT), str(Path.home())):
            for prefix in (directory, directory.replace("\\", "/")):
                for encoding in ("utf-8", "utf-16-le"):
                    if prefix.encode(encoding) in data:
                        raise Failure(f"Build-machine path in {relative}.")


def verify_archive(archive, *, allow_preview=False, allow_untested=False):
    checksum = Path(str(archive) + ".sha256").read_text(encoding="utf-8").strip()
    if checksum != f"{file_digest(archive)}  {archive.name}":
        raise Failure(f"Archive checksum mismatch: {archive.name}")
    if archive.suffix == ".zip":
        container = zipfile.ZipFile(archive)
        members = [(entry.filename, entry.file_size, entry.external_attr >> 16, entry)
                   for entry in container.infolist() if not entry.is_dir()]
        open_member = container.open
    else:
        container = tarfile.open(archive, "r:gz")
        members = []
        for entry in container.getmembers():
            if not entry.isfile() and not entry.isdir():
                container.close()
                raise Failure(f"Unsupported archive entry: {entry.name}")
            if entry.isfile():
                members.append((entry.name, entry.size, entry.mode, entry))
        open_member = container.extractfile
    with container:
        names = [name for name, _, _, _ in members]
        if any(PurePosixPath(name).name.casefold() == MODEL_FILE for name in names):
            raise Failure("VTComplete weights must be published beside the archive.")
        if len(names) != len(set(names)):
            raise Failure("Duplicate archive paths.")
        roots = {PurePosixPath(name).parts[0] for name in names}
        if len(roots) != 1 or any(".." in PurePosixPath(name).parts or "\\" in name
                                  or PurePosixPath(name).is_absolute() for name in names):
            raise Failure("Unsafe archive paths.")
        root = roots.pop()
        entries = {name.removeprefix(root + "/"): (size, mode, entry) for name, size, mode, entry in members}
        with open_member(entries["manifest.json"][2]) as stream:
            manifest = json.load(stream)
        target, version = manifest["target"], manifest["version"]
        if target not in TARGETS.values():
            raise Failure("Unsupported release target.")
        baseline = manifest.get("glibcBaseline")
        format_version = manifest.get("formatVersion")
        if target == TARGETS["linux"] and format_version in (2, 3):
            # Format 2 archives named the glibc variant. They can still be verified individually.
            supported = linux_abi.VERIFIABLE_BASELINES if format_version == 2 else (linux_abi.BASELINE,)
            if baseline not in supported:
                raise Failure("Missing or unsupported Linux glibc baseline.")
        elif baseline is not None:
            raise Failure("Unexpected glibc baseline in release manifest.")
        expected_root = archive_name(version, update_package_target(manifest))
        extension = ".zip" if target == TARGETS["win32"] else ".tar.gz"
        if root != expected_root or archive.name != expected_root + extension:
            raise Failure("Archive name does not match its manifest.")
        if (format_version not in (1, 2, 3) or manifest.get("product") != "VTCode"
                or manifest.get("portable") is not True or manifest.get("tag") != f"v{version}"
                or not re.fullmatch(r"[0-9a-f]{40}", manifest.get("sourceRevision", ""))
                or not re.fullmatch(r"[0-9a-f]{64}", manifest.get("sourceFingerprint", ""))):
            raise Failure("Invalid release manifest.")
        if not allow_preview and (manifest.get("preview") is not False or manifest.get("sourceDirty") is not False):
            raise Failure("Preview or uncommitted source: rebuild from a clean commit for publication.")
        files = {file["path"]: file for file in manifest["files"]}
        if len(files) != len(manifest["files"]) or set(entries) != set(files) | {"manifest.json"}:
            raise Failure("Archive payload does not match its manifest.")
        for name, file in files.items():
            size, _, entry = entries[name]
            with open_member(entry) as stream:
                if size != file["size"] or digest(stream) != file["sha256"]:
                    raise Failure(f"Archive payload mismatch: {name}")
        binary = "vtcode.exe" if target == TARGETS["win32"] else "vtcode"
        required = {binary, "settings.json", "validation.json", "LICENSE", "README.md",
                    "THIRD_PARTY_NOTICES.md", "vendor/crossterm/LICENSE",
                    "grammars/.cache/textmate-registry.json.gz", "grammars/.cache/source.fingerprint",
                    "grammars/bundled/index.json"}
        if (manifest.get("binary") != binary or not required <= set(files)
                or any(files[name]["size"] == 0 for name in required)
                or sum(name.startswith("grammars/") and name.endswith(".tmLanguage.json") for name in files) < 3
                or not any(name.startswith("themes/") and name.endswith(".json") for name in files)):
            raise Failure("Incomplete portable payload.")
        with open_member(entries["grammars/bundled/index.json"][2]) as stream:
            bundled = bundled_grammar_paths(stream.read())
        if not bundled <= set(files) or any(files[name]["size"] == 0 for name in bundled):
            raise Failure("Missing bundled grammar source.")
        if target == TARGETS["linux"] and not entries[binary][1] & 0o111:
            raise Failure("Linux binary is not executable.")
        if baseline:
            with open_member(entries[binary][2]) as stream:
                try:
                    abi = linux_abi.verify(stream.read(), baseline)
                except ValueError as error:
                    raise Failure(str(error)) from error
            if manifest.get("linuxAbi") != abi:
                raise Failure("Linux ABI manifest does not match the executable.")
        with open_member(entries["validation.json"][2]) as stream:
            report = json.load(stream)
        identity_matches = (report.get("target") == target and report.get("glibcBaseline") == baseline
                            and all(report.get(key) == manifest.get(key) for key in source_state_keys()))
        if manifest.get("testsSkipped") is True or report.get("testsSkipped") is True:
            allowed = allow_preview if manifest.get("preview") is True else allow_untested
            validation_matches = (allowed
                                  and manifest.get("testsSkipped") is True and report.get("testsSkipped") is True
                                  and report.get("passed") is False and report.get("checks") == [])
        else:
            validation_matches = (manifest.get("testsSkipped", False) is False
                                  and report.get("testsSkipped", False) is False and report.get("passed") is True
                                  and recorded_checks_match(report, target)
                                  and all(check.get("exitCode") == 0 for check in report["checks"]))
        if not identity_matches or not validation_matches:
            raise Failure("Missing or inconsistent validation report.")
    print(f"Verified: {archive}")
    return manifest


def recorded_checks_match(report, target):
    commands = [check.get("command") for check in report.get("checks", [])]
    # v0.24.0 and older releases also ran clippy; v0.23.0 and older had no reruns.
    accepted = (check_commands(target, lint=False), check_commands(target), check_commands(target, rerun=False))
    return commands in accepted


def source_state_keys():
    return ("sourceRevision", "sourceDirty", "sourceFingerprint")


def archive_name(version, package_target):
    return f"vtcode-{version}-{package_target}-portable"


def resolve_output_dir(output_dir=None):
    output = Path(output_dir).expanduser().resolve() if output_dir is not None else ROOT / "dist"
    # Generated packages inside an unignored source directory would invalidate
    # source fingerprints partway through testing or packaging.
    if output.is_relative_to(ROOT):
        ignored = subprocess.run(["git", "check-ignore", "--quiet", "--", output.as_posix() + "/"], cwd=ROOT)
        if ignored.returncode != 0:
            raise Failure("The output directory inside the checkout must be Git-ignored. "
                          "Use dist/, target/, or a directory outside the checkout.")
    return output


def release(ctx, *, preview=False, reuse=False, output_dir=None, skip_tests=False, untested=False):
    if reuse and (skip_tests or untested):
        raise Failure("--reuse-tests and skipping tests cannot be combined.")
    if untested and (preview or skip_tests):
        raise Failure("--release-without-tests makes a release. Use --skip-tests for a preview.")
    preview = preview or skip_tests
    skip_tests = skip_tests or untested
    env, target, version, build, rustc = ctx
    baseline = env.get("VTCODE_GLIBC_BASELINE")
    if target == TARGETS["linux"] and baseline != linux_abi.BASELINE:
        raise Failure("Use linux-release, or release --glibc 2.28 in a matching environment.")
    output = resolve_output_dir(output_dir)
    state = source_state()
    if state["sourceDirty"] and not preview:
        raise Failure("Commit changes before creating release artifacts, or use --preview.")
    # A source copy has no tags; the checkout it came from was checked.
    if not preview and not os.environ.get(SOURCE_SNAPSHOT_ENV):
        check_release_tag(version, state)
    if skip_tests:
        print("Tests skipped; compiling and packaging only.", flush=True)
        report = {"formatVersion": 1, "target": target, "rustc": rustc, **state,
                  "passed": False, "testsSkipped": True, "checks": []}
        if baseline:
            report["glibcBaseline"] = baseline
    else:
        report = reuse_tests(ctx) if reuse else test(ctx, state, lint=False)
    build_env = release_environment(env)
    # src/install.rs reads this. Only release packages can update themselves.
    build_env["VTCODE_PACKAGE"] = "preview" if preview else "release"
    run(["cargo", "build", "--locked", "--release", "--target", target,
         "--bin", "vtcode", "--example", "rebuild_syntax_cache"], env=build_env)
    if preview:
        output /= "preview"
    output /= f"v{version}"
    output.mkdir(parents=True, exist_ok=True)
    name = archive_name(version, linux_abi.PACKAGE_TARGET if baseline else target)
    binary = "vtcode.exe" if sys.platform == "win32" else "vtcode"
    executable_suffix = ".exe" if sys.platform == "win32" else ""
    with tempfile.TemporaryDirectory(prefix=".stage-", dir=output) as staging:
        staging = Path(staging)
        model = staging / MODEL_FILE
        shutil.copyfile(ROOT / "assets" / MODEL_FILE, model)
        model_info = model_asset(model)
        model_checksum = staging / (MODEL_FILE + ".sha256")
        model_checksum.write_text(f"{model_info['sha256']}  {MODEL_FILE}\n", encoding="utf-8", newline="\n")
        package = staging / name
        package.mkdir()
        shutil.copyfile(build / target / "release" / binary, package / binary)
        (package / binary).chmod(0o755)
        copy_assets(package)
        run([build / target / "release" / "examples" / f"rebuild_syntax_cache{executable_suffix}", "grammars"],
            env=env, cwd=package)
        check_payload(package, binary)
        abi = linux_abi.verify((package / binary).read_bytes(), baseline) if baseline else None
        (package / "settings.json").write_text("{}\n", encoding="utf-8", newline="\n")
        write_json(package / "validation.json", report)
        files = [{"path": file.relative_to(package).as_posix(), "size": file.stat().st_size,
                  "sha256": file_digest(file)} for file in sorted(package.rglob("*")) if file.is_file()]
        manifest = {"formatVersion": 3 if baseline else 2, "product": "VTCode", "version": version, "tag": f"v{version}",
                    "target": target, "binary": binary, "portable": True, "preview": preview, **state, "files": files,
                    "vtcompleteModel": model_info}
        if skip_tests:
            manifest["testsSkipped"] = True
        if baseline:
            manifest.update(glibcBaseline=baseline, linuxAbi=abi)
        write_json(package / "manifest.json", manifest)
        extension = ".zip" if sys.platform == "win32" else ".tar.gz"
        archive = staging / (name + extension)
        if sys.platform == "win32":
            with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as container:
                for file in sorted(package.rglob("*")):
                    if file.is_file():
                        container.write(file, file.relative_to(staging).as_posix())
        else:
            with tarfile.open(archive, "w:gz") as container:
                container.add(package, arcname=name)
        checksum = Path(str(archive) + ".sha256")
        checksum.write_text(f"{file_digest(archive)}  {archive.name}\n", encoding="utf-8", newline="\n")
        verify_archive(archive, allow_preview=preview, allow_untested=untested)
        if source_state() != state:
            raise Failure("Sources changed during the release build. Run checks and packaging again.")
        archive.replace(output / archive.name)
        checksum.replace(output / checksum.name)
        model.replace(output / MODEL_FILE)
        model_checksum.replace(output / model_checksum.name)
    print(f"{'Preview' if preview else 'Release'} artifacts ready: {output}")


def verify(directory, require_both=False, allow_preview=False, require_linux=False,
           allow_untested=False):
    paths = sorted([*directory.glob("*.zip"), *directory.glob("*.tar.gz")])
    if not paths:
        raise Failure(f"No release archives in {directory}")
    manifests = [verify_archive(path, allow_preview=allow_preview, allow_untested=allow_untested)
                 for path in paths]
    packages = {update_package_target(manifest) for manifest in manifests}
    if len(packages) != len(manifests):
        raise Failure("Duplicate release package target.")
    if require_both and packages != {TARGETS["win32"], linux_abi.PACKAGE_TARGET}:
        raise Failure("Expected exactly one Windows archive and one Linux glibc 2.28 archive.")
    if require_linux and packages != {linux_abi.PACKAGE_TARGET}:
        raise Failure("Expected exactly one Linux glibc 2.28 archive.")
    for key in ("version", *source_state_keys()):
        if len({manifest[key] for manifest in manifests}) != 1:
            raise Failure(f"Archives were built from different sources: {key}")
    expected_model = manifests[0].get("vtcompleteModel")
    if any(manifest.get("vtcompleteModel") != expected_model for manifest in manifests):
        raise Failure("Archives were built with different VTComplete weights.")
    if expected_model is not None:
        model = model_asset(directory / MODEL_FILE)
        checksum = directory / (MODEL_FILE + ".sha256")
        if (model != expected_model or not checksum.is_file()
                or checksum.read_text(encoding="utf-8").strip() != f"{model['sha256']}  {MODEL_FILE}"):
            raise Failure("VTComplete model checksum mismatch.")
    print(f"Verified {len(paths)} archive(s) for {manifests[0]['tag']} at {manifests[0]['sourceRevision']}.")
    return manifests


def update_package_target(manifest):
    """Must match package_target in src/install.rs."""
    if manifest["target"] == TARGETS["linux"] and manifest.get("formatVersion") == 3:
        return linux_abi.PACKAGE_TARGET
    baseline = manifest.get("glibcBaseline")
    return manifest["target"] + (f"-glibc-{baseline}" if baseline else "")


def update_payload(directory, manifests, notes):
    """Describe verified archives for the updater (src/update/manifest.rs)."""
    protocol = re.search(r"const VERSION: u32 = (\d+);", (ROOT / "src/remote.rs").read_text(encoding="utf-8"))
    packages = {}
    for manifest in manifests:
        target, version = update_package_target(manifest), manifest["version"]
        archive = directory / (archive_name(version, target)
                               + (".zip" if manifest["binary"].endswith(".exe") else ".tar.gz"))
        binary = next(file for file in manifest["files"] if file["path"] == manifest["binary"])
        packages[target] = {"archive": archive.name, "size": archive.stat().st_size,
                            "sha256": file_digest(archive), "binarySize": binary["size"],
                            "binarySha256": binary["sha256"]}
    payload = {"formatVersion": 1, "product": "VTCode", "version": manifests[0]["version"],
               "remoteProtocol": int(protocol.group(1)), "notes": notes, "packages": packages}
    if "vtcompleteModel" in manifests[0]:
        payload["vtcompleteModel"] = manifests[0]["vtcompleteModel"]
    return payload


def sign_update(directory, notes, private_keys, allow_untested=False):
    """Write a signed vtcode-update.json for the archives in a release folder."""
    manifests = verify(directory, require_both=True, allow_untested=allow_untested)
    # The protocol comes from the checkout, so it must be the released source.
    state = source_state()
    if any(state[key] != manifests[0][key] for key in source_state_keys()):
        raise Failure("Check out the exact commit these archives were built from, then sign again.")
    payload = update_payload(directory, manifests, notes.read_text(encoding="utf-8"))
    output = directory / UPDATE_FILE
    with tempfile.TemporaryDirectory() as temporary:
        source = Path(temporary) / "payload.json"
        write_json(source, payload)
        run(["cargo", "run", "--quiet", "--locked", "--example", "update_key", "--", "sign",
             source, output, ROOT / "assets/update-keys.txt", *private_keys])
    print(f"Signed update information: {output}")


def main():
    configure_output()
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    setup_parser = sub.add_parser("setup", help="Install missing Rust components and a private ACP Python environment")
    test_parser = sub.add_parser("test", help="Run the full native CI suite, including external ACP peers")
    release_parser = sub.add_parser("release", help="Test, build and verify a native portable release")
    linux_parser = sub.add_parser("linux-release", help="Build the Linux glibc 2.28 archive in a container (Docker or Podman, including WSL)")
    linux_parser.add_argument("--engine", choices=("auto", "docker", "podman"), default="auto")
    linux_parser.add_argument("--wsl-distro", default="Ubuntu", help="WSL distribution when invoked on Windows")
    for native_parser in (setup_parser, test_parser, release_parser, linux_parser):
        native_parser.add_argument("--glibc", choices=(linux_abi.BASELINE,),
                                   help="Linux release glibc baseline (automatic with linux-release)")
    for build_parser in (release_parser, linux_parser):
        tests = build_parser.add_mutually_exclusive_group()
        tests.add_argument("--reuse-tests", action="store_true", help="Reuse checks only if sources, compiler and baseline still match")
        tests.add_argument("--skip-tests", action="store_true",
                           help="Compile and package without tests; implies --preview")
        tests.add_argument("--release-without-tests", action="store_true",
                           help="Make a publishable release without tests; the package records that they were skipped")
        build_parser.add_argument("--preview", action="store_true", help="Allow work in progress; write non-publishable artifacts under dist/preview")
        build_parser.add_argument("--output-dir", type=Path,
                                  help="Output root (default: repo/dist); previews add preview/, then all builds add v<VERSION>/")
    verify_parser = sub.add_parser("verify", help="Verify archive checksums, manifests and matching source revisions")
    verify_parser.add_argument("directory", type=Path, help="Directory containing archives and their .sha256 files")
    verify_parser.add_argument("--require-all", "--require-both", dest="require_both", action="store_true",
                               help="Require Windows and Linux glibc 2.28 from the same sources")
    verify_parser.add_argument("--require-linux", "--require-linux-both", action="store_true", help="Require only the Linux glibc 2.28 archive")
    verify_parser.add_argument("--allow-preview", action="store_true")
    verify_parser.add_argument("--allow-untested", action="store_true",
                               help="Accept releases made with --release-without-tests")
    sign_parser = sub.add_parser("sign-update", help="Sign the update information for a finished release (see docs/releasing.md)")
    sign_parser.add_argument("directory", type=Path, help="Folder with the Windows and Linux release archives")
    sign_parser.add_argument("--notes", type=Path, required=True, help="Release notes in Markdown")
    sign_parser.add_argument("--key", type=Path, action="append", required=True,
                             help="Private key file; repeat to sign with more than one")
    sign_parser.add_argument("--allow-untested", action="store_true",
                             help="Sign a release made with --release-without-tests")
    args = parser.parse_args()
    if args.command in ("release", "linux-release") and args.skip_tests:
        args.preview = True
    if args.command in ("release", "linux-release") and args.release_without_tests and args.preview:
        parser.error("--release-without-tests makes a release. Use --skip-tests for a preview.")
    if args.command == "setup":
        setup(args.glibc)
    elif args.command == "verify":
        verify(args.directory, args.require_both, args.allow_preview, args.require_linux,
               args.allow_untested)
    elif args.command == "sign-update":
        sign_update(args.directory, args.notes, args.key, args.allow_untested)
    elif args.command == "linux-release":
        if args.output_dir is not None:
            args.output_dir = resolve_output_dir(args.output_dir)
        state = source_state()
        if state["sourceDirty"] and not args.preview:
            raise Failure("Commit changes before creating release artifacts, or use --preview.")
        if sys.platform == "win32":
            if not args.preview:
                version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
                check_release_tag(version, state)
            if args.output_dir is None:
                args.output_dir = resolve_output_dir()
            linux_release.build(ROOT, run, args, snapshot=source_snapshot())
        else:
            linux_release.build(ROOT, run, args)
        if source_state() != state:
            raise Failure("Sources changed during the Linux build. Rebuild the archive.")
    else:
        ctx = context(args.glibc)
        if args.command == "test":
            test(ctx)
        else:
            release(ctx, preview=args.preview, reuse=args.reuse_tests, output_dir=args.output_dir,
                    skip_tests=args.skip_tests, untested=args.release_without_tests)


if __name__ == "__main__":
    try:
        main()
    except (Failure, subprocess.CalledProcessError, OSError, ValueError, KeyError, tarfile.TarError, zipfile.BadZipFile) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        sys.exit(1)
