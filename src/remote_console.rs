//! Windows SSH needs a private console for native input and authentication.
//! Structured stdout/stderr bypass ConPTY entirely through a protected pipe:
//! a terminal renderer is never used as the service's byte transport.
use super::*;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use windows_sys::Win32::System::Console::{
    INPUT_RECORD, KEY_EVENT, KEY_EVENT_RECORD, KEY_EVENT_RECORD_0,
};
#[path = "remote_console_channel.rs"]
mod channel;
pub(crate) use channel::run_host;

pub(super) fn terminate_job(job: &OwnedHandle) {
    unsafe {
        windows_sys::Win32::System::JobObjects::TerminateJobObject(job.as_raw_handle(), 1);
    }
}
struct Cancel {
    killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
    armed: bool,
}
impl Drop for Cancel {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.killer.kill();
        }
    }
}

pub(super) fn spawn(
    program: &std::ffi::OsStr,
    args: &[OsString],
    size: ratatui::layout::Size,
    cwd: &Path,
    stdin: Option<&Path>,
    pipe_protocol: bool,
) -> io::Result<Transport> {
    let pair = portable_pty::native_pty_system()
        .openpty(portable_pty::PtySize {
            cols: size.width.max(2),
            rows: size.height.saturating_sub(2).max(2),
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(io::Error::other)?;
    let mut input = channel::Pipe::new()?;
    let mut data = channel::Pipe::new_reader()?;
    // With -T, Windows OpenSSH can leave CONIN$ in line mode. Feeding
    // protocol records as console keys can echo data and stall on Ctrl+J.
    // Keep the native console for prompts, but give SSH byte-stream stdin.
    let mut protocol = (pipe_protocol && stdin.is_none())
        .then(channel::Pipe::new)
        .transpose()?;
    let host_args: Vec<_> = [input.name.clone(), data.name.clone()]
        .into_iter()
        .chain(
            protocol
                .iter()
                .flat_map(|pipe| ["--stdin-pipe".into(), pipe.name.clone()]),
        )
        .chain(
            stdin
                .into_iter()
                .flat_map(|path| ["--stdin".into(), path.as_os_str().to_owned()]),
        )
        .chain(["--".into(), program.to_owned()])
        .chain(args.iter().cloned())
        .collect();
    let mut command = portable_pty::CommandBuilder::new(crate::install::helper_executable());
    command.cwd(cwd);
    #[cfg(not(test))]
    {
        command.arg("--headless-console-host");
        command.args(&host_args);
    }
    #[cfg(test)]
    {
        command.args([
            "--ignored",
            "--exact",
            "remote::launch::console::tests::console_host_fixture",
            "--nocapture",
        ]);
        command.env("VT_HEADLESS_HOST_ARGS", serde_json::to_string(&host_args)?);
    }
    let child = pair
        .slave
        .spawn_command(command)
        .map_err(io::Error::other)?;
    drop(pair.slave);
    let mut cancel = Cancel {
        killer: child.clone_killer(),
        armed: true,
    };
    let handle = child
        .as_raw_handle()
        .ok_or_else(|| io::Error::other("Missing private console handle"))?;
    let pid = child
        .process_id()
        .ok_or_else(|| io::Error::other("Missing private console process ID"))?;
    let job = channel::child_job(handle)?;
    input.connect(handle, pid)?;
    data.connect(handle, pid)?;
    if let Some(pipe) = &mut protocol {
        pipe.connect(handle, pid)?;
    }
    let reader = data.into_writer()?;
    let mut input = input.into_writer()?;
    input.write_all(&[1])?;
    // Only the helper's own console diagnostics use ConPTY. SSH's stdout and
    // stderr are already connected directly to the verified data pipe.
    let console_output = Some(pair.master.try_clone_reader().map_err(io::Error::other)?);
    let mut ascii = [(0, 0, 0); 128];
    for (byte, template) in ascii.iter_mut().enumerate() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = match byte as u8 {
            b'\n' => KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
            b'\r' => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            27 => KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            byte => KeyEvent::new(KeyCode::Char(char::from(byte)), KeyModifiers::NONE),
        };
        crate::input_terminal::for_each_win32_key(key, |vk, unit, _, control| {
            *template = (vk, unit, control);
        });
    }
    let writer = Records {
        pipe: input,
        protocol: protocol.map(channel::Pipe::into_writer).transpose()?,
        records: vec![INPUT_RECORD::default(); channel::MAX_RECORDS],
        ascii,
    };
    cancel.armed = false;
    Ok(Transport {
        child,
        master: pair.master,
        reader: Box::new(reader),
        writer: Box::new(writer),
        job: Some(job),
        console_output,
    })
}

struct Records {
    pipe: channel::PipeWriter,
    protocol: Option<channel::PipeWriter>,
    records: Vec<INPUT_RECORD>,
    ascii: [(u16, u16, u32); 128],
}
impl Records {
    fn clear(&mut self) {
        // Initialize padding in the actual retained allocation before exposing
        // the local ABI byte frame. No uninitialized memory crosses the pipe.
        unsafe {
            std::ptr::write_bytes(self.records.as_mut_ptr(), 0, self.records.len());
        }
    }
    fn set(&mut self, index: usize, vk: u16, unit: u16, down: u8, control: u32) {
        self.records[index].EventType = KEY_EVENT as u16;
        self.records[index].Event.KeyEvent = KEY_EVENT_RECORD {
            bKeyDown: i32::from(down),
            wRepeatCount: 1,
            wVirtualKeyCode: vk,
            wVirtualScanCode: 0,
            uChar: KEY_EVENT_RECORD_0 { UnicodeChar: unit },
            dwControlKeyState: control,
        };
    }
    fn send(&mut self, count: usize) -> io::Result<()> {
        channel::write_records(
            channel::record_bytes(&self.records[..count]),
            &mut self.pipe,
        )
    }
}
impl Write for Records {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        self.clear();
        let text = std::str::from_utf8(bytes).map_err(io::Error::other)?;
        let mut count = 0;
        let mut consumed = 0;
        for ch in text.chars() {
            if count + ch.len_utf16() > self.records.len() {
                break;
            }
            if ch.is_ascii() {
                let (vk, unit, control) = self.ascii[ch as usize];
                self.set(count, vk, unit, 1, control);
                count += 1;
            } else {
                for &unit in ch.encode_utf16(&mut [0; 2]).iter() {
                    self.set(count, 0, unit, 1, 0);
                    count += 1;
                }
            }
            consumed += ch.len_utf8();
        }
        self.send(count)?;
        Ok(consumed)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.pipe.flush()
    }
}
impl LoginWriter for Records {
    fn protocol(&mut self) -> &mut dyn Write {
        match self.protocol {
            Some(ref mut pipe) => pipe,
            None => self,
        }
    }

    fn key(&mut self, key: crossterm::event::KeyEvent, _: bool, _: bool) -> io::Result<()> {
        self.clear();
        let mut count = 0;
        crate::input_terminal::for_each_win32_key(key, |vk, unit, down, control| {
            self.set(count, vk, unit, down, control);
            count += 1;
        });
        self.send(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_gui_console_prompts_and_protocol_bytes_use_separate_streams() {
        let exe = std::env::current_exe().unwrap();
        let mut transport = spawn(
            exe.as_os_str(),
            &[
                "--ignored".into(),
                "--exact".into(),
                "remote::launch::console::tests::piped_stdin_fixture".into(),
                "--nocapture".into(),
            ],
            ratatui::layout::Size::new(100, 30),
            &std::env::current_dir().unwrap(),
            None,
            true,
        )
        .unwrap();
        transport.writer.write_all(b"p").unwrap();
        let stream = transport.writer.protocol();
        // Include LF, CR, ESC, NUL and non-UTF8 bytes, with no trailing
        // Return key for a line-buffered console to accidentally depend on.
        stream.write_all(&test_bytes()).unwrap();
        stream.flush().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            if let Some(status) = transport.child.try_wait().unwrap() {
                assert!(status.success(), "console fixture failed: {status}");
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "protocol input stalled"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn test_bytes() -> Vec<u8> {
        (0..=255u8).cycle().take(8192).collect()
    }

    #[test]
    #[ignore = "Child of the Windows SSH console test"]
    fn piped_stdin_fixture() {
        use std::{io::IsTerminal, os::windows::io::AsRawHandle};
        use windows_sys::Win32::System::Console::ReadConsoleInputW;
        assert!(!io::stdin().is_terminal());
        let input = std::fs::File::open("CONIN$").unwrap();
        loop {
            let mut record = INPUT_RECORD::default();
            let mut n = 0;
            // SAFETY: the handle is live and record has capacity for one event.
            unsafe {
                assert_ne!(
                    ReadConsoleInputW(input.as_raw_handle(), &mut record, 1, &mut n),
                    0
                );
                if n == 1 && record.EventType == KEY_EVENT as u16 {
                    assert_eq!(record.Event.KeyEvent.uChar.UnicodeChar, b'p' as u16);
                    break;
                }
            }
        }
        let mut received = [0; 8192];
        io::stdin().read_exact(&mut received).unwrap();
        assert_eq!(received.as_slice(), test_bytes());
    }

    #[test]
    #[ignore = "Internal private console process"]
    fn console_host_fixture() {
        let args = std::env::var("VT_HEADLESS_HOST_ARGS").unwrap();
        let args: Vec<std::ffi::OsString> = serde_json::from_str(&args).unwrap();
        let crate::cli::Command::ConsoleHost(args) =
            crate::cli::parse(std::iter::once("--headless-console-host".into()).chain(args))
                .unwrap()
        else {
            panic!("expected console host command")
        };
        std::process::exit(super::run_host(&args).unwrap());
    }
}
