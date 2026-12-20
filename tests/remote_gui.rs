//! Exercise the real embedded server without a system display, network or X tools.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    os::{
        linux::net::SocketAddrExt,
        unix::{
            fs::PermissionsExt,
            net::{SocketAddr, UnixStream},
        },
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::xproto::*,
    rust_connection::{DefaultStream, RustConnection},
    wrapper::ConnectionExt as _,
};

#[allow(dead_code)]
#[path = "../src/gui/wire.rs"]
mod wire;
use wire::{Input, Update};

const EXE: &str = env!("CARGO_BIN_EXE_vtcode");
const WAIT: Duration = Duration::from_secs(8);
struct Viewer {
    child: Child,
    frames: mpsc::Receiver<(Update, Vec<u8>)>,
}
impl Viewer {
    fn open(key: &str) -> Self {
        let mut child = Command::new(EXE)
            .args(["--gui-serve", key])
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = child.stdout.take().unwrap();
        let (ready, status) = mpsc::channel();
        let (tx, frames) = mpsc::sync_channel(64);
        thread::spawn(move || {
            let hello = wire::read::<wire::Hello>(&mut out).and_then(wire::Hello::check);
            if ready.send(hello).is_err() {
                return;
            }
            let mut decoder = wire::Decoder::new().unwrap();
            while let Ok((update, data)) = decoder.read_update(&mut out) {
                if tx.send((update, data)).is_err() {
                    break;
                }
            }
        });
        let viewer = Self { child, frames };
        status.recv_timeout(WAIT).unwrap().unwrap();
        viewer
    }
    fn send(&mut self, event: Input) {
        let input = self.child.stdin.as_mut().unwrap();
        wire::send_input(input, &event).unwrap();
        input.flush().unwrap();
    }
    // Read one unacknowledged repaint of the test window, if there is one.
    fn tile(&self, wait: Duration) -> Option<(u64, Vec<u8>)> {
        let mut pixels = vec![];
        let start = Instant::now();
        loop {
            let (msg, data) = self
                .frames
                .recv_timeout(wait.saturating_sub(start.elapsed()))
                .ok()?;
            match msg {
                Update::Pixels => {
                    let mut batch = data.as_slice();
                    let (_, area, body) = wire::take(&mut batch).unwrap();
                    assert_eq!((area.x, area.y, area.w, area.h), (0, 0, 256, 128));
                    assert!(batch.is_empty());
                    let mut rgb = vec![0; 256 * 128];
                    body.apply(area, 256, 128, &mut rgb).unwrap();
                    pixels.extend(rgb.into_iter().flat_map(u32::to_le_bytes));
                }
                Update::Present(seq) => return Some((seq, pixels)),
                _ => {}
            }
        }
    }
    #[track_caller]
    fn until(&mut self, mut done: impl FnMut(&Update, &[u8]) -> bool) {
        let start = Instant::now();
        loop {
            let (msg, data) = self
                .frames
                .recv_timeout(WAIT.saturating_sub(start.elapsed()))
                .unwrap();
            if let Update::Present(seq) = msg {
                self.send(Input::Ack(seq));
            }
            if done(&msg, &data) {
                return;
            }
        }
    }
}
impl Drop for Viewer {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let start = Instant::now();
        while self.child.try_wait().unwrap().is_none() {
            if start.elapsed() > WAIT {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn connect(display: &str, cookie: Vec<u8>) -> io::Result<RustConnection> {
    let addr = SocketAddr::from_abstract_name(format!("/tmp/.X11-unix/X{}", &display[1..]))?;
    let (stream, _) = DefaultStream::from_unix_stream(UnixStream::connect_addr(&addr)?)?;
    RustConnection::connect_to_stream_with_auth_info(
        stream,
        0,
        b"MIT-MAGIC-COOKIE-1".to_vec(),
        cookie,
    )
    .map_err(io::Error::other)
}

fn shell_environment(key: &str, config_dirs: Option<&str>) -> (String, PathBuf, String) {
    let mut shell = Command::new(EXE)
        .args(["--gui-shell", key])
        .env("SHELL", "/bin/sh")
        .env_remove("XDG_CONFIG_DIRS")
        .envs(config_dirs.map(|dirs| ("XDG_CONFIG_DIRS", dirs)))
        .env("XDG_CONFIG_HOME", "/custom/user/config")
        .env("WAYLAND_DISPLAY", "should-be-unset")
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/login/desktop")
        .env("DBUS_STARTER_ADDRESS", "unix:path=/login/desktop")
        .env("GTK_USE_PORTAL", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    shell
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"test -z "$WAYLAND_DISPLAY$DBUS_STARTER_ADDRESS$GTK_USE_PORTAL" &&
test "$XDG_CONFIG_HOME" = /custom/user/config &&
printf '%s\n' "$DISPLAY" "$XAUTHORITY" "$DBUS_SESSION_BUS_ADDRESS" "$XDG_CONFIG_DIRS"
"#,
        )
        .unwrap();
    let output = shell.wait_with_output().unwrap();
    assert!(output.status.success());
    let env = String::from_utf8(output.stdout).unwrap();
    let mut lines = env.lines();
    let display = lines.next().unwrap().to_owned();
    let path = PathBuf::from(lines.next().unwrap());
    let bus = lines.next().unwrap().to_owned();
    assert_eq!(
        bus,
        format!("unix:path={}/bus", path.parent().unwrap().display())
    );
    let config = path.with_file_name("config");
    let inherited = config_dirs.filter(|d| !d.is_empty()).unwrap_or("/etc/xdg");
    assert_eq!(
        lines.next().unwrap(),
        format!("{inherited}:{}", config.display())
    );
    for version in ["gtk-3.0", "gtk-4.0"] {
        assert_eq!(
            fs::read_to_string(config.join(version).join("settings.ini")).unwrap(),
            "[Settings]\ngtk-enable-animations=false\n"
        );
    }
    assert_eq!(
        fs::read_to_string(config.join("kdeglobals")).unwrap(),
        "[KDE]\nAnimationDurationFactor=0\n"
    );
    (display, path, bus)
}

#[test]
fn private_display_input_damage_and_reconnect() {
    let nonce: [u8; 16] = ring::rand::generate(&ring::rand::SystemRandom::new())
        .unwrap()
        .expose();
    let key = format!("{:032x}", u128::from_be_bytes(nonce));
    let mut viewer = Viewer::open(&key);
    let env = shell_environment(&key, None);
    let (display, path, bus) = &env;
    let socket = path.with_file_name("bus");
    // The daemon is optional. When available, verify a working bus, with
    // no desktop portal that could steal file dialogs from this display.
    if Command::new("dbus-daemon")
        .arg("--version")
        .output()
        .is_ok_and(|p| p.status.success())
    {
        UnixStream::connect(&socket).expect("private session bus");
        if let Ok(reply) = Command::new("dbus-send")
            .env("DBUS_SESSION_BUS_ADDRESS", bus)
            .args([
                "--session",
                "--print-reply",
                "--reply-timeout=2000",
                "--dest=org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus.ListActivatableNames",
            ])
            .output()
        {
            assert!(reply.status.success(), "{reply:?}");
            assert!(
                !String::from_utf8_lossy(&reply.stdout).contains("org.freedesktop.portal.Desktop")
            );
        }
    }
    for f in [path.as_path(), path.parent().unwrap()] {
        assert_eq!(fs::metadata(f).unwrap().permissions().mode() & 0o077, 0);
    }
    let bytes = fs::read(path).unwrap();
    assert!(connect(display, vec![0; 16]).is_err());
    let c = connect(display, bytes[bytes.len() - 16..].to_vec()).unwrap();

    // Check the running server and its embedded US keyboard map and core fonts.
    // X.Org encodes 21.1.26 as 1.21.1.26 in the X11 setup reply.
    assert!(c.setup().release_number >= 12_101_026);
    let mapping = c.get_keyboard_mapping(38, 1).unwrap().reply().unwrap();
    assert!(
        mapping
            .keysyms
            .starts_with(&[u32::from(b'a'), u32::from(b'A')])
    );
    for name in [b"fixed".as_slice(), b"cursor"] {
        let font = c.generate_id().unwrap();
        c.open_font(font, name).unwrap().check().unwrap();
        let metrics = c.query_font(font).unwrap().reply().unwrap();
        assert!(metrics.font_ascent > 0);
        c.close_font(font).unwrap().check().unwrap();
    }

    let duplicate = Command::new(EXE)
        .args(["--gui-serve", &key])
        .output()
        .unwrap();
    let err = wire::read::<wire::Hello>(&mut &duplicate.stdout[..])
        .unwrap()
        .check()
        .unwrap_err();
    assert!(err.to_string().contains("already attached"));

    let root = c.setup().roots[0].root;
    c.change_property8(
        PropMode::REPLACE,
        root,
        AtomEnum::RESOURCE_MANAGER,
        AtomEnum::STRING,
        b"Xft.dpi: 96\nXft.antialias: 1\n",
    )
    .unwrap()
    .check()
    .unwrap();
    viewer.send(Input::Dpi(144));
    viewer.send(Input::Dpi(u16::MAX));
    viewer.send(Input::WindowIcons);
    let id = c.generate_id().unwrap();
    let mask = EventMask::BUTTON_PRESS | EventMask::KEY_PRESS;
    c.create_window(
        0,
        id,
        root,
        10,
        20,
        256,
        128,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new()
            .background_pixel(0x123456)
            .event_mask(mask),
    )
    .unwrap()
    .check()
    .unwrap();
    c.change_property8(
        PropMode::REPLACE,
        id,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"test\0Test App\0",
    )
    .unwrap()
    .check()
    .unwrap();
    let icon = c
        .intern_atom(false, b"_NET_WM_ICON")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    let set_icon = |data: &[u32]| {
        c.change_property32(PropMode::REPLACE, id, icon, AtomEnum::CARDINAL, data)
            .unwrap()
            .check()
            .unwrap();
    };
    // Choose a useful size from several EWMH images. A transparent
    // neighbour must not tint the visible pixel when downsampling.
    let mut images = vec![1, 1, 0xff0000ff, 128, 128];
    images.extend((0..128 * 128).map(|i| if i % 2 == 0 { 0xff123456 } else { 0x00ff0000 }));
    set_icon(&images);
    c.map_window(id).unwrap().check().unwrap();
    viewer.until(|msg, _| {
        matches!(msg,Update::Show(w)
            if w.id==id && w.w==256 && w.app.as_deref()==Some("Test App"))
    });
    // The first repaint can race with the viewer's icon request.
    let (mut got_icon, mut painted) = (false, false);
    viewer.until(|msg, rgba| {
        if let Update::Icon {
            id: window,
            width,
            height,
            ..
        } = msg
        {
            assert_eq!((*window, *width, *height), (id, 64, 64));
            assert_eq!(rgba, [0x12, 0x34, 0x56, 128].repeat(64 * 64));
            got_icon = true;
        }
        painted |= matches!(msg, Update::Present(_));
        got_icon && painted
    });
    set_icon(&images);
    set_icon(&[1, 1, 0x804321ab]);
    viewer.until(|msg, rgba| {
        if let Update::Icon { id: window, .. } = msg {
            assert_eq!(*window, id);
            assert_eq!(rgba, [0x43, 0x21, 0xab, 0x80]);
            return true;
        }
        false
    });
    let gc = c.generate_id().unwrap();
    c.create_gc(gc, id, &CreateGCAux::new().foreground(0x765432))
        .unwrap();
    c.poly_fill_rectangle(
        id,
        gc,
        &[Rectangle {
            x: 132,
            y: 4,
            width: 7,
            height: 9,
        }],
    )
    .unwrap()
    .check()
    .unwrap();
    viewer.until(|msg, data| {
        if let Update::Pixels = msg {
            let mut batch = data;
            let (window, area, data) = wire::take(&mut batch).unwrap();
            assert!(batch.is_empty());
            assert_eq!(window, id);
            assert_eq!((area.x, area.y, area.w, area.h), (132, 4, 7, 9));
            assert_eq!(data, wire::Patch::Fill(0x765432));
            return true;
        }
        false
    });
    viewer.until(|msg, _| matches!(msg, Update::Present(_)));

    // Withhold acknowledgements like a stalled connection. The server must
    // stop instead of queueing frames, and skip to the newest one later. A
    // viewer that didn't ask for previews gets exact pixels throughout.
    let mut pending = Vec::new();
    let mut image = vec![0; 256 * 128 * 4];
    let mut seed = 12345678u32;
    loop {
        for pixel in image.as_chunks_mut::<4>().0 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            pixel.copy_from_slice(&(seed >> 8).to_le_bytes());
        }
        c.put_image(ImageFormat::Z_PIXMAP, id, gc, 256, 128, 0, 0, 0, 24, &image)
            .unwrap()
            .check()
            .unwrap();
        let Some((seq, received)) = viewer.tile(Duration::from_millis(500)) else {
            break;
        };
        pending.push(seq);
        assert!(received == image);
        assert!(pending.len() < 8, "too much unacknowledged data");
    }
    assert!(pending.len() >= 2, "stopped after {}", pending.len());
    // One cumulative acknowledgement must free the entire window, including
    // the earlier unacknowledged updates.
    viewer.send(Input::Ack(*pending.last().unwrap()));
    let (seq, latest) = viewer.tile(WAIT).unwrap();
    assert!(latest == image);
    viewer.send(Input::Ack(seq));

    for down in [true, false] {
        viewer.send(Input::Button(id, 12, 35, 1, down));
    }
    for down in [true, false] {
        viewer.send(Input::Key(id, 38, down, Some('a')));
    }
    let start = Instant::now();
    let (mut button, mut keypress) = (false, false);
    while !(button && keypress) {
        assert!(start.elapsed() < WAIT);
        match c.poll_for_event().unwrap() {
            Some(x11rb::protocol::Event::ButtonPress(e)) => {
                assert_eq!((e.event_x, e.event_y, e.detail), (12, 35, 1));
                button = true;
            }
            Some(x11rb::protocol::Event::KeyPress(e)) => {
                assert_eq!(e.detail, 38);
                keypress = true;
            }
            _ => thread::sleep(Duration::from_millis(5)),
        }
    }
    viewer.send(Input::Wheel(id, 17, 24, 5, 2));
    let start = Instant::now();
    let mut ticks = 0;
    while ticks < 2 {
        assert!(start.elapsed() < WAIT);
        match c.poll_for_event().unwrap() {
            Some(x11rb::protocol::Event::ButtonPress(e)) => {
                assert_eq!((e.event_x, e.event_y, e.detail), (17, 24, 5));
                ticks += 1;
            }
            None => thread::sleep(Duration::from_millis(5)),
            _ => {}
        }
    }
    clipboard_roundtrip(&mut viewer, &c, id);
    scroll_roundtrip(&mut viewer, &c, id, gc);
    viewer.send(Input::Resize(id, 300, 150));
    viewer.until(|msg, _| matches!(msg,Update::Show(w) if w.id==id && (w.w,w.h)==(300,150)));
    let resources = c
        .get_property(
            false,
            root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            256,
        )
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(resources.value, b"Xft.antialias: 1\nXft.dpi: 144\n");
    drop(viewer);
    let mut viewer = Viewer::open(&key);
    assert_eq!(env, shell_environment(&key, Some("/custom/site:/etc/xdg")));
    viewer.until(|msg, _| matches!(msg,Update::Show(w) if w.id==id && w.w==300));
    // The viewer may reconnect after the windows have already been sent.
    viewer.send(Input::WindowIcons);
    viewer.until(|msg, rgba| {
        matches!(msg, Update::Icon { id: w, .. } if *w == id) && rgba == [0x43, 0x21, 0xab, 0x80]
    });
    c.delete_property(id, icon).unwrap().check().unwrap();
    viewer.until(|msg, rgba| {
        matches!(msg, Update::Icon {id:w, width:0, height:0, len:0} if *w == id) && rgba.is_empty()
    });
    window_actions(&mut viewer, &c, id);
    previews_and_hidden_windows(&mut viewer, &c, root);
    viewer.send(Input::Focus(id, true));
    // An invalid icon advertised by a client cannot tear down the display.
    set_icon(&[u32::MAX, u32::MAX, 0xff000000]);
    // Resizing an inactive window must not steal focus or interrupt
    // keyboard input in the active one.
    let other = c.generate_id().unwrap();
    c.create_window(
        0,
        other,
        root,
        450,
        60,
        120,
        80,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::default(),
    )
    .unwrap()
    .check()
    .unwrap();
    c.map_window(other).unwrap().check().unwrap();
    viewer.until(|msg, _| matches!(msg,Update::Show(w) if w.id==other));
    viewer.send(Input::Resize(id, 310, 155));
    viewer.until(|msg, _| matches!(msg,Update::Show(w) if w.id==id && w.w==310));
    viewer.until(|msg, _| matches!(msg, Update::Present(_)));
    assert_eq!(c.get_input_focus().unwrap().reply().unwrap().focus, other);
    c.destroy_window(other).unwrap().check().unwrap();
    viewer.until(|msg, _| matches!(msg,Update::Hide(hidden) if *hidden==other));
    viewer.send(Input::Focus(id, true));
    // Simulate Ctrl+Q closing the app before the viewer sees key-up. No
    // further input or focus messages arrive for the vanished window.
    let held = || {
        let keys = c.query_keymap().unwrap().reply().unwrap().keys;
        let down = |code: usize| keys[code / 8] & (1 << (code % 8)) != 0;
        let pointer = c.query_pointer(root).unwrap().reply().unwrap();
        (
            down(37),
            down(24),
            pointer.mask.contains(KeyButMask::BUTTON1),
        )
    };
    viewer.send(Input::Button(id, 12, 35, 1, true));
    viewer.send(Input::Key(id, 37, true, None));
    viewer.send(Input::Key(id, 24, true, None));
    let start = Instant::now();
    while held() != (true, true, true) {
        assert!(start.elapsed() < WAIT, "missing held input");
        thread::sleep(Duration::from_millis(5));
    }
    // Replacing a pixmap is not a focus change.
    viewer.send(Input::Resize(id, 320, 160));
    viewer.until(|msg, _| matches!(msg,Update::Show(w) if w.id==id && w.w==320));
    assert_eq!(held(), (true, true, true));
    c.unmap_window(id).unwrap().check().unwrap();
    viewer.until(|msg, _| matches!(msg,Update::Hide(hidden) if *hidden==id));
    let start = Instant::now();
    while held() != (false, false, false) {
        assert!(start.elapsed() < WAIT, "input still held after unmap");
        thread::sleep(Duration::from_millis(5));
    }
    c.map_window(id).unwrap().check().unwrap();
    viewer.until(|msg, _| matches!(msg,Update::Show(w) if w.id==id));
    assert_eq!(
        held(),
        (false, false, false),
        "input leaked into the next window"
    );
    assert!(
        Command::new(EXE)
            .arg("--end-remote-gui")
            .env("VTCODE_GUI_SESSION", &key)
            .status()
            .unwrap()
            .success()
    );
    let start = Instant::now();
    while path.exists() {
        assert!(start.elapsed() < WAIT);
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!socket.exists());
    assert!(!path.with_file_name("bus.conf").exists());
    assert!(!path.with_file_name("config").exists());
}

// An app's own title bar asks the window manager to move or maximize it.
fn window_actions(viewer: &mut Viewer, c: &RustConnection, id: u32) {
    use wire::WindowAction::{self, *};
    let root = c.setup().roots[0].root;
    let atom = |name: &[u8]| c.intern_atom(false, name).unwrap().reply().unwrap().atom;
    let list = |window, name| {
        c.get_property(false, window, name, AtomEnum::ANY, 0, 64)
            .unwrap()
            .reply()
            .unwrap()
            .value32()
            .map_or_else(Vec::new, |v| v.collect())
    };
    let request = |name, data: [u32; 5]| {
        c.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            ClientMessageEvent::new(32, id, name, data),
        )
        .unwrap()
        .check()
        .unwrap();
    };
    let supported = atom(b"_NET_SUPPORTED");
    let check = atom(b"_NET_SUPPORTING_WM_CHECK");
    let moveresize = atom(b"_NET_WM_MOVERESIZE");
    let state = atom(b"_NET_WM_STATE");
    let full = atom(b"_NET_WM_STATE_FULLSCREEN");
    let horizontal = atom(b"_NET_WM_STATE_MAXIMIZED_HORZ");
    let vertical = atom(b"_NET_WM_STATE_MAXIMIZED_VERT");
    let modal = atom(b"_NET_WM_STATE_MODAL");
    // Viewers that don't opt in must not receive an unknown message, and
    // apps must not rely on requests nobody answers.
    assert!(!list(root, supported).contains(&moveresize));
    assert!(list(root, check).is_empty());
    request(moveresize, [0, 0, 8, 1, 1]);
    c.change_property32(PropMode::REPLACE, id, state, AtomEnum::ATOM, &[modal])
        .unwrap()
        .check()
        .unwrap();
    viewer.send(Input::WindowActions);
    viewer.send(Input::State(id, true, false));
    let wait = |expected: &[u32]| {
        let start = Instant::now();
        while list(id, state) != expected {
            assert!(start.elapsed() < WAIT, "wrong window state");
            thread::sleep(Duration::from_millis(5));
        }
    };
    wait(&[modal, vertical, horizontal]);
    assert!(list(root, supported).contains(&moveresize));
    let manager = list(root, check);
    assert_eq!(list(manager[0], check), manager);
    viewer.send(Input::State(id, false, true));
    wait(&[modal, full]);
    viewer.send(Input::State(id, false, false));
    wait(&[modal]);

    let iconify = atom(b"WM_CHANGE_STATE");
    let cases: [(u32, [u32; 5], WindowAction); 7] = [
        (moveresize, [5, 6, 8, 1, 1], Move),
        (moveresize, [5, 6, 4, 1, 1], Resize(4)),
        (iconify, [3, 0, 0, 0, 0], Minimize),
        (state, [2, vertical, horizontal, 1, 0], Maximize(None)),
        (
            state,
            [0, horizontal, vertical, 1, 0],
            Maximize(Some(false)),
        ),
        (state, [1, full, 0, 1, 0], Fullscreen(Some(true))),
        (state, [0, full, 0, 1, 0], Fullscreen(Some(false))),
    ];
    for (name, data, expected) in cases {
        // Unrelated and malformed requests are dropped before it.
        request(moveresize, [0, 0, 11, 1, 1]);
        request(state, [7, full, 0, 1, 0]);
        request(state, [1, modal, 0, 1, 0]);
        request(name, data);
        let mut got = None;
        viewer.until(|msg, _| {
            if let Update::Action(window, action) = msg {
                assert_eq!(*window, id);
                got = Some(*action);
            }
            got.is_some()
        });
        assert_eq!(got, Some(expected));
    }
}

// Moving photos may be approximate, also after scrolling, but they must become
// exact once they stop. Nothing is sent for a window nobody can see.
fn previews_and_hidden_windows(viewer: &mut Viewer, c: &RustConnection, root: u32) {
    const W: u16 = 400;
    const H: u16 = 300;
    let id = c.generate_id().unwrap();
    c.create_window(
        0,
        id,
        root,
        30,
        40,
        W,
        H,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::default(),
    )
    .unwrap();
    let gc = c.generate_id().unwrap();
    c.create_gc(gc, id, &CreateGCAux::default()).unwrap();
    c.map_window(id).unwrap().check().unwrap();
    viewer.until(|msg, _| matches!(msg, Update::Show(w) if w.id == id));
    viewer.send(Input::Adaptive);
    viewer.until(|msg, _| matches!(msg, Update::Restart));

    // Smooth shapes with the slight grain of a camera.
    let photo = |phase: u32, scroll: u32| -> Vec<u32> {
        let wave = |v: u32| 128. + 90. * (v as f32 / 37.).sin();
        (0..u32::from(H))
            .flat_map(|y| {
                (0..u32::from(W)).map(move |x| {
                    let row = y + scroll;
                    let grain = (x.wrapping_mul(7919) ^ row.wrapping_mul(104_729) ^ phase)
                        .wrapping_mul(2_654_435_761)
                        >> 29;
                    let rgb = [x + phase, row + 2 * phase, x + row].map(|v| wave(v) as u32 + grain);
                    rgb[0] << 16 | rgb[1] << 8 | rgb[2]
                })
            })
            .collect()
    };
    let put = |pixels: &[u32], pause: Duration| {
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
        for (i, rows) in bytes.chunks(usize::from(W) * 4 * 100).enumerate() {
            let y = (i * 100) as i16;
            c.put_image(ImageFormat::Z_PIXMAP, id, gc, W, 100, 0, y, 0, 24, rows)
                .unwrap();
            if !pause.is_zero() {
                c.flush().unwrap();
                thread::sleep(pause);
            }
        }
    };
    let draw = |pixels: &[u32]| {
        c.grab_server().unwrap();
        put(pixels, Duration::ZERO);
        c.ungrab_server().unwrap().check().unwrap();
    };
    let mut rendered = vec![0; usize::from(W) * usize::from(H)];
    let (mut previews, mut copies) = (0, 0);
    let mut show = |msg: &Update, mut batch: &[u8]| {
        if matches!(msg, Update::Pixels) {
            while !batch.is_empty() {
                let (window, area, patch) = wire::take(&mut batch).unwrap();
                if window != id {
                    continue;
                }
                previews += usize::from(matches!(patch, wire::Patch::Jpeg(_)));
                copies += usize::from(matches!(patch, wire::Patch::Rows(_)));
                patch.apply(area, W, H, &mut rendered).unwrap();
            }
        }
        (
            matches!(msg, Update::Present(_)),
            rendered.clone(),
            previews,
            copies,
        )
    };
    let mut last = (false, vec![], 0, 0);
    for frame in 0..14u32 {
        draw(&photo(frame.min(9), frame.saturating_sub(9) * 17));
        viewer.until(|msg, data| {
            last = show(msg, data);
            last.0
        });
        thread::sleep(Duration::from_millis(25));
    }
    let expected = photo(9, 4 * 17);
    while last.1 != expected {
        viewer.until(|msg, data| {
            last = show(msg, data);
            last.0
        });
    }
    let (_, _, previews, copies) = last;
    assert!(previews > 0, "motion was sent without previews");
    assert!(copies > 0, "scrolled photos were sent again");

    // Each frame has blocks of its own color all over and is drawn in three
    // steps. None of it may be shown half finished. The next one is drawn once
    // this one is complete, or a slow build would never finish a repaint and
    // rightly show its progress instead.
    const PATIENCE: Duration = Duration::from_millis(200);
    const COLORS: [u32; 4] = [0xff0000, 0x00ff00, 0x0000ff, 0xffffff];
    let blocks = || (30..usize::from(H)).step_by(60).map(|y| y * usize::from(W));
    let (mut frames, mut torn, mut held) = (0, 0, false);
    for frame in 0..20u32 {
        let mut pixels = photo(frame * 11, 0);
        for at in blocks() {
            for row in 0..24 {
                let left = at + row * usize::from(W);
                for x in [20, 190, 360] {
                    pixels[left + x..][..24].fill(COLORS[frame as usize % 4]);
                }
            }
        }
        let start = Instant::now();
        put(&pixels, Duration::from_micros(500));
        let mut complete = false;
        while !complete || start.elapsed() < Duration::from_millis(40) {
            assert!(start.elapsed() < WAIT, "frame {frame} was never completed");
            let Ok((msg, data)) = viewer.frames.recv_timeout(Duration::from_millis(5)) else {
                continue;
            };
            let mut batch = data.as_slice();
            while matches!(msg, Update::Pixels) && !batch.is_empty() {
                held |= wire::take(&mut batch).unwrap().2 == wire::Patch::Hold;
            }
            let (_, shown, ..) = show(&msg, &data);
            let Update::Present(seq) = msg else { continue };
            viewer.send(Input::Ack(seq));
            if std::mem::take(&mut held) {
                continue;
            }
            let near = |p: u32| {
                let off = |c: u32| -> u32 {
                    let part = |s: u32| (p >> s & 255).abs_diff(c >> s & 255);
                    part(0) + part(8) + part(16)
                };
                COLORS.iter().position(|c| off(*c) < 150)
            };
            let mut seen: Vec<_> = blocks()
                .flat_map(|at| [32, 202, 372].map(|x| at + 12 * usize::from(W) + x))
                .map(|i| near(shown[i]))
                .collect();
            seen.dedup();
            complete = seen == [Some(frame as usize % 4)];
            frames += 1;
            torn += usize::from(seen.len() > 1 && start.elapsed() < PATIENCE);
        }
    }
    // A busy machine may delay the steps of the drawing itself.
    assert!(torn * 5 <= frames, "{torn} of {frames} frames were torn");

    viewer.send(Input::Visible(id, false));
    // Exact pixels for the last frame may have been on their way.
    while let Ok((msg, data)) = viewer.frames.recv_timeout(Duration::from_millis(500)) {
        show(&msg, &data);
        if let Update::Present(seq) = msg {
            viewer.send(Input::Ack(seq));
        }
    }
    for phase in 20..24 {
        draw(&photo(phase, 0));
        thread::sleep(Duration::from_millis(30));
    }
    while let Ok((msg, data)) = viewer.frames.recv_timeout(Duration::from_millis(200)) {
        if matches!(msg, Update::Pixels) {
            let mut batch = data.as_slice();
            while !batch.is_empty() {
                assert_ne!(
                    wire::take(&mut batch).unwrap().0,
                    id,
                    "drew a hidden window"
                );
            }
        }
        if let Update::Present(seq) = msg {
            viewer.send(Input::Ack(seq));
        }
    }
    viewer.send(Input::Visible(id, true));
    let expected = photo(23, 0);
    viewer.until(|msg, data| {
        let (presented, rendered, ..) = show(msg, data);
        presented && rendered == expected
    });
    c.destroy_window(id).unwrap().check().unwrap();
    viewer.until(|msg, _| matches!(msg, Update::Hide(hidden) if *hidden == id));
}

fn clipboard_roundtrip(viewer: &mut Viewer, c: &RustConnection, id: u32) {
    use x11rb::{CURRENT_TIME, NONE, protocol::Event};
    let atom = |name| c.intern_atom(false, name).unwrap().reply().unwrap().atom;
    let clip = atom(b"CLIPBOARD");
    let utf8 = atom(b"UTF8_STRING");
    let targets = atom(b"TARGETS");
    let property = atom(b"TEST_PASTE");
    let next = || {
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < WAIT, "missing clipboard event");
            if let Some(e) = c.poll_for_event().unwrap() {
                match e {
                    Event::KeyPress(_) | Event::SelectionRequest(_) | Event::SelectionNotify(_) => {
                        return e;
                    }
                    _ => {}
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
    };
    let press = |viewer: &mut Viewer, input, code| {
        viewer.send(input);
        viewer.send(Input::Key(id, code, false, None));
        let event = next();
        assert!(
            matches!(event, Event::KeyPress(k) if k.detail == code),
            "{event:?}"
        );
    };
    let claim = || {
        c.set_selection_owner(id, clip, CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap()
    };
    viewer.send(Input::Focus(id, true));
    claim();
    // Neither an existing clipboard nor a normal key triggers a read.
    press(viewer, Input::Key(id, 38, true, None), 38);
    press(viewer, Input::Copy(id, 54, 42), 54);
    claim();
    let Event::SelectionRequest(e) = next() else {
        panic!("expected copy request")
    };
    assert_eq!((e.selection, e.target), (clip, utf8));
    let text = "explicit copy λ";
    c.change_property8(
        PropMode::REPLACE,
        e.requestor,
        e.property,
        utf8,
        text.as_bytes(),
    )
    .unwrap();
    c.send_event(
        false,
        e.requestor,
        EventMask::NO_EVENT,
        SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: e.time,
            requestor: e.requestor,
            selection: clip,
            target: utf8,
            property: e.property,
        },
    )
    .unwrap();
    c.flush().unwrap();
    viewer.until(|msg, _| matches!(msg, Update::Copied(42, s) if s == text));

    // A later ownership change is unrelated. The next event must be the
    // paste key, with the temporary selection already available.
    claim();
    press(viewer, Input::Paste(id, 55, "local text".into()), 55);
    let convert = |target| {
        c.convert_selection(id, clip, target, property, CURRENT_TIME)
            .unwrap();
        c.flush().unwrap();
        let Event::SelectionNotify(e) = next() else {
            panic!("expected paste response")
        };
        assert_eq!((e.selection, e.target), (clip, target));
        e.property
    };
    assert_eq!(convert(targets), property);
    assert_eq!(convert(utf8), property);
    let data = c
        .get_property(true, id, property, utf8, 0, 100)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(data.value, b"local text");
    assert_eq!(convert(utf8), NONE, "paste text must not remain available");

    // If the app ignores Paste, focus loss still discards the offer.
    press(viewer, Input::Paste(id, 55, "unused".into()), 55);
    viewer.send(Input::Focus(id, false));
    viewer.send(Input::Focus(id, true));
    press(viewer, Input::Key(id, 38, true, None), 38);
    assert_eq!(convert(utf8), NONE);

    // An app that consumes the key without asking for text cannot hold
    // the offer open indefinitely, even if the viewer stays focused.
    press(viewer, Input::Paste(id, 55, "expires".into()), 55);
    let start = Instant::now();
    while c.get_selection_owner(clip).unwrap().reply().unwrap().owner != NONE {
        assert!(start.elapsed() < WAIT, "paste offer did not expire");
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(convert(utf8), NONE);
}

// Reconstruct from actual messages. The viewport includes short edge tiles,
// a fixed header/footer, and a pixel that changes independently of scrolling.
fn scroll_roundtrip(viewer: &mut Viewer, c: &RustConnection, id: u32, gc: u32) {
    // Two full tile rows at this width expand beyond MAX_BLOCK. The
    // encoder has to split coalesced copies to keep them decodable.
    const W: u16 = 1057;
    const H: u16 = 585;
    viewer.send(Input::Resize(id, W, H));
    viewer.until(|msg, _| matches!(msg,Update::Show(w) if w.id==id && (w.w,w.h)==(W,H)));
    let mut rendered = vec![0; usize::from(W) * usize::from(H)];
    let mut full_width_copy = false;
    for (frame, offset) in [0u32, 13, 26, 10, 2, 43, 84, 96].into_iter().enumerate() {
        let mut expected: Vec<u32> = (0..H)
            .flat_map(|y| {
                (0..W).map(move |x| {
                    if !(10..H - 10).contains(&y) {
                        return 0x325678;
                    }
                    if (x, y) == (341, 170) {
                        return frame as u32;
                    }
                    let line = u32::from(y) + offset;
                    // When the step drops from 41 to 12 the first eight
                    // rows below the header match both displacements.
                    if matches!(line, 106..=113 | 135..=142) {
                        return 0xffffff;
                    }
                    (line << 13) | (u32::from(x) * 13)
                })
            })
            .collect();
        let bytes: Vec<_> = expected.iter().flat_map(|p| p.to_le_bytes()).collect();
        // Keep individual requests under X11's ordinary request size.
        // The server should see one repaint across all the tiles.
        c.grab_server().unwrap();
        for (i, rows) in bytes.chunks(usize::from(W) * 4 * 50).enumerate() {
            let h = (rows.len() / (usize::from(W) * 4)) as u16;
            c.put_image(
                ImageFormat::Z_PIXMAP,
                id,
                gc,
                W,
                h,
                0,
                (i * 50) as i16,
                0,
                24,
                rows,
            )
            .unwrap();
        }
        c.ungrab_server().unwrap().check().unwrap();
        let mut copied = 0;
        let mut copied_edge = false;
        let mut copied_top = false;
        let mut around_edit = [false; 2];
        viewer.until(|msg, mut batch| {
            if let Update::Pixels = msg {
                while !batch.is_empty() {
                    let (window, area, patch) = wire::take(&mut batch).unwrap();
                    assert_eq!(window, id);
                    if let wire::Patch::Rows(source) = patch {
                        copied += area.bytes();
                        full_width_copy |= area.w == W;
                        copied_edge |= area.y + area.h > 512;
                        copied_top |= area.x == 0 && area.y == 10 && source == 22 && area.h >= 118;
                        if area.x <= 341 && 341 < area.x + area.w {
                            for (i, y) in [140, 210].into_iter().enumerate() {
                                around_edit[i] |= area.y <= y && y < area.y + area.h;
                            }
                        }
                    }
                    patch.apply(area, W, H, &mut rendered).unwrap();
                }
            }
            matches!(msg, Update::Present(_)) && rendered == expected
        });
        if frame != 0 {
            assert!(
                copied > bytes.len() / 3,
                "too little reuse on frame {frame}: {copied} bytes"
            );
        }
        // After two 41-row steps only 22 of the last tile's 63 moving
        // rows are reusable. They still match the known displacement.
        if offset == 84 {
            assert!(copied_edge, "missed the surviving rows above the footer");
        }
        if offset == 96 {
            assert!(copied_top, "blank rows hid the change of scroll speed");
        }
        // Small edits cross both tile boundaries. The next scroll must
        // still be able to use untouched rows from the same cached tiles.
        if frame == 1 {
            assert_eq!(
                around_edit, [true; 2],
                "missed reuse around the changed pixel"
            );
            let rects = [
                Rectangle {
                    x: 247,
                    y: 121,
                    width: 43,
                    height: 11,
                },
                Rectangle {
                    x: 271,
                    y: 143,
                    width: 7,
                    height: 2,
                },
                // Widely separated edits in the same tile, over detailed pixels.
                Rectangle {
                    x: 533,
                    y: 151,
                    width: 6,
                    height: 7,
                },
                Rectangle {
                    x: 737,
                    y: 236,
                    width: 6,
                    height: 7,
                },
            ];
            let color = 0xff23cd;
            c.change_gc(gc, &ChangeGCAux::new().foreground(color))
                .unwrap();
            c.poly_fill_rectangle(id, gc, &rects)
                .unwrap()
                .check()
                .unwrap();
            for r in rects {
                for y in r.y as u16..r.y as u16 + r.height {
                    let start = usize::from(y) * usize::from(W) + r.x as usize;
                    expected[start..start + usize::from(r.width)].fill(color);
                }
            }
            viewer.until(|msg, mut batch| {
                if let Update::Pixels = msg {
                    while !batch.is_empty() {
                        let (window, area, patch) = wire::take(&mut batch).unwrap();
                        assert_eq!(window, id);
                        if area.x >= 512 {
                            assert!(area.w <= 6 && area.h <= 7, "oversized marker {area:?}");
                        } else {
                            assert!(area.y >= 121 && area.y + area.h <= 145);
                        }
                        patch.apply(area, W, H, &mut rendered).unwrap();
                    }
                }
                matches!(msg, Update::Present(_)) && rendered == expected
            });
        }
    }
    assert!(full_width_copy, "adjacent scroll tiles were never combined");
}
