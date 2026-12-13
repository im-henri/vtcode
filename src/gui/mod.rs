//! The display rides a bounded process stream on the authenticated SSH/job
//! connection. The viewer has its own main thread and cannot block editor input.
use crate::remote::{RemotePath, client::Client};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests;

#[cfg(target_os = "linux")]
mod display;
#[cfg(target_os = "linux")]
mod server;
mod viewer;
mod wire;

pub(crate) use crate::cli::GuiMode as Mode;

impl Mode {
    pub fn disabled(&self) -> bool {
        !self.enabled()
    }
}

pub(crate) fn helper(args: &[OsString]) -> Option<io::Result<()>> {
    let cmd = args.first()?.to_str()?;
    match cmd {
        "--gui-viewer" if args.len() == 2 || (args.len() == 3 && args[2] == "--pty") => {
            Some(viewer::run(args[1] == "clipboard", args.len() == 3))
        }
        #[cfg(target_os = "linux")]
        "--end-remote-gui" if args.len() == 1 => Some(display::stop()),
        #[cfg(target_os = "linux")]
        "--gui-shell" | "--gui-host" | "--gui-serve" if args.len() == 2 => {
            let key = args[1].to_str().unwrap_or_default();
            Some(match cmd {
                "--gui-shell" => display::shell(key),
                "--gui-host" => display::host(key),
                _ => server::run(key),
            })
        }
        _ => None,
    }
}

pub(crate) fn attach(client: &Client, key: &str, mode: Mode, pty: bool) -> io::Result<()> {
    // /proc/self/exe selects the exact running Linux service, even when the
    // remote PATH or the login node's VTCode differs from the compute node.
    let pipe = client.spawn_async(
        "/proc/self/exe".into(),
        vec!["--gui-serve".into(), key.into()],
        RemotePath::default(),
        None,
        Default::default(),
    )?;
    let (mut reader, mut writer, killer) = pipe.split();
    // On interactive SSH terminals, tiny input records can incur extra
    // traffic and a full scheduling interval per key. Retain the ordinary
    // input format there. Display output is compact in both cases.
    writer.compact_input = !pty;
    #[cfg(not(test))]
    let exe = std::env::current_exe()?;
    #[cfg(test)]
    let exe = std::env::var_os("VTCODE_GUI_TEST_EXE").ok_or_else(|| {
        io::Error::other("Set VTCODE_GUI_TEST_EXE to the local vtcode executable")
    })?;
    let mut launch = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        launch.creation_flags(0x08000000);
    }
    let mut child = launch
        .arg("--gui-viewer")
        .arg(if mode == Mode::Clipboard {
            "clipboard"
        } else {
            "windows"
        })
        .args(pty.then_some("--pty"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    let (ready, status) = mpsc::sync_channel(1);
    // The local viewer acknowledges only after both displays are available.
    // Keep ownership of the process handle here until the handshake completes.
    let remote_ready = ready.clone();
    thread::Builder::new()
        .name("gui-frames".into())
        .spawn(move || {
            // Report a failed remote spawn before dropping the viewer's
            // input. Otherwise its EOF hides the original transport error.
            match io::copy(&mut reader, &mut input) {
                Err(error) if error.kind() != io::ErrorKind::BrokenPipe => {
                    let _ = remote_ready.try_send(Err(error));
                }
                Ok(0) => {
                    let _ = remote_ready.try_send(Err(io::Error::other(
                        "The remote display service exited before startup. Check that the host runs a matching x86-64 Linux VTCode.",
                    )));
                }
                _ => {}
            }
        })?;
    let key = key.to_owned();
    thread::Builder::new()
        .name("gui-input".into())
        .spawn(move || {
            let result = wire::read::<wire::Hello>(&mut output).and_then(wire::Hello::check);
            let ok = result.is_ok();
            if ok {
                killer.client.set_gui_session(Some(key));
            }
            if ready.send(result).is_ok() && ok {
                let _ = io::copy(&mut output, &mut writer);
            }
            // End Display leaves the editor and ordinary terminals usable.
            killer.client.set_gui_session(None);
            drop(killer);
        })?;
    match status.recv_timeout(Duration::from_secs(30)) {
        Ok(Ok(())) => {
            thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(())
        }
        result => {
            let _ = child.kill();
            let _ = child.wait();
            Err(match result {
                Ok(Err(err)) if err.kind() != io::ErrorKind::UnexpectedEof => err,
                Err(mpsc::RecvTimeoutError::Timeout) => io::Error::new(
                    io::ErrorKind::TimedOut,
                    "SSH connected, but the display did not complete its handshake within 30 seconds.",
                ),
                _ => io::Error::other(
                    "Could not start the display. Check the local desktop and update VTCode on the remote Linux host.",
                ),
            })
        }
    }
}

fn describe(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}
