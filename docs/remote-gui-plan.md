# Remote GUI over SSH

Launch an unmodified X11 application from VTCode's [remote terminal](remote.md#remote-x11-windows)
on Linux and use it in its own local window on Windows or Linux. Aim for
responsiveness at least as good as VNC on the same connection.

## Approach

Embed a [standalone Xvfb build](https://github.com/unpins/xvfb) in the Linux
VTCode executable. VTCode starts a private virtual display on the remote host
and configures the terminal so applications can use it automatically.

VTCode's Rust code streams compressed window updates over SSH, displays each
window locally and sends input back to the application. Use benchmarks to
guide capture and encoding choices.

## What users should be able to do

- [x] Enable GUI support per remote target. Leave no graphics work running
  when disabled.
- [ ] Run applications without extra installs, administrator access, manual
  display setup or additional open network ports. Include offline hosts,
  machines without a GPU and scheduler jobs on compute nodes.
- [ ] Use multiple windows across monitors and display scales. Handle focus,
  resizing, menus, dialogs, keyboard layouts, mouse input and optional
  manual copy and paste.
- [x] Keep a session private, disconnect, reconnect to running applications
  and explicitly end the session.
- [ ] Keep typing and editing responsive during heavy screen updates.
  Adapt to changing bandwidth and restore sharp detail when motion stops.

## What to verify

- [ ] Test over SSH from Windows to WSL without relying on WSLg, then test
  on real remote hosts and with a Linux client.
- [ ] Verify the embedded runtime works offline on a host without a GPU or
  system X server. Review license notices and how to ship security updates.
- [ ] Test 2D applications across X11 toolkits, browsers and video playback.
  Document limitations for applications that require GLX or GPU acceleration.
- [ ] Compare input latency, image quality, bandwidth, CPU and memory use
  against VNC under varying network delay, bandwidth limits and packet loss.

See the [local and SSH tests](remote-gui-testing.md) for reproducible checks.
