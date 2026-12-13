use super::*;
use std::{hint::black_box, time::Instant};

#[test]
fn frame_prefix_matches_the_advertised_protocol_version() {
    assert_eq!(PREFIX, format!("VTCR{VERSION}"));
}

#[test]
fn message_growth_caps_reserved_capacity_at_the_message_limit() {
    let mut data = Vec::with_capacity(8);
    data.extend_from_slice(b"12345678");
    append_with_bounded_growth(&mut data, b"abc", 11);
    assert_eq!(data, b"12345678abc");
    assert_eq!(data.capacity(), 11);
}

#[test]
fn compressed_remote_messages_require_exactly_one_complete_zlib_stream() {
    let value = "compressible message".repeat(100);
    let mut packet = encode(&value).unwrap();
    assert_eq!(packet.remove(0), 1);
    assert_eq!(
        decode_compressed(&packet).unwrap(),
        serde_json::to_vec(&value).unwrap()
    );

    let mut trailing = packet.clone();
    trailing.extend_from_slice(b"trailing bytes");
    assert_eq!(
        decode_compressed(&trailing).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );

    let mut truncated = packet.clone();
    truncated.pop();
    assert!(decode_compressed(&truncated).is_err());

    let mut bad_checksum = packet;
    *bad_checksum.last_mut().unwrap() ^= 0x01;
    assert!(decode_compressed(&bad_checksum).is_err());
}

#[test]
fn decoder_rejects_unknown_encodings_before_reserving_a_transfer() {
    let mut frames = Vec::new();
    write_message(&mut frames, 'S', 42, 7, &vec![2; CHUNK + 1]).unwrap();
    let first = frames
        .split_inclusive(|byte| *byte == b'\n')
        .next()
        .unwrap();
    let mut decoder = Decoder::new('S', 42);
    assert!(decoder.line(first).is_err());
    assert!(!decoder.in_progress(7));
    assert_eq!(decoder.bytes, 0);
}

#[test]
fn decoder_rejects_non_utf8_in_an_active_record_but_keeps_binary_shell_output() {
    let mut decoder = Decoder::new('S', 42);
    let invalid = format!("{PREFIX}S:{:016x}:1:0:1:", 42);
    let mut packet = invalid.into_bytes();
    packet.extend_from_slice(b"\xff\n");
    assert!(
        decoder
            .line_with_output(&packet, |_| panic!("protocol bytes reached shell output"))
            .is_err()
    );

    let output = b"shell output \xff\n";
    let mut observed = Vec::new();
    assert!(
        decoder
            .line_with_output(output, |line| observed.extend_from_slice(line))
            .unwrap()
            .is_none()
    );
    assert_eq!(observed, output);
}

#[test]
fn search_output_discards_obsolete_batches_and_finishes_partial_frames() {
    let hit = |label: &str| search::Hit {
        path: RemotePath::new(b"file.txt".to_vec()).unwrap(),
        line: 1,
        start: 0,
        end: 1,
        text: label.into(),
    };
    let mut queue = OutputQueue::default();
    queue
        .push(Response {
            id: 0,
            result: Ok(Reply::SearchProgress {
                request: 7,
                hits: vec![hit("started")],
            }),
        })
        .unwrap();
    let packet = queue.packets.front_mut().unwrap();
    // An incompressible packet forces the normal multi-frame/reassembly path.
    packet.data = encode(&Response {
        id: 0,
        result: Ok(Reply::SearchProgress {
            request: 7,
            hits: vec![hit(&(0..20_000)
                .map(|i| format!("{i:x}"))
                .collect::<String>())],
        }),
    })
    .unwrap();
    queue.bytes = packet.data.len();
    let mut bytes = Vec::new();
    queue.step(&mut bytes, 42).unwrap();
    assert!(queue.packets.front().unwrap().offset > 0);
    queue
        .push(Response {
            id: 0,
            result: Ok(Reply::SearchProgress {
                request: 7,
                hits: vec![hit("obsolete")],
            }),
        })
        .unwrap();
    queue
        .push(Response {
            id: 7,
            result: Ok(Reply::Search {
                hits: Vec::new(),
                truncated: false,
                draft_aliases: Vec::new(),
            }),
        })
        .unwrap();
    queue
        .push(Response {
            id: 0,
            result: Ok(Reply::SearchProgress {
                request: 8,
                hits: vec![hit("current")],
            }),
        })
        .unwrap();
    queue.discard_obsolete_search(8).unwrap();
    while !queue.is_empty() {
        queue.step(&mut bytes, 42).unwrap();
    }
    let mut decoder = Decoder::new('S', 42);
    let mut current = false;
    let mut partial = false;
    let mut cancelled = false;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        if let Some((_, data)) = decoder.line(line).unwrap() {
            let reply: Response = serde_json::from_slice(&data).unwrap();
            match reply.result {
                Ok(Reply::SearchProgress { request: 8, hits }) => {
                    assert_eq!(&*hits[0].text, "current");
                    current = true;
                }
                Ok(Reply::SearchProgress { request: 7, hits }) => {
                    assert_ne!(&*hits[0].text, "obsolete");
                    partial = true;
                }
                Err(error) => {
                    assert_eq!(reply.id, 7);
                    assert_eq!(error.into_io().kind(), io::ErrorKind::Interrupted);
                    cancelled = true;
                }
                other => panic!("unexpected reply: {other:?}"),
            }
        }
    }
    assert!(current && partial && cancelled);
    assert_eq!(queue.bytes, 0);
}

#[test]
fn search_progress_queue_errors_keep_the_request_id_in_the_wire_frame() {
    let mut queue = OutputQueue {
        bytes: MAX_MESSAGE * 2,
        ..OutputQueue::default()
    };
    queue
        .push(Response {
            id: 0,
            result: Ok(Reply::SearchProgress {
                request: 7,
                hits: Vec::new(),
            }),
        })
        .unwrap();
    let mut bytes = Vec::new();
    queue.step(&mut bytes, 42).unwrap();
    let (id, data) = Decoder::new('S', 42).line(&bytes).unwrap().unwrap();
    let response: Response = serde_json::from_slice(&data).unwrap();
    assert_eq!(id, 7);
    assert_eq!(response.id, id);
    assert!(
        response
            .result
            .unwrap_err()
            .to_string()
            .contains("queue is full")
    );
}

#[test]
fn history_page_queue_error_keeps_the_history_id_and_offset() {
    let page = serde_json::from_value(
        serde_json::json!({ "offset": 200, "result": { "Ok": [[], false] } }),
    )
    .unwrap();
    let mut queue = OutputQueue {
        bytes: MAX_MESSAGE * 2,
        ..OutputQueue::default()
    };
    queue
        .push(Response {
            id: 0,
            result: Ok(Reply::HistoryPage { history: 7, page }),
        })
        .unwrap();
    let mut bytes = Vec::new();
    queue.step(&mut bytes, 42).unwrap();
    let (id, data) = Decoder::new('S', 42).line(&bytes).unwrap().unwrap();
    assert_ne!(id & EVENT_ID, 0);
    let response: Response = serde_json::from_slice(&data).unwrap();
    assert_eq!(response.id, 0);
    let Reply::HistoryPage { history, page } = response.result.unwrap() else {
        panic!()
    };
    assert_eq!(history, 7);
    let page = serde_json::to_value(page).unwrap();
    assert_eq!(page["offset"], 200);
    assert!(
        page["result"]["Err"]
            .as_str()
            .unwrap()
            .contains("queue is full")
    );
}

#[test]
fn search_progress_batches_finish_before_their_terminal_reply_without_blocking_other_requests() {
    let mut entropy = 7u64;
    let text = (0..40_000)
        .map(|_| {
            entropy ^= entropy << 13;
            entropy ^= entropy >> 7;
            entropy ^= entropy << 17;
            char::from(b' ' + (entropy % 95) as u8)
        })
        .collect::<String>();
    let hit = |text: String| search::Hit {
        path: RemotePath::new(b"file.txt".to_vec()).unwrap(),
        line: 1,
        start: 0,
        end: 1,
        text: text.into(),
    };
    let mut queue = OutputQueue::default();
    queue
        .push(Response {
            id: 0,
            result: Ok(Reply::SearchProgress {
                request: 7,
                hits: vec![hit(text)],
            }),
        })
        .unwrap();
    let mut bytes = Vec::new();
    queue.step(&mut bytes, 42).unwrap();
    assert!(
        !queue.is_empty(),
        "exercise a partially written progress event"
    );
    queue
        .push(Response {
            id: 0,
            result: Ok(Reply::SearchProgress {
                request: 7,
                hits: vec![hit("second".into())],
            }),
        })
        .unwrap();
    queue
        .push(Response {
            id: 7,
            result: Ok(Reply::Search {
                hits: Vec::new(),
                truncated: false,
                draft_aliases: Vec::new(),
            }),
        })
        .unwrap();
    queue
        .push(Response {
            id: 8,
            result: Ok(Reply::Done),
        })
        .unwrap();
    while !queue.is_empty() {
        queue.step(&mut bytes, 42).unwrap();
    }
    let mut decoder = Decoder::new('S', 42);
    let mut received = Vec::new();
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        if let Some((_, data)) = decoder.line(line).unwrap() {
            let response: Response = serde_json::from_slice(&data).unwrap();
            received.push(match response.result.unwrap() {
                Reply::SearchProgress { hits, .. } => {
                    if hits[0].text.len() > 100 {
                        "first"
                    } else {
                        "second"
                    }
                }
                Reply::Search { .. } => "done",
                Reply::Done => "other request",
                _ => panic!("unexpected reply"),
            });
        }
    }
    assert_eq!(received, ["other request", "first", "second", "done"]);
}

#[test]
fn large_git_startup_progress_finishes_before_completion_without_blocking_other_replies() {
    let mut entropy = 13u64;
    let files = (0..128)
        .map(|_| {
            let path = (0..192)
                .map(|_| {
                    entropy ^= entropy << 13;
                    entropy ^= entropy >> 7;
                    entropy ^= entropy << 17;
                    b'a' + (entropy % 26) as u8
                })
                .collect();
            crate::app::GitFileChange {
                path: RemotePath::new(path).unwrap(),
                original_path: None,
                status: 'M',
                staged: false,
                directory: false,
            }
        })
        .collect();
    let discovery = || git::Discovery {
        roots: vec![RemotePath::default()],
        parent: None,
        errors: Vec::new(),
    };
    let mut queue = OutputQueue::default();
    queue
        .push(Response {
            id: 0,
            result: Ok(Reply::GitStatusProgress {
                request: 7,
                progress: git::StatusProgress::Repository {
                    root: RemotePath::default(),
                    branch: "main".into(),
                },
            }),
        })
        .unwrap();
    let mut bytes = Vec::new();
    queue.step(&mut bytes, 42).unwrap();
    queue
        .push(Response {
            id: 0,
            result: Ok(Reply::GitStatusProgress {
                request: 7,
                progress: git::StatusProgress::Snapshot {
                    discovery: discovery(),
                    scan: Box::new(git::Scan {
                        root: RemotePath::default(),
                        branch: "main".into(),
                        files,
                        operation: None,
                        worktree_paths: None,
                    }),
                },
            }),
        })
        .unwrap();
    queue.step(&mut bytes, 42).unwrap();
    assert!(
        !queue.is_empty(),
        "the primary snapshot must span multiple frames"
    );
    queue
        .push(Response {
            id: 7,
            result: Ok(Reply::GitStatus {
                discovery: discovery(),
                scans: Vec::new(),
            }),
        })
        .unwrap();
    queue
        .push(Response {
            id: 8,
            result: Ok(Reply::Done),
        })
        .unwrap();
    while !queue.is_empty() {
        queue.step(&mut bytes, 42).unwrap();
    }
    let mut decoder = Decoder::new('S', 42);
    let mut received = Vec::new();
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        if let Some((_, data)) = decoder.line(line).unwrap() {
            let response: Response = serde_json::from_slice(&data).unwrap();
            received.push(match response.result.unwrap() {
                Reply::GitStatusProgress {
                    progress: git::StatusProgress::Repository { .. },
                    ..
                } => "branch",
                Reply::GitStatusProgress {
                    progress: git::StatusProgress::Snapshot { scan, .. },
                    ..
                } => {
                    assert_eq!(scan.files.len(), 128);
                    "snapshot"
                }
                Reply::GitStatus { .. } => "complete",
                Reply::Done => "other request",
                _ => panic!("unexpected reply"),
            });
        }
    }
    assert_eq!(
        received,
        ["branch", "other request", "snapshot", "complete"]
    );
}

#[test]
fn remote_direct_display_roundtrips_all_bytes_and_rejects_bad_records() {
    let data: Vec<_> = (0..=255u8).cycle().take(32 * 1024).collect();
    let session = u64::MAX - 1;
    let process = u64::MAX;
    let mut queue = OutputQueue::default();
    queue
        .push(Response {
            id: 0,
            result: Ok(Reply::DisplayData {
                process,
                direct: true,
                bytes: data.clone(),
            }),
        })
        .unwrap();
    let mut out = Vec::new();
    while !queue.is_empty() {
        queue.step(&mut out, session).unwrap();
    }
    // Include all framing overhead. Base64 alone would add one third.
    assert!(out.len() < data.len() * 11 / 10);
    let receiver = Decoder::new('S', session);
    let mut result = Vec::new();
    for line in out.split_inclusive(|&b| b == b'\n') {
        assert!(line.len() < MAX_LINE);
        assert!(!line.contains(&27));
        assert!(
            Decoder::new('S', 0)
                .line_with_output(line, |_| panic!("display data leaked into diagnostics"))
                .unwrap()
                .is_none()
        );
        assert!(
            Decoder::new('C', session)
                .direct_display(line)
                .unwrap()
                .is_none()
        );
        assert!(Decoder::new('S', 0).direct_display(line).unwrap().is_none());
        assert!(receiver.process(line).unwrap().is_none());
        let mut crlf = line[..line.len() - 1].to_vec();
        crlf.extend_from_slice(b"\r\n");
        let (id, bytes) = receiver.direct_display(&crlf).unwrap().unwrap();
        assert_eq!(id, process);
        assert_eq!(receiver.direct_display(line).unwrap().unwrap().1, bytes);
        result.extend(bytes);
    }
    assert_eq!(result, data);
    let prefix = receiver.direct_prefix.as_ref().unwrap();
    for body in [
        b"z:abc\n".as_slice(),
        b"1:\n",
        b"1:\xff\n",
        b"1:\xff!\n",
        b"2:raw\x1b\n",
        b"2:unfinished",
    ] {
        assert!(
            receiver
                .direct_display(&[prefix.as_bytes(), body].concat())
                .is_err()
        );
    }
    let mut oversized = format!("{prefix}1:").into_bytes();
    oversized.extend(vec![b'x'; PROCESS_CHUNK + 1]);
    oversized.push(b'\n');
    assert!(receiver.direct_display(&oversized).is_err());
}

#[test]
fn remote_display_records_preserve_order_session_and_pty_bounds() {
    let mut queue = OutputQueue::default();
    let bytes = (0..32 * 1024).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    let process = u64::MAX;
    for payload in [&bytes[..], b"tail"] {
        queue
            .push(Response {
                id: 0,
                result: Ok(Reply::DisplayData {
                    process,
                    direct: false,
                    bytes: payload.to_vec(),
                }),
            })
            .unwrap();
    }
    queue
        .push(Response {
            id: 0,
            result: Ok(Reply::ProcessEnd {
                process,
                error: None,
            }),
        })
        .unwrap();
    let mut out = Vec::new();
    while !queue.is_empty() {
        queue.step(&mut out, 9).unwrap();
    }
    let mut receiver = Decoder::new('S', 9);
    let mut result = Vec::new();
    let mut ended = false;
    for line in out.split_inclusive(|&c| c == b'\n') {
        assert!(!ended);
        assert!(line.len() < 4096 && line.starts_with(OSC));
        assert!(Decoder::new('C', 9).process(line).unwrap().is_none());
        assert!(Decoder::new('S', 8).process(line).unwrap().is_none());
        if let Some((id, encoded)) = receiver.process(line).unwrap() {
            assert_eq!(id, process);
            result.extend(URL_SAFE_NO_PAD.decode(encoded).unwrap());
        } else {
            let (_, json) = receiver.line(line).unwrap().unwrap();
            let response: Response = serde_json::from_slice(&json).unwrap();
            assert!(matches!(
                response.result,
                Ok(Reply::ProcessEnd {
                    process: u64::MAX,
                    error: None
                })
            ));
            ended = true;
        }
    }
    assert!(ended);
    assert_eq!(result, [&bytes[..], b"tail"].concat());
    let mut input = Vec::new();
    write_input(
        &mut input,
        9,
        process,
        &URL_SAFE_NO_PAD.encode(&bytes[..4096]),
    )
    .unwrap();
    let receiver = Decoder::new('C', 9);
    result.clear();
    for line in input.split_inclusive(|&c| c == b'\n') {
        assert!(line.len() < 4096);
        let (id, encoded) = receiver.process(line).unwrap().unwrap();
        assert_eq!(id, process);
        result.extend(URL_SAFE_NO_PAD.decode(encoded).unwrap());
    }
    assert_eq!(result, &bytes[..4096]);
    for body in ["@x:AA", "@7:", "@1", &format!("@1:{}", "a".repeat(3000))] {
        assert!(
            receiver
                .process(format!("{}{body}", receiver.prefix).as_bytes())
                .is_err()
        );
    }
}

#[test]
fn terminal_output_keeps_order_and_eof_while_another_terminal_can_echo() {
    let mut entropy = 23u64;
    let output: Vec<u8> = (0..32 * 1024)
        .map(|_| {
            entropy ^= entropy << 13;
            entropy ^= entropy >> 7;
            entropy ^= entropy << 17;
            entropy as u8
        })
        .collect();
    let mut queue = OutputQueue::default();
    queue
        .push(Response {
            id: 0,
            result: Ok(Reply::SearchProgress {
                request: 7,
                hits: Vec::new(),
            }),
        })
        .unwrap();
    for (process, bytes) in [(7, output.as_slice()), (7, b"tail"), (8, b"echo")] {
        queue
            .push(Response {
                id: 0,
                result: Ok(Reply::ProcessData {
                    process,
                    data: URL_SAFE_NO_PAD.encode(bytes),
                }),
            })
            .unwrap();
    }
    queue
        .push(Response {
            id: 0,
            result: Ok(Reply::ProcessEnd {
                process: 7,
                error: None,
            }),
        })
        .unwrap();
    // Request and process IDs use separate ordering domains.
    queue
        .push(Response {
            id: 7,
            result: Ok(Reply::Done),
        })
        .unwrap();
    let mut wire = Vec::new();
    queue.step(&mut wire, 42).unwrap();
    let (_, first) = Decoder::new('S', 42).line(&wire).unwrap().unwrap();
    assert!(matches!(
        serde_json::from_slice::<Response>(&first).unwrap().result,
        Ok(Reply::ProcessData { process: 8, .. })
    ));
    queue.step(&mut wire, 42).unwrap();
    assert!(queue.packets.iter().any(|packet| packet.offset != 0));
    while !queue.is_empty() {
        queue.step(&mut wire, 42).unwrap();
    }
    let mut decoder = Decoder::new('S', 42);
    let mut received = Vec::new();
    let mut actual = Vec::new();
    for line in wire.split_inclusive(|byte| *byte == b'\n') {
        if let Some((_, bytes)) = decoder.line(line).unwrap() {
            let response: Response = serde_json::from_slice(&bytes).unwrap();
            match response.result.unwrap() {
                Reply::ProcessData { process: 7, data } => {
                    let bytes = URL_SAFE_NO_PAD.decode(data).unwrap();
                    received.push(if bytes.len() > 4 { "bulk" } else { "tail" });
                    actual.extend(bytes);
                }
                Reply::ProcessData { process: 8, data } => {
                    assert_eq!(URL_SAFE_NO_PAD.decode(data).unwrap(), b"echo");
                    received.push("echo");
                }
                Reply::ProcessEnd {
                    process: 7,
                    error: None,
                } => received.push("end"),
                Reply::SearchProgress { .. } => received.push("search"),
                Reply::Done => received.push("request"),
                other => panic!("unexpected reply: {other:?}"),
            }
        }
    }
    assert_eq!(
        received
            .iter()
            .copied()
            .filter(|item| !matches!(*item, "search" | "request"))
            .collect::<Vec<_>>(),
        ["echo", "bulk", "tail", "end"]
    );
    assert!(received.contains(&"search") && received.contains(&"request"));
    assert_eq!(&actual[..output.len()], output);
    assert_eq!(&actual[output.len()..], b"tail");
    assert_eq!(queue.bytes, 0);
}

#[test]
fn continuous_terminal_output_cannot_starve_workspace_replies() {
    let mut queue = OutputQueue::default();
    queue
        .push(Response {
            id: 7,
            result: Ok(Reply::Done),
        })
        .unwrap();
    let mut decoder = Decoder::new('S', 42);
    let mut completed = false;
    for _ in 0..9 {
        queue
            .push(Response {
                id: 0,
                result: Ok(Reply::ProcessData {
                    process: 1,
                    data: URL_SAFE_NO_PAD.encode(b"output"),
                }),
            })
            .unwrap();
        let mut bytes = Vec::new();
        queue.step(&mut bytes, 42).unwrap();
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            if let Some((id, _)) = decoder.line(line).unwrap() {
                completed |= id == 7;
            }
        }
    }
    assert!(
        completed,
        "workspace traffic must make progress during a terminal flood"
    );
}

#[derive(Default)]
struct Writes {
    bytes: Vec<u8>,
    calls: usize,
}
impl Write for Writes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.calls += 1;
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn completed_single_frames_do_not_need_a_fragment_assembly_slot() {
    let mut decoder = Decoder::new('C', 42);
    for id in 1..=MAX_PENDING as u64 {
        let mut bytes = Vec::new();
        write_frame(
            &mut bytes,
            'C',
            42,
            id,
            0,
            &vec![0; CHUNK],
            false,
            &mut String::new(),
        )
        .unwrap();
        assert!(decoder.line(&bytes).unwrap().is_none());
    }
    // A small cancellation acknowledgement or error must still be deliverable
    // while every *incomplete* message has an assembly slot.
    let mut bytes = Vec::new();
    write_message(&mut bytes, 'C', 42, 99, &encode(&"done").unwrap()).unwrap();
    let (id, data) = decoder.line(&bytes).unwrap().unwrap();
    assert_eq!(id, 99);
    assert_eq!(serde_json::from_slice::<String>(&data).unwrap(), "done");
    assert_eq!(decoder.pending.len(), MAX_PENDING);
    assert_eq!(decoder.bytes, MAX_PENDING * CHUNK);
    // Reusing a partially assembled ID must still fail, even for a final frame.
    bytes.clear();
    write_message(&mut bytes, 'C', 42, 1, &encode(&"wrong").unwrap()).unwrap();
    assert!(decoder.line(&bytes).is_err());
}

#[test]
fn frame_writer_is_atomic_and_handles_partial_writes_and_pty_wrappers() {
    for direction in ['C', 'S'] {
        for size in [1, CHUNK - 1, CHUNK, CHUNK + 1, CHUNK * 3 + 1] {
            let mut data = vec![0];
            data.extend((0..size).map(|i| (i % 251) as u8));
            let mut writer = Writes::default();
            write_message(&mut writer, direction, u64::MAX, u64::MAX, &data).unwrap();
            let frames = data.len().div_ceil(CHUNK);
            assert_eq!(
                writer.calls, frames,
                "one write per frame, {direction}/{size}"
            );
            struct Partial<'a>(&'a mut Vec<u8>);
            impl Write for Partial<'_> {
                fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                    let size = bytes.len().min(7);
                    self.0.extend_from_slice(&bytes[..size]);
                    Ok(size)
                }
                fn flush(&mut self) -> io::Result<()> {
                    Ok(())
                }
            }
            let mut partial = Vec::new();
            write_message(
                &mut Partial(&mut partial),
                direction,
                u64::MAX,
                u64::MAX,
                &data,
            )
            .unwrap();
            assert_eq!(writer.bytes, partial);
            let mut decoder = Decoder::new(direction, u64::MAX);
            let mut result = None;
            for line in writer.bytes.split_inclusive(|byte| *byte == b'\n') {
                assert!(line.len() < 4096, "canonical PTY line budget");
                let mut wrapped = b"shell prefix\x1b[0m".to_vec();
                wrapped.extend_from_slice(line);
                // Shell/ConPTY text may precede a server OSC record.
                result = decoder
                    .line(if direction == 'S' { &wrapped } else { line })
                    .unwrap();
            }
            assert_eq!(result.unwrap(), (u64::MAX, data[1..].to_vec()));
        }
    }
}

#[test]
fn server_envelope_after_client_echo_is_not_mistaken_for_the_echo() {
    let mut bytes = format!("{PREFIX}C:echoed-client-text ").into_bytes();
    write_message(&mut bytes, 'S', 42, 7, &encode(&"answer").unwrap()).unwrap();
    let mut decoder = Decoder::new('S', 42);
    let (id, data) = decoder.line(&bytes).unwrap().unwrap();
    assert_eq!(id, 7);
    assert_eq!(serde_json::from_slice::<String>(&data).unwrap(), "answer");
}

#[test]
#[ignore = "Transport CPU benchmark; run explicitly on an otherwise idle core"]
fn transport_cpu_benchmark() {
    // Fixed entropy prevents an unrealistically compressible all-identical
    // document from hiding framing costs. The inputs and iteration counts stay
    // identical across before/after runs.
    let tiny = encode(&serde_json::json!({"id": 7, "result": {"Saved": {
        "revision": "f1a9f613c52a0e57", "identity": "example.py", "size": 900,
        "modified": 123456789
    }}}))
    .unwrap();
    let mut entropy = 7u64;
    let mut bulk = vec![0];
    bulk.extend((0..128 * 1024).map(|_| {
        entropy ^= entropy << 13;
        entropy ^= entropy >> 7;
        entropy ^= entropy << 17;
        b' ' + (entropy % 95) as u8
    }));
    for (label, data, iterations) in [("small", tiny, 30_000), ("bulk", bulk, 200)] {
        let mut frame = Vec::new();
        write_message(&mut frame, 'S', 42, 7, &data).unwrap();
        let lines: Vec<_> = frame.split_inclusive(|byte| *byte == b'\n').collect();
        let mut decoder = Decoder::new('S', 42);
        let start = Instant::now();
        for _ in 0..iterations {
            for line in &lines {
                black_box(decoder.line(black_box(line)).unwrap());
            }
        }
        let decode = start.elapsed().as_secs_f64() * 1e9 / iterations as f64;
        let mut writer = Writes::default();
        writer.bytes.reserve(frame.len());
        let start = Instant::now();
        for _ in 0..iterations {
            writer.bytes.clear();
            write_message(black_box(&mut writer), 'S', 42, 7, black_box(&data)).unwrap();
        }
        let write = start.elapsed().as_secs_f64() * 1e9 / iterations as f64;
        println!(
            "WIRE_BENCH {{\"label\":\"{label}\",\"bytes\":{},\"frames\":{},\"iterations\":{iterations},\"decode_ns\":{decode:.1},\"write_ns\":{write:.1},\"writes_per_message\":{}}}",
            data.len(),
            lines.len(),
            writer.calls / iterations
        );
    }
}

#[test]
fn diagnostics_observer_only_sees_non_protocol_output() {
    let mut decoder = Decoder::new('S', 42);
    let mut data = vec![0];
    data.extend((0..10_000).map(|n| (n % 251) as u8));
    let mut frames = Vec::new();
    write_message(&mut frames, 'S', 42, 7, &data).unwrap();
    let mut seen = Vec::new();
    let mut complete = None;
    for line in frames.split_inclusive(|b| *b == b'\n') {
        if let Some(message) = decoder
            .line_with_output(line, |output| seen.push(output.to_vec()))
            .unwrap()
        {
            complete = Some(message);
        }
    }
    assert_eq!(complete.unwrap().1, data[1..]);
    let mut echo = Vec::new();
    write_message(&mut echo, 'C', 42, 8, &[0, 1, 2, 3]).unwrap();
    for line in echo.split_inclusive(|b| *b == b'\n') {
        decoder
            .line_with_output(line, |output| seen.push(output.to_vec()))
            .unwrap();
    }
    let broken = format!("{PREFIX}S:000000000000002a:broken\n");
    assert!(
        decoder
            .line_with_output(broken.as_bytes(), |output| seen.push(output.to_vec()))
            .is_err()
    );
    assert!(seen.is_empty(), "No frame payload may reach diagnostics");
    decoder
        .line_with_output(b"ssh: Permission denied (publickey).\n", |output| {
            seen.push(output.to_vec())
        })
        .unwrap();
    assert_eq!(seen, [b"ssh: Permission denied (publickey).\n".to_vec()]);
}
