"""Rerunning a few failed tests alone instead of the whole release suite."""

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


def output(*programs):
    """Cargo test output; each program is (path, failed names) or None for doc tests."""
    lines = ["   Compiling vtcode v0.24.0\n"]
    for program, failed in programs:
        lines.append(f"     Running unittests src/main.rs ({program})\n" if program else "   Doc-tests vtcode\n")
        lines += ["\n", "running 3 tests\n"]
        if failed:
            lines += ["\n", "failures:\n", "\n"]
            for name in failed:
                lines += [f"---- {name} stdout ----\n", "    left: 1\n", "    noise_line\n", "\n"]
            lines += ["failures:\n"] + [f"    {name}\n" for name in failed] + ["\n"]
            lines.append(f"test result: FAILED. 2 passed; {len(failed)} failed\n")
        else:
            lines.append("test result: ok. 3 passed; 0 failed\n")
    return lines


class RetryAloneTests(unittest.TestCase):
    def retry(self, lines, *, passes=True, command=COMMAND):
        calls = []

        def run(arguments, **kwargs):
            calls.append([str(argument) for argument in arguments])
            if not passes:
                raise subprocess.CalledProcessError(101, arguments)

        with patch.object(local, "run", side_effect=run):
            return local.retry_alone(command, lines, {}, None), calls

    def test_a_test_that_passes_alone_counts_as_passed(self):
        lines = output(("target/debug/deps/vtcode-1", ["app::tests::slow"]), ("target/debug/deps/other-2", []),
                       (None, []))
        retried, calls = self.retry(lines)
        self.assertEqual(retried, ["app::tests::slow"])
        call, = calls
        self.assertEqual(Path(call[0]), local.ROOT / "target/debug/deps/vtcode-1")
        self.assertEqual(call[1:], ["--exact", "app::tests::slow", "--test-threads=1"])

    def test_ignored_tests_are_rerun_with_the_same_options(self):
        command = ["cargo", "test", "--locked", "--bin", "vtcode", "acp_", "--", "--ignored", "--test-threads=1"]
        retried, calls = self.retry(output(("/cache/target/deps/vtcode-1", ["acp::a"])), command=command)
        self.assertEqual(retried, ["acp::a"])
        self.assertEqual(calls[0][1:], ["--exact", "acp::a", "--test-threads=1", "--ignored"])

    def test_failing_again_alone_fails_the_release(self):
        self.assertIsNone(self.retry(output(("target/deps/vtcode-1", ["a"])), passes=False)[0])

    def test_unrerunnable_failures_fail_the_release(self):
        too_many = output(("target/deps/vtcode-1", ["a", "b", "c", "d"]))
        doc_test = output((None, ["src/lib.rs - f (line 3)"]))
        crashed = output(("target/deps/vtcode-1", ["a"]), ("target/deps/other-2", []))[:-1]
        compile_error = ["error[E0308]: mismatched types\n"]
        for lines in (too_many, doc_test, crashed, compile_error):
            with self.subTest(lines=lines[-1]):
                retried, calls = self.retry(lines)
                self.assertIsNone(retried)
                self.assertEqual(calls, [])
        self.assertIsNone(self.retry(output(("deps/x-1", ["a"])), command=["cargo", "clippy"])[0])

    def test_reports_from_older_releases_still_verify(self):
        target = local.TARGETS["linux"]
        for legacy in (False, True):
            report = {"checks": [{"command": command} for command in local.check_commands(target, legacy)]}
            self.assertTrue(local.recorded_checks_match(report, target))
        self.assertFalse(local.recorded_checks_match({"checks": []}, target))


if __name__ == "__main__":
    unittest.main()
