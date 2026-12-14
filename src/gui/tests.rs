use super::*;
use crate::{
    remote::{Command, launch::Launch},
    remote_targets::Target,
};
use std::time::Instant;

#[test]
fn remote_gui_is_opt_in_and_clipboard_requires_a_separate_choice() {
    let parse = |args: &[&str]| Launch::parse(args.iter().map(OsString::from));
    let plain = parse(&["--remote", "test"]).unwrap().unwrap();
    let gui = parse(&["--remote", "test", "--remote-gui"])
        .unwrap()
        .unwrap();
    let clip = parse(&["--remote-gui=clipboard", "--remote", "test"])
        .unwrap()
        .unwrap();
    assert!(plain != gui && gui != clip);
    for args in [
        &["--remote-gui"][..],
        &["--remote-gui", "--headless"],
        &["--remote", "test", "--remote-gui=yes"],
        &["--remote", "test", "--remote-gui", "--remote-gui=clipboard"],
    ] {
        assert!(parse(args).is_err());
    }
    let mut target: Target = serde_json::from_str(r#"{"name":"old","host":"test"}"#).unwrap();
    assert!(target.launch().unwrap() == plain);
    assert!(!serde_json::to_string(&target).unwrap().contains("gui"));
    target.gui = Mode::Windows;
    assert!(target.launch().unwrap() == gui);
    target.gui = Mode::Clipboard;
    let copy: Target = serde_json::from_slice(&serde_json::to_vec(&target).unwrap()).unwrap();
    assert!(copy.launch().unwrap() == clip);
}

#[test]
fn remote_gui_clipboard_never_falls_back_to_automatic_sharing() {
    let legacy = || serde_json::from_str::<wire::Hello>(r#"{"version":5,"error":null}"#).unwrap();
    legacy().check_for_viewer(false).unwrap();
    assert!(legacy().check_for_viewer(true).is_err());
    wire::Hello::new(None).check_for_viewer(true).unwrap();
    assert!(serde_json::from_str::<wire::Input>(r#""ShareClipboard""#).is_err());
    assert!(serde_json::from_str::<wire::Update>(r#"{"Clipboard":"unsolicited"}"#).is_err());
}

#[test]
fn remote_gui_compact_inputs_keep_unicode_releases_and_receipts_in_order() {
    let mut buffer = Vec::new();
    for event in [
        wire::Input::Receipt(wire::SEQ_MASK),
        wire::Input::Key(u32::MAX, 255, true, Some(char::MAX)),
        wire::Input::Key(u32::MAX, 255, false, None),
        wire::Input::Ack(0),
    ] {
        wire::send_input(&mut buffer, &event).unwrap();
    }
    assert_eq!(buffer.len(), 24);
    wire::send_input(&mut buffer, &wire::Input::Point(u32::MAX, 8191, 0)).unwrap();
    assert_eq!(buffer.len(), 32);
    wire::send_input(&mut buffer, &wire::Input::Point(1, 0, 8191)).unwrap();
    wire::send_input(&mut buffer, &wire::Input::Point(2, 8192, 99)).unwrap();
    wire::send_input(&mut buffer, &wire::Input::Focus(5, true)).unwrap();
    let mut input = buffer.as_slice();
    assert!(matches!(
        wire::read_input(&mut input).unwrap(),
        wire::Input::Receipt(wire::SEQ_MASK)
    ));
    assert!(matches!(
        wire::read_input(&mut input).unwrap(),
        wire::Input::Key(u32::MAX, 255, true, Some(char::MAX))
    ));
    assert!(matches!(
        wire::read_input(&mut input).unwrap(),
        wire::Input::Key(u32::MAX, 255, false, None)
    ));
    assert!(matches!(
        wire::read_input(&mut input).unwrap(),
        wire::Input::Ack(0)
    ));
    for (id, x, y) in [(u32::MAX, 8191, 0), (1, 0, 8191), (2, 8192, 99)] {
        assert!(matches!(
            wire::read_input(&mut input).unwrap(),
            wire::Input::Point(i, a, b) if (i, a, b) == (id, x, y)
        ));
    }
    assert!(matches!(
        wire::read_input(&mut input).unwrap(),
        wire::Input::Focus(5, true)
    ));
    assert!(input.is_empty());
    for invalid in [
        0x8011_0002u32,
        0x8000_d801,
        0x6400_0000,
        0xc000_0000,
        u32::MAX,
    ] {
        assert!(wire::read_input(&mut &[invalid.to_be_bytes(), [0; 4]].concat()[..]).is_err());
    }
}

#[test]
fn remote_gui_cursor_references_follow_full_shapes_only() {
    let legacy: wire::Hello = serde_json::from_str(r#"{"version":5,"error":null}"#).unwrap();
    assert!(!legacy.compact_pointer);
    let shape = |color| wire::Cursor {
        width: 2,
        height: 1,
        x: 0,
        y: 0,
        argb: vec![color, 0],
    };
    let mut server = None;
    let mut viewer = Vec::new();
    let mut decoder = wire::Decoder::new().unwrap();
    let mut check = |server: &mut Option<Vec<wire::Cursor>>, expected: wire::Cursor, index| {
        let mut bytes = vec![];
        expected.clone().send(&mut bytes, server).unwrap();
        let (msg, _) = decoder.read_update(&mut &bytes[..]).unwrap();
        match msg {
            wire::Update::Cursor(cursor) => {
                assert_eq!(index, None);
                assert_eq!(cursor, expected);
                wire::remember_cursor(&mut viewer, cursor);
            }
            wire::Update::CursorRef(i) => {
                assert_eq!(Some(i), index);
                assert_eq!(viewer[usize::from(i)], expected);
            }
            _ => panic!("unexpected cursor message"),
        }
    };
    check(&mut server, shape(1), None);
    check(&mut server, shape(1), None);
    server = Some(vec![]);
    check(&mut server, shape(1), None);
    check(&mut server, wire::Cursor { x: 1, ..shape(1) }, None);
    check(&mut server, shape(1), Some(1));
    check(&mut server, shape(1), Some(1));
    for i in 2..18 {
        check(&mut server, shape(i), None);
    }
    check(&mut server, shape(2), Some(15));
    check(&mut server, shape(1), None);
    assert_eq!(viewer.len(), 16);
}

#[test]
fn remote_gui_text_strips_cover_the_original_rectangle_exactly() {
    let area = wire::Area {
        x: 2,
        y: 1,
        w: 37,
        h: 73,
    };
    for striped in [false, true] {
        let mut expected = vec![0; 41 * 75];
        let mut bytes = vec![];
        for y in 0..73 {
            for x in 0..37 {
                let color = if striped {
                    1 + y / 3
                } else {
                    match y {
                        0..=4 | 33..=37 | 66.. => 0xffffff,
                        16..=25 => 1 + x,
                        _ => 1 + x * 257 + y,
                    }
                };
                expected[(y + 1) * 41 + x + 2] = color as u32;
                bytes.extend_from_slice(&(color as u32).to_le_bytes());
            }
        }
        let mut batch = Vec::new();
        wire::append(&mut batch, 17, area, &bytes);
        let mut batch = batch.as_slice();
        let mut rendered = vec![0; 41 * 75];
        let mut top = area.y;
        while !batch.is_empty() {
            let (id, a, patch) = wire::take(&mut batch).unwrap();
            assert_eq!((id, a.x, a.y, a.w), (17, area.x, top, area.w));
            if striped {
                assert_eq!(a.h, area.h);
            } else {
                assert!(matches!(
                    patch,
                    wire::Patch::Fill(_) | wire::Patch::Columns(_)
                ));
            }
            top += a.h;
            patch.apply(a, 41, 75, &mut rendered).unwrap();
        }
        assert_eq!(top, area.y + area.h);
        assert_eq!(rendered, expected);
    }
}

#[test]
fn remote_gui_reuses_lossless_history_across_raw_patches_and_controls() {
    let mut encoder = wire::Encoder::new().unwrap();
    let mut decoder = wire::Decoder::new().unwrap();
    let area = wire::Area {
        x: 1,
        y: 1,
        w: 121,
        h: 17,
    };
    let mut value = 42u32;
    let pixels = (0..area.bytes() / 4)
        .flat_map(|_| {
            value = value.wrapping_mul(1664525).wrapping_add(1013904223);
            let shade = (value >> 24) as u8;
            [shade, shade, shade, 255]
        })
        .collect::<Vec<_>>();
    let mut batch = Vec::new();
    wire::append(&mut batch, 11, area, &pixels);
    assert_eq!(batch.len(), 12 + pixels.len() / 4 * 3);
    let mut stream = Vec::new();
    let first = encoder.send_batch(&mut stream, &batch).unwrap();
    let mut raw = Vec::new();
    wire::copy_rows(&mut raw, 11, area, 0);
    encoder.send_batch(&mut stream, &raw).unwrap();
    wire::present(&mut stream, wire::SEQ_MASK).unwrap();
    let repeated = encoder.send_batch(&mut stream, &batch).unwrap();
    assert!(repeated < first / 4);
    let mut stream = stream.as_slice();
    assert_eq!(decoder.read_update(&mut stream).unwrap().1, batch);
    assert_eq!(decoder.read_update(&mut stream).unwrap().1, raw);
    assert!(matches!(
        decoder.read_update(&mut stream).unwrap().0,
        wire::Update::Present(wire::SEQ_MASK)
    ));
    let (_, last) = decoder.read_update(&mut stream).unwrap();
    assert_eq!(last, batch);
    assert!(stream.is_empty());
    let (_, rect, patch) = wire::take(&mut last.as_slice()).unwrap();
    let mut rendered = vec![0; 123 * 19];
    patch.apply(rect, 123, 19, &mut rendered).unwrap();
    for (y, line) in rendered.chunks(123).enumerate() {
        for (x, &pixel) in line.iter().enumerate() {
            let expected = if (1..=121).contains(&x) && (1..=17).contains(&y) {
                u32::from(pixels[((y - 1) * 121 + x - 1) * 4]) * 0x010101
            } else {
                0
            };
            assert_eq!(pixel, expected);
        }
    }
    batch[8] |= 0x80;
    assert!(wire::take(&mut batch.as_slice()).is_err());
}

#[test]
fn remote_gui_rejects_bad_frames_and_requires_exact_lossless_pixels() {
    let a = wire::Area {
        x: 10,
        y: 15,
        w: 128,
        h: 80,
    };
    assert!(a.fits(138, 95));
    assert!(!a.fits(137, 95));
    assert!(!wire::Area { x: u16::MAX, ..a }.fits(u16::MAX, 95));
    assert!(!wire::dimensions(0, 20));
    assert!(!wire::dimensions(8192, 8192));
    let px: Vec<u8> = (0..a.bytes()).map(|i| (i % 251) as u8).collect();
    let mut frame = Vec::new();
    let mut batch = Vec::new();
    wire::append(&mut batch, 7, a, &px);
    wire::append(&mut batch, 8, a, &px);
    let raw = batch.len() as u32;
    let compressed = zstd::bulk::compress(&batch, 1).unwrap();
    let len = compressed.len() as u32;
    let mut encoder = wire::Encoder::new().unwrap();
    let mut decoder = wire::Decoder::new().unwrap();
    assert_eq!(encoder.send_batch(&mut frame, &batch).unwrap(), frame.len());
    let mut data = &frame[..];
    let (msg, uncompressed) = decoder.read_update(&mut data).unwrap();
    assert!(matches!(msg, wire::Update::Pixels));
    assert_eq!(uncompressed, batch);
    assert!(
        decoder
            .read_update(&mut &u32::MAX.to_be_bytes()[..])
            .is_err()
    );
    assert!(decoder.decode(&mut &compressed[..], raw, u32::MAX).is_err());
    assert!(decoder.decode(&mut &compressed[..2], raw, len).is_err());
    assert!(
        wire::Decoder::new()
            .unwrap()
            .decode(&mut &compressed[..], raw + 1, len)
            .is_err()
    );
    assert!(
        wire::Decoder::new()
            .unwrap()
            .decode(&mut &compressed[..], raw - 1, len)
            .is_err()
    );
    assert!(wire::take(&mut &uncompressed[..11]).is_err());
    assert!(wire::take(&mut &uncompressed[..12]).is_err());
    let mut bytes = uncompressed.as_slice();
    for window in [7, 8] {
        let (id, area, pixels) = wire::take(&mut bytes).unwrap();
        assert_eq!(id, window);
        assert_eq!(area.bytes(), a.bytes());
        assert_eq!(pixels, wire::Patch::Pixels(&px));
    }
    assert!(bytes.is_empty());
    assert!(data.is_empty());
    assert!(wire::read::<wire::Input>(&mut &u32::MAX.to_be_bytes()[..]).is_err());
    let hello: wire::Hello = serde_json::from_str(r#"{"version":255,"error":null}"#).unwrap();
    assert!(hello.check().is_err());
}

#[test]
fn remote_gui_icons_are_optional_and_bounded() {
    let legacy: wire::Hello = serde_json::from_str(r#"{"version":5,"error":null}"#).unwrap();
    assert!(!legacy.window_icons);
    legacy.check().unwrap();
    let mut decoder = wire::Decoder::new().unwrap();
    let pixels = [12, 34, 56, 255];
    let packed = zstd::bulk::compress(&pixels, 1).unwrap();
    let len = packed.len() as u32;
    let mut decode = |width, height, len, data: &[u8]| {
        let mut frame = Vec::new();
        let icon = wire::Update::Icon {
            id: 8,
            width,
            height,
            len,
        };
        wire::send(&mut frame, &icon).unwrap();
        frame.extend_from_slice(data);
        decoder.read_update(&mut &frame[..])
    };
    assert_eq!(decode(1, 1, len, &packed).unwrap().1, pixels);
    assert!(decode(0, 0, 0, &[]).unwrap().1.is_empty());
    assert!(decode(0, 1, len, &packed).is_err());
    assert!(decode(wire::ICON_SIZE + 1, 1, len, &packed).is_err());
    assert!(decode(1, 1, u32::MAX, &[]).is_err());
    assert!(decode(1, 1, len, &packed[1..]).is_err());
    assert!(decode(1, 2, len, &packed).is_err());
}

#[test]
fn remote_gui_ordered_patches_preserve_overlaps_and_odd_widths() {
    let mut encoder = wire::Encoder::new().unwrap();
    let mut decoder = wire::Decoder::new().unwrap();
    for (from, to) in [(0, 2), (2, 0)] {
        let mut batch = Vec::new();
        let a = wire::Area {
            x: 2,
            y: to,
            w: 5,
            h: 5,
        };
        wire::copy_rows(&mut batch, 1, a, from);
        let mut frame = Vec::new();
        encoder.send_batch(&mut frame, &batch).unwrap();
        let (_, body) = decoder.read_update(&mut &frame[..]).unwrap();
        let mut pixels: Vec<u32> = (0..63).collect();
        let mut expected = pixels.clone();
        for y in 0..5 {
            for x in 2..7 {
                expected[(usize::from(to) + y) * 9 + x] = pixels[(usize::from(from) + y) * 9 + x];
            }
        }
        let (_, area, patch) = wire::take(&mut &body[..]).unwrap();
        patch.apply(area, 9, 7, &mut pixels).unwrap();
        assert_eq!(pixels, expected);
        assert!(wire::Patch::Rows(3).apply(a, 9, 7, &mut pixels).is_err());
        assert!(
            wire::Patch::Rows(u16::MAX)
                .apply(a, 9, 7, &mut pixels)
                .is_err()
        );
        assert!(
            wire::Patch::Rows(0)
                .apply(wire::Area { y: 3, ..a }, 9, 7, &mut pixels)
                .is_err()
        );
    }
    let a = wire::Area {
        x: 0,
        y: 0,
        w: 13,
        h: 7,
    };
    for colors in [1, 2, 3] {
        let expected: Vec<u32> = (0..91).map(|i| (i % colors) * 0x314159).collect();
        let rgb: Vec<u8> = expected.iter().flat_map(|p| p.to_le_bytes()).collect();
        let mut batch = Vec::new();
        wire::append(&mut batch, 1, a, &rgb);
        if colors <= 2 {
            assert!(batch.len() < 32);
        }
        for n in 0..batch.len() {
            assert!(wire::take(&mut &batch[..n]).is_err());
        }
        let (_, area, patch) = wire::take(&mut &batch[..]).unwrap();
        let mut rendered = vec![0; 91];
        patch.apply(area, 13, 7, &mut rendered).unwrap();
        assert_eq!(rendered, expected);
    }
}

#[test]
#[ignore = "Requires a disposable SSH target with xterm, a local desktop and VTCODE_GUI_TEST_EXE"]
fn remote_gui_ssh_native_window() {
    let args: Vec<String> =
        serde_json::from_str(&std::env::var("VTCODE_GUI_TEST_ARGS").unwrap()).unwrap();
    let launch = Launch::parse(args.into_iter().map(OsString::from))
        .unwrap()
        .unwrap();
    let (client, owner) = launch
        .start(ratatui::layout::Size::new(120, 40), Default::default())
        .unwrap()
        .endpoint_for_test()
        .unwrap();
    let proc = client
        .spawn(
            String::new(),
            vec![],
            crate::remote::RemotePath::default(),
            Some((120, 40)),
            Default::default(),
        )
        .unwrap();
    let (mut reader, mut writer, killer) = proc.split();
    let title = format!("vtcode-gui-test-{}", std::process::id());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = [0; 512];
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            if tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let start = Instant::now();
    writeln!(writer,r#"xterm -title {title} -geometry 42x12 -e /bin/sh -c 'read line; printf "\033]0;{title}-typed\007"; sleep 30'; "$VTCODE_GUI_EXE" --end-remote-gui; exit"#).unwrap();
    for typed in [false, true] {
        let suffix = if typed { "-typed" } else { "" };
        let name = format!("{title}{suffix} — VTCode Remote");
        while !native_event(&name, typed) {
            assert!(
                start.elapsed() < Duration::from_secs(20) && !killer.ended(),
                "Missing {name}. Shell output: {}",
                String::from_utf8_lossy(&rx.try_iter().flatten().collect::<Vec<_>>())
            );
            thread::sleep(Duration::from_millis(40));
        }
        println!("{name} appeared after {:?}", start.elapsed());
        client.call(Command::Ping).unwrap();
    }
    while !killer.ended() && start.elapsed() < Duration::from_secs(25) {
        thread::sleep(Duration::from_millis(40));
    }
    assert!(killer.ended(), "Window close did not reach xterm");
    client.call(Command::Shutdown).unwrap();
    drop(owner);
}

#[cfg(windows)]
fn native_event(title: &str, close: bool) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let name: Vec<u16> = title.encode_utf16().chain([0]).collect();
    // Only post messages to the uniquely titled test window.
    unsafe {
        let w = FindWindowW(std::ptr::null(), name.as_ptr());
        if w.is_null() || IsWindowVisible(w) == 0 {
            return false;
        }
        if close {
            assert_ne!(PostMessageW(w, WM_CLOSE, 0, 0), 0);
        } else {
            assert_ne!(PostMessageW(w, WM_KEYDOWN, 13, 0x001c0001), 0);
            assert_ne!(PostMessageW(w, WM_KEYUP, 13, 0xc01c0001u32 as isize), 0);
        }
    }
    true
}

#[cfg(target_os = "linux")]
fn native_event(title: &str, close: bool) -> bool {
    use x11rb::{
        connection::Connection,
        protocol::{xproto::*, xtest::ConnectionExt as _},
    };
    let (c, screen) = x11rb::connect(None).unwrap();
    let root = c.setup().roots[screen].root;
    let atom = |s: &[u8]| c.intern_atom(false, s).unwrap().reply().unwrap().atom;
    let name = atom(b"_NET_WM_NAME");
    for id in c.query_tree(root).unwrap().reply().unwrap().children {
        let Ok(prop) = c
            .get_property(false, id, name, AtomEnum::ANY, 0, 128)
            .unwrap()
            .reply()
        else {
            continue;
        };
        if prop.value != title.as_bytes()
            || c.get_window_attributes(id)
                .unwrap()
                .reply()
                .unwrap()
                .map_state
                != MapState::VIEWABLE
        {
            continue;
        }
        if close {
            c.send_event(
                false,
                id,
                EventMask::NO_EVENT,
                ClientMessageEvent::new(
                    32,
                    id,
                    atom(b"WM_PROTOCOLS"),
                    [atom(b"WM_DELETE_WINDOW"), 0, 0, 0, 0],
                ),
            )
            .unwrap()
            .check()
            .unwrap();
        } else {
            c.set_input_focus(InputFocus::POINTER_ROOT, id, 0u32)
                .unwrap()
                .check()
                .unwrap();
            for ty in [KEY_PRESS_EVENT, KEY_RELEASE_EVENT] {
                c.xtest_fake_input(ty, 36, 0, 0, 0, 0, 0)
                    .unwrap()
                    .check()
                    .unwrap();
            }
        }
        return true;
    }
    false
}
