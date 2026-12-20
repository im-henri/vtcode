"""Rerunning failed tests instead of the whole release suite."""

import importlib.util
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parents[1]))
spec = importlib.util.spec_from_file_location("local", Path(__file__).parents[1] / "local.py")
local = importlib.util.module_from_spec(spec)
spec.loader.exec_module(local)

COMMAND = ["cargo", "test", "--locked", "--no-fail-fast"]


def results(failed):
    """libtest output for one run in which the named tests failed."""
    lines = ["\n", "running 3 tests\n"]
    if failed:
        lines += ["\n", "failures:\n", "\n"]
        for name in failed:
            lines += [f"---- {name} stdout ----\n", "    left: 1\n", "    noise_line\n", "\n"]
        lines += ["failures:\n"] + [f"    {name}\n" for name in failed] + ["\n"]
        return lines + [f"test result: FAILED. 2 passed; {len(failed)} failed\n"]
    return lines + ["test result: ok. 3 passed; 0 failed\n"]


def output(*programs):
    """Cargo test output; each program is (path, failed names), with None for doc tests."""
    lines = ["   Compiling vtcode v0.24.0\n"]
    for program, failed in programs:
        lines.append(f"     Running unittests src/main.rs ({program})\n" if program else "   Doc-tests vtcode\n")
        lines += results(failed)
    return lines


class RerunFailuresTests(unittest.TestCase):
    def rerun(self, lines, *, fail_together=(), fail_alone=(), command=COMMAND):
        calls = []

        def run(arguments, **kwargs):
            arguments = [str(argument) for argument in arguments]
            calls.append(arguments)
            alone = "--test-threads=1" in arguments and arguments.count("--exact") == 1 and len(calls) > 1
            names = arguments[arguments.index("--exact") + 1:]
            failed = [name for name in names if name in (fail_alone if alone else fail_together)]
            if "lines" in kwargs:
                kwargs["lines"].extend(results(failed))
            if failed:
                raise subprocess.CalledProcessError(101, arguments)

        with patch.object(local, "run", side_effect=run):
            return local.rerun_failures(command, lines, {}, None), calls

    def test_tests_that_pass_together_need_no_single_thread_run(self):
        lines = output(("target/debug/deps/vtcode-1", ["app::a", "app::b"]), ("target/debug/deps/other-2", []),
                       (None, []))
        reruns, calls = self.rerun(lines)
        self.assertEqual(reruns, {"rerun": ["app::a", "app::b"], "passedAlone": []})
        call, = calls
        self.assertEqual(Path(call[0]), local.ROOT / "target/debug/deps/vtcode-1")
        self.assertEqual(call[1:], ["--exact", "app::a", "app::b"])

    def test_tests_that_fail_again_run_alone_on_one_thread(self):
        lines = output(("deps/vtcode-1", ["app::a", "app::b"]), ("deps/other-2", ["other::c"]))
        reruns, calls = self.rerun(lines, fail_together=["app::b", "other::c"])
        self.assertEqual(reruns, {"rerun": ["app::a", "app::b", "other::c"], "passedAlone": ["app::b", "other::c"]})
        self.assertEqual([call[1:] for call in calls], [
            ["--exact", "app::a", "app::b"], ["--exact", "other::c"],
            ["--exact", "app::b", "--test-threads=1"], ["--exact", "other::c", "--test-threads=1"]])

    def test_ignored_tests_keep_their_options(self):
        command = ["cargo", "test", "--locked", "--bin", "vtcode", "acp_", "--", "--ignored", "--test-threads=1"]
        reruns, calls = self.rerun(output(("/cache/target/deps/vtcode-1", ["acp::a"])), command=command,
                                   fail_together=["acp::a"])
        self.assertEqual(reruns["passedAlone"], ["acp::a"])
        self.assertEqual(calls[0][1:], ["--exact", "acp::a", "--ignored", "--test-threads=1"])
        self.assertEqual(calls[1][1:], ["--exact", "acp::a", "--test-threads=1", "--ignored"])

    def test_a_test_that_fails_alone_fails_the_release(self):
        reruns, _ = self.rerun(output(("deps/vtcode-1", ["a"])), fail_together=["a"], fail_alone=["a"])
        self.assertIsNone(reruns)

    def test_unrerunnable_failures_fail_the_release(self):
        too_many = output(("deps/vtcode-1", [f"t{number}" for number in range(local.MAX_RERUN_TESTS + 1)]))
        doc_test = output((None, ["src/lib.rs - f (line 3)"]))
        crashed = output(("deps/vtcode-1", ["a"]), ("deps/other-2", []))[:-1]
        compile_error = ["error[E0308]: mismatched types\n"]
        for lines in (too_many, doc_test, crashed, compile_error):
            with self.subTest(lines=lines[-1]):
                reruns, calls = self.rerun(lines)
                self.assertIsNone(reruns)
                self.assertEqual(calls, [])
        self.assertIsNone(self.rerun(output(("deps/x-1", ["a"])), command=["cargo", "clippy"])[0])
        many = [f"t{number}" for number in range(local.MAX_ALONE_TESTS + 1)]
        self.assertIsNone(self.rerun(output(("deps/vtcode-1", many)), fail_together=many)[0])

    def test_reports_from_older_releases_still_verify(self):
        target = local.TARGETS["linux"]
        for options in ({"lint": False}, {}, {"rerun": False}):
            report = {"checks": [{"command": command} for command in local.check_commands(target, **options)]}
            self.assertTrue(local.recorded_checks_match(report, target))
        self.assertNotIn(["cargo", "clippy", "--locked", "--all-targets"], local.check_commands(target, lint=False))
        self.assertFalse(local.recorded_checks_match({"checks": []}, target))

    def test_releases_default_to_six_jobs(self):
        with patch.dict(local.os.environ, {}, clear=True):
            env = local.environment()
        self.assertEqual((env["CARGO_BUILD_JOBS"], env["RUST_TEST_THREADS"]), ("6", "6"))


if __name__ == "__main__":
    unittest.main()
