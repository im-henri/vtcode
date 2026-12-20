"""Check build isolation and Windows-to-WSL forwarding without a container daemon."""

import argparse
import os
from pathlib import Path
import sys
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parents[1]))
import linux_release
import local


class LinuxReleaseTests(unittest.TestCase):
    def options(self, **overrides):
        return argparse.Namespace(**({"engine": "podman", "wsl_distro": "Ubuntu",
                                      "glibc": None, "preview": True, "reuse_tests": False,
                                      "skip_tests": False, "release_without_tests": False,
                                      "output_dir": None} | overrides))

    def test_default_build_runs_only_the_glibc_228_container(self):
        with tempfile.TemporaryDirectory() as temporary:
            calls = []
            with (patch.object(sys, "platform", "linux"),
                  patch.object(os, "uname", create=True) as uname,
                  patch.object(os, "getuid", create=True, return_value=1000),
                  patch.object(os, "getgid", create=True, return_value=1000),
                  patch.object(linux_release.shutil, "which", return_value="/usr/bin/podman"),
                  patch.dict(os.environ, {"VTCODE_LINUX_RELEASE_CACHE": temporary})):
                uname.return_value.machine = "x86_64"
                linux_release.build(local.ROOT, lambda command: calls.append([str(arg) for arg in command]), self.options())
            build, run = calls
            self.assertIn("build", build)
            self.assertIn("GLIBC_BASELINE=2.28", build)
            self.assertIn("run", run)
            self.assertIn(f"{Path(temporary) / 'glibc-2.28'}:/cache", run)
            self.assertIn(f"{local.ROOT}:{linux_release.CONTAINER_WORKSPACE}", run)
            self.assertEqual(run[run.index("--workdir") + 1], linux_release.CONTAINER_WORKSPACE)
            self.assertEqual(run[-3:], ["--glibc", "2.28", "--preview"])
            self.assertIn("--userns=keep-id", run)

    def test_payload_paths_distinguish_lsp_literals_from_build_paths(self):
        with tempfile.TemporaryDirectory() as temporary:
            package = Path(temporary)
            (package / "grammars/.cache").mkdir(parents=True)
            (package / "themes").mkdir()
            (package / "grammars/bundled").mkdir()
            (package / "grammars/bundled/index.json").write_bytes(b'{"version":1,"grammars":{"fixture":{"scopeName":"source.fixture"}}}')
            (package / "grammars/bundled/fixture.json").write_bytes(b'{"scopeName":"source.fixture","patterns":[]}')
            for number in range(3):
                (package / f"grammars/grammar-{number}.tmLanguage.json").write_bytes(b"grammar")
            (package / "themes/dark.json").write_bytes(b"{}")
            (package / "grammars/.cache/textmate-registry.json.gz").write_bytes(b"cache")
            (package / "grammars/.cache/source.fingerprint").write_bytes(b"fingerprint")
            binary = package / "vtcode"
            binary.write_bytes(b"/workspaceSymbolProvider\0/workspace/fileOperations/willRename\0.vtcode/workspaces")
            with (patch.object(local, "ROOT", Path(linux_release.CONTAINER_WORKSPACE)),
                  patch.object(Path, "home", return_value=Path("/cache/home"))):
                local.check_payload(package, "vtcode")
                for directory in (local.ROOT, Path.home()):
                    for encoding in ("utf-8", "utf-16-le"):
                        with self.subTest(directory=str(directory), encoding=encoding):
                            path = str(directory / "src/main.rs").replace("\\", "/")
                            binary.write_bytes(path.encode(encoding))
                            with self.assertRaisesRegex(local.Failure, "Build-machine path"):
                                local.check_payload(package, "vtcode")

    def snapshot(self):
        return {"sourceRevision": "a" * 40, "sourceDirty": False, "sourceFingerprint": "b" * 64,
                "files": ["README.md"], "modes": {"README.md": 0o644}}

    def windows_build(self, options):
        calls = []

        def run(command, **kwargs):
            calls.append([str(arg) for arg in command])
            if "bash" in command:
                return "/home/builder/.cache/vtcode-release/source"
            return "/mnt/c/folder with spaces" if kwargs.get("capture") else None

        with patch.object(sys, "platform", "win32"):
            linux_release.build(local.ROOT, run, options, snapshot=self.snapshot())
        return calls

    def test_windows_builds_from_a_copy_on_the_wsl_disk(self):
        calls = self.windows_build(self.options(glibc="2.28", wsl_distro="Build Ubuntu", reuse_tests=True))
        unpack, build = calls[-2:]
        self.assertTrue(all(call[:3] == ["wsl", "-d", "Build Ubuntu"] for call in calls))
        self.assertTrue(all("\\" not in call[-1] for call in calls[:-1]))
        self.assertEqual(unpack[-1], linux_release.WSL_SOURCE)
        self.assertEqual(build[build.index("--cd") + 1], "/home/builder/.cache/vtcode-release/source")
        self.assertIn("VTCODE_SOURCE_SNAPSHOT=/home/builder/.cache/vtcode-release/source/"
                      + linux_release.SNAPSHOT_FILE, build)
        # Without --output-dir, the archives still land in the Windows checkout.
        self.assertEqual(build[build.index("--output-dir") + 1], "/mnt/c/folder with spaces")
        self.assertEqual(build[-2:], ["--preview", "--reuse-tests"])

    def test_windows_forwards_skip_tests_to_wsl(self):
        calls = self.windows_build(self.options(skip_tests=True))
        self.assertIn("--skip-tests", calls[-1])
        self.assertNotIn("--reuse-tests", calls[-1])

    def test_source_copy_proves_where_it_came_from(self):
        with tempfile.TemporaryDirectory() as temporary:
            source, copy = Path(temporary) / "source", Path(temporary) / "copy"
            (source / "src").mkdir(parents=True)
            (source / "src/main.rs").write_bytes(b"fn main() {}\r\n")
            (source / "run.sh").write_bytes(b"#!/bin/sh\n")
            names = ["run.sh", "src/main.rs"]
            with patch.object(local, "ROOT", source):
                state = {"sourceRevision": "a" * 40, "sourceDirty": False,
                         "sourceFingerprint": local.source_fingerprint(names)}
            snapshot = {**state, "files": names, "modes": {"run.sh": 0o755, "src/main.rs": 0o644}}
            archive = Path(temporary) / "source.tar"
            linux_release.write_source_archive(source, snapshot, archive)
            with tarfile.open(archive) as container:
                self.assertEqual(container.getmember("run.sh").mode, 0o755)
                container.extractall(copy, filter="data")
            environment = {local.SOURCE_SNAPSHOT_ENV: str(copy / linux_release.SNAPSHOT_FILE)}
            with patch.object(local, "ROOT", copy), patch.dict(os.environ, environment):
                self.assertEqual(local.source_state(), state)
                (copy / "src/main.rs").write_bytes(b"fn main() {}\n")
                with self.assertRaisesRegex(local.Failure, "differs"):
                    local.source_state()

    @unittest.skipUnless(sys.platform == "linux", "The container entrypoint runs under Linux")
    def test_container_entrypoint_skips_test_environment_setup(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            fake_bin = directory / "bin"
            fake_bin.mkdir()
            python = fake_bin / "python3"
            python.write_text('#!/bin/sh\nprintf \'%s\\n\' "$@" >> "$VTCODE_TEST_COMMANDS"\n', encoding="utf-8")
            python.chmod(0o755)
            log = directory / "commands"
            arguments = ["--glibc", "2.28", "--skip-tests", "--output-dir", str(directory / "build output")]
            env = {**os.environ, "PATH": str(fake_bin) + os.pathsep + os.environ["PATH"],
                   "CARGO_HOME": str(directory / "cargo"), "VTCODE_TEST_COMMANDS": str(log)}
            subprocess.run(["bash", str(local.ROOT / "scripts/linux/run.sh"), *arguments], env=env, check=True)
            self.assertEqual(log.read_text().splitlines(), ["scripts/local.py", "release", *arguments])

    def test_native_baseline_must_match_host_glibc(self):
        with patch.object(sys, "platform", "linux"), patch.object(local, "run", side_effect=["glibc 2.43", "glibc 2.28"]):
            with self.assertRaisesRegex(local.Failure, "Requested glibc 2.28"):
                local.environment("2.28")
            with patch.dict(os.environ, {"CARGO_TARGET_DIR": "/build/target"}):
                env = local.environment("2.28")
                self.assertEqual(env["CARGO_TARGET_DIR"], str(Path("/build/target") / "glibc-2.28"))
                self.assertEqual(env["VTCODE_GLIBC_BASELINE"], "2.28")

    def test_windows_translates_the_output_path_before_forwarding_to_wsl(self):
        with tempfile.TemporaryDirectory() as temporary:
            calls = []
            output = Path(temporary) / "build output"
            resolved_output = output.resolve().as_posix()

            def run(command, **kwargs):
                calls.append([str(arg) for arg in command])
                if kwargs.get("capture"):
                    return "/mnt/d/build output" if command[-1] == resolved_output else "/home/builder/source"

            with patch.object(sys, "platform", "win32"):
                linux_release.build(local.ROOT, run, self.options(output_dir=output), snapshot=self.snapshot())
        self.assertEqual(calls[0][-3:], ["wslpath", "-u", resolved_output])
        build = calls[-1]
        self.assertEqual(build[build.index("--output-dir") + 1], "/mnt/d/build output")

    def test_linux_mounts_custom_output_separately_from_the_build_cache(self):
        with tempfile.TemporaryDirectory() as temporary:
            calls = []
            output = Path(temporary) / "build output"
            with (patch.object(sys, "platform", "linux"),
                  patch.object(os, "uname", create=True) as uname,
                  patch.object(os, "getuid", create=True, return_value=1000),
                  patch.object(os, "getgid", create=True, return_value=1000),
                  patch.object(linux_release.shutil, "which", return_value="/usr/bin/docker"),
                  patch.dict(os.environ, {"VTCODE_LINUX_RELEASE_CACHE": str(Path(temporary) / "cache")})):
                uname.return_value.machine = "x86_64"
                linux_release.build(local.ROOT, lambda command: calls.append([str(arg) for arg in command]),
                                    self.options(engine="docker", output_dir=output, skip_tests=True))
            self.assertTrue(output.is_dir())
            run, = [call for call in calls if "run" in call]
            self.assertIn(f"{output.resolve()}:{linux_release.CONTAINER_OUTPUT}", run)
            self.assertIn(f"{Path(temporary) / 'cache' / 'glibc-2.28'}:/cache", run)
            self.assertEqual(run[-6:], ["--glibc", "2.28", "--preview", "--skip-tests",
                                        "--output-dir", linux_release.CONTAINER_OUTPUT])

    def test_test_report_from_other_baseline_is_not_reusable(self):
        with tempfile.TemporaryDirectory() as temporary:
            build = Path(temporary)
            target = local.TARGETS["linux"]
            state = {"sourceRevision": "a" * 40, "sourceDirty": True, "sourceFingerprint": "b" * 64}
            report = {**state, "passed": True, "target": target, "rustc": "test compiler", "glibcBaseline": "2.43",
                      "checks": [{"command": command, "exitCode": 0} for command in local.check_commands(target)]}
            directory = build / "local-ci" / target
            directory.mkdir(parents=True)
            local.write_json(directory / "validation.json", report)
            with patch.object(local, "check_python"), patch.object(local, "source_state", return_value=state):
                with self.assertRaisesRegex(local.Failure, "stale or incomplete"):
                    local.reuse_tests(({"VTCODE_GLIBC_BASELINE": "2.28"}, target, "1.2.3", build, "test compiler"))


if __name__ == "__main__":
    unittest.main()
