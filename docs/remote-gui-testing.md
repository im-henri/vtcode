# Testing remote GUI

See the [typing and terminal follow-up](remote-gui-typing.md) and
[original Firefox and xterm benchmarks](remote-gui-app-benchmarks.md) for
native viewer measurements, including standalone TigerVNC and X0tigervnc.

Run `cargo test --locked --bin vtcode remote` on each client platform. On
Linux x86-64, also run `cargo test --locked --test remote_gui`. This opens
a private embedded display and checks the X.Org release, keyboard mapping,
core fonts, access control, input, exact pixels,
backpressure, previews that become exact, hidden windows, resize, reconnect
and shutdown.
It also checks that changing font DPI preserves other X resources, resizing
a background window leaves focus alone, and a disappearing window releases
held keys and mouse buttons even when no key-up can reach the viewer.
The clipboard test uses synthetic text on the private display. It checks
that a copy request reads one new selection and that a paste offer expires
after a text request or focus loss.
The scroll test reconstructs every frame, including reversals, a stationary
header and footer, a moving region with an independent edit, and short edge
tiles. It checks that adjacent copies combine across the window and that
small edits across tile boundaries survive the next scroll. It also checks
that scrolling rows on both sides of an edit are reused and that distant
markers in one tile do not resend the chart between them.
It does not use a desktop session or an installed X server.

## Reduced motion

On a host with GTK 3 tools, run `gtk-query-settings gtk-enable-animations`
in a new remote GUI terminal. Expect `FALSE` unless a higher-priority setting
overrides the session default. Check that opening and closing a GTK popover
skips the fade and that a separate desktop session keeps its own preference.

## Window menu and app title bars

The unit tests cover the menu layout, its hover area, resize edges and the
saved preference. `cargo test --locked --test remote_gui` checks requests
from an app's title bar and the window state reported back to it.

On a desktop, open an app that draws its own title bar, such as Code OSS.
Check that it opens without a local title bar and that a grip appears
briefly at the top. Check that the app's title bar moves the window, a double-click and
its own buttons maximize, restore and minimize it, and all edges resize it.
Repeat with the menu's top row. Turn on **Show title bar**, reopen the app
and check that the title bar is still there. Check that dragging a selection across the top edge
does not open the menu.

## Popups at the screen edges

The unit tests cover the placement math. On a desktop, maximize an app and
right-click near the bottom, the right edge and the bottom right corner.
Check that each menu opens fully on screen and that its items respond.
Repeat with a submenu near the right edge, in full screen, at an output
scale of 150%, and on a second monitor.

## File dialogs on a host with a desktop session

Use an SSH host with a logged-in desktop. In a new remote GUI terminal,
launch a fresh Code OSS instance with an isolated user data directory.
Choose **File → Open Folder**, cancel the picker and repeat. Check that
the picker opens on the client each time, that **Open File** also works,
and that the editor accepts input after cancellation. Repeat with a second
toolkit such as GTK. Close the apps and disconnect. Check that the private
bus exits with Xvfb without ending the host's desktop session.

## Native window over SSH

Build VTCode on both ends. Use a disposable workspace and an SSH host that
can run the matching Linux executable and xterm. Run on a test desktop.
On Linux use a dedicated X display without a reparenting window manager.
The test moves keyboard focus to a test window and injects Return.

Set `VTCODE_GUI_TEST_EXE` to the absolute path of the local VTCode binary.
Set `VTCODE_GUI_TEST_ARGS` to a JSON array of normal VTCode arguments, for
example

```json
["--remote", "test", "--remote-gui", "--remote-folder", "/tmp/disposable-workspace"]
```

Run `cargo test --locked --bin vtcode remote_gui_ssh_native_window -- --ignored --nocapture`.
The test launches xterm from a VTCode terminal, verifies its native window
and the title change caused by typing, checks the editor connection, and
closes the window and display.

## Windows SSH checks

Run `cargo test --locked --bin vtcode -- remote_gui console_host_validates terminal_replies`.
The Windows console test sends a simulated prompt response through the
private console and a separate 8 KiB payload through the helper's stdin
pipe. The payload includes control bytes and has no final Return key.

For a release check with Windows OpenSSH, use a disposable Linux workspace.
Start with `--remote-gui` and no SSH override. Verify that a new integrated
terminal has a private `DISPLAY` and accepts input immediately, including
in shells that query terminal capabilities. Close a GUI app with its quit shortcut,
close the terminal, then launch it again in a new terminal. Try resizing
back to the initial size quickly. At 150% scaling on the primary monitor,
check for 144 DPI in `xprop -root RESOURCE_MANAGER` and compare the X11
window's pixel size with the Windows client area. Disconnect and reattach
to a background app started with `nohup`. Repeat the launch check with
`--ssh-command "ssh -e none -tt"` for hosts that require a terminal.

## Local capture comparison

On Linux with libX11, build a release binary and run

```sh
cargo build --locked --release --bin vtcode
python3 scripts/tests/benchmark_remote_gui.py --vtcode target/release/vtcode \
    --vnc /path/to/X0tigervnc --xvfb /path/to/Xvfb --samples 30 --extended --check-scroll
```

For VTCode alone omit `--vnc`, `--xvfb` and `--check-scroll`. The external
programs are only needed for the comparison. TigerVNC uses lossless ZRLE
by default. Repeat with `--encoding tight` to test lossless Tight. Both
allow CopyRect. Run on an idle machine with the same Xvfb build for both sides.

Both servers receive the same 1024 × 768 X11 repaints on a private 4K
display. The original cases change one row and scroll text forward.
`--extended` adds reverse scrolling, a pane moving three lines at a time
with stationary content above and below, and a multicolor chart moving
five pixels at a time. The `overlay` case repeats the chart with a fixed
toolbar. The `markers` case changes two small indicators over a stationary
chart. The `traces` case moves those edits through a dense signal plot.
`--check-scroll` fails if VTCode exceeds TigerVNC
in mean response bytes or median latency on any scrolling workload.

Timing starts at key injection and ends at receipt of the final encoded
update. A 60 ms quiet interval between samples is excluded. Mean bytes
include server-to-client display protocol headers and frame boundaries.
Input, acknowledgements, the outer VTCode transport, SSH framing and client
rendering are excluded. CPU time and proportional resident memory include
the X server and capture processes. Results describe these workloads only.
`--rtt-ms 60 --mbps 5` adds a simple transfer-time estimate. Test actual
network conditions separately through the SSH test, including under
simultaneous load. Record the machine and build profile with results.

## Tearing

Measured on 2026-12-20 against `5283a8fe`. A frame is torn if it shows parts
of two of the app's frames. The test apps draw blocks in a different color
on each frame, all over the window, and the client looks for more than one
of these colors whenever the server says to show a frame.

- The server copies a window to a snapshot when a repaint begins and sends
  all of it from there. After a change larger than a typed character it
  first waits until nothing is drawn for 1.5 ms, at most 8 ms in total,
  since some apps draw a window in several steps.
- A large repaint takes several messages. The server marks the incomplete
  ones with `Hold`, and the viewer keeps showing the last complete picture.
  After 200 ms it shows the progress instead. Full-window video on a 2 Mbps
  link therefore still tears.
- On Windows the viewer presents through a Direct3D swap chain. It used to
  copy up to eight rectangles to the window while the desktop could be
  composed in between. It falls back to that if Direct3D is missing.

| Full-window animation, 30 frames/s | Torn before | Torn after |
|---|---:|---:|
| Scrolling text, 10 Mbps, 40 ms | 1 of 151 | 0 of 151 |
| Scrolling text at 60 frames/s, 1 Gbps | 279 of 325 | 0 of 300 |
| Moving photo, 50 Mbps, 20 ms | 123 of 285 | 0 of 290 |
| Moving photo, 10 Mbps, 40 ms | 94 of 220 | 0 of 224 |
| Text drawn in steps, 50 Mbps, 20 ms | 149 of 300 | 0 of 151 |
| Moving photo in Firefox, 50 Mbps, 20 ms | 138 of 317 | 0 of 293 |

The counts after the change include held frames. The table covers what the
server asks the viewer to show. It does not include the copy to the screen,
which was not measured. Typing latency and data use stayed the same.

## Previews, flow control and long history

Measured on 2026-12-20 against `d9fba5f4`. A second review of Xpra led to
these changes. A viewer opts in with `Adaptive`, so either end can be older.

- The compressor keeps 8 MiB of pixel history and finds long matches. Going
  back to an earlier page, tab or menu costs little.
- The server limits the bytes in flight from the measured delivery rate and
  round trip instead of allowing three frames. It sends the focused window
  first, and small changes before large ones.
- Video, and photos that would take noticeably long, are sent as JPEG. The
  exact pixels follow when the area settles and nothing else is waiting.
  Text and simple graphics never use previews, unlike the old blur.
- A probe finds the direction of a scroll before any tile is sent, so that
  copies never overwrite their own source.
- Hidden windows are not captured. The viewer decodes photos on its reader
  thread. Cursor shapes are sent as compressed binary.

Synthetic scenes on a simulated link, both ends on an i7-12700 under WSL2.
Key times run from sending a key to having the complete response.

| Scene and link | Before | After |
|---|---:|---:|
| Scroll one line | 14.6 KB | 3.9 KB |
| Jump to new text, 5 Mbps, 60 ms | 136 KB / 321 ms | 17 KB / 65 ms |
| Return to an earlier page, 5 Mbps, 60 ms | 134 KB / 319 ms | 2.7 KB / 51 ms |
| 60 updates per second, 100 Mbps, 150 ms | 19 frames/s | 62 frames/s |
| Photo exact, 5 Mbps, 60 ms | 2,251 ms | 1,674 ms |
| Typing beside a video, 5 Mbps, 60 ms | 406 ms, 9 frames/s | 122 ms, 20 frames/s |

Firefox 162 ran on a laptop on Wi-Fi with a 1500 × 1020 window, over SSH to
the native Windows viewer. The 5 Mbps row limits the rate after SSH. Once
idle, the windows matched the X server's pixels with every combination of
old and new ends, except for the bottom row. The capture misses that row
under the frame of a window without a title bar, also before this change.

| Firefox over SSH | Before | After |
|---|---:|---:|
| Document, 5 × Page Down | 214 KB | 82 KB |
| Document, 3 × Page Up | 135 KB | 18 KB |
| Photos and screenshots, 3 × Page Up | 2,155 KB | 1,052 KB |
| Moving photo | 35 frames/s, 8.3 Mbps | 50 frames/s, 3.7 Mbps |
| Typing beside it, 5 Mbps | 160 ms, 17 frames/s | 35 ms, 49 frames/s |

Some ideas did not help. Palette patches made the stream larger, because
the compressor already finds the repeated colors. H.264 would need a large
native dependency.

## Sparse updates and interrupted scrolls

The server checks whether it is worth splitting a repaint and whether a
scroll can reuse several runs of rows. These ideas come from Xpra's
[damage region handling](https://github.com/Xpra-org/xpra/blob/master/xpra/server/window/compress.py)
and [scroll detection](https://github.com/Xpra-org/xpra/blob/master/xpra/server/window/video_compress.py).
VTCode compares the actual pixels and emits existing row-copy instructions
in the order the viewer can apply them in place. Input waiting on the
server goes to X11 before capture. The viewer can present up to eight
separate dirty rectangles when it has the previous frame at native size.

Compared with `123e2c2d` using 30 inputs per case on an x86-64 Linux laptop.
Both builds used the release profile with 16 codegen units for VTCode.
The benchmark ran the X11 workload on the laptop and carried the display
stream over SSH to a WSL client. A separate control connection synchronized
the workload between samples. Times run from sending a key to receiving the
last encoded update. Byte counts cover the display response only, excluding
SSH framing, input and acknowledgements. These timings exclude native drawing.

| Workload | Mean bytes before → after | Median ms before → after |
|---|---:|---:|
| Single row | 46 → 46 | 5.08 → 5.29 |
| Forward scroll | 94 → 94 | 7.05 → 7.12 |
| Reverse scroll | 53 → 53 | 6.24 → 7.05 |
| Scrolling pane | 133 → 133 | 5.40 → 5.41 |
| Scrolling chart | 99 → 99 | 6.88 → 6.81 |
| Chart with fixed toolbar | 559 → 177 | 7.00 → 6.79 |
| Chart markers | 174 → 38 | 5.24 → 5.11 |
| Signal plot markers | 4,399 → 38 | 5.42 → 5.23 |

The local benchmark reproduced the byte counts. Latency varied across
runs on this fast connection. The clearest gain was sending fewer pixels
when changes were separated by a detailed background.

## Checking actual SSH traffic

The local capture benchmark stops before the outer SSH transport. On direct
connections, matching clients and servers can send compressed display bytes
with a short session header and escape just the bytes that interfere with
framing. A forced SSH PTY or an older peer keeps the printable Base64
records. The optimization applies to display output only. Measure both
directions to include input, acknowledgements and SSH packet overhead.

Use one dedicated SSH connection per backend. For VTCode use the normal
remote editor and viewer so the measurement includes process messages and
flow control. For TigerVNC transport the private RFB stream over SSH as
well. Keep the editor idle and use the same scroll sequence on both.

On Linux, take the difference in `bytes_received` and `bytes_sent` from
`ss -tin` on the client connection, starting after the initial window has
settled and ending after the last update and acknowledgements. Divide by the
number of scrolls. Report each direction and the total. These counters
include SSH overhead and exclude network packet headers. For a constrained
link, record the configured bandwidth and round-trip delay separately.

## Release measurements

Measured on an i7-12700 in Ubuntu under WSL2, with Rust 1.98, TigerVNC
1.15.0 and the same Xvfb 21.1.24-1 executable on both sides. Each run
used 30 samples per workload. The final build used Cargo release at
optimization level 3 with `--config profile.release.package.vtcode.codegen-units=16`.
The original VTCode baseline used the default release profile.

Mean encoded response bytes and median key-to-update time are shown
together. The VTCode column gives the range across the two paired runs.

| Workload | VTCode | TigerVNC ZRLE | TigerVNC Tight |
|---|---:|---:|---:|
| Single row | 77 B / 1.97–2.48 ms | 87 B / 9.31 ms | 90 B / 9.85 ms |
| Forward | 239 B / 3.73–4.38 ms | 923 B / 14.82 ms | 1,080 B / 19.48 ms |
| Reverse | 212 B / 3.78 ms | 838 B / 15.16 ms | 1,004 B / 20.26 ms |
| Pane | 336 B / 3.79–3.97 ms | 699 B / 12.59 ms | 865 B / 15.39 ms |
| Chart | 384 B / 3.86–3.87 ms | 8,090 B / 17.67 ms | 9,092 B / 22.78 ms |

The original VTCode release used 4,045–4,122 B per forward scroll in two
runs. In the final ZRLE comparison, forward scrolling took 6.33 ms of
server CPU per sample for VTCode and 8.67 ms for TigerVNC. A single-row
edit used more CPU on VTCode in that run (2.67 ms versus 1.33 ms).

Separate forward-scroll tests used the native Linux viewer and an SSH
connection for each backend. All 90 VTCode frames matched the source
window pixel for pixel. The table counts mean encrypted bytes per event,
including input and acknowledgements, with each direction rounded separately.

| SSH test | VTCode down / up | ZRLE down / up | VTCode total | ZRLE total |
|---|---:|---:|---:|---:|
| Loopback, key | 645 / 432 | 1,271 / 96 | 1,077 | 1,367 |
| Loopback, wheel | 651 / 433 | 1,319 / 96 | 1,084 | 1,415 |
| 60 ms RTT, 5 Mbps, key | 669 / 442 | 1,383 / 96 | 1,111 | 1,479 |

The constrained link used a local delay and rate limiter in each direction.
It did not simulate packet loss. Use the local capture test for comparable
timings since the SSH test checked the native VTCode window but stopped at
receipt of the encoded response for TigerVNC.
