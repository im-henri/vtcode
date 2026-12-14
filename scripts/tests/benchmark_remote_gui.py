"""Local Linux capture benchmark. An X11 client repaints on each injected key.

Measures input to receipt of the final encoded block, excluding client rendering
and outer SSH framing. Optional network costs are estimates for one round trip
and a serialized response. Run on an idle host with optimized binaries.
"""

import argparse
import ctypes
import json
import math
import os
from pathlib import Path
import queue
import secrets
import socket
import statistics
import struct
import subprocess
import tempfile
import threading
import time
from contextlib import ExitStack


WIDTH, HEIGHT = 1024, 768
QUIET = 0.06
TIMEOUT = 8


def resources(pids):
    """CPU ticks and proportional resident memory of the display processes only."""
    ticks = kib = 0
    memory_available = True
    for pid in pids:
        proc = Path("/proc") / str(pid)
        stat = (proc / "stat").read_text().rsplit(")", 1)[1].split()
        ticks += int(stat[11]) + int(stat[12])
        try:
            for line in (proc / "smaps_rollup").read_text().splitlines():
                if line.startswith("Pss:"):
                    kib += int(line.split()[1])
                    break
        except (FileNotFoundError, PermissionError):
            memory_available = False
    return ticks, round(kib / 1024, 2) if memory_available else None


def children(pid):
    return Path(f"/proc/{pid}/task/{pid}/children").read_text().split()


def stop(child):
    if child.poll() is None:
        child.terminate()
    try:
        child.wait(timeout=2)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait()


def exact(stream, n):
    data = stream.read(n)
    if len(data) != n:
        raise EOFError("Server closed the connection")
    return data


class VTCode:
    def __init__(self, args, stack, _folder):
        self.key = secrets.token_hex(16)
        self.server = subprocess.Popen(
            [args.vtcode, "--gui-serve", self.key],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        )
        stack.callback(stop, self.server)
        hello, _ = self.read()
        if hello.get("error"):
            raise RuntimeError(hello["error"])
        stack.callback(
            subprocess.run, [args.vtcode, "--end-remote-gui"],
            env=dict(os.environ, VTCODE_GUI_SESSION=self.key),
            stdout=subprocess.DEVNULL, timeout=TIMEOUT,
        )
        env = subprocess.check_output(
            [args.vtcode, "--gui-shell", self.key], env=dict(os.environ, SHELL="/bin/sh"),
            input=b'echo "$DISPLAY $XAUTHORITY"\n', timeout=TIMEOUT,
        )
        display, authority = env.decode().strip().split()
        os.environ.update(DISPLAY=display, XAUTHORITY=authority)
        supervisor, = children(self.server.pid)
        # Account for Xvfb and the optional private D-Bus daemon.
        self.pids = [self.server.pid, supervisor, *children(supervisor)]
        self.completed = queue.Queue()
        self.lock = threading.Lock()
        threading.Thread(target=self.consume, daemon=True).start()

    def read(self):
        stream = self.server.stdout
        n = int.from_bytes(exact(stream, 4), "big")
        # v4 tags Present directly in the length word.
        if n >> 29 == 2:
            return {"Present": n & ((1 << 29) - 1)}, 4
        # v3+ uses a binary packet including any compression metadata.
        # Retain v2 JSON-plus-body support for baseline comparisons.
        if n & (1 << 31):
            length = n & ((1 << 30) - 1)
            if not 5 <= length <= 1024 * 1024 + 4100:
                raise ValueError(f"Invalid pixel packet length {length}")
            exact(stream, length)
            return {}, 4 + length
        message = json.loads(exact(stream, n))
        length = message.get("Pixels", {}).get("len", 0)
        exact(stream, length)
        return message, 4 + n + length

    def send(self, command):
        data = json.dumps(command, separators=(",", ":")).encode()
        with self.lock:
            self.server.stdin.write(struct.pack(">I", len(data)) + data)
            self.server.stdin.flush()

    def consume(self):
        size = 0
        try:
            while True:
                message, n = self.read()
                size += n
                if "Present" in message:
                    self.completed.put((size, time.monotonic()))
                    self.send({"Ack": message["Present"]})
                    size = 0
        except (EOFError, BrokenPipeError):
            return

    def press(self, window):
        for down in (True, False):
            self.send({"Key": [window, 38, down, "a"]})

    def receive(self, initial=False):
        size, end = self.completed.get(timeout=TIMEOUT)
        # One repaint can span several bounded batches. The quiet period
        # separates samples and is excluded from the reported latency.
        while True:
            try:
                n, end = self.completed.get(timeout=QUIET)
                size += n
            except queue.Empty:
                return size, end


class TigerVNC:
    """Minimal RFB 3.8 client using a private Unix socket and lossless pixels."""

    def __init__(self, args, stack, folder):
        display = f":{32000 + secrets.randbelow(4000)}"
        auth = folder / "auth"
        fields = (b"", b"", b"MIT-MAGIC-COOKIE-1", secrets.token_bytes(16))
        auth.write_bytes(b"\xff\xff" + b"".join(struct.pack(">H", len(v)) + v for v in fields))
        os.environ.update(DISPLAY=display, XAUTHORITY=str(auth))
        xvfb = subprocess.Popen([
            args.xvfb, display, "-pn", "-nolisten", "tcp", "-auth", auth,
            "-screen", "0", "3840x2160x24", "-noreset",
        ])
        stack.callback(stop, xvfb)
        time.sleep(0.5)
        if xvfb.poll() is not None:
            raise RuntimeError("Could not start the comparison display")
        path = folder / "rfb"
        self.server = subprocess.Popen([
            args.vnc, "-localhost", "-rfbport", "-1", "-rfbunixpath", path,
            "-SecurityTypes", "None", "-FrameRate", "60", "-AlwaysShared",
        ])
        stack.callback(stop, self.server)
        self.pids = [self.server.pid, xvfb.pid]
        start = time.monotonic()
        while not path.exists():
            if self.server.poll() is not None or time.monotonic() - start > TIMEOUT:
                raise RuntimeError("TigerVNC did not create its private socket")
            time.sleep(0.05)
        self.sock = stack.enter_context(socket.socket(socket.AF_UNIX))
        self.sock.settimeout(TIMEOUT)
        self.sock.connect(str(path))
        self.stream = stack.enter_context(self.sock.makefile("rb"))
        version = exact(self.stream, 12)
        if version != b"RFB 003.008\n":
            raise ValueError(f"Unexpected RFB version {version!r}")
        self.sock.sendall(version)
        if 1 not in exact(self.stream, exact(self.stream, 1)[0]):
            raise ValueError("Unexpected RFB security types")
        self.sock.sendall(b"\x01")
        if exact(self.stream, 4) != bytes(4):
            raise ValueError("RFB handshake failed")
        self.sock.sendall(b"\x01")
        init = exact(self.stream, 24)
        if init[4] != 32:
            raise ValueError("Expected 32-bit pixels")
        exact(self.stream, int.from_bytes(init[-4:], "big"))
        # Allow CopyRect with either lossless encoding. No JPEG quality hint.
        encoding = {"zrle": 16, "tight": 7}[args.encoding]
        self.sock.sendall(struct.pack(">BBHii", 2, 0, 2, 1, encoding))

    def tight_size(self, width, height):
        """Consume a 24-bit Tight rectangle, counting control and payload bytes."""
        mode = exact(self.stream, 1)[0] >> 4
        if mode == 8:  # solid fill
            return 1 + len(exact(self.stream, 3))
        if mode > 7:
            raise ValueError(f"Unexpected Tight mode {mode}")
        size = 1
        stride = 3 * width
        if mode & 4:
            kind = exact(self.stream, 1)[0]
            size += 1
            if kind == 1:  # palette
                colors = exact(self.stream, 1)[0] + 1
                size += 1 + len(exact(self.stream, 3 * colors))
                stride = (width + 7) // 8 if colors == 2 else width
            elif kind not in (0, 2):
                raise ValueError(f"Unexpected Tight filter {kind}")
        length = stride * height
        if length >= 12:  # compact length of compressed data
            length = 0
            for shift in (0, 7, 14):
                byte = exact(self.stream, 1)[0]
                size += 1
                length |= (byte if shift == 14 else byte & 127) << shift
                if byte < 128:
                    break
        return size + len(exact(self.stream, length))

    def press(self, _window):
        for down in (True, False):
            self.sock.sendall(struct.pack(">BBHI", 4, down, 0, ord("a")))

    def receive(self, initial=False):
        self.sock.sendall(struct.pack(">BBHHHH", 3, not initial, 0, 0, WIDTH, HEIGHT))
        kind, _, count = struct.unpack(">BBH", exact(self.stream, 4))
        if kind != 0:
            raise ValueError(f"Unexpected RFB message {kind}")
        size = 4
        for _ in range(count):
            _, _, w, h, encoding = struct.unpack(">HHHHi", exact(self.stream, 12))
            if encoding == 16:
                n = int.from_bytes(exact(self.stream, 4), "big")
                size += 4
            elif encoding == 7:
                size += 12 + self.tight_size(w, h)
                continue
            elif encoding == 1:
                n = 4
            elif encoding == 0:
                n = w * h * 4
            else:
                raise ValueError(f"Unexpected RFB encoding {encoding}")
            exact(self.stream, n)
            size += 12 + n
        end = time.monotonic()
        time.sleep(QUIET)
        return size, end


def measure(backend, args):
    results = {}
    with ExitStack() as stack:
        folder = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        peer = backend(args, stack, folder)
        x = ctypes.CDLL("libX11.so.6")
        x.XOpenDisplay.restype = x.XCreateGC.restype = ctypes.c_void_p
        display = ctypes.c_void_p(x.XOpenDisplay(None))
        if not display.value:
            raise RuntimeError("Could not open private test display")
        stack.callback(x.XCloseDisplay, display)
        root = x.XDefaultRootWindow(display)
        win = x.XCreateSimpleWindow(display, root, 0, 0, WIDTH, HEIGHT, 0, 0, 0x151720)
        gc = ctypes.c_void_p(x.XCreateGC(display, win, 0, None))
        event = ctypes.create_string_buffer(256)
        x.XSelectInput(display, win, 1)
        x.XMapWindow(display, win)
        x.XSync(display, 0)

        def row(index, number):
            x.XSetForeground(display, gc, 0x151720)
            x.XFillRectangle(display, win, gc, 0, 16 * index, WIDTH, 16)
            x.XSetForeground(display, gc, 0x66CCFF)
            text = (f"{number:4d}  let answer = input.lines().map(parse).collect::<Vec<_>>();"
                    f"  // update {number * 27:08x}").encode()
            x.XDrawString(display, win, gc, 0, 16 * index + 12, text, len(text))

        def chart(offset):
            # Move by a fraction of a line. Each entry has a distinct label,
            # color and bar length, with no dependency on installed fonts.
            x.XSetForeground(display, gc, 0x151720)
            x.XFillRectangle(display, win, gc, 0, 0, WIDTH, HEIGHT)
            for i in range(offset // 19, (offset + HEIGHT) // 19 + 1):
                y = i * 19 - offset
                value = (i * 2654435761) & 0xFFFFFFFF
                x.XSetForeground(display, gc, (value & 0xBFBFBF) | 0x404040)
                label = f"{i:04d}   {value:08x}".encode()
                x.XDrawString(display, win, gc, 7, y + 14, label, len(label))
                x.XFillRectangle(display, win, gc, 130, y + 2, 5 + value % 880, 14)

        def overlay():
            # A stationary floating toolbar interrupts otherwise matching rows.
            x.XSetForeground(display, gc, 0x353747)
            x.XFillRectangle(display, win, gc, 334, 309, 356, 22)
            x.XSetForeground(display, gc, 0xFFFFFF)
            label = b"Zoom    Reset view    Export"
            x.XDrawString(display, win, gc, 348, 324, label, len(label))

        def traces():
            # Dense, static signal plots. Each sample annotates another part
            # of the image so dictionary reuse alone cannot hide overdraw.
            x.XSetForeground(display, gc, 0x151720)
            x.XFillRectangle(display, win, gc, 0, 0, WIDTH, HEIGHT)
            for i in range(72):
                x.XSetForeground(display, gc, (i * 2654435761 & 0xBFBFBF) | 0x404040)
                base = 64 + 128 * (i // 12)
                prev = base
                for col in range(8, WIDTH + 1, 8):
                    y = base + int(55 * math.sin(col * (i + 1) / 1400 + i))
                    x.XDrawLine(display, win, gc, col - 8, prev, col, y)
                    prev = y

        time.sleep(0.25)
        peer.receive(initial=True)
        x.XSetInputFocus(display, win, 1, 0)
        for i in range(48):
            row(i, i)
        x.XSync(display, 0)
        time.sleep(0.25)
        peer.receive()
        modes = ["row", "scroll"]
        if args.extended:
            modes += ["reverse", "pane", "chart", "overlay", "markers", "traces"]
        for mode in modes:
            if mode in ("chart", "overlay", "markers", "traces"):
                x.XGrabServer(display)
                if mode == "traces":
                    traces()
                else:
                    chart(0)
                if mode == "overlay":
                    overlay()
                x.XUngrabServer(display)
                x.XSync(display, 0)
                peer.receive()
            samples, sizes = [], []
            before, _ = resources(peer.pids)
            for n in range(args.samples):
                start = time.monotonic()
                peer.press(win)
                while not x.XCheckWindowEvent(display, win, 1, event):
                    if time.monotonic() - start > TIMEOUT:
                        raise TimeoutError("Key did not arrive")
                    time.sleep(0.0005)
                x.XGrabServer(display)
                if mode == "row":
                    row(6, n + 110)
                elif mode == "scroll":
                    for i in range(48):
                        row(i, i + n + 1100)
                elif mode == "reverse":
                    for i in range(48):
                        row(i, i + args.samples - n + 1098)
                elif mode in ("chart", "overlay"):
                    chart(5 * (n + 1))
                    if mode == "overlay":
                        overlay()
                elif mode in ("markers", "traces"):
                    cell = n % 24 if mode == "traces" else 0
                    step = n // 24 if mode == "traces" else n
                    x.XSetForeground(display, gc, 0xFFBB55 if step % 2 else 0x3377DD)
                    for x0, y0 in ((12, 14), (231, 110)):
                        x.XFillRectangle(display, win, gc, x0 + cell % 4 * 256, y0 + cell // 4 * 128, 7, 9)
                else:
                    # Preserve a toolbar and footer. Move three lines at
                    # once, across tile boundaries in alternating directions.
                    offset = min(n % 20, 20 - n % 20)
                    for i in range(7, 42):
                        row(i, i + 1102 + 3 * offset)
                x.XUngrabServer(display)
                x.XSync(display, 0)
                size, arrival = peer.receive()
                samples.append(1000 * (arrival - start))
                sizes.append(size)
            after, pss = resources(peer.pids)
            result = {
                "backend": backend.__name__, "workload": mode, "samples": len(samples),
                "median_ms": round(statistics.median(samples), 2),
                "p95_ms": round(sorted(samples)[math.ceil(len(samples) * 0.95) - 1], 2),
                "mean_bytes": round(statistics.mean(sizes)),
                "server_cpu_ms_per_sample": round(
                    1000 * (after - before) / os.sysconf("SC_CLK_TCK") / len(samples), 3
                ),
                "server_pss_mib": pss,
            }
            if backend is TigerVNC:
                result["encoding"] = args.encoding
            if args.mbps:
                result["estimated_median_ms"] = round(statistics.median(
                    t + args.rtt_ms + n * 8 / (args.mbps * 1000)
                    for t, n in zip(samples, sizes)
                ), 2)
            results[mode] = result
            print(json.dumps(result), flush=True)
    return results


def check_scroll(vtcode, tiger):
    failures = []
    for mode, reference in tiger.items():
        if mode in ("row", "markers", "traces"):
            continue
        for field in ("mean_bytes", "median_ms"):
            actual = vtcode[mode][field]
            if actual > reference[field]:
                failures.append(f"{mode} {field} {actual} > TigerVNC {reference[field]}")
    if failures:
        raise SystemExit("\n".join(failures))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--vtcode", default="target/release/vtcode")
    parser.add_argument("--vnc", help="Path to X0tigervnc for an optional comparison")
    parser.add_argument("--encoding", choices=["zrle", "tight"], default="zrle",
                        help="Lossless TigerVNC encoding (default: zrle)")
    parser.add_argument("--xvfb", default="Xvfb", help="X server for the optional comparison")
    parser.add_argument("--samples", type=int, default=30)
    parser.add_argument("--extended", action="store_true", help="Add reverse, pane, chart, overlay, marker and trace cases")
    parser.add_argument("--check-scroll", action="store_true",
                        help="Fail if any scroll exceeds TigerVNC mean bytes or median latency")
    parser.add_argument("--rtt-ms", type=float, default=0)
    parser.add_argument("--mbps", type=float)
    options = parser.parse_args()
    if options.samples < 1 or options.rtt_ms < 0 or (options.mbps is not None and options.mbps <= 0):
        parser.error("Use positive sample counts and bandwidth, and nonnegative latency")
    if options.check_scroll and not options.vnc:
        parser.error("--check-scroll requires --vnc")
    vtcode = measure(VTCode, options)
    if options.vnc:
        tiger = measure(TigerVNC, options)
        if options.check_scroll:
            check_scroll(vtcode, tiger)
