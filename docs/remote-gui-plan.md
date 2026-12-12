# Remote GUI over SSH

Launch an unmodified X11 application from VTCode's [remote terminal](remote.md)
on Linux and use it in its own local window on Windows or Linux. Aim for
responsiveness at least as good as VNC on the same connection.

## What users should be able to do

- [ ] Enable GUI support per remote target. Leave no graphics work running
  when disabled.
- [ ] Run applications without extra installs, administrator access, manual
  display setup or additional open network ports. Include offline hosts,
  machines without a GPU and scheduler jobs on compute nodes.
- [ ] Use multiple windows across monitors and display scales. Handle focus,
  resizing, menus, dialogs, keyboard layouts, mouse input and optional
  clipboard sharing.
- [ ] Keep a session private, disconnect, reconnect to running applications
  and explicitly end the session.
- [ ] Keep typing and editing responsive during heavy screen updates.
  Adapt to changing bandwidth and restore sharp detail when motion stops.

## What to verify

- [ ] Test over SSH from Windows to WSL without relying on WSLg, then test
  on real remote hosts and with a Linux client.
- [ ] Check compatibility across X11 toolkits, browsers, video and 3D workloads,
  with and without hardware acceleration.
- [ ] Compare input latency, image quality, bandwidth, CPU and memory use
  against VNC under varying network delay, bandwidth limits and packet loss.

## Starting idea

Evaluate bringing [yserver](https://github.com/joske/yserver) into VTCode's
source tree and adapting it for remote windows. Check headless rendering,
portable packaging, license notices and the cost of getting updates for each
window. Revisit the server, transport and encoding choices as we learn.
