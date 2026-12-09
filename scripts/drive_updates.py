#!/usr/bin/env python3
"""Drive real updates: signed packages, a local server and the real editor.

Builds several versions with the `update-test` feature and a throwaway key,
then updates a scratch install from a shell in a pseudo-terminal. Nothing in
the repository, your install or your settings changes, and nothing is
published.

    uv pip install pywinpty pyte          (Windows; on Linux only pyte)
    python scripts/drive_updates.py [--work DIR] [--reuse-builds] [--only NAME]

Exit status is the number of scenarios that failed.
"""
import argparse
import hashlib
import http.server
import io
import json
import os
from pathlib import Path
import queue
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import traceback
import zipfile

import linux_abi
import pyte

ROOT = Path(__file__).resolve().parents[1]
WINDOWS = sys.platform == "win32"
EXE = ".exe" if WINDOWS else ""
TARGET = "x86_64-pc-windows-msvc" if WINDOWS else linux_abi.PACKAGE_TARGET
MODEL_FILE = "vtcomplete_inline_model.bin"
COLUMNS, ROWS = 120, 40
CTRL_S, ESC, ENTER, TAB, F1 = "\x13", "\x1b", "\r", "\t", "\x1bOP"
OLD, NEW, NEXT, CRASHING = "90.0.0", "90.0.1", "90.0.2", "90.0.3"
SGR = re.compile(r"\x1b\[([0-9:;]*)m")


def check(condition, message):
    if not condition:
        raise AssertionError(message)


# --- Builds and packages -------------------------------------------------

def target_dir():
    metadata = subprocess.run(["cargo", "metadata", "--no-deps", "--format-version", "1"],
                              cwd=ROOT, check=True, capture_output=True, text=True).stdout
    return Path(json.loads(metadata)["target_directory"]) / "debug"


def build(work, reuse):
    builds = work / "builds"
    builds.mkdir(parents=True, exist_ok=True)
    signer = builds / f"update_key{EXE}"
    if not (reuse and signer.exists()):
        subprocess.run(["cargo", "build", "--quiet", "--locked", "--example", "update_key"], cwd=ROOT, check=True)
        shutil.copy2(target_dir() / "examples" / signer.name, signer)
    for version in (OLD, NEW, NEXT, CRASHING):
        binary = builds / f"vtcode-{version}{EXE}"
        if reuse and binary.exists():
            continue
        print(f"Building {version}...", flush=True)
        env = os.environ | {"VTCODE_PACKAGE": "release", "VTCODE_UPDATE_TEST_VERSION": version}
        env.pop("VTCODE_UPDATE_TEST_CRASH", None)
        if not WINDOWS:
            env["VTCODE_GLIBC_BASELINE"] = linux_abi.BASELINE
        if version == CRASHING:
            env["VTCODE_UPDATE_TEST_CRASH"] = "1"
        subprocess.run(["cargo", "build", "--quiet", "--locked", "--bin", "vtcode", "--features", "update-test"],
                       cwd=ROOT, env=env, check=True)
        built = builds / "building"
        shutil.copy2(target_dir() / f"vtcode{EXE}", built)
        if not WINDOWS:
            # Debug info makes this over 1 GB, which the updater refuses.
            subprocess.run(["strip", "--strip-debug", built], check=True)
        built.replace(binary)
    return builds


class Releases:
    """Signed releases and a server for them. Scenarios may change `latest`."""

    def __init__(self, work, builds):
        self.folder = Path(tempfile.mkdtemp(prefix="releases-", dir=work))
        self.builds = builds
        self.latest = NEW
        self.files = {}
        self.requests = []
        self.delay = 0
        signer = builds / f"update_key{EXE}"
        self.signer, self.private = signer, self.folder / "test.key"
        output = subprocess.run([signer, "generate", self.private], check=True, capture_output=True, text=True).stdout
        self.public = output.strip().splitlines()[-1]
        (self.folder / "keys.txt").write_text(self.public + "\n")
        for version in (NEW, NEXT, CRASHING):
            self.publish(version)
        releases = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_GET(self):
                releases.requests.append(self.path)
                name = self.path.removeprefix("/latest/download/")
                if name != self.path:
                    data = releases.files.get(f"{releases.latest}/{name}")
                else:
                    data = releases.files.get(self.path.removeprefix("/download/v"))
                if data is None:
                    self.send_error(404)
                    return
                requested = re.fullmatch(r"bytes=(\d+)-(\d+)", self.headers.get("Range", ""))
                if requested:
                    start, end = int(requested[1]), int(requested[2]) + 1
                    self.send_response(206)
                    self.send_header("Content-Range", f"bytes {start}-{end - 1}/{len(data)}")
                    data = data[start:end]
                    time.sleep(releases.delay)
                else:
                    self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                try:
                    self.end_headers()
                    self.wfile.write(data)
                except OSError:
                    pass  # One scenario stops VTCode during a download.

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.env = {"VTCODE_UPDATE_TEST_SERVER": f"http://127.0.0.1:{self.server.server_port}",
                    "VTCODE_UPDATE_TEST_KEY": self.public}

    def publish(self, version, protocol=None):
        binary = (self.builds / f"vtcode-{version}{EXE}").read_bytes()
        root = f"vtcode-{version}-{TARGET}-portable"
        members = {f"vtcode{EXE}": binary, "README.md": f"Readme {version}\n".encode(), "LICENSE": b"License\n"}
        buffer = io.BytesIO()
        if WINDOWS:
            with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED, compresslevel=1) as archive:
                for name, data in members.items():
                    archive.writestr(f"{root}/{name}", data)
            name = root + ".zip"
        else:
            with tarfile.open(fileobj=buffer, mode="w:gz", compresslevel=1) as archive:
                for member, data in members.items():
                    info = tarfile.TarInfo(f"{root}/{member}")
                    info.size, info.mode = len(data), 0o755
                    archive.addfile(info, io.BytesIO(data))
            name = root + ".tar.gz"
        archive = buffer.getvalue()
        if protocol is None:
            source = (ROOT / "src/remote.rs").read_text(encoding="utf-8")
            protocol = int(re.search(r"const VERSION: u32 = (\d+);", source)[1])
        weights = f"VTComplete model asset for {version}".encode()
        payload = {"formatVersion": 1, "product": "VTCode", "version": version, "remoteProtocol": protocol,
                   "notes": f"Notes for {version}",
                   "vtcompleteModel": {"size": len(weights), "sha256": hashlib.sha256(weights).hexdigest()},
                   "packages": {TARGET: {"archive": name, "size": len(archive),
                                         "sha256": hashlib.sha256(archive).hexdigest(),
                                         "binarySize": len(binary),
                                         "binarySha256": hashlib.sha256(binary).hexdigest()}}}
        source, signed = self.folder / "payload.json", self.folder / "signed.json"
        source.write_text(json.dumps(payload))
        subprocess.run([self.signer, "sign", source, signed, self.folder / "keys.txt", self.private], check=True)
        self.files[f"{version}/vtcode-update.json"] = signed.read_bytes()
        self.files[f"{version}/{name}"] = archive
        self.files[f"{version}/{MODEL_FILE}"] = weights
        return f"{version}/{name}"

    def downloads(self):
        return [path for path in self.requests if path.startswith("/download/")]


class Install:
    """A scratch install. Its path has characters that are easy to mishandle."""

    def __init__(self, work, releases, version=OLD, mode="manual"):
        self.releases = releases
        self.folder = Path(tempfile.mkdtemp(prefix="install é ; ", dir=work))
        self.exe = self.folder / f"vtcode{EXE}"
        shutil.copy2(releases.builds / f"vtcode-{version}{EXE}", self.exe)
        self.exe.chmod(0o755)
        (self.folder / "README.md").write_bytes(b"Readme original\n")
        (self.folder / "LICENSE").write_bytes(b"Edited by the user\n")
        hashes = {"README.md": b"Readme original\n", "LICENSE": b"License original\n"}
        (self.folder / "manifest.json").write_text(json.dumps({"files": [
            {"path": name, "sha256": hashlib.sha256(data).hexdigest()} for name, data in hashes.items()]}))
        self.settings = self.folder / "settings.json"
        self.settings.write_text(json.dumps({"update.mode": mode, "futureSetting": {"keep": True}}))
        self.project = self.folder / "project"
        self.project.mkdir()
        (self.project / "note.txt").write_text("saved line\n")
        self.state = self.folder / ".vtcode/updates" / ("windows" if WINDOWS else "linux")
        self.env = os.environ | releases.env
        self.env.pop("TERM_PROGRAM", None)

    def run(self, *args, expect=0):
        result = subprocess.run([self.exe, *args], env=self.env, cwd=self.folder, capture_output=True,
                                text=True, encoding="utf-8", timeout=180, stdin=subprocess.DEVNULL)
        check(result.returncode == expect or expect is None,
              f"{args}: exit {result.returncode}\n{result.stdout}\n{result.stderr}")
        return result.stdout + result.stderr

    def version(self):
        return self.run("--version").split()[-1]

    def is_build(self, version):
        return self.exe.read_bytes() == (self.releases.builds / f"vtcode-{version}{EXE}").read_bytes()

    def backup(self, version):
        return self.folder / f".vtcode-previous-{version}{EXE}"

    def processes(self):
        """(pid, parent pid) of every process running from this install."""
        if WINDOWS:
            command = ("Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -and "
                       "$_.ExecutablePath.StartsWith($env:INSTALL_FOLDER) } | "
                       "ForEach-Object { \"$($_.ProcessId) $($_.ParentProcessId)\" }")
            output = subprocess.run(["powershell", "-NoProfile", "-Command", command], capture_output=True,
                                    text=True, check=True, env=self.env | {"INSTALL_FOLDER": str(self.folder)}).stdout
            return [tuple(map(int, line.split())) for line in output.splitlines() if line.strip()]
        found = []
        for process in Path("/proc").iterdir():
            if process.name.isdigit():
                try:
                    if os.readlink(process / "exe").startswith(str(self.folder)):
                        status = (process / "stat").read_text().rsplit(")", 1)[1].split()
                        found.append((int(process.name), int(status[1])))
                except OSError:
                    pass
        return found


# --- Terminal ------------------------------------------------------------

class Terminal:
    """A shell in a pseudo-terminal. The editor runs inside it, as it would
    for a person, so a broken handover shows up as a competing prompt."""

    def __init__(self, install):
        self.install = install
        self.screen = pyte.Screen(COLUMNS, ROWS)
        self.stream = pyte.Stream(self.screen)
        self.output = queue.Queue()
        self.pending = ""
        if WINDOWS:
            from winpty import PtyProcess
            self.process = PtyProcess.spawn(["powershell.exe", "-NoLogo", "-NoProfile"], dimensions=(ROWS, COLUMNS),
                                            cwd=str(install.folder), env=install.env)
        else:
            import fcntl
            import pty
            import struct
            import termios
            self.pid, self.fd = pty.fork()
            if self.pid == 0:
                os.chdir(install.folder)
                os.execvpe("bash", ["bash", "--norc", "--noprofile", "-i"],
                           install.env | {"TERM": "xterm-256color", "PS1": "READY> "})
            fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLUMNS, 0, 0))
        threading.Thread(target=self._pump, daemon=True).start()
        if WINDOWS:
            self.settle(2)
            self.write("function prompt { 'READY> ' }" + ENTER)
        self.wait("READY>", 20)

    def _pump(self):
        decoder = __import__("codecs").getincrementaldecoder("utf-8")("replace")
        while True:
            try:
                data = self.process.read(65536) if WINDOWS else decoder.decode(os.read(self.fd, 65536))
            except (EOFError, OSError):
                return
            if data:
                self.output.put(data)

    def settle(self, seconds):
        deadline = time.time() + seconds
        while (remaining := deadline - time.time()) > 0:
            try:
                data = self.pending + self.output.get(timeout=remaining)
            except queue.Empty:
                return
            cut = data.rfind("\x1b")
            if cut != -1 and not re.search(r"[A-Za-z~\\\x07]", data[cut + 2:]):
                data, self.pending = data[:cut], data[cut:]
            else:
                self.pending = ""
            # pyte reads only ';' between SGR parameters, and colors don't
            # matter here. It would also print private-mode SGR sequences.
            data = re.sub(r"\x1b\[[<=>?][0-9;]*[mu]", "", SGR.sub("", data))
            self.stream.feed(data)

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display).replace("·", " ")

    def write(self, text):
        if WINDOWS:
            self.process.write(text)
        else:
            os.write(self.fd, text.encode())

    def keys(self, text, pause=0.05):
        for key in text:
            self.write(key)
            self.settle(pause)

    def wait(self, wanted, seconds=30, absent=False):
        deadline = time.time() + seconds
        while time.time() < deadline:
            self.settle(0.2)
            if (wanted in self.text()) != absent:
                return
        raise AssertionError(f"{'Still' if absent else 'Never'} saw {wanted!r}:\n{self.text()}")

    def start_editor(self, path="project/note.txt", wanted="saved line"):
        self.write((f".\\vtcode.exe {path}" if WINDOWS else f"./vtcode {path}") + ENTER)
        self.wait(wanted, 60)
        self.settle(1.5)

    def command(self, name):
        self.write(F1)
        self.settle(0.6)
        self.keys(name, 0.01)
        self.wait(name, 10)
        self.settle(0.5)
        self.write(ENTER)
        self.settle(0.5)

    def download(self, version):
        self.command("Update: Check for Updates")
        self.wait("Update available", 30)
        self.wait(version, 5)
        check(not [path for path in self.install.releases.downloads() if f"/v{version}/" in path],
              "Checking must not download")
        self.command("Update: Download Update")
        self.wait("Restart to Update", 180)

    def restart(self):
        self.command("Update: Restart to Update")
        self.wait("Restart to update?", 10)
        check("will close" not in self.text(), f"No terminal is open:\n{self.text()}")
        self.write(TAB)  # "Later" has the focus.
        self.settle(0.3)
        self.write(ENTER)

    def about(self):
        self.command("Help: About")
        self.wait("Native terminal code editor", 10)
        text = self.text()
        self.write(ESC)
        self.settle(0.5)
        return text

    def quit(self, choice=""):
        self.command("Quit")
        self.wait("uit", 10)
        self.write(choice or ENTER)

    def shell(self, command, wanted):
        """Run a shell command, which only works with an intact terminal."""
        self.write(command + ENTER)
        self.wait(wanted, 20)

    def close(self):
        try:
            if WINDOWS:
                self.process.terminate(force=True)
            else:
                os.kill(self.pid, 9)
                os.close(self.fd)
                os.waitpid(self.pid, 0)
        except OSError:
            pass
        for pid, _ in self.install.processes():
            try:
                os.kill(pid, 9)
            except OSError:
                pass


# --- Scenarios -----------------------------------------------------------

def scenario_update_twice_in_one_terminal(work, releases):
    """Edits, input, processes and the shell survive two updates in a row."""
    install = Install(work, releases)
    terminal = Terminal(install)
    try:
        terminal.start_editor()
        first = install.processes()
        check(len(first) == 1, f"Expected one editor: {first}")
        terminal.keys("unsaved ")
        for index, version in enumerate((NEW, NEXT)):
            releases.latest = version
            terminal.download(version)
            terminal.restart()
            terminal.wait("unsaved", 60)
            terminal.wait(f"You are now using VTCode {version}.", 10)
            terminal.settle(3)
            check(install.is_build(version), f"{version} is not in place")
            # The very first key must reach the new editor, exactly once.
            mark = "XY"[index]
            terminal.keys(mark)
            terminal.wait(mark, 10)
            check(terminal.text().count("READY>") == 0, f"The shell is competing:\n{terminal.text()}")
            running = install.processes()
            if WINDOWS:
                check(len(running) == 2, f"Expected an editor and one waiting process: {running}")
                check(first[0][0] in [pid for pid, _ in running], "The shell's own process ended")
            else:
                check(running == first, f"The process changed: {first} to {running}")
        # A fast check shows that it runs, also when the result is the same.
        for _ in range(2):
            terminal.command("Update: Check for Updates")
            terminal.wait("Checking for updates…", 5)
            terminal.wait("No updates available", 10)
            terminal.wait(f"VTCode {NEXT} is up to date.", 5)
        check((install.project / "note.txt").read_text() == "saved line\n", "Restarting saved the file")
        deadline = time.monotonic() + 30
        while install.backup(NEW).exists() and time.monotonic() < deadline:
            terminal.settle(0.2)
        check(not install.backup(NEW).exists(), "A healthy editor kept the previous executable")
        check("no previous version" in install.run("--rollback", expect=1), "Stale rollback target")
        check((install.folder / "README.md").read_text() == f"Readme {NEXT}\n", "The readme is old")
        check((install.folder / "LICENSE").read_text() == "Edited by the user\n", "An edited file was replaced")
        check(json.loads(install.settings.read_text())["futureSetting"] == {"keep": True}, "Settings were lost")
        terminal.write(CTRL_S)
        terminal.settle(1.5)
        saved = (install.project / "note.txt").read_text()
        check("unsaved" in saved and saved.count("X") == 1 and saved.count("Y") == 1, f"Saved {saved!r}")
        terminal.quit()
        terminal.wait("READY>", 30)
        # pyte has no alternate screen, so old frames stay until cleared.
        terminal.shell('$code = $LASTEXITCODE; clear; "exit-$code"' if WINDOWS else 'code=$?; clear; echo exit-$code',
                       "exit-0")
        check(not install.processes(), "A process is still running")
    finally:
        terminal.close()


def scenario_nothing_downloads_without_a_click(work, releases):
    """An automatic check only tells the user about the update."""
    install = Install(work, releases, mode="notify")
    terminal = Terminal(install)
    try:
        terminal.start_editor()
        releases.requests.clear()
        deadline = time.time() + 60
        while "Update available" not in terminal.text():
            check(time.time() < deadline, f"No automatic check:\n{terminal.text()}")
            terminal.keys("a", 1)
        terminal.wait("↑ Update", 5)
        terminal.settle(5)
        check(releases.requests == ["/latest/download/vtcode-update.json"], f"Requests: {releases.requests}")
        check(install.is_build(OLD), "The executable changed")
    finally:
        terminal.close()


def scenario_progress_is_visible_and_can_be_cancelled(work, releases):
    install = Install(work, releases)
    terminal = Terminal(install)
    releases.delay = 0.7
    try:
        terminal.start_editor()
        terminal.command("Update: Check for Updates")
        terminal.wait("Update available", 30)
        terminal.command("Update: Download Update")
        terminal.wait("Downloading update", 10)
        terminal.wait("━─", 60)
        check("Cancel Download" in terminal.text(), f"No way to cancel:\n{terminal.text()}")
        row = next(i for i, line in enumerate(terminal.screen.display) if "Cancel Download" in line)
        column = terminal.screen.display[row].index("Cancel Download")
        # A real click on the notice: press, then release.
        for end in "Mm":
            terminal.write(f"\x1b[<0;{column + 2};{row + 1}{end}")
        terminal.wait("Downloading update", 10, absent=True)
        terminal.wait("Update available", 30)
        count = len(releases.downloads())
        terminal.settle(3)
        check(len(releases.downloads()) == count, "Still downloading")
        releases.delay = 0.1
        terminal.command("Update: Download Update")
        terminal.wait("Update ready", 180)
        check("Downloading update" not in terminal.text(), "The old notice is still there")
        check(install.is_build(OLD), "Installed without a restart")
    finally:
        terminal.close()


def scenario_a_prepared_update_is_installed_on_exit(work, releases):
    """Only the last window to close installs it."""
    install = Install(work, releases)
    model = install.folder / ".vtcode/models" / MODEL_FILE
    model.parent.mkdir(parents=True)
    model.write_bytes(b"Already installed model")
    terminal, other = Terminal(install), None
    try:
        terminal.start_editor()
        terminal.download(NEW)
        other = Terminal(install)
        (install.folder / "second").mkdir()
        (install.folder / "second/two.txt").write_text("second file\n")
        other.start_editor("second/two.txt", "second file")
        terminal.quit()
        terminal.wait("READY>", 30)
        check(install.is_build(OLD), "Installed while another window was open")
        other.quit()
        other.wait("READY>", 30)
        check(install.is_build(NEW), "Not installed on the last exit")
        check(install.version() == NEW, "Wrong version")
        check(model.read_bytes() == b"Already installed model", "The model was replaced by the GUI update")
        check(not any(path.endswith(MODEL_FILE) for path in releases.downloads()), "The GUI updater fetched weights")
    finally:
        terminal.close()
        if other:
            other.close()


def scenario_a_second_window_keeps_working_and_can_restart(work, releases):
    """A window that stays open after another one updated can still restart."""
    install = Install(work, releases)
    terminal, other = Terminal(install), None
    try:
        other = Terminal(install)
        (install.folder / "second").mkdir()
        (install.folder / "second/two.txt").write_text("second file\n")
        other.start_editor("second/two.txt", "second file")
        terminal.start_editor()
        terminal.download(NEW)
        terminal.restart()
        terminal.wait(f"You are now using VTCode {NEW}.", 60)
        deadline = time.monotonic() + 30
        trial = install.state / "trial.json"
        while trial.exists() and time.monotonic() < deadline:
            terminal.settle(0.2)
        check(not trial.exists(), "The new window did not finish its startup trial")
        check(install.is_build(NEW), "Not installed")
        check(OLD in other.about(), "The other window changed version")
        check(install.backup(OLD).exists(), "The running version's file is gone")
        other.command("Update: Check for Updates")
        other.wait("Restart to Update", 30)
        other.restart()
        other.settle(4)
        other.wait("second file", 60)
        check(NEW in other.about(), "The other window did not update")
    finally:
        terminal.close()
        if other:
            other.close()


def scenario_command_line_update_and_rollback(work, releases):
    install = Install(work, releases)
    model = install.folder / ".vtcode/models" / MODEL_FILE
    output = install.run("--update")
    check(f"Updated VTCode {OLD} to {NEW}" in output, output)
    check(install.version() == NEW and install.is_build(NEW), "Not updated")
    check(not model.exists(), "The CLI updater installed weights")
    model.parent.mkdir(parents=True)
    model.write_bytes(b"Already installed model")
    check("up to date" in install.run("--update"), "Updated twice")
    check(f"Returned to VTCode {OLD}" in install.run("--rollback"), "No rollback")
    check(install.version() == OLD and install.is_build(OLD), "Not rolled back")
    check("no previous version" in install.run("--rollback", expect=1), "Rolled back twice")
    # An explicit update still works after a rollback.
    install.run("--update")
    check(install.version() == NEW, "Could not update again")
    check(model.read_bytes() == b"Already installed model", "The CLI updater replaced the model")
    check(not any(path.endswith(MODEL_FILE) for path in releases.downloads()), "The CLI updater fetched weights")


def scenario_successful_headless_launch_removes_the_backup(work, releases):
    install = Install(work, releases)
    install.run("--update")
    check(install.version() == NEW and install.backup(OLD).is_file(), "Missing trial backup")
    install.run("--headless", "missing-directory", expect=1)
    check(install.backup(OLD).is_file(), "Failed server startup discarded the backup")
    install.run("--headless", "project")
    check(not install.backup(OLD).exists(), "Healthy server kept the backup")
    check("no previous version" in install.run("--rollback", expect=1), "Stale rollback target")


def scenario_untrusted_updates_change_nothing(work, releases):
    """Wrong keys, changed archives and replayed releases are refused."""
    install = Install(work, releases)
    good = dict(releases.files)
    _, other = subprocess.run([releases.signer, "generate", releases.folder / "other.key"], check=True,
                              capture_output=True, text=True).stdout.strip().rsplit("\n", 1)
    install.env["VTCODE_UPDATE_TEST_KEY"] = other
    check("not signed" in install.run("--update", expect=1), "Accepted an unknown key")
    install.env["VTCODE_UPDATE_TEST_KEY"] = releases.public

    archive = next(name for name in releases.files if name.startswith(f"{NEW}/vtcode-{NEW}"))
    changed = bytearray(good[archive])
    changed[len(changed) // 2] ^= 1
    releases.files[archive] = bytes(changed)
    check("does not match" in install.run("--update", expect=1), "Accepted a changed archive")
    releases.files[archive] = good[archive][:-1000]
    install.run("--update", expect=1)
    releases.files.update(good)

    check(install.is_build(OLD) and install.version() == OLD, "The executable changed")
    leftovers = [path.name for path in install.folder.glob(".vtcode-*")]
    check(not leftovers, f"Left behind: {leftovers}")

    # After a newer release was seen, an older signed one is a replay.
    releases.latest = NEXT
    install.run("--update")
    install.run("--rollback")
    releases.latest = NEW
    check("withdrawn" in install.run("--update"), "Accepted a replayed release")
    check(install.version() == OLD, "Installed a replayed release")


def scenario_an_interrupted_download_continues(work, releases):
    install = Install(work, releases)
    releases.delay = 0.7
    process = subprocess.Popen([install.exe, "--update"], env=install.env, cwd=install.folder,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    part = None
    deadline = time.time() + 60
    while part is None or part.stat().st_size < 5_000_000:
        check(process.poll() is None and time.time() < deadline, "The download ended too soon")
        part = next(install.state.glob("*.part"), None) if install.state.exists() else None
        time.sleep(0.05)
    process.kill()
    process.wait()
    size = part.stat().st_size
    check(install.version() == OLD, "Killing the download broke the install")
    releases.delay = 0
    starts = []
    original = releases.requests
    releases.requests = []
    install.run("--update")
    starts = releases.downloads()
    releases.requests = original + releases.requests
    whole = len(releases.files[next(n for n in releases.files if n.startswith(f"{NEW}/vtcode-{NEW}"))])
    expected = -(-(whole - size) // (4 * 1024 * 1024))
    check(len(starts) <= expected + 1, f"Downloaded again from the start: {len(starts)} parts, not {expected}")
    check(install.version() == NEW, "Not updated")


def scenario_a_crashing_version_is_rolled_back(work, releases):
    """Two crashes restore the previous version, which opens the same file."""
    install = Install(work, releases)
    releases.latest = CRASHING
    install.run("--update")
    check(install.version() == CRASHING, "Not updated")
    terminal = Terminal(install)
    try:
        run = ".\\vtcode.exe project/note.txt" if WINDOWS else "./vtcode project/note.txt"
        for attempt in (1, 2):
            terminal.write("clear" + ENTER)
            terminal.settle(1)
            terminal.write(f"{run}; echo crash{attempt}-" + ("$(1+1)" if WINDOWS else "$((1+1))") + ENTER)
            terminal.wait(f"crash{attempt}-2", 60)
            check(install.is_build(CRASHING), f"Rolled back after crash {attempt}, which is too early")
        terminal.start_editor()
        check(install.is_build(OLD), "Not rolled back")
        check(OLD in terminal.about(), "Wrong version is running")
        terminal.keys("Z")
        terminal.wait("Z", 10)
        # The rolled-back version is still there for a deliberate retry.
        state = json.loads((install.state / "state.json").read_text())
        check(CRASHING in state["skipped"], f"State: {state}")
    finally:
        terminal.close()


def scenario_updates_can_be_turned_off(work, releases):
    install = Install(work, releases)
    (install.folder / "updates-disabled").touch()
    check("turned off" in install.run("--update", expect=1), "Ignored updates-disabled")
    (install.folder / "updates-disabled").unlink()
    install.env["VTCODE_DISABLE_UPDATES"] = "1"
    check("turned off" in install.run("--update", expect=1), "Ignored VTCODE_DISABLE_UPDATES")
    check(install.is_build(OLD), "The executable changed")


def main():
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8", errors="replace")
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--work", type=Path, default=Path(tempfile.gettempdir()) / "vtcode-updates",
                        help="Scratch folder for builds and installs")
    parser.add_argument("--reuse-builds", action="store_true", help="Use the builds from the last run")
    parser.add_argument("--only", help="Run scenarios whose name contains this text")
    args = parser.parse_args()
    work = args.work.resolve()
    builds = build(work, args.reuse_builds)
    failures = 0
    for name, scenario in list(globals().items()):
        if not name.startswith("scenario_") or (args.only and args.only not in name):
            continue
        run = Path(tempfile.mkdtemp(prefix="run-", dir=work))
        releases = Releases(run, builds)
        started = time.time()
        try:
            scenario(run, releases)
            print(f"ok    {name[9:]} ({time.time() - started:.0f} s)", flush=True)
        except Exception as error:
            failures += 1
            print(f"FAIL  {name[9:]}: {error}", flush=True)
            if not isinstance(error, AssertionError):
                traceback.print_exc()
        finally:
            releases.server.shutdown()
            time.sleep(0.5)
            shutil.rmtree(run, ignore_errors=True)
    return failures


if __name__ == "__main__":
    sys.exit(main())
