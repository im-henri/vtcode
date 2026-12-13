"""Linux-only application benchmark on a dedicated loopback SSH connection.

Run from the repository root. See docs/remote-gui-app-benchmarks.md.
The SSH endpoint must log in as this user on this machine. Both viewers
and all injected input run on private displays. Startup is unmeasured.
"""

import argparse
import ctypes as c
import fcntl
import hashlib
import html
import json
import math
import os
import pty
import re
import secrets
import select
import shlex
import shutil
import socket
import statistics
import struct
import subprocess as sp
import sys
import tempfile
import termios
import threading
import time
from contextlib import ExitStack
from pathlib import Path

now = time.monotonic
wait = time.sleep
libc = c.CDLL(None)
X = c.CDLL("libX11.so.6")
xt = c.CDLL("libXtst.so.6")
damage = c.CDLL("libXdamage.so.1")
X.XOpenDisplay.restype = c.c_void_p
X.XGetImage.restype = c.c_void_p
damage.XDamageCreate.restype = c.c_ulong


class Image(c.Structure):
    _fields_ = [("size", c.c_int * 4), ("data", c.c_void_p)]


def pixels(display, win, rect):
    """Read 24-bit RGB in a 32-bit Xvfb pixmap, ignoring the padding byte."""
    x, y, w, h = rect
    p = c.c_void_p(X.XGetImage(display, win, x, y, w, h, -1, 2))
    if not p.value:
        raise RuntimeError("XGetImage failed")
    data = bytearray(c.string_at(c.cast(p, c.POINTER(Image)).contents.data, w * h * 4))
    X.XDestroyImage(p)
    data[3::4] = bytes(w * h)
    return data


def connection(stack, env):
    os.environ["XAUTHORITY"] = env["XAUTHORITY"]
    d = c.c_void_p(X.XOpenDisplay(env["DISPLAY"].encode()))
    if not d.value:
        raise RuntimeError(f"Could not open private display {env['DISPLAY']}")
    stack.callback(X.XCloseDisplay, d)
    return d


def stop(p):
    if p.poll() is None:
        p.terminate()
    try:
        p.wait(timeout=4)
    except sp.TimeoutExpired:
        p.kill()
        p.wait()


def spawn(stack, env, cmd, **kwargs):
    p = sp.Popen(cmd, env=env, **kwargs)
    stack.callback(stop, p)
    return p


def screen(stack, folder, name, args, integrated=None):
    auth = folder / name
    fields = [b"", b"", b"MIT-MAGIC-COOKIE-1", secrets.token_bytes(16)]
    auth.write_bytes(b"\xff\xff" + b"".join(struct.pack(">H", len(s)) + s for s in fields))
    display = ":" + str(32000 + secrets.randbelow(12000))
    env = dict(
        os.environ,
        HOME=str(folder),
        DISPLAY=display,
        XAUTHORITY=str(auth),
        XDG_SESSION_TYPE="x11",
        GDK_BACKEND="x11",
        TERM="xterm-256color",
    )
    for v in ("WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DBUS_SESSION_BUS_ADDRESS"):
        env.pop(v, None)
    server, opts = (
        (args.vnc, ["-geometry", "3840x2160", "-depth", "24", "-dpi", "100", *integrated])
        if integrated
        else (args.xvfb, ["-screen", "0", "4096x2304x24" if name == "local" else "3840x2160x24"])
    )
    proc = spawn(
        stack, env, [server, display, "-pn", "-nolisten", "tcp", "-auth", auth, "-noreset", *opts]
    )
    wait(0.35)
    if proc.poll() is not None:
        raise RuntimeError(f"Private X server {server} failed")
    return env, proc.pid


def tree(env):
    return sp.check_output(["xwininfo", "-root", "-tree"], env=env).decode(errors="replace")


def window(env, pattern, timeout=16):
    deadline = now() + timeout
    while now() < deadline:
        text = tree(env)
        for line in text.splitlines():
            if re.search(pattern, line, re.IGNORECASE):
                m = re.search(
                    r"(0x[0-9a-f]+).*?\s(\d+)x(\d+)[+-]\d+[+-]\d+\s+([+-]\d+)([+-]\d+)", line
                )
                if m and int(m[2]) > 300 and int(m[3]) > 200:
                    return (int(m[1], 16), *map(int, m.groups()[1:]))
        wait(0.1)
    raise RuntimeError(f"Missing {pattern} on {env['DISPLAY']}\n{text[:1400]}")


def children(pid):
    result = set()
    for f in Path(f"/proc/{pid}/task").glob("*/children"):
        try:
            result.update(map(int, f.read_text().split()))
        except (FileNotFoundError, ProcessLookupError):
            pass
    return result


def descendants(pid):
    ids = {int(pid)}
    for child in children(pid):
        ids.update(descendants(child))
    return ids


def cpu(ids, include_exited=False):
    """CPU milliseconds across all threads. Include reaped browser children when requested."""
    if not include_exited:
        # A keystroke can take much less than one /proc clock tick. The
        # display processes live for the whole sample, so use their precise
        # CPU clocks. Keep /proc for the browser's changing process tree.
        elapsed = 0
        for pid in ids:
            clock = c.c_int()
            error = libc.clock_getcpuclockid(pid, c.byref(clock))
            if error:
                raise OSError(error, os.strerror(error))
            elapsed += time.clock_gettime_ns(clock.value)
        return elapsed / 1e6
    ticks = 0
    for pid in ids:
        try:
            v = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
            ticks += sum(map(int, v[11:15]))
        except (ProcessLookupError, FileNotFoundError):
            pass
    return ticks * 1000 / os.sysconf("SC_CLK_TCK")


def traffic(port):
    s = sp.check_output(
        ["ss", "-ntii", "state", "established", "dst", f"127.0.0.1:{port}"]
    ).decode()

    def val(name):
        values = re.findall(name + r":(\d+)", s)
        if len(values) != 1:
            raise RuntimeError("Expected one dedicated SSH connection: " + s[:500])
        return int(values[0])

    return val("bytes_received"), val("bytes_sent")


def vtcode(stack, folder, env, args, ssh):
    """Launch a real editor on a PTY. Connect the app to its private GUI session."""
    pid_file = folder / "owner"
    workspace = folder / "work"
    workspace.mkdir()
    launch = folder / "launcher"
    launch.write_text(
        "#!/bin/sh\ncd "
        + shlex.quote(str(workspace))
        + " || exit 1\n"
        + "echo $$ > "
        + shlex.quote(str(pid_file))
        + "\nexec "
        + shlex.quote(args.vtcode)
        + " --headless\n"
    )
    launch.chmod(0o700)
    master, slave = pty.openpty()
    stack.callback(os.close, master)
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
    client = spawn(
        stack,
        env,
        [
            args.vtcode,
            "--remote",
            args.host,
            "--remote-gui",
            "--ssh-command",
            shlex.join(ssh + ["-tt" if args.pty else "-T"]),
            "--remote-command",
            str(launch),
        ],
        cwd=workspace,
        stdin=slave,
        stdout=slave,
        stderr=slave,
    )
    os.close(slave)

    def drain():
        try:
            while os.read(master, 65536):
                pass
        except OSError:
            pass

    threading.Thread(target=drain, daemon=True).start()
    deadline = now() + 20
    key = None
    while now() < deadline and client.poll() is None:
        wait(0.1)
        if not pid_file.exists():
            continue
        raw_pid = pid_file.read_text().strip()
        if not raw_pid:
            continue
        owner = int(raw_pid)
        for child in children(owner):
            try:
                cmd = Path(f"/proc/{child}/cmdline").read_bytes().split(b"\0")
            except FileNotFoundError:
                continue
            if b"--gui-serve" in cmd:
                key = cmd[-2].decode()
        if key:
            break
    if not key:
        raise RuntimeError("The SSH session did not start a local VTCode GUI server")
    wait(1)
    out = (
        sp.check_output(
            [args.vtcode, "--gui-shell", key],
            env=dict(env, SHELL="/bin/sh"),
            input=b'echo "$DISPLAY $XAUTHORITY $DBUS_SESSION_BUS_ADDRESS"\n',
            timeout=6,
        )
        .decode()
        .strip()
        .split()
    )
    if len(out) not in (2, 3) or key not in out[1]:
        raise RuntimeError("Unexpected display")
    stack.callback(
        sp.run,
        [args.vtcode, "--end-remote-gui"],
        env=dict(env, VTCODE_GUI_SESSION=key),
        timeout=4,
        stdout=sp.DEVNULL,
        stderr=sp.DEVNULL,
    )
    remote = dict(env, DISPLAY=out[0], XAUTHORITY=out[1])
    if len(out) == 3:
        remote["DBUS_SESSION_BUS_ADDRESS"] = out[2]
    local = set()
    for pid in descendants(client.pid):
        if Path(f"/proc/{pid}/exe").resolve() == Path(args.vtcode).resolve():
            local.add(pid)
    if len(local) < 2 or len(descendants(owner)) < 4:
        raise RuntimeError("Cannot identify VTCode viewer and server processes")
    return remote, descendants(owner), local


def vnc(stack, folder, env, args, ssh):
    rfb = folder / "rfb"
    forwarded = folder / "forwarded"
    opts = [
        "-localhost",
        "-rfbport",
        "-1",
        "-rfbunixpath",
        rfb,
        "-SecurityTypes",
        "None",
        "-FrameRate",
        "60",
        "-AlwaysShared",
    ]
    remote, xpid = screen(stack, folder, "remote", args, opts if args.standalone else None)
    if not args.standalone:
        server = spawn(stack, remote, [args.vnc, *opts])
    for _ in range(60):
        if rfb.exists():
            break
        wait(0.05)
    if not rfb.exists():
        raise RuntimeError("Missing private X0tigervnc socket")
    # Route the native viewer socket through this test SSH session.
    # Neither RFB endpoint listens on TCP.
    listener = stack.enter_context(socket.socket(socket.AF_UNIX))
    listener.settimeout(8)
    listener.bind(str(forwarded))
    listener.listen(1)
    encoding = (
        []
        if args.backend == "auto"
        else ["-AutoSelect=0", "-PreferredEncoding", args.backend, "-NoJPEG", "-FullColor"]
    )
    viewer = spawn(
        stack,
        env,
        [
            args.viewer,
            "-geometry",
            "3840x2160+0+0",
            "-RemoteResize=0",
            *encoding,
            "-Shared",
            "-SendClipboard=0",
            "-AcceptClipboard=0",
            "-SecurityTypes",
            "None",
            "-ReconnectOnError=0",
            "-AlertOnFatalError=0",
            forwarded,
        ],
    )
    conn, _ = listener.accept()
    with conn:
        spawn(
            stack,
            env,
            ssh + ["-T", args.host, "exec nc -U " + shlex.quote(str(rfb))],
            stdin=conn,
            stdout=conn,
        )
    listener.close()
    wait(1.8)
    servers = descendants(xpid) if args.standalone else {xpid, server.pid}
    return remote, servers, {viewer.pid}


def firefox(stack, folder, remote, args):
    profile = folder / "profile"
    profile.mkdir()
    prefs = {
        "browser.shell.checkDefaultBrowser": False,
        "browser.startup.homepage": "about:blank",
        "browser.startup.homepage_override.mstone": "ignore",
        "browser.startup.firstrunSkipsHomepage": True,
        "browser.aboutwelcome.enabled": False,
        "browser.newtabpage.enabled": False,
        "browser.startup.page": 0,
        "browser.sessionstore.resume_from_crash": False,
        "datareporting.policy.dataSubmissionEnabled": False,
        "datareporting.policy.dataSubmissionPolicyBypassNotification": True,
        "toolkit.telemetry.enabled": False,
        "app.update.auto": False,
        "browser.messaging-system.whatsNewPanel.enabled": False,
        "browser.startup.upgradeDialog.enabled": False,
        "browser.tabs.warnOnClose": False,
        "browser.discovery.enabled": False,
        "dom.push.enabled": False,
        "browser.urlbar.suggest.searches": False,
        "ui.caretBlinkTime": 0,
        "layout.css.devPixelsPerPx": "1.0",
    }
    if args.app not in ("smooth", "gallery"):
        prefs["general.smoothScroll"] = False
    (profile / "user.js").write_text(
        "".join(f"user_pref({json.dumps(k)}, {json.dumps(v)});\n" for k, v in prefs.items())
    )
    doc = folder / "read.html"
    parts = [
        """<!DOCTYPE html><meta charset="utf-8"><title>Remote bench</title>
<style>body{margin:0 auto;width:900px;color:#21344b;font:18px/1.6 "DejaVu Sans"}
h2,h1{color:#152243;line-height:1.2} pre,textarea,code{font:16px/1.5 "DejaVu Sans Mono"}
code{background:#e8f0fd}textarea{width:850px;height:340px;padding:24px;caret-color:transparent}
pre{padding:18px;background:#eff4fe;overflow:hidden}html{scrollbar-width:none}</style>"""
    ]
    if args.app == "typing":
        parts.append('<h1>Notes</h1><textarea autofocus spellcheck="false"></textarea>')
    elif args.app == "hover":
        # Alternate native cursor shapes. A small highlight makes each
        # pointer crossing measurable with the same XDamage clock as keys.
        parts.append("""<style>
body{display:flex}div{width:450px;height:500px;cursor:text}div+div{cursor:pointer}
div:hover::before{content:"";display:block;width:16px;height:16px;margin:160px;background:blue}
</style><div></div><div></div>""")
    elif args.app == "gallery":
        for image in sorted(Path("screenshots").glob("*.png")):
            shutil.copyfile(image, folder / image.name)
            parts.append(f"<h2>{html.escape(image.stem)}</h2>")
            parts.append(f'<img width="900" src="{html.escape(image.name)}">')
    else:
        source = Path("docs/remote.md").read_text().splitlines()
        for _ in range(5):
            paragraph = []
            incode = False
            for line in source + [""]:
                if line.startswith(("~~~", chr(96) * 3)):
                    parts.append("</pre>" if incode else "<pre>")
                    incode = not incode
                elif incode:
                    parts.append(html.escape(line) + "\n")
                elif not line and paragraph:
                    text = html.escape(" ".join(paragraph))
                    parts.append(
                        "<p>" + re.sub(r"\x60([^\x60]+)\x60", r"<code>\1</code>", text) + "</p>"
                    )
                    paragraph = []
                elif line.startswith("#"):
                    parts.append("<h2>" + html.escape(line.lstrip("# ")) + "</h2>")
                elif line:
                    paragraph.append(line)
    doc.write_text("".join(parts))
    env = dict(
        remote,
        MOZ_ENABLE_WAYLAND="0",
        MOZ_CRASHREPORTER_DISABLE="1",
        MOZ_DISABLE_AUTO_SAFE_MODE="1",
        MOZ_REMOTE_SETTINGS_DEVTOOLS="0",
        MOZ_DBUS_REMOTE="0",
        GTK_USE_PORTAL="0",
    )
    return spawn(
        stack,
        env,
        [
            args.firefox,
            "--no-remote",
            "--profile",
            profile,
            "--width",
            "1152",
            "--height",
            "864",
            doc.as_uri(),
        ],
    )


def terminal(stack, folder, remote, args):
    script = folder / "term.py"
    script.write_text(r"""import os, sys, tty
tty.setraw(0)
if sys.argv[1] == "xterm-typing":
    while key := os.read(0, 1):
        os.write(1, key)
    sys.exit(0)
i=0
while True:
    for _ in range(58 if i==0 else 1):
        s=f"{i:04d}  {i*65537:08x}  \033[36mINFO\033[0m  scanned {37*i:5d} lines in module_{i%127:03d}     {13*i%997:4d} matches   build {i*193:09x}"
        os.write(1,(s+"\r\n").encode())
        i+=1
    if not os.read(0,1):break
""")
    return spawn(
        stack,
        remote,
        [
            args.xterm,
            "-title",
            "Remote bench",
            "-bw",
            "0",
            "-geometry",
            "130x42+24+24",
            "-fa",
            "DejaVu Sans Mono",
            "-fs",
            "10",
            "-xrm",
            "XTerm*cursorBlink:false",
            "-e",
            sys.executable,
            str(script),
            args.app,
        ],
    )


def focus(local, remote, view, target, x, y):
    # These are both private X servers, with no desktop window manager.
    X.XWarpPointer(local, 0, X.XDefaultRootWindow(local), 0, 0, 0, 0, x + 60, y + 220)
    X.XSetInputFocus(local, view, 1, 0)
    X.XSync(local, 0)
    wait(0.15)
    X.XSetInputFocus(remote, target, 1, 0)
    X.XSync(remote, 0)


def tap(local, code):
    for state in (1, 0):
        xt.XTestFakeKeyEvent(local, code, state, 0)
    X.XFlush(local)


def watch(local):
    """Wait for changes to the private client desktop using XDamage."""
    base, error = c.c_int(), c.c_int()
    if not damage.XDamageQueryExtension(local, c.byref(base), c.byref(error)):
        raise RuntimeError("Local XDamage is unavailable")
    major, minor = c.c_int(), c.c_int()
    damage.XDamageQueryVersion(local, c.byref(major), c.byref(minor))
    handle = damage.XDamageCreate(local, X.XDefaultRootWindow(local), 3)
    X.XSync(local, 0)
    fd = X.XConnectionNumber(local)
    event = c.create_string_buffer(256)

    def changes(timeout):
        if not X.XPending(local) and not select.select([fd], [], [], timeout)[0]:
            return False
        dirty = False
        while X.XPending(local):
            X.XNextEvent(local, event)
            if c.c_int.from_buffer(event).value == base.value:
                dirty = True
        if dirty:
            damage.XDamageSubtract(local, handle, 0, 0)
            X.XFlush(local)
        return dirty

    return changes


def run(args):
    with ExitStack() as stack:
        folder = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        localenv, _ = screen(stack, folder, "local", args)
        local = connection(stack, localenv)
        ssh = ["ssh", "-F", args.config, "-e", "none"]
        host = vtcode if args.backend == "vtcode" else vnc
        remoteenv, servers, viewers = host(stack, folder, localenv, args, ssh)
        remote = connection(stack, remoteenv)
        is_term = args.app in ("xterm", "xterm-typing")
        user = terminal if is_term else firefox
        app = user(stack, folder, remoteenv, args)
        window(remoteenv, "Remote bench")
        wait(1 if is_term else 3.2)
        win, width, height, x, y = window(remoteenv, "Remote bench")
        if args.backend == "vtcode":
            view, vw, vh, vx, vy = window(localenv, "Remote bench.*VTCode Remote")
            if (vw, vh) != (width, height):
                raise RuntimeError(f"Different size {vw}x{vh} {width}x{height}")
        else:
            view, vw, vh, vx, vy = window(localenv, "TigerVNC")
            vx += x
            vy += y
        focus(local, remote, view, win, vx, vy)
        wait(0.5)
        changes = watch(local)
        # Omit borders, window chrome and the browser navigation toolbar.
        top = 4 if is_term else 155
        src = (4, top, width - 12, height - top - 8)
        dst = (vx + 4, vy + top, *src[2:])
        local_root = X.XDefaultRootWindow(local)

        def received():
            return pixels(local, local_root, dst)

        def verify():
            a = pixels(remote, win, src)
            b = received()
            if a != b and args.backend == "auto":
                mae = sum(abs(i - j) for i, j in zip(a, b)) / (len(a) * 0.75)
                print("auto mean RGB error", round(mae, 3), file=sys.stderr)
                if mae > 12:
                    raise RuntimeError("Large difference between remote and local content")
            elif a != b:
                print(tree(localenv)[:900], tree(remoteenv)[:900], file=sys.stderr)
                print("diff", sum(i != j for i, j in zip(a, b)), a[:16], b[:16], file=sys.stderr)
                raise RuntimeError("Viewport differs between source and viewer")
            return hashlib.sha256(a).hexdigest()[:16]

        typing = args.app in ("typing", "xterm-typing")

        def action(i):
            if args.app == "hover":
                x = vx + width // 2 + (200 if i % 2 else -200)
                X.XWarpPointer(local, 0, local_root, 0, 0, 0, 0, x, vy + 300)
                X.XFlush(local)
                return
            # Xvfb evdev codes. Scroll with Down, type a-h into the text
            # field, or ask the terminal log generator for another line.
            if typing:
                tap(local, [38, 56, 54, 40, 26, 41, 42, 43][i % 8])
            else:
                tap(local, 38 if is_term else 116)

        if args.slow:
            wait(4)
        for i in range(4 if args.app == "hover" else 3):
            action(i)
            wait(1.35 if args.slow else 0.5)
        wait(2 if args.slow else 0.5)
        start_hash = verify()
        old = received()
        server_type = (
            "VTCode"
            if args.backend == "vtcode"
            else ("Xtigervnc" if args.standalone else "X0tigervnc")
        )
        first, last, frames = [], [], []

        def resources():
            if not all(Path(f"/proc/{pid}").exists() for pid in servers | viewers | {app.pid}):
                raise RuntimeError("A benchmark process exited")
            return [
                *traffic(args.port),
                cpu(servers),
                cpu(viewers),
                cpu(descendants(app.pid), True),
            ]

        before = resources()
        started = now()
        if args.paced:
            # Account for the final half second of rendering work in the
            # cost of the input sequence, keeping the denominator fixed.
            step = 1 / 8
            count = 0
            drift = []
            for i in range(args.samples):
                drift.append(now() - started - i * step)
                action(i)
                deadline = started + (i + 1) * step
                if i == args.samples - 1:
                    deadline += 0.5
                while now() < deadline:
                    if changes(max(0, deadline - now())):
                        image = received()
                        if image != old:
                            count += 1
                            old = image
            after = resources()
            end_hash = verify()
            if (end_hash == start_hash and args.app != "hover") or not count:
                raise RuntimeError("No visible progress")
            down, up, server, viewer, application = [b - a for a, b in zip(before, after)]
            seconds = args.samples * step
            print(
                json.dumps(
                    {
                        "server": server_type,
                        "backend": args.backend,
                        "app": args.app,
                        "n": args.samples,
                        "size": [width, height],
                        "start": start_hash,
                        "end": end_hash,
                        "down": down,
                        "up": up,
                        "seconds": seconds,
                        "changes": count,
                        "mbps": round((down + up) * 8 / seconds / 1e6, 3),
                        "max_late_ms": round(max(drift) * 1000, 2),
                        "server_cpu_pct": round(server / seconds / 10, 2),
                        "viewer_cpu_pct": round(viewer / seconds / 10, 2),
                        "app_cpu_pct": round(application / seconds / 10, 2),
                    }
                ),
                flush=True,
            )
            return
        for i in range(args.samples):
            changes(0)
            t = now()
            action(i)
            update = []
            while True:
                left = (update[-1] + (1.25 if args.slow else 0.12) if update else t + 5) - now()
                if left <= 0:
                    break
                if changes(left):
                    # Only count local damage that changes content inside
                    # the measured viewport. Exclude the readback itself.
                    ts = now()
                    image = received()
                    if image != old:
                        update.append(ts)
                        old = image
            if not update:
                print(tree(remoteenv)[:900], file=sys.stderr)
                raise RuntimeError(f"No visible content change after input {i}")
            first.append(1000 * (update[0] - t))
            last.append(1000 * (update[-1] - t))
            frames.append(len(update))
        duration = now() - started
        after = resources()
        end_hash = verify()
        if start_hash == end_hash and args.app != "hover":
            raise RuntimeError("No visible progress")
        down, up, server, viewer, application = [
            round((b - a) / args.samples, 2) for a, b in zip(before, after)
        ]
        result = {
            "server": server_type,
            "backend": args.backend,
            "app": args.app,
            "n": args.samples,
            "size": [width, height],
            "start": start_hash,
            "end": end_hash,
            "down": down,
            "up": up,
            "bytes": round(down + up),
            "first_ms": round(statistics.median(first), 2),
            "last_ms": round(statistics.median(last), 2),
            "p95_ms": round(sorted(last)[math.ceil(args.samples * 0.95) - 1], 2),
            "server_cpu_ms": server,
            "viewer_cpu_ms": viewer,
            "app_cpu_ms": application,
            "changes": round(statistics.mean(frames), 2),
            "seconds": round(duration, 2),
        }
        print(json.dumps(result), flush=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--config", required=True, help="Dedicated test SSH config for a local login")
    p.add_argument("--host", default="test")
    p.add_argument(
        "--port",
        type=int,
        required=True,
        help="Loopback SSH port in the config (one connection only)",
    )
    p.add_argument("--backend", choices=["vtcode", "ZRLE", "Tight", "auto"], required=True)
    p.add_argument(
        "--slow",
        action="store_true",
        help="Allow longer warm-up and quiet periods on a separately limited connection",
    )
    p.add_argument(
        "--paced",
        action="store_true",
        help="Measure throughput with eight inputs per second instead of individual latencies",
    )
    p.add_argument(
        "--app",
        choices=["scroll", "typing", "smooth", "gallery", "hover", "xterm", "xterm-typing"],
        required=True,
    )
    p.add_argument("--samples", type=int, default=30)
    p.add_argument("--vtcode", required=True)
    p.add_argument("--xvfb", required=True)
    p.add_argument("--vnc", help="Server executable (X0tigervnc or Xtigervnc)")
    p.add_argument("--standalone", action="store_true")
    p.add_argument("--pty", action="store_true", help="Force a remote PTY for VTCode (job launchers)")
    p.add_argument("--viewer", default="xtigervncviewer")
    p.add_argument("--xterm", default="xterm")
    p.add_argument("--firefox", default="firefox")
    args = p.parse_args()
    args.vtcode = str(Path(args.vtcode).resolve(strict=True))
    args.config = str(Path(args.config).resolve(strict=True))
    args.vnc = args.vnc or ("Xtigervnc" if args.standalone else "X0tigervnc")
    if args.samples < 1 or not 1 <= args.port <= 65535:
        p.error("Use a positive sample count and valid port")
    if args.standalone and args.backend == "vtcode":
        p.error("--standalone is for TigerVNC only")
    if args.pty and args.backend != "vtcode":
        p.error("--pty is for VTCode only")
    run(args)
