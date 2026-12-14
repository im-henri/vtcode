//! One private display per remote launch and workspace. Its independent
//! supervisor reaps Xvfb even after the SSH transport has gone away.
use super::*;
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File},
    os::{
        fd::{AsRawFd, FromRawFd},
        linux::net::SocketAddrExt,
        unix::{
            fs::{DirBuilderExt, MetadataExt},
            net::{SocketAddr, UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    time::Instant,
};
use x11rb::rust_connection::{DefaultStream, RustConnection};

const COOKIE: &[u8] = b"MIT-MAGIC-COOKIE-1";
const SESSION: &str = "VTCODE_GUI_SESSION";

fn directory(key: &str) -> io::Result<PathBuf> {
    if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("Invalid display session"));
    }
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let dir = PathBuf::from(format!("/tmp/vtcode-gui-{uid}-{key}"));
    match DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let st = fs::symlink_metadata(&dir)?;
    if !st.is_dir() || st.uid() != uid || st.mode() & 0o077 != 0 {
        return Err(io::Error::other("Unsafe display session directory"));
    }
    Ok(dir)
}
fn exclusive(path: PathBuf) -> io::Result<File> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    file.try_lock().map_err(|_| {
        io::Error::other("This display is already attached. Disconnect the other viewer first.")
    })?;
    Ok(file)
}

#[cfg(target_arch = "x86_64")]
fn runtime() -> io::Result<File> {
    // Executing from a sealed private memory file also works on noexec /tmp.
    const DATA: &[u8] = include_bytes!("../../vendor/xvfb/xvfb-21.1.24-1-x86_64-linux.zst");
    if format!("{:x}", Sha256::digest(DATA))
        != "3d37b304e32231532702f8173dd44287b31e5b03c474c9387820cf9e1e2a7003"
    {
        return Err(io::Error::other("Embedded display checksum mismatch"));
    }
    // SAFETY: constant NUL-terminated name, unique ownership of returned fd.
    let fd = unsafe {
        libc::memfd_create(
            c"vtcode-xvfb".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    zstd::stream::copy_decode(DATA, &mut file)?;
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    // SAFETY: the file is a live sealable memfd.
    if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}
#[cfg(not(target_arch = "x86_64"))]
fn runtime() -> io::Result<File> {
    Err(io::Error::other(
        "The embedded display requires x86-64 Linux",
    ))
}

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| io::Error::other("Unable to generate X authority"))?;
    Ok(bytes)
}
fn authority(path: &Path, number: u16) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = File::options()
        .write(true)
        .truncate(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(&u16::MAX.to_be_bytes())?;
    for field in [
        b"".as_slice(),
        number.to_string().as_bytes(),
        COOKIE,
        &random::<16>()?,
    ] {
        file.write_all(&(field.len() as u16).to_be_bytes())?;
        file.write_all(field)?;
    }
    Ok(())
}
fn x_socket(number: u16) -> io::Result<UnixStream> {
    let name = format!("/tmp/.X11-unix/X{number}");
    UnixStream::connect_addr(&SocketAddr::from_abstract_name(name.as_bytes())?)
        .or_else(|_| UnixStream::connect(name))
}
fn peer(stream: &UnixStream) -> io::Result<u32> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of_val(&cred) as libc::socklen_t;
    // SAFETY: valid peer socket, buffers sized for Linux SO_PEERCRED.
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut size,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(cred.pid as u32)
}
struct Server(std::process::Child);
impl Drop for Server {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            // SAFETY: our unreaped child cannot have its pid reused.
            unsafe {
                libc::kill(self.0.id() as i32, libc::SIGTERM);
            }
            for _ in 0..50 {
                if matches!(self.0.try_wait(), Ok(Some(_))) {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn start(dir: &Path) -> io::Result<(Server, u16, UnixStream)> {
    let file = runtime()?;
    for _ in 0..8 {
        // Explicit display + partial networking supports WSL's read-only
        // /tmp/.X11-unix. Xlib and x11rb use Linux abstract sockets there.
        let number = 100 + u16::from_be_bytes(random()?) % 30000;
        let auth = dir.join("authority");
        authority(&auth, number)?;
        let mut server = Server(
            Command::new(format!("/proc/self/fd/{}", file.as_raw_fd()))
                .arg(format!(":{number}"))
                .args(["-pn", "-nolisten", "tcp", "-auth"])
                .arg(auth)
                .args([
                    "-screen",
                    "0",
                    "3840x2160x24",
                    "-terminate",
                    "-extension",
                    "MIT-SCREEN-SAVER",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(File::create(dir.join("server.log"))?))
                .spawn()?,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(status) = server.0.try_wait()? {
                if x_socket(number).is_ok() {
                    break;
                }
                return Err(io::Error::other(format!(
                    "Xvfb exited with {status}. See {}/server.log",
                    dir.display()
                )));
            }
            if let Ok(socket) = x_socket(number)
                && peer(&socket)? == server.0.id()
            {
                // With -terminate, closing the readiness probe before the
                // first X client connects can take the entire display down.
                return Ok((server, number, socket));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    Err(io::Error::other("No free virtual display"))
}

fn bus_address(dir: &Path) -> String {
    format!("unix:path={}/bus", dir.display())
}

// Toolkit defaults for this private display. Applications can skip drawing
// intermediate frames altogether, and personal settings still take precedence.
const GTK_CONFIGS: [&str; 2] = ["gtk-3.0", "gtk-4.0"];

fn write_motion_defaults(config: &Path) -> io::Result<()> {
    for version in GTK_CONFIGS {
        let gtk = config.join(version);
        fs::create_dir_all(&gtk)?;
        fs::write(
            gtk.join("settings.ini"),
            "[Settings]\ngtk-enable-animations=false\n",
        )?;
    }
    fs::write(
        config.join("kdeglobals"),
        "[KDE]\nAnimationDurationFactor=0\n",
    )
}

// A desktop session bus can send file choosers to a different display.
// Let apps on this display talk to each other without importing the login
// desktop's service activation directories. An auto-started portal can also
// keep Xvfb alive after the last application and viewer close.
fn start_bus(dir: &Path) -> io::Result<Server> {
    let socket = dir.join("bus");
    let _ = fs::remove_file(&socket);
    let config = dir.join("bus.conf");
    // The address contains only a fixed prefix, uid and hexadecimal session id.
    fs::write(
        &config,
        format!(
            r#"<busconfig>
  <type>session</type>
  <listen>{}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*"/>
    <allow receive_sender="*"/>
    <allow own="*"/>
  </policy>
</busconfig>"#,
            bus_address(dir)
        ),
    )?;
    let mut command = Command::new("dbus-daemon");
    command
        .arg("--nofork")
        .arg(format!("--config-file={}", config.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    // SAFETY: prctl takes only scalar arguments. Do not leave a session bus
    // running if the display supervisor is killed without running Drop.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut bus = Server(command.spawn()?);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Some(status) = bus.0.try_wait()? {
            return Err(io::Error::other(format!(
                "dbus-daemon exited with {status}"
            )));
        }
        if let Ok(stream) = UnixStream::connect(&socket)
            && peer(&stream)? == bus.0.id()
        {
            return Ok(bus);
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err(io::Error::other(
        "Timed out starting the private session bus",
    ))
}

pub(super) fn host(key: &str) -> io::Result<()> {
    let dir = directory(key)?;
    let _lock = exclusive(dir.join("host.lock"))?;
    let socket = dir.join("control");
    let _ = fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;
    listener.set_nonblocking(true)?;
    let (mut child, number, probe) = start(&dir)?;
    let config = dir.join("config");
    if let Err(e) = write_motion_defaults(&config) {
        eprintln!("Could not set reduced motion defaults: {e}");
    }
    let bus = start_bus(&dir)
        .map_err(|e| eprintln!("Private session bus unavailable: {e}"))
        .ok();
    let until = Instant::now() + Duration::from_secs(45);
    let mut startup_probe = Some(probe);
    while child.0.try_wait()?.is_none() && (startup_probe.is_none() || Instant::now() < until) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_read_timeout(Some(Duration::from_secs(1)))?;
                let mut cmd = [0];
                if stream.read_exact(&mut cmd).is_ok() {
                    if cmd == *b"X" {
                        break;
                    }
                    if cmd == *b"?" {
                        let _ = stream.write_all(&number.to_be_bytes());
                        let _ = stream.write_all(&child.0.id().to_be_bytes());
                    }
                    if cmd == *b"!" {
                        startup_probe = None;
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                // Wake immediately for a shell, reconnect or stop request.
                // The timeout is only for reaping Xvfb after its last client.
                let mut fd = libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: the listener outlives poll and fd is one writable entry.
                if unsafe { libc::poll(&mut fd, 1, 1000) } < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
    drop(bus);
    drop(child);
    for version in GTK_CONFIGS {
        let gtk = config.join(version);
        let _ = fs::remove_file(gtk.join("settings.ini"));
        let _ = fs::remove_dir(gtk);
    }
    let _ = fs::remove_file(config.join("kdeglobals"));
    let _ = fs::remove_dir(config);
    let _ = fs::remove_file(dir.join("bus"));
    let _ = fs::remove_file(dir.join("bus.conf"));
    let _ = fs::remove_file(socket);
    let _ = fs::remove_file(dir.join("authority"));
    Ok(())
}
fn control(dir: &Path, code: u8) -> io::Result<UnixStream> {
    let mut stream = UnixStream::connect(dir.join("control"))?;
    stream.set_read_timeout(Some(Duration::from_secs(7)))?;
    stream.write_all(&[code])?;
    Ok(stream)
}
fn query(dir: &Path) -> io::Result<(u16, u32)> {
    let mut buf = [0; 6];
    control(dir, b'?')?.read_exact(&mut buf)?;
    Ok((
        u16::from_be_bytes([buf[0], buf[1]]),
        u32::from_be_bytes(buf[2..].try_into().unwrap()),
    ))
}

pub(super) fn connect(key: &str) -> io::Result<(RustConnection, File)> {
    let dir = directory(key)?;
    let lock = exclusive(dir.join("viewer.lock"))?;
    let (number, pid) = if let Ok(state) = query(&dir) {
        state
    } else {
        let mut cmd = Command::new("/proc/self/exe");
        cmd.args(["--gui-host", key])
            .current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(File::create(dir.join("host.log"))?));
        // SAFETY: setsid is async-signal-safe. Keep the display alive when
        // the connection's process group or controlling PTY goes away.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let mut child = cmd.spawn()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(info) = query(&dir) {
                thread::spawn(move || {
                    let _ = child.wait();
                });
                break info;
            }
            if child.try_wait()?.is_some() || Instant::now() >= deadline {
                return Err(io::Error::other(format!(
                    "Cannot start Xvfb. See {}/host.log",
                    dir.display()
                )));
            }
            thread::sleep(Duration::from_millis(40));
        }
    };
    let stream = x_socket(number)?;
    if peer(&stream)? != pid {
        return Err(io::Error::other("Unexpected X server owner"));
    }
    let auth = fs::read(dir.join("authority"))?;
    let cookie = auth
        .get(auth.len().saturating_sub(16)..)
        .filter(|c| c.len() == 16)
        .ok_or_else(|| io::Error::other("Missing X authority"))?;
    let (stream, _) = DefaultStream::from_unix_stream(stream)?;
    let connection = RustConnection::connect_to_stream_with_auth_info(
        stream,
        0,
        COOKIE.to_vec(),
        cookie.to_vec(),
    )
    .map_err(describe)?;
    control(&dir, b'!')?;
    Ok((connection, lock))
}

pub(super) fn shell(key: &str) -> io::Result<()> {
    let dir = directory(key)?;
    let (number, pid) = query(&dir)?;
    if peer(&x_socket(number)?)? != pid {
        return Err(io::Error::other("Display has ended"));
    }
    let program = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let integration =
        crate::terminal_shell::Integration::prepare(&program, &[]).unwrap_or_default();
    let mut command = Command::new(&program);
    let config = dir.join("config");
    if config.is_dir() {
        let mut dirs = std::env::var_os("XDG_CONFIG_DIRS")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/etc/xdg".into());
        if !std::env::split_paths(&dirs).any(|p| p == config) {
            dirs.push(":");
            dirs.push(config);
        }
        command.env("XDG_CONFIG_DIRS", dirs);
    }
    Err(command
        .args(integration.args)
        .envs(integration.env)
        .env("DISPLAY", format!(":{number}"))
        .env("XAUTHORITY", dir.join("authority"))
        // Even when dbus-daemon is absent, give toolkits an explicit private
        // address. Unsetting it lets them rediscover the login desktop's bus.
        .env("DBUS_SESSION_BUS_ADDRESS", bus_address(&dir))
        .env_remove("DBUS_SESSION_BUS_PID")
        .env_remove("DBUS_SESSION_BUS_WINDOWID")
        .env_remove("DBUS_STARTER_ADDRESS")
        .env_remove("DBUS_STARTER_BUS_TYPE")
        .env_remove("GTK_USE_PORTAL")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env("XDG_SESSION_TYPE", "x11")
        .env("GDK_BACKEND", "x11")
        .env("QT_QPA_PLATFORM", "xcb")
        .env("VTCODE_GUI_EXE", std::env::current_exe()?)
        .env(SESSION, key)
        .exec())
}
pub(super) fn stop() -> io::Result<()> {
    let key = std::env::var(SESSION)
        .map_err(|_| io::Error::other("Run this inside a VTCode remote GUI terminal"))?;
    control(&directory(&key)?, b'X')?;
    println!("Ending the remote display and its applications.");
    Ok(())
}
