#!/usr/bin/env python3
"""Replay English Vim Tutor 1.7 in installed Vim and VT Code on Windows.

Both editors receive keyboard input in pseudoterminals. Checkpoints compare
saved edits, cursor positions, and visible command feedback. Each exercise
uses fresh copies of the installed tutor and isolated editor settings.

    uv pip install pywinpty pyte
    python scripts/drive_vim_tutor.py
    python scripts/drive_vim_tutor.py --vim C:/path/to/vim.exe 5.3 7.1
"""

import argparse
import concurrent.futures
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass

import drive_vim_mode as driver
from drive_vim_mode import CR, ESC, Editor, ctrl, wait_for

ROOT = pathlib.Path(__file__).resolve().parent.parent
ARROWS = ("\x1bOD", "\x1bOB", "\x1bOA", "\x1bOC")
LESSONS = tuple(
    f"{chapter}.{exercise}"
    for chapter, total in enumerate((6, 7, 4, 4, 4, 5, 3), start=1)
    for exercise in range(1, total + 1)
)


@dataclass(frozen=True)
class Fixture:
    vim: pathlib.Path
    tutor: pathlib.Path
    lines: list[str]
    starts: dict[str, int]
    msys: bool


def installed_vim():
    if vim := shutil.which("vim"):
        return pathlib.Path(vim)
    for variable in ("ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"):
        if directory := os.environ.get(variable):
            for install in ("Git", "Programs/Git"):
                vim = pathlib.Path(directory) / install / "usr/bin/vim.exe"
                if vim.is_file():
                    return vim
    return None


def installed_runtime(vim, work, msys):
    subprocess.run(
        [vim, "-Nu", "NONE", "-i", "NONE", "-n", "-es",
         "-c", "call writefile([$VIMRUNTIME], 'runtime-path')", "-c", "qa!"],
        cwd=work, check=True, timeout=15,
    )
    runtime = (work / "runtime-path").read_text(encoding="utf-8").strip()
    if msys:
        runtime = subprocess.run(
            [vim.with_name("cygpath.exe"), "-w", runtime],
            check=True, capture_output=True, text=True, timeout=10,
        ).stdout.strip()
    return pathlib.Path(runtime)


def normalize(screen_text):
    # Ignore Vim's private terminal-mode queries, which pyte treats as SGR.
    return original_normalize(re.sub(r"\x1b\[[?>][0-9;]*m", "", screen_text))


original_normalize = driver.normalize


class Lesson:
    def __init__(self, key, exe, is_vim, scratch, fixture):
        self.key = key
        self.fixture = fixture
        self.exe = fixture.vim if is_vim else exe
        self.vim = is_vim
        self.root = scratch / key / ("vim" if is_vim else "vt")
        self.root.mkdir(parents=True)
        self.file = self.root / "tutor.txt"
        self.file.write_bytes(fixture.tutor.read_bytes())
        if key == "7.2" and not self.vim:
            app = exe.parent / "startup-script"
            app.mkdir()
            self.exe = shutil.copy2(exe, app)
            settings = json.loads((exe.parent / "settings.json").read_text(encoding="utf-8"))
            settings["vimrcPath"] = str(self.root / "_vimrc")
            (app / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
        self.checkpoints = {}
        self.start()

    def start(self, filename="tutor.txt", vimrc="NONE"):
        args = ["-Nu", vimrc, "-n", "-i", "NONE", "--cmd", "set ruler backspace=indent,eol,start"] if self.vim else []
        if self.vim and self.fixture.msys:
            args += ["--cmd", "set shell=/usr/bin/bash"]
        self.e = Editor(self.exe, [*args, self.root / filename], self.root)
        self.e.settle(1.15)
        if not self.e.alive():
            raise RuntimeError(f"Startup failed for {filename}: {self.screen()[-300:]}")

    def screen(self):
        return "\n".join(self.e.lines())

    def keys(self, seq):
        self.e.keys(seq, pause=0.033)

    def special(self, seq):
        self.e.process.write(seq)
        self.e.settle(0.13)

    def ex(self, command):
        self.keys(":" + command + CR)
        self.e.settle(0.30)

    def go(self, text):
        first = self.fixture.starts[self.key] - 1
        row = next(
            i for i, line in enumerate(self.fixture.lines[first:], first + 1) if text in line
        )
        self.keys(f"{row}Gzz")
        return row

    def part(self, lineno, char=0):
        self.keys(f"{lineno}G0" + (f"{char}l" if char else ""))

    def record(self, name, data):
        self.checkpoints[name] = data

    def sees(self, name, text):
        self.record(name, text in self.screen())

    def match_appearance(self, word):
        """Colors of visible search matches, keyed by screen position."""
        matches = {}
        for row, text in enumerate(self.e.lines()[:-1]):
            for match in re.finditer(re.escape(word), text):
                col = match.start()
                chars = (self.e.screen.buffer[row][col + i] for i in range(len(word)))
                matches[row, col] = tuple((char.fg, char.bg, char.reverse) for char in chars)
        return matches

    def pos(self, name, line_only=False):
        if self.vim:
            out = self.root / "pos"
            out.unlink(missing_ok=True)
            self.e.process.write(":call writefile([line('.'),col('.')],'pos')\r")
            if not wait_for(self.e, out.is_file):
                raise RuntimeError(f"Vim did not report a position after {name}")
            vals = out.read_text().splitlines()
        else:
            self.e.process.write(":echo line('.') col('.')\r")
            pattern = re.compile(r"NORMAL\s+(\d+)\s+(\d+)\s*$")
            wait_for(self.e, lambda: pattern.search(self.e.status()))
            match = pattern.search(self.e.status())
            vals = match.groups() if match else []
        if len(vals) != 2:
            raise RuntimeError(f"Could not observe the cursor after {name}: {self.e.status()}")
        line, col = map(int, vals)
        self.record(name, line if line_only else (line, max(1, col)))

    def save(self):
        self.ex("w")
        self.e.settle(0.22)
        return self.file.read_text(encoding="utf-8").splitlines()

    def disk(self, name, file):
        p = self.root / file
        self.record(name, p.read_text(encoding="utf-8").splitlines() if p.exists() else None)

    def exited(self, name):
        self.e.settle(0.5)
        self.record(name, not self.e.alive())

    def editing(self, row, marker, keys):
        self.part(row, self.fixture.lines[row - 1].index(marker))
        self.keys(keys)

    def shell(self, command):
        self.ex("!" + command)
        self.e.settle(0.55)

    def dismiss_output(self):
        if self.vim or "Press ENTER" in self.screen() or "Press Enter" in self.screen():
            self.keys(CR)
        self.e.settle(0.35)

def basic_editing(lesson, key):
    tutor = lesson.fixture.lines
    esc = ESC
    if key == "1.1":
        lesson.keys("15j")
        lesson.pos("repeated j")
        lesson.keys("k07l")
        for key in "hjkl":
            lesson.keys(key)
            lesson.pos(f"motion {key}")
        for label, arrow in zip(("left", "down", "up", "right"), ARROWS):
            lesson.special(arrow)
            lesson.pos(f"arrow {label}")
    elif key == "1.2":
        lesson.go("Lesson 1.2:")
        lesson.keys("ix" + esc)
        lesson.ex("q!")
        lesson.exited(":q! exits")
        lesson.record("unsaved edit discarded", lesson.file.read_bytes() == lesson.fixture.tutor.read_bytes())
        lesson.e.close()
        lesson.start()
        lesson.go("Lesson 1.2:")
        lesson.sees("tutor reopened", "EXITING VIM")
    elif key == "1.3":
        row = lesson.go("The ccow jumpedd")
        src = tutor[row - 1]
        extra = [
            src.index(word) + off
            for word, off in [("ccow", 0), ("jumpedd", 6), ("ovverr", 1),
                              ("ovverr", 5), ("thhe", 1), ("mooon", 1)]
        ]
        for col in sorted(extra, reverse=True):
            lesson.part(row, col)
            lesson.keys("x")
        lesson.record("corrected line", lesson.save()[row-1])
    elif key == "1.4":
        row = lesson.go("There is text misng")
        for marker, text in [(".", "line"), ("this", "from "), ("ng", "si"), ("text", "some ")]:
            lesson.editing(row, marker, "i" + text + esc)
        lines = lesson.save()
        lesson.record("corrected line", lines[row-1])
    elif key == "1.5":
        row = lesson.go("---> There is some text missing from th")
        lesson.keys("Ais line." + esc)
        other = lesson.go("---> There is also some text miss")
        lesson.keys("Aing here." + esc)
        lines = lesson.save()
        lesson.record("completed lines", [lines[row-1], lines[other-1]])
    elif key == "1.6":
        lesson.e.close()
        (lesson.root / "file.txt").write_bytes(b"first\nsecond\n")
        lesson.start("file.txt")
        lesson.keys("dwAthird" + esc)
        lesson.ex("wq")
        lesson.exited(":wq exits")
        lesson.disk(":wq saves", "file.txt")
        lesson.e.close()
        lesson.start("new.txt")
        lesson.keys("ifirst" + esc)
        lesson.ex("wq")
        lesson.exited(":wq exits a new file")
        lesson.disk(":wq creates new file", "new.txt")


def deletion_and_undo(lesson, key):
    tutor = lesson.fixture.lines
    if key == "2.1":
        row = lesson.go("There are a some words")
        lesson.ex("set showcmd")
        for word in reversed(["a some", "fun", "paper"]):
            lesson.editing(row, word, "d")
            lesson.e.settle(0.14)
            lesson.record("pending operator", bool(re.search(r"(?:^|\s)d(?:\s|$)", lesson.e.status())))
            lesson.keys("w")
        lesson.record("corrected line", lesson.save()[row-1])
    elif key == "2.2":
        row = lesson.go("Somebody typed")
        lesson.editing(row, ". end", "ld$")
        lesson.record("corrected line", lesson.save()[row-1])
    elif key == "2.3":
        row = lesson.go("A short list of motions:")
        lesson.keys("0w")
        lesson.pos("w")
        lesson.keys("e")
        lesson.pos("e")
        lesson.keys("$")
        lesson.pos("$")
        lesson.keys("0wde")
        lesson.record("de", lesson.save()[row-1])
    elif key == "2.4":
        lesson.go("This is just a line with words")
        for count in ["2w", "3e", "0", "4w", "2e", "0"]:
            lesson.keys(count)
            lesson.pos(count)
    elif key == "2.5":
        row = lesson.go("this ABC DE")
        for word, count in reversed([("ABC",2),("FGHI",4),("Q RS",3)]):
            lesson.editing(row, word, f"d{count}w")
        lesson.record("corrected line", lesson.save()[row-1])
    elif key == "2.6":
        row = lesson.go("2)  Mud is fun")
        lesson.keys("ddj2dd")
        lesson.record("remaining poem", lesson.save()[row-2:row+2])
    elif key == "2.7":
        row = lesson.go("Fiix the errors oon")
        src = tutor[row-1]
        lesson.editing(row, "iix", "xu")
        lesson.record("u", lesson.save()[row-1])
        for part in reversed(["iix", "oon", "hhis", "eeplace", "tth"]):
            lesson.part(row, src.index(part))
            lesson.keys("x")
        lesson.record("fixed line", lesson.save()[row-1])
        lesson.keys("U")
        lesson.record("U", lesson.save()[row-1])
        lesson.keys("uuu")
        lesson.record("undo U and x", lesson.save()[row-1])
        lesson.keys(ctrl("r")*3)
        lesson.record("redo", lesson.save()[row-1])


def put_and_change(lesson, key):
    tutor = lesson.fixture.lines
    esc = ESC
    bs = "\x7f"
    if key == "3.1":
        row = lesson.go("d) Can you learn too?")
        lesson.keys(f"ddjpjdd{row-1}Gp")
        lesson.record("reordered lines", lesson.save()[row-1:row+3])
    elif key == "3.2":
        row = lesson.go("Whan this lime")
        src, target = tutor[row-1:row+1]
        for i, (old, new) in enumerate(zip(src, target)):
            if old != new:
                lesson.part(row, i)
                lesson.keys("r"+new)
        lesson.record("corrected line", lesson.save()[row-1])
    elif key == "3.3":
        row = lesson.go("This lubw")
        for marker, text in reversed([("ubw","ine"),("wptfd","words"),("mrrf","need"),("usf","using")]):
            lesson.editing(row, marker, "ce"+text+esc)
        lesson.record("corrected line", lesson.save()[row-1])
    elif key == "3.4":
        row = lesson.go("needs some help")
        lesson.editing(row, "some help", "c$to bx"+bs+"e corrected using the  c$  command."+esc)
        lesson.record("corrected line", lesson.save()[row-1])


def navigation_and_search(lesson, key):
    tutor = lesson.fixture.lines
    if key == "4.1":
        row = lesson.go("Lesson 4.1:")
        if lesson.vim:
            lesson.ex("set noruler")
        lesson.keys(ctrl("g"))
        lesson.e.settle(0.20)
        lesson.sees("CTRL-G shows filename", "tutor.txt")
        lesson.sees("CTRL-G shows current line", f"line {row} of {len(tutor)}")
        for name, k in [("bottom","G"),("top","gg"),("number G",f"{row}G")]:
            lesson.keys(k)
            lesson.e.settle(0.24)
            lesson.pos(name, True)
    elif key == "4.2":
        lesson.go("Lesson 4.2:")
        for name, keys in [("forward","/errroor"+CR),("n","n"),("N","N"),("backward","?errroor"+CR),("older",ctrl("o")),("older twice",ctrl("o")),("newer",ctrl("i")),("wrap","G/errroor"+CR)]:
            lesson.keys(keys)
            lesson.pos(name)
    elif key == "4.3":
        row = lesson.go("This ( is a test line")
        for text in ["( is","['s","{'s","('s"]:
            lesson.part(row, tutor[row-1].index(text))
            lesson.keys("%")
            lesson.pos(f"% from {text}")
            lesson.keys("%")
            lesson.pos(f"round trip {text}")
    elif key == "4.4":
        row = lesson.go("thee best time")
        lesson.ex("s/thee/the")
        lesson.record("single", lesson.save()[row-1])
        lesson.ex("s/thee/the/g")
        lesson.record("global line", lesson.save()[row-1])
        lesson.ex(f"{row},{row+1}s/the/THE/g")
        lesson.record("range", lesson.save()[row-1])
        lesson.ex("%s/errroor/ERR/g")
        lesson.record("whole file", sum(s.count("ERR") for s in lesson.save()))
        lesson.ex(r"%s/\<CTRL\>/Control/gc")
        lesson.e.settle(0.35)
        lesson.record("confirm prompt", "replace with" in lesson.screen().lower())
        lesson.keys("ynq")
        lesson.record("confirmed replacement", sum(s.count("Control") for s in lesson.save()))


def files_and_shell(lesson, key):
    tutor = lesson.fixture.lines
    esc = ESC
    if key in ("5.1","5.2","5.3","5.4"):
        listing = "ls" if lesson.vim and lesson.fixture.msys else "dir"
        if key in ("5.1","5.2"):
            lesson.shell(listing)
            lesson.sees("shell shows tutor file", "tutor.txt")
            lesson.dismiss_output()
        if key == "5.2":
            lesson.keys("ggA edit"+esc)
            lesson.ex("w TEST")
            lesson.disk("whole file written", "TEST")
            lesson.keys(ctrl("g"))
            lesson.record("original filename remains active", "tutor.txt\"" in lesson.e.status())
            lesson.shell(listing)
            lesson.sees("shell shows TEST", "TEST")
            lesson.dismiss_output()
            lesson.shell("rm TEST" if lesson.vim and lesson.fixture.msys else "del TEST")
            lesson.dismiss_output()
            lesson.record("test copy deleted", not (lesson.root/"TEST").exists())
        if key == "5.3":
            row = lesson.go("1. Move the cursor to this line.")
            end = next(i for i in range(row,len(tutor)) if "5. Vim will write" in tutor[i-1])
            lesson.keys("0lv")
            if not wait_for(lesson.e, lambda: "VISUAL" in lesson.e.status()):
                raise RuntimeError("Visual mode did not start")
            lesson.keys(f"{end - row}jl:")
            has_range = wait_for(lesson.e, lambda: lesson.e.status().lstrip().startswith(":'<,'>"))
            lesson.record("visual Ex range", has_range)
            if not has_range:
                return
            lesson.keys("w TEST" + CR)
            p = lesson.root/"TEST"
            lesson.record(
                "writes whole selected lines",
                p.read_text(encoding="utf-8").splitlines() if wait_for(lesson.e, p.is_file) else None,
            )
            lesson.keys(ctrl("g"))
            lesson.record(
                "original file remains active",
                wait_for(lesson.e, lambda: '"tutor.txt"' in lesson.e.status()),
            )
        if key == "5.4":
            (lesson.root/"TEST").write_bytes(b"  selected lesson line\ninserted text\n")
            row = lesson.go("1. Place the cursor just above this line.")
            lesson.keys("k$")
            lesson.ex("r TEST")
            lesson.pos("first inserted line")
            lesson.record("retrieved file", lesson.save()[row-1:row+1])
            lesson.go("1. Place the cursor just above this line.")
            lesson.ex("r !echo external text")
            lines = lesson.save()
            lesson.record("read shell output", any(line.rstrip() == "external text" for line in lines))
            lesson.ex("r !cd ." if not (lesson.vim and lesson.fixture.msys) else "r !true")
            lesson.record("empty shell output", len(lesson.save()))


def open_replace_yank_and_options(lesson, key):
    tutor = lesson.fixture.lines
    esc = ESC
    if key == "6.1":
        row = lesson.go("---> After typing  o")
        lesson.ex("set noai")
        lesson.keys("oopened below"+esc)
        lesson.keys("2jOopened above"+esc)
        lesson.ex("set ai")
        lesson.keys("jOindented above"+esc)
        lesson.record("opened lines", lesson.save()[row-1:row+5])
    elif key == "6.2":
        row = lesson.go("This li will allow")
        lesson.keys("0")
        for step, text in [("3e","ne"),("5e","ice"),("e","ng")]:
            lesson.keys(step + "a" + text + esc)
        lesson.record("appended words", lesson.save()[row-1])
    elif key == "6.3":
        row = lesson.go("Adding 123 to xxx")
        for i, text in [(tutor[row-1].rindex("xxx"),"579"),(tutor[row-1].index("xxx"),"456")]:
            lesson.part(row,i)
            lesson.keys("R"+text+esc)
        lesson.record("replaced words", lesson.save()[row-1])
    elif key == "6.4":
        row = lesson.go("a) this is the first item.")
        src = tutor[row-1]
        lesson.part(row,src.index(")")+1)
        lesson.keys("v"+str(src.index("first")-src.index(")")-3)+"lyj$pa second"+esc)
        lesson.part(row,src.index(" item."))
        lesson.keys("v$yj$p")
        lesson.record("yanked phrases", lesson.save()[row-1:row+1])
        lesson.part(row, src.index("first"))
        lesson.keys("ywj$pa!" + esc)
        lesson.record("word yank", lesson.save()[row])
        lesson.keys("kyyp")
        lesson.record("line yank", lesson.save()[row-1:row+1])
    elif key == "6.5":
        lesson.go("Lesson 6.5:")
        for name, keys in [("initial","/ignore"+CR),("repeat 1","n"),("repeat 2","n"),("case-insensitive",":set ic"+CR+"n"),("case-insensitive again","n"),("incremental and highlight",":set hls is"+CR+"/ignore"+CR),("disable ignore case",":set noic"+CR+"n"),("inline ignore case",":nohlsearch"+CR+"/ignore\\c"+CR)]:
            lesson.keys(keys)
            lesson.pos(name)
        before = lesson.match_appearance("ignore")
        lesson.ex("nohlsearch")
        after = lesson.match_appearance("ignore")
        lesson.record("nohlsearch removes visible highlights", changed_appearance(before, after))
        lesson.go("Lesson 6.5:")
        # A match below the viewport makes incremental movement observable
        # while the command line is still open.
        distant = "Modified for Vim by Bram Moolenaar"
        lesson.keys("/" + distant)
        lesson.e.settle(0.30)
        lesson.record("incsearch previews a distant match before Enter",
                 any(distant in line for line in lesson.e.lines()[:-1]))
        lesson.keys(ESC)
        lesson.pos("Escape restores the pre-search position", line_only=True)
        lesson.keys(":set hls? is? ic?"+CR)
        for token in ("hlsearch","incsearch","noignorecase"):
            lesson.sees(f"option feedback {token}",token)


def help_startup_and_completion(lesson, key):
    esc = ESC
    if key == "7.1":
        for name, cmd, sample in [("default","help","VIM - main help file"),("motion","help w","words forward"),("command-line key","help c_CTRL-D","List names that match"),("insert index","help insert-index","Insert mode"),("manual","help user-manual","Table Of Contents")]:
            lesson.ex(cmd)
            if name == "default":
                lesson.sees("help is visible", "help.txt")
                lesson.keys(ctrl("w")*2)
                lesson.keys(ctrl("g"))
                lesson.e.settle(0.25)
                lesson.record("Ctrl-W Ctrl-W returns to tutor", '"tutor.txt"' in lesson.e.status())
                lesson.keys(ctrl("w")*2)
            lesson.sees(name, sample)
            if re.search(r"E\d+:", lesson.e.status()) or "vimhelp.org" in lesson.e.status():
                continue
            lesson.ex("q")
        lesson.special("\x1bOP")
        lesson.sees("F1 opens help", "help.txt")
        if "help.txt" in lesson.screen():
            lesson.ex("q")
        lesson.keys(ctrl("g"))
        lesson.e.settle(0.25)
        lesson.record(":q closes help and leaves tutor", '"tutor.txt"' in lesson.e.status())
    elif key == "7.2":
        vimrc = "_vimrc"
        lesson.ex("e " + vimrc)
        lesson.ex("r $VIMRUNTIME/vimrc_example.vim")
        lesson.ex("w")
        lesson.e.settle(0.45)
        p = lesson.root/vimrc
        text = p.read_text(encoding="utf-8") if p.exists() else ""
        lesson.record("reads and saves example startup script", "An example for a vimrc file" in text)
        lesson.record("startup script file present", p.exists())
        lesson.ex("help vimrc-intro")
        lesson.sees("vimrc-intro help", "vimrc-intro")
        if "usr_05.txt" in lesson.screen():
            lesson.ex("q")
        # Verify on restart that both editors read the script we just wrote.
        lesson.keys("Go" + "nnoremap Q 20G" + esc)
        lesson.ex("w")
        lesson.e.close()
        lesson.start(vimrc=p.as_posix())
        lesson.keys("Q")
        lesson.pos("startup mapping loaded", line_only=True)
    elif key == "7.3":
        lesson.ex("set nocp")
        lesson.shell("ls" if lesson.vim and lesson.fixture.msys else "dir")
        lesson.dismiss_output()
        lesson.keys(":e"+ctrl("d"))
        lesson.e.settle(0.40)
        lesson.sees("Ctrl-D lists commands", "echo" )
        lesson.record("Ctrl-D preserves typed prefix", lesson.e.status().strip().endswith(":e"))
        lesson.keys("d\t")
        lesson.e.settle(0.30)
        lesson.record("Tab expands command", ":edit" in lesson.e.status())
        (lesson.root/"FILE.txt").write_bytes(b"completion fixture\n")
        lesson.keys(" FIL\t")
        lesson.record("Tab expands filename", ":edit FILE.txt" in lesson.e.status())
        lesson.keys(CR)
        lesson.e.settle(0.55)
        lesson.sees("completion opens file", "completion fixture")
        lesson.keys(":help insert-ind\t")
        lesson.record("Tab expands a help topic", ":help insert-index" in lesson.e.status())
        lesson.keys(ESC)


CHAPTERS = (
    basic_editing,
    deletion_and_undo,
    put_and_change,
    navigation_and_search,
    files_and_shell,
    open_replace_yank_and_options,
    help_startup_and_completion,
)


def changed_appearance(before, after):
    return any(before[pos] != after[pos] for pos in before.keys() & after.keys())


def run_one(key, exe, is_vim, root, fixture):
    lesson = Lesson(key, exe, is_vim, root, fixture)
    try:
        chapter = int(key.split('.')[0])
        CHAPTERS[chapter - 1](lesson, key)
    except (RuntimeError, OSError, StopIteration) as error:
        lesson.record("replay error", str(error) or type(error).__name__)
    finally:
        screen = lesson.screen()
        lesson.e.close()
    return lesson.checkpoints, screen



def summarize(runs, lessons, failures):
    def short(value):
        display = repr(value)
        return display if len(display) <= 300 else display[:300] + "…"

    passed = 0
    for lesson in lessons:
        expected, vim_screen = runs[lesson, True]
        actual, vt_screen = runs[lesson, False]
        differences = [
            (label, expected.get(label), actual.get(label))
            for label in dict.fromkeys([*expected, *actual])
            if actual.get(label) != expected.get(label)
            or expected.get(label) is False
            or expected.get(label) is None
            or label == "replay error"
        ]
        if differences:
            print(f"FAIL {lesson}")
            for label, vim, vtcode in differences:
                print(f"  {label}: Vim {short(vim)}, VT Code {short(vtcode)}")
            if failures:
                failures.mkdir(parents=True, exist_ok=True)
                (failures / f"{lesson}-vim.txt").write_text(vim_screen, encoding="utf-8")
                (failures / f"{lesson}-vtcode.txt").write_text(vt_screen, encoding="utf-8")
        else:
            print(f"OK   {lesson} ({len(actual)} checks)")
            passed += 1
    print(f"{passed}/{len(lessons)} exercises match")
    return int(passed != len(lessons))


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=pathlib.Path, default=ROOT / "target/debug/vtcode.exe")
    parser.add_argument("--vim", type=pathlib.Path, default=installed_vim())
    parser.add_argument("--runtime", type=pathlib.Path, help="Vim runtime directory")
    parser.add_argument("--failures", type=pathlib.Path, help="Save terminal screens for mismatches")
    parser.add_argument("--jobs", type=int, default=2, help="Concurrent terminal sessions")
    parser.add_argument("lessons", nargs="*", metavar="LESSON")
    args = parser.parse_args()
    if args.vim is None or not args.vim.is_file():
        parser.error("provide the path to an installed Vim with --vim")
    if not args.exe.is_file():
        parser.error("build VT Code or provide its executable with --exe")
    lessons = args.lessons or LESSONS
    if invalid := set(lessons) - set(LESSONS):
        parser.error(f"unknown exercise: {', '.join(sorted(invalid))}")
    if args.jobs < 1:
        parser.error("--jobs must be positive")

    driver.normalize = normalize
    os.environ["TERM"] = "xterm-256color"
    # The replay inspects rendered search highlights as well as screen text.
    os.environ.pop("NO_COLOR", None)
    vim = args.vim.resolve()
    msys = vim.with_name("msys-2.0.dll").is_file()
    if msys:
        os.environ["PATH"] += os.pathsep + str(vim.parent)

    with tempfile.TemporaryDirectory(prefix="vtcode-vimtutor-") as tmp:
        scratch = pathlib.Path(tmp)
        runtime = (args.runtime or installed_runtime(vim, scratch, msys)).resolve()
        os.environ["VIMRUNTIME"] = runtime.as_posix()
        tutor = runtime / "tutor/tutor"
        lines = tutor.read_text(encoding="utf-8").splitlines()
        starts = {}
        for i, line in enumerate(lines, 1):
            if match := re.match(r"^\s*Lesson (\d\.\d):", line):
                starts[match[1]] = i
        if tuple(starts) != LESSONS:
            parser.error(f"expected the English Vim Tutor 1.7 at {tutor}")
        fixture = Fixture(vim, tutor, lines, starts, msys)

        app = scratch / "app"
        app.mkdir()
        exe = pathlib.Path(shutil.copy2(args.exe, app / "vtcode.exe"))
        settings = {
            "vimMode": True,
            "quickSuggestions": False,
            "showMinimap": False,
            "trimTrailingOnSave": False,
        }
        (app / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
        (app / "vimrc").write_text('" isolated vimrc\n', encoding="utf-8")
        runs = {}
        with concurrent.futures.ThreadPoolExecutor(max_workers=args.jobs) as pool:
            futures = {
                pool.submit(run_one, lesson, exe, is_vim, scratch, fixture): (lesson, is_vim)
                for lesson in lessons
                for is_vim in (True, False)
            }
            for future in concurrent.futures.as_completed(futures):
                lesson, is_vim = futures[future]
                editor = "Vim" if is_vim else "VT Code"
                try:
                    runs[lesson, is_vim] = future.result()
                except Exception as error:
                    raise RuntimeError(f"{editor}: exercise {lesson} failed") from error
                print(f"Ran {lesson} in {editor}", flush=True)
        return summarize(runs, lessons, args.failures)


if __name__ == "__main__":
    sys.exit(main())
