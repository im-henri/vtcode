# Typing and terminal scrolling over SSH

## Scroll and cursor updates

The server reuses verified rows right up to the viewport edge and checks
the exposed strip for unchanged pixels. Repeated scanlines separate text
into strips that the existing column encoder can compress independently
of line spacing. A viewer that opts in to cursor reuse keeps
the last 16 full shapes. A repeated shape needs only a reference. Direct
connections also pack pointer motion into eight bytes when supported.

These are paired WSL loopback runs of `9349fc0f` and the updated release
using the [application driver](remote-gui-app-benchmarks.md#reproducing-the-tests).
Each pair shows before → after. Bytes are mean encrypted SSH traffic in both
directions per input. Latency is median time to the last visible change.
CPU is mean process time per input. All start and end viewport hashes
matched across builds and each viewer matched its source.

| Workload | Inputs | SSH bytes | Median ms | Server CPU ms | Viewer CPU ms |
|---|---:|---:|---:|---:|---:|
| Firefox cursor changes | 25 | 3,904 → 252 | 15.15 → 15.16 | 1.51 → 1.54 | 0.47 → 0.43 |
| Firefox scroll, animation off | 30 | 13,661 → 7,299 | 32.19 → 32.25 | 3.86 → 3.91 | 1.29 → 1.09 |
| Firefox smooth scroll | 14 | 20,807 → 18,410 | 184.75 → 184.97 | 20.64 → 22.17 | 7.41 → 7.61 |
| Firefox screenshot gallery | 14 | 32,600 → 32,318 | 184.70 → 184.75 | 20.63 → 22.66 | 7.39 → 7.92 |
| xterm log line | 30 | 408 → 348 | 3.02 → 3.31 | 1.59 → 1.82 | 0.72 → 0.80 |
| Firefox key | 30 | 252 → 250 | 15.15 → 15.14 | 1.33 → 1.41 | 0.32 → 0.33 |
| xterm key | 30 | 212 → 212 | 1.46 → 1.38 | 0.53 → 0.48 | 0.32 → 0.33 |

These single runs show little latency change on loopback. Both animated
workloads averaged nine visible changes per key in both builds. They used
more CPU in this run. The hover test measures repeated transitions after
warm-up. Each new cursor shape still needs a full image.

With sustained smooth scrolling (`--app smooth --samples 40 --paced`),
traffic fell from 1.151 to 0.987 Mbps. Both runs showed 296 changes and
ended on the same pixels. Server CPU was 11.31% → 10.73% of one core
and viewer CPU was 5.07% → 4.82%. CPU varied with the input cadence.

A separate SSH test applied a 2 Mbps limit and 30 ms of delay in each
direction through a local proxy. For 20 Firefox scrolls with animation off
and `--slow`, mean traffic fell from 12,434 to 7,306 bytes per input.
Median latency fell from 137.5 to 121.7 ms and p95 from 168.9 to 140.7 ms.
This shorter sequence covers a different stretch of the document.

The [local capture checks](remote-gui-testing.md#local-capture-comparison)
also passed against lossless X0tigervnc Tight and ZRLE with 30 samples
per case. VTCode used 94 response bytes for forward scroll, 53 for
reverse, 133 for a pane and 99 for a chart. Median latency ranged from
1.88 to 2.21 ms across these cases, versus 12.52 to 17.55 ms for TigerVNC.
These checks exclude SSH and viewer rendering.

## Direct SSH traffic after display framing changes

The table compares release builds before and after the capture and transport
changes, starting from `30d57595`. Each figure is the mean total encrypted
SSH bytes in both directions for 25 inputs in one WSL loopback run.
The benchmark verified the source and viewer pixels at the start and end.

| Input | Before | After | Reduction |
|---|---:|---:|---:|
| xterm key | 267 | 218 | 18% |
| xterm log line | 553 | 418 | 24% |
| Firefox key | 309 | 257 | 17% |
| Firefox scroll, animation disabled | 15,915 | 10,961 | 31% |

These runs measured bandwidth. Median input latency changed by less
than 0.3 ms in each case. The forced PTY check used 737 bytes per xterm
log line. The printable encoding stays available for PTYs and older peers.

## Earlier release results on loopback

VTCode used 75% fewer bytes than lossless TigerVNC Tight per xterm log
line and 9% fewer per xterm keystroke. Both actions reached the viewer
faster with VTCode. In Firefox, typing took about 2 ms longer with VTCode
despite using 11% fewer bytes.

Each cell is the median of three runs. The backend order rotated between
runs. Bytes and CPU time are per-input means within each run. The two
latency columns give the median and 95th percentile within each run.

| Input | Display | SSH bytes | Median ms | p95 ms | Server CPU ms | Viewer CPU ms |
|---|---|---:|---:|---:|---:|---:|
| xterm key | VTCode | 260 | 1.37 | 1.76 | 0.61 | 0.33 |
| | Tight | 286 | 9.26 | 9.56 | 0.32 | 0.22 |
| | ZRLE | 294 | 9.27 | 9.52 | 0.34 | 0.21 |
| xterm log line | VTCode | 544 | 3.01 | 3.71 | 1.83 | 0.71 |
| | Tight | 2,165 | 11.61 | 12.16 | 1.15 | 1.36 |
| | ZRLE | 2,233 | 11.60 | 12.12 | 1.19 | 1.23 |
| Firefox key | VTCode | 305 | 15.22 | 16.39 | 1.67 | 0.32 |
| | Tight | 344 | 13.07 | 13.80 | 0.71 | 0.21 |
| | ZRLE | 359 | 13.00 | 13.81 | 0.74 | 0.20 |

For xterm typing, VTCode sent 92 bytes upstream versus 148 for Tight.
The return traffic was larger at 168 versus 138 bytes. For scrolling,
VTCode sent 446 bytes downstream versus 2,016 for Tight. Server CPU
remained higher in all three workloads. In xterm scrolling, lower viewer
CPU nearly offset the difference. Total CPU for typing remained higher.

All 27 runs passed exact source-to-viewer pixel checks at the start and
end. The populated log had two initial viewport hashes across the runs.
All backends ended with the same viewport hash for each workload. The
three VTCode scroll runs used 544–546 bytes per line.

## Effect of the SSH terminal

These are separate single-run checks with the same driver. The baseline
was the release executable from the original application benchmarks.
The final two rows recheck the release build after retaining the previous
input format for forced PTYs. Each cell gives bytes per input and median
latency in milliseconds.

| VTCode | xterm key | xterm log line | Firefox key |
|---|---:|---:|---:|
| Baseline, previous default `-tt` | 1,305 / 3.02 | 4,779 / 5.28 | 1,260 / 15.21 |
| Baseline, `-T` | 1,109 / 2.93 | 4,380 / 5.39 | 1,070 / 15.32 |
| Optimized, `-tt` | 460 / 1.73 | 758 / 3.25 | 505 / 15.17 |
| Optimized, direct default `-T` | 260 / 1.49 | 546 / 3.44 | 304 / 15.21 |

With a forced PTY, using the same compact input format as direct SSH
had increased xterm typing latency to 19.30 ms and scrolling to 19.51 ms.
Keeping the previous input format fixed this regression. Forced-PTY typing
still costs more bytes than TigerVNC over its ordinary SSH connection.
Changing only the SSH setting on the baseline left most of the original
bandwidth gap intact.

## Scrolling regression checks

The five-second Firefox smooth-scroll test on the final release build
used 1.53 Mbps, 12.65% server CPU and 5.62% viewer CPU. Standalone Tight
used 85.57 Mbps, 42.12% and 34.71% respectively. The viewer observed
296 and 301 changes and the final document hashes matched. CPU percentages
are relative to one logical core.

The [local capture tests](remote-gui-testing.md#local-capture-comparison)
also passed `--extended --check-scroll` against both lossless X0tigervnc
encodings with 30 samples per case. VTCode averaged 104 response bytes for
forward scroll, 77 for reverse, 131 for a pane and 127 for a chart.
Those figures exclude SSH, input and acknowledgement traffic.

## What changed

The [first release comparison](remote-gui-app-benchmarks.md) identified
two different costs. A trace of xterm typing showed that a 67-byte key
press and release occupied a 247-byte process record before SSH framing.
Every second small update also sent a separate acknowledgement. On
scrolls, row copies already worked, but the new antialiased text was
compressed without the previous line's pixels.

- Display output now uses one layer of printable Base64. Direct sessions
  also use compact binary key records. The next input can carry the last
  frame's receipt. Continuous output still gets regular feedback.
- The display compressor keeps up to 512 KiB of pixel history for the
  connection. Current versions [keep 8 MiB](remote-gui-testing.md#previews-flow-control-and-long-history). Short multicolor strips store the three color channels
  column by column. Repeated glyphs can match even when they move along
  the line. No font or application knowledge is required.
- Xvfb can write into a private shared-memory segment. The server checks
  predicted scrolls against the previous pixels, waits for damage or input,
  and falls back to ordinary image requests without MIT-SHM. The viewer
  can update just the dirty region when its previous buffer is available.
- Direct GUI sessions use SSH without an extra remote PTY. Launch prefixes,
  startup shells and explicit SSH options retain their existing behavior.
  When SSH requests a PTY with `-t` or `-tt`, VTCode keeps the previous
  keyboard input format. The compact input format added delay with that
  SSH configuration in testing. On Unix, the private local login terminal
  stops echoing protocol bytes after authentication to avoid interrupting
  the display stream in the middle of a record.
  Update both ends together. VTCode uses remote protocol 38 and
  GUI protocol 5.

## Measurement details

These are local WSL2 results from Ubuntu 26.04 on an i7-12700. VTCode
0.13.0 used Cargo release, optimization level 3 and 16 code generation
units. Both ends ran the same executable in each VTCode session. The
comparison used standalone Xtigervnc 1.15.0 with its native viewer at
full color, with CopyRect enabled and JPEG disabled. All connections used
loopback SSH, the same private display sizes and the same applications.

Each individual test used three warm-up inputs and 30 measured inputs.
The typing sequence cycled through a–h in xterm 407 running a raw echo
program or in a Firefox 162.0 text area. The scroll sequence appended one
colored log entry per input to a full terminal. Both typing tests reuse
glyphs frequently. Results can vary with text, fonts, key timing and
network conditions.

Bytes include both directions of encrypted SSH, including the idle editor
and flow control. Latency ends at the last observed change to the client
viewport after an injected key. The 120 ms quiet interval is excluded
from latency. Server and viewer CPU include the quiet interval and use
Linux process CPU clocks for sub-tick precision. They exclude the test
application, SSH, the client X server and the driver. The VTCode server
includes Xvfb and the headless service. The VTCode viewer includes the
local editor. See the [original conditions](remote-gui-app-benchmarks.md#test-conditions-and-interpretation)
for the remaining details.

## Reproduction

Use the [original setup and driver](remote-gui-app-benchmarks.md#reproducing-the-tests).
The VTCode binary must be the same release build on both sides. For the
three individual workloads, run the following with the `bench` array from
that guide.

```bash
for app in xterm-typing xterm typing; do
    "${bench[@]}" --app "$app" --backend vtcode --samples 30
    "${bench[@]}" --app "$app" --backend Tight --standalone --samples 30
    "${bench[@]}" --app "$app" --backend ZRLE --standalone --samples 30
done
```

For comparison with the previous VTCode release build, use the same
driver and select its executable with `--vtcode`. Add `--pty` to reproduce
the previous SSH invocation. The VNC viewer always uses the private
socket relay over SSH without a remote PTY.
