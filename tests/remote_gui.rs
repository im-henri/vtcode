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
    // Read one unacknowledged repaint of the 128x128 test tile.
    fn tile(&self) -> (u64, Vec<u8>) {
        let mut pixels = vec![];
        let start = Instant::now();
        loop {
            let (msg, data) = self
                .frames
                .recv_timeout(WAIT.saturating_sub(start.elapsed()))
                .unwrap();
            match msg {
                Update::Pixels => {
                    let mut batch = data.as_slice();
                    let (_, area, body) = wire::take(&mut batch).unwrap();
                    assert_eq!((area.x, area.y, area.w, area.h), (0, 0, 128, 128));
                    assert!(batch.is_empty());
                    let mut rgb = vec![0; 128 * 128];
                    body.apply(area, 128, 128, &mut rgb).unwrap();
                    pixels.extend(rgb.into_iter().flat_map(u32::to_le_bytes));
                }
                Update::Present(seq) => return (seq, pixels),
                _ => {}
            }
        }
    }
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

#[test]
fn private_display_input_damage_and_reconnect() {
    let nonce: [u8; 16] = ring::rand::generate(&ring::rand::SystemRandom::new())
        .unwrap()
        .expose();
    let key = format!("{:032x}", u128::from_be_bytes(nonce));
    let mut viewer = Viewer::open(&key);
    let mut shell = Command::new(EXE)
        .args(["--gui-shell", &key])
        .env("SHELL", "/bin/sh")
        .env("WAYLAND_DISPLAY", "should-be-unset")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    shell
        .stdin
        .take()
        .unwrap()
        .write_all(b"test -z \"$WAYLAND_DISPLAY\" && echo \"$DISPLAY\" && echo \"$XAUTHORITY\"\n")
        .unwrap();
    let output = shell.wait_with_output().unwrap();
    assert!(output.status.success());
    let env = String::from_utf8(output.stdout).unwrap();
    let (display, path) = env.trim().split_once('\n').unwrap();
    let path = PathBuf::from(path);
    for f in [&*path, path.parent().unwrap()] {
        assert_eq!(fs::metadata(f).unwrap().permissions().mode() & 0o077, 0);
    }
    let bytes = fs::read(&path).unwrap();
    assert!(connect(display, vec![0; 16]).is_err());
    let c = connect(display, bytes[bytes.len() - 16..].to_vec()).unwrap();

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
    c.map_window(id).unwrap().check().unwrap();
    viewer.until(|msg, _| matches!(msg,Update::Show(w) if w.id==id && w.w==256));
    viewer.until(|msg, _| matches!(msg, Update::Present(_)));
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

    // Withhold acknowledgements like a slow client. A busy region may
    // lose detail, but a quiet one must converge without further damage.
    let mut pending = Vec::new();
    let mut image = vec![0; 128 * 128 * 4];
    let mut seed = 12345678u32;
    for frame in 0..3 {
        for pixel in image.as_chunks_mut::<4>().0 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            pixel.copy_from_slice(&(seed >> 8).to_le_bytes());
        }
        c.put_image(ImageFormat::Z_PIXMAP, id, gc, 128, 128, 0, 0, 0, 24, &image)
            .unwrap()
            .check()
            .unwrap();
        let (seq, received) = viewer.tile();
        pending.push(seq);
        assert_eq!(received.len(), image.len());
        assert_eq!(received == image, frame < 2);
    }
    thread::sleep(Duration::from_millis(250));
    assert!(
        viewer
            .frames
            .try_iter()
            .all(|(m, _)| !matches!(m, Update::Pixels | Update::Present(_)))
    );
    // One cumulative acknowledgement must free the entire three-frame
    // window, including the earlier unacknowledged updates.
    viewer.send(Input::Ack(*pending.last().unwrap()));
    let (seq, refined) = viewer.tile();
    assert_eq!(refined.len(), image.len());
    assert!(refined == image);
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
    viewer.until(|msg, _| matches!(msg,Update::Show(w) if w.id==id && w.w==300));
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
}

// Reconstruct from actual messages. The viewport includes short edge tiles,
// a fixed header/footer, and a pixel that changes independently of scrolling.
fn scroll_roundtrip(viewer: &mut Viewer, c: &RustConnection, id: u32, gc: u32) {
    const W: u16 = 241;
    const H: u16 = 259;
    viewer.send(Input::Resize(id, W, H));
    viewer.until(|msg, _| matches!(msg,Update::Show(w) if w.id==id && (w.w,w.h)==(W,H)));
    let mut rendered = vec![0; usize::from(W) * usize::from(H)];
    for (frame, offset) in [0u32, 13, 26, 10, 2, 43].into_iter().enumerate() {
        let expected: Vec<u32> = (0..H)
            .flat_map(|y| {
                (0..W).map(move |x| {
                    if !(10..249).contains(&y) {
                        return 0x325678;
                    }
                    if (x, y) == (161, 170) {
                        return frame as u32;
                    }
                    let line = u32::from(y) + offset;
                    (line << 13) | (u32::from(x) * 13)
                })
            })
            .collect();
        let bytes: Vec<_> = expected.iter().flat_map(|p| p.to_le_bytes()).collect();
        c.put_image(ImageFormat::Z_PIXMAP, id, gc, W, H, 0, 0, 0, 24, &bytes)
            .unwrap()
            .check()
            .unwrap();
        let mut copied = 0;
        viewer.until(|msg, mut batch| {
            if let Update::Pixels = msg {
                while !batch.is_empty() {
                    let (window, area, patch) = wire::take(&mut batch).unwrap();
                    assert_eq!(window, id);
                    if let wire::Patch::Rows(_) = patch {
                        copied += area.bytes();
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
    }
}
