"""Build the portable Linux archive in the pinned glibc 2.28 container."""

import io
import json
import os
from pathlib import Path
import shutil
import sys
import tarfile
import tempfile
import tomllib

import linux_abi


# A generic /workspace prefix also occurs in LSP JSON pointers and portable
# workspace settings paths. Use a distinct root for strict build-path checks.
CONTAINER_WORKSPACE = "/vtcode-release-source"
CONTAINER_OUTPUT = "/vtcode-release-output"
# Build jobs and test threads unless CARGO_BUILD_JOBS or RUST_TEST_THREADS say
# otherwise. Matches local.py; more makes a release louder and busier.
DEFAULT_JOBS = "6"


# Where WSL keeps the copy of the sources, relative to its home folder.
WSL_SOURCE = ".cache/vtcode-release/source"
SNAPSHOT_FILE = ".vtcode-source-snapshot.json"
# Replaces the previous copy. $1 is the archive, $2 the folder below $HOME.
UNPACK = 'set -eu; dest="$HOME/$2"; rm -rf "$dest"; mkdir -p "$dest"; tar -xf "$1" -C "$dest"; printf %s "$dest"'


def write_source_archive(root, snapshot, archive):
    """Pack the exact bytes that snapshot fingerprints, keeping times for Cargo."""
    with tarfile.open(archive, "w", format=tarfile.PAX_FORMAT) as container:
        for name in snapshot["files"]:
            path = root / name
            if not path.is_file():
                continue
            info = container.gettarinfo(path, arcname=name)
            info.mode, info.uid, info.gid, info.uname, info.gname = snapshot["modes"][name], 0, 0, "", ""
            with path.open("rb") as stream:
                container.addfile(info, stream)
        data = json.dumps({key: value for key, value in snapshot.items() if key != "modes"}).encode()
        info = tarfile.TarInfo(SNAPSHOT_FILE)
        info.size, info.mode = len(data), 0o644
        container.addfile(info, io.BytesIO(data))


def build(root, run, args, snapshot=None):
    if sys.platform == "win32":
        # --exec bypasses WSL's shell, which otherwise consumes Windows backslashes.
        wsl = ["wsl", "-d", args.wsl_distro]
        to_linux = lambda path: run([*wsl, "--exec", "wslpath", "-u", Path(path).as_posix()], capture=True)
        output = Path(args.output_dir if args.output_dir is not None else root / "dist").expanduser().resolve()
        options = ["--engine", args.engine, "--output-dir", to_linux(output)]
        if args.preview:
            options.append("--preview")
        if args.reuse_tests:
            options.append("--reuse-tests")
        if args.skip_tests:
            options.append("--skip-tests")
        if args.release_without_tests:
            options.append("--release-without-tests")
        # Git and file reads through the WSL mount of a Windows folder are very
        # slow, so the build gets a copy on WSL's own disk. One archive crosses
        # the mount quickly; the snapshot lets the copy prove where it came from.
        with tempfile.TemporaryDirectory(prefix="vtcode-linux-release-") as temporary:
            archive = Path(temporary) / "source.tar"
            write_source_archive(root, snapshot, archive)
            linux_root = run([*wsl, "--exec", "bash", "-c", UNPACK, "unpack", to_linux(archive), WSL_SOURCE],
                             capture=True)
        run([*wsl, "--cd", linux_root, "--exec", "env", f"VTCODE_SOURCE_SNAPSHOT={linux_root}/{SNAPSHOT_FILE}",
             "python3", "scripts/local.py", "linux-release", *options])
        return
    if sys.platform != "linux":
        raise ValueError("Linux releases require x86_64 Linux or WSL.")
    engine = args.engine
    if engine == "auto":
        engine = next((name for name in ("docker", "podman") if shutil.which(name)), None)
    if not engine or not shutil.which(engine):
        raise ValueError("Install Docker or rootless Podman in Linux/WSL, then rerun linux-release.")
    if os.uname().machine != "x86_64":
        raise ValueError("Linux releases currently require an x86_64 build host.")
    command = [engine] + (["--cgroup-manager=cgroupfs"] if engine == "podman" else [])
    channel = tomllib.loads((root / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
    cache_root = Path(os.environ.get("VTCODE_LINUX_RELEASE_CACHE", "~/.cache/vtcode-release")).expanduser().absolute()
    output_mount = []
    if args.output_dir is not None:
        output = Path(args.output_dir).expanduser().resolve()
        output.mkdir(parents=True, exist_ok=True)
        output_mount = ["--volume", f"{output}:{CONTAINER_OUTPUT}"]
    baseline = linux_abi.BASELINE
    image = f"vtcode-release:glibc-{baseline}-rust-{channel}"
    build_options = ["--network=slirp4netns"] if engine == "podman" else []
    run([*command, "build", *build_options, "--platform", "linux/amd64", "--tag", image,
         "--build-arg", f"GLIBC_BASELINE={baseline}", "--build-arg", f"RUST_TOOLCHAIN={channel}",
         root / "scripts/linux"])
    cache = cache_root / f"glibc-{baseline}"
    cache.mkdir(parents=True, exist_ok=True)
    # Keep caches in Linux and outputs owned by the caller, including under WSL.
    options = ["--user", f"{os.getuid()}:{os.getgid()}"]
    if engine == "podman":
        options.extend(["--userns=keep-id", "--network=slirp4netns", "--security-opt=label=disable"])
    release_args = ["--glibc", baseline]
    if args.preview:
        release_args.append("--preview")
    if args.reuse_tests:
        release_args.append("--reuse-tests")
    if args.skip_tests:
        release_args.append("--skip-tests")
    if args.release_without_tests:
        release_args.append("--release-without-tests")
    if args.output_dir is not None:
        release_args.extend(["--output-dir", CONTAINER_OUTPUT])
    snapshot = os.environ.get("VTCODE_SOURCE_SNAPSHOT")
    if snapshot:
        relative = Path(snapshot).resolve().relative_to(Path(root).resolve()).as_posix()
        options.extend(["--env", f"VTCODE_SOURCE_SNAPSHOT={CONTAINER_WORKSPACE}/{relative}"])
    run([*command, "run", "--rm", *options,
         "--volume", f"{root}:{CONTAINER_WORKSPACE}", "--volume", f"{cache}:/cache",
         *output_mount,
         "--workdir", CONTAINER_WORKSPACE, "--env", "HOME=/cache/home",
         "--env", "CARGO_HOME=/cache/cargo", "--env", "CARGO_TARGET_DIR=/cache/target",
         "--env", f"CARGO_BUILD_JOBS={os.environ.get('CARGO_BUILD_JOBS', DEFAULT_JOBS)}",
         "--env", f"RUST_TEST_THREADS={os.environ.get('RUST_TEST_THREADS', DEFAULT_JOBS)}",
         image, *release_args])
