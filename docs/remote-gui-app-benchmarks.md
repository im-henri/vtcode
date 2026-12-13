# Release benchmarks with Firefox and xterm

The [typing and terminal follow-up](remote-gui-typing.md) measures the
optimized GUI protocol and compares it with this baseline. The original
release results below use the previous forced-PTY transport and independent
compression for each batch.

## Sustained Firefox scrolling

The driver pressed Down eight times a second for five seconds on a local
HTML document. The test measured both directions of the encrypted SSH
connection. CPU figures are percentages of a single logical core. They
include the work to finish the last update, divided by the five seconds
of input. The browser runs on the remote side and has its own column.

| Display | Mbps | Server CPU | Viewer CPU | Firefox CPU | Visible changes |
|---|---:|---:|---:|---:|---:|
| VTCode | 2.79 | 31.2% | 5.4% | 12.4% | 296 |
| Xtigervnc Tight | 85.56 | 42.2% | 35.6% | 13.0% | 301 |
| Xtigervnc ZRLE | 92.88 | 49.6% | 41.2% | 12.6% | 301 |
| Xtigervnc auto | 183.87 | 28.6% | 40.6% | 12.6% | 453 |
| X0tigervnc Tight | 84.53 | 86.8% | 37.0% | 12.4% | 297 |
| X0tigervnc ZRLE | 90.32 | 93.4% | 41.0% | 12.6% | 293 |
| X0tigervnc auto | 181.26 | 73.4% | 41.2% | 12.6% | 447 |

The lossless Firefox runs ended on identical document pixels. Compared
with standalone Tight, VTCode used about 97% less traffic and 26% less
server CPU during sustained scrolling. Automatic encoding used slightly
less server CPU than VTCode and considerably more client CPU. Automatic
mode used JPEG on loopback. Partial repaints can produce more visible
changes than there are animation frames.

## Individual inputs on loopback

Each row covers 30 inputs in a fresh session. Bytes are the **mean total
encrypted SSH bytes per input**, including return traffic. First and last
are median times from the key press to the first and last observed change
in the content area. The p95 column shows the 95th percentile of the
last change. Server and viewer CPU are mean milliseconds per input,
excluding the application itself.

Firefox ran at 1152 × 864. The Down key scrolled a local version of
[the remote guide](remote.md) or a gallery of the repository's screenshots.
The typing test entered text into a local HTML text area. xterm ran at
1044 × 718 with antialiased fonts and scrolled a colored log by one line
per key press.

Two cases favored standalone TigerVNC on traffic. A Firefox keystroke used
1,296 bytes with VTCode and 344 with Tight. Of that total, 497 and 148
bytes respectively went from client to server. For xterm, standalone
TigerVNC's logs recorded CopyRect operations. It used 2,146 bytes per
line with Tight, versus 4,780 for VTCode. VTCode showed the new line
in 5.4 ms versus 11.6 ms.

### Firefox smooth scrolling

| Display | Bytes | First ms | Last ms | p95 last ms | Server CPU ms | Viewer CPU ms |
|---|---:|---:|---:|---:|---:|---:|
| VTCode | 49,598 | 62.5 | 198.5 | 202.4 | 61.7 | 8.0 |
| Xtigervnc Tight | 1,614,952 | 67.7 | 196.5 | 197.6 | 65.7 | 49.7 |
| Xtigervnc ZRLE | 1,756,089 | 67.7 | 196.4 | 197.6 | 78.0 | 60.7 |
| Xtigervnc auto | 4,354,532 | 64.9 | 285.3 | 294.0 | 54.3 | 69.3 |
| X0tigervnc Tight | 1,590,830 | 65.2 | 201.0 | 214.6 | 155.0 | 52.0 |
| X0tigervnc ZRLE | 1,660,565 | 79.1 | 201.5 | 217.5 | 173.0 | 68.3 |
| X0tigervnc auto | 4,341,793 | 71.0 | 290.4 | 295.5 | 143.7 | 71.3 |

### Firefox with scroll animation disabled

| Display | Bytes | First ms | Last ms | p95 last ms | Server CPU ms | Viewer CPU ms |
|---|---:|---:|---:|---:|---:|---:|
| VTCode | 38,759 | 30.9 | 30.9 | 42.0 | 12.3 | 1.3 |
| Xtigervnc Tight | 176,682 | 46.4 | 46.4 | 47.5 | 9.0 | 5.3 |
| X0tigervnc Tight | 176,849 | 48.1 | 48.1 | 50.9 | 24.0 | 5.3 |
| X0tigervnc ZRLE | 193,489 | 48.1 | 48.1 | 50.8 | 25.7 | 6.3 |
| X0tigervnc auto | 1,262,420 | 39.4 | 161.1 | 171.4 | 34.3 | 19.0 |

### Firefox scrolling through screenshots

| Display | Bytes | First ms | Last ms | p95 last ms | Server CPU ms | Viewer CPU ms |
|---|---:|---:|---:|---:|---:|---:|
| VTCode | 58,777 | 63.0 | 196.7 | 202.1 | 63.3 | 9.0 |
| Xtigervnc Tight | 2,951,202 | 68.5 | 196.8 | 206.2 | 131.7 | 101.0 |
| X0tigervnc Tight | 2,380,583 | 77.8 | 215.8 | 230.7 | 183.3 | 83.3 |
| X0tigervnc ZRLE | 2,381,413 | 80.7 | 219.2 | 232.4 | 183.3 | 93.7 |
| X0tigervnc auto | 2,900,764 | 73.5 | 297.3 | 305.4 | 161.7 | 96.3 |

### Typing into Firefox

| Display | Bytes | First ms | Last ms | p95 last ms | Server CPU ms | Viewer CPU ms |
|---|---:|---:|---:|---:|---:|---:|
| VTCode | 1,296 | 13.9 | 13.9 | 15.1 | 3.7 | 0.7 |
| Xtigervnc Tight | 344 | 13.1 | 13.1 | 13.8 | 0.7 | 0.3 |
| X0tigervnc Tight | 344 | 14.0 | 14.0 | 15.1 | 3.3 | 0.0 |
| X0tigervnc ZRLE | 357 | 14.1 | 14.1 | 15.0 | 3.0 | 0.3 |
| X0tigervnc auto | 604 | 14.1 | 14.1 | 34.8 | 3.7 | 0.0 |

### xterm scrolling one line

| Display | Bytes | First ms | Last ms | p95 last ms | Server CPU ms | Viewer CPU ms |
|---|---:|---:|---:|---:|---:|---:|
| VTCode | 4,780 | 5.4 | 5.4 | 7.1 | 5.0 | 0.7 |
| Xtigervnc Tight | 2,146 | 11.6 | 11.6 | 12.2 | 1.3 | 1.7 |
| Xtigervnc ZRLE | 2,222 | 11.7 | 11.7 | 12.4 | 1.0 | 1.3 |
| Xtigervnc auto | 24,437 | 11.7 | 111.4 | 112.0 | 1.7 | 1.7 |
| X0tigervnc Tight | 37,501 | 20.2 | 20.2 | 22.7 | 10.3 | 6.7 |
| X0tigervnc ZRLE | 37,995 | 21.3 | 21.3 | 23.6 | 10.7 | 7.7 |
| X0tigervnc auto | 515,748 | 19.4 | 127.8 | 132.9 | 18.3 | 11.7 |

## Firefox smooth scrolling with a limited link

A local SSH proxy applied 30 ms of delay and a 5 Mbps rate limit in each
direction, without deliberate packet loss. Each run covered ten Down
keys. The test allowed 1.25 seconds of quiet after the final change per
key. Use `--slow` for these longer waits. Configure link shaping separately.

| Display | Bytes | First ms | Last ms | p95 last ms | Server CPU ms | Viewer CPU ms |
|---|---:|---:|---:|---:|---:|---:|
| VTCode | 60,082 | 124.7 | 304.5 | 335.1 | 218.0 | 7.0 |
| Xtigervnc Tight | 526,581 | 400.1 | 1017.6 | 1091.1 | 652.0 | 17.0 |
| Xtigervnc auto | 1,639,528 | 493.1 | 2953.3 | 3586.8 | 1002.0 | 42.0 |

Here VTCode delivered an average of 6.5 visible changes per key versus
3.0 with lossless Tight. The automatic viewer initially estimated a
throughput of 15.7 Mbps on the rate-limited link and selected quality 6.
Its result reflects that choice and the proxy's traffic pacing. The
longer quiet interval also makes CPU time per input sensitive to background
work. Compare CPU within this table or use the sustained test for load.

## Test conditions and interpretation

- Measured on 2026-12-13 in Ubuntu 26.04 under WSL2 on an Intel Core i7-12700. VTCode
  0.13.0 used Rust 1.98, the Cargo release profile at optimization level
  3 and 16 code generation units. All VTCode processes used the same
  release executable. Firefox 162.0 came from Mozilla's Linux release archive.
  TigerVNC 1.15.0 and xterm 407 came from Ubuntu release packages.
- Both clients used real Linux windows and real SSH sessions on loopback.
  The editor, test project and browser profile were disposable. Each side
  used its own private X display. The remote desktop was 3840 × 2160 at
  depth 24. Firefox loaded local files using a fresh profile.
- **Xtigervnc** integrates the X server and encoder. **X0tigervnc**
  captures an existing display using the same Xvfb 21.1.24-1 executable
  embedded in VTCode. Both TigerVNC servers used a 60 Hz frame limit
  and the native TigerVNC viewer via a private socket over SSH.
- Tight and ZRLE were explicitly lossless at full color. **Auto** used
  TigerVNC's automatic encoding selection. Its logs showed JPEG use.
  The viewer can change pixels again after the first response, so count
  all those bytes and distinguish first response from the last change.
- Each discrete input test started with three warm-up inputs. The driver
  injected a key at the native viewer, timed XDamage notifications on
  the client display and confirmed changes by reading the content area.
  The final quiet interval was excluded from latency. It was 120 ms
  on loopback and 1.25 seconds on the limited link.
  This measures visible content changes in the virtual desktop. It
  excludes physical monitor scanout. Changes can be coalesced or cover
  partial updates. Treat the change count as an observation of activity.
- The driver compared the viewer's content pixels with the source at the
  beginning and end of each run, excluding the toolbar and borders.
  Lossless modes required exact agreement. Auto allowed JPEG differences.
  Startup and initial painting were excluded.
- Server CPU includes the remote display processes and the VTCode headless
  service when applicable. Viewer CPU includes the native client plus the
  local VTCode editor when applicable. The client X server, SSH processes,
  socket relay and benchmark driver are excluded. CPU time comes from
  Linux process counters and includes the quiet periods. Small differences
  are sensitive to scheduling and counter resolution.
- Each configuration ran once. Treat these numbers as local observations
  of specific inputs, content and rendering settings. The results can change with key rate, codecs, fonts, browser
  version, network conditions and the application's drawing operations.

## Reproducing the tests

Use one dedicated, noninteractive SSH login on `127.0.0.1` in the same
Linux environment, with verified host keys and the same user and filesystem.
Its port must have only one client connection during a run. Provide its
config file and port. The driver does not start or configure an SSH server.
The VNC relay uses OpenBSD `nc -U` on the test host. It opens no TCP VNC port.

From the repository root, make the release executables, `xwininfo`, Python 3,
`ss`, OpenSSH and the X11, XTest and XDamage libraries available. Use a
working XKB setup for standalone Xtigervnc. This WSL run provided
`xkbcomp` in an isolated mount namespace. Install the DejaVu fonts
for comparable layout. The application driver is
[benchmark_remote_gui_apps.py](../scripts/tests/benchmark_remote_gui_apps.py).

```bash
cargo build --locked --release --bin vtcode --config profile.release.package.vtcode.codegen-units=16
bench=(python3 scripts/tests/benchmark_remote_gui_apps.py
       --vtcode target/release/vtcode --xvfb /path/to/Xvfb
       --config /path/to/test-ssh-config --host test --port "$TEST_PORT")
"${bench[@]}" --backend vtcode --app smooth --samples 40 --paced
"${bench[@]}" --backend Tight --standalone --app smooth --samples 40 --paced
"${bench[@]}" --backend Tight --app smooth --samples 40 --paced
```

Omit `--paced` and use `--samples 30` for the individual input tests.
Choose `smooth`, `scroll`, `typing`, `gallery`, `hover`, `xterm` or `xterm-typing` for `--app`.
The Firefox `hover` workload alternates between text and pointer cursors
after four warm-up moves. A small highlight marks the active region.
Latency measures the time until the highlight appears.
An even number of moves returns to the original viewport.
Pass `--pty` for VTCode to reproduce the original forced-PTY SSH setting.
The other TigerVNC choices are `--backend ZRLE` and `--backend auto`.
Each command prints one JSON record. Compare the source viewport hashes
across runs of the same workload and sample count.
