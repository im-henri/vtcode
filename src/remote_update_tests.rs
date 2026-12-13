use super::*;
use crate::{background::UiWake, update::manifest};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

fn release_with(targets: &[&str]) -> Release {
    let mut release = manifest::tests::release("9.0.0", targets[0]);
    for target in &targets[1..] {
        let package = manifest::tests::release("9.0.0", target).packages[*target].clone();
        release.packages.insert((*target).into(), package);
    }
    release
}

#[test]
fn older_and_unreported_versions_are_offered_but_not_newer_ones() {
    assert!(is_older("0.0.1"));
    assert!(is_older(""));
    assert!(!is_older(install::VERSION));
    assert!(!is_older("999.0.0"));
    // Something unreadable is not a reason to replace a server's VTCode.
    assert!(!is_older("custom build"));
}

#[test]
fn the_server_target_wins_and_otherwise_its_glibc_picks_the_newest_baseline() {
    let gnu = |baseline: &str| format!("x86_64-unknown-linux-gnu-glibc-{baseline}");
    let release = release_with(&[
        &gnu("2.17"),
        &gnu("2.28"),
        &gnu("2.39"),
        "x86_64-pc-windows-msvc",
    ]);

    let reported = Facts::parse(
        &format!("vtcode-self-test 0.10.2 {}", gnu("2.17")),
        "Linux x86_64/glibc 2.40",
    );
    assert_eq!(reported.version, "0.10.2");
    assert_eq!(reported.package(&release).unwrap().0, gnu("2.17"));

    let older = Facts::parse("", "Linux x86_64/glibc 2.35");
    assert_eq!(older.version, "");
    assert_eq!(older.package(&release).unwrap().0, gnu("2.28"));
    let newest = Facts::parse("", "Linux x86_64/glibc 2.39");
    assert_eq!(newest.package(&release).unwrap().0, gnu("2.39"));

    for (self_test, system) in [
        ("", "Linux x86_64/glibc 2.12"),
        ("", "Linux aarch64/glibc 2.39"),
        ("", "Linux x86_64/"),
        ("", "Darwin x86_64/"),
        (
            "vtcode-self-test 0.10.2 riscv64-unknown-linux-gnu",
            "Linux riscv64/glibc 2.39",
        ),
    ] {
        let facts = Facts::parse(self_test, system);
        let error = facts.package(&release).unwrap_err();
        assert!(error.contains("has no download"), "{error}");
    }
}

#[test]
fn the_linux_archive_fits_compatible_servers_with_or_without_a_legacy_target() {
    let release = release_with(&[install::LINUX_PACKAGE_TARGET, "x86_64-pc-windows-msvc"]);
    for system in ["Linux x86_64/glibc 2.28", "Linux x86_64/glibc 2.43"] {
        for reported in [
            "",
            "vtcode-self-test 0.10.2 x86_64-unknown-linux-gnu-glibc-2.28",
            "vtcode-self-test 0.10.2 x86_64-unknown-linux-gnu-glibc-2.43",
        ] {
            let facts = Facts::parse(reported, system);
            assert_eq!(
                facts.package(&release).unwrap().0,
                install::LINUX_PACKAGE_TARGET
            );
        }
    }
    for system in [
        "Linux x86_64/glibc 2.27",
        "Linux aarch64/glibc 2.43",
        "Linux x86_64/musl",
    ] {
        assert!(Facts::parse("", system).package(&release).is_err());
    }
}

#[test]
fn the_announced_length_matches_the_base64_lines_sent() {
    for size in (0..400).chain([57 * 1024, 57 * 1024 + 1, 1_000_003]) {
        let data = vec![7u8; size];
        let mut text = String::new();
        for line in data.chunks(LINE_BYTES) {
            STANDARD.encode_string(line, &mut text);
            text.push('\n');
        }
        assert_eq!(encoded_len(size as u64), text.len() as u64, "{size} bytes");
    }
}

#[test]
fn a_server_update_succeeds_only_when_the_server_catches_up() {
    let newer = format!("vtcode {}", install::VERSION);
    assert!(finish_remote_update("0", &newer).is_ok());
    assert!(finish_remote_update("0", "vtcode 999.0.0").is_ok());
    let failed = finish_remote_update("1", &newer).unwrap_err();
    assert!(failed.contains("exit status 1"), "{failed}");
    // The newest release can be older than an unreleased build here.
    let behind = finish_remote_update("0", "vtcode 0.0.1").unwrap_err();
    assert!(
        behind.contains("0.0.1") && behind.contains(install::VERSION),
        "{behind}"
    );
}

#[test]
fn install_over_takes_exactly_three_paths() {
    let parse = |args: &[&str]| crate::cli::parse(args.iter().map(OsString::from));
    use std::ffi::OsString;
    assert_eq!(
        parse(&["--install-over", "/opt/vtcode", "m", "a"]),
        Ok(crate::cli::Command::InstallOver {
            executable: "/opt/vtcode".into(),
            manifest: "m".into(),
            archive: "a".into(),
        })
    );
    assert!(parse(&["--install-over", "/opt/vtcode", "m"]).is_err());
    assert!(parse(&["--install-over", "/opt/vtcode", "m", "a", "b"]).is_err());
}

#[test]
fn scripts_run_through_the_startup_shell_but_not_the_scheduler() {
    let launch = Launch::with_startup(
        "ssh".into(),
        vec!["host".into(), "unused".into()],
        RemoteStartup {
            folder: "/work".into(),
            install_dir: "~/VT Code".into(),
            launch_prefix: "submitcmd --queue dev".into(),
            shell: "bash -lc".into(),
            ..Default::default()
        },
    );
    let hello = Hello {
        version: 0,
        app_version: "0.1.0".into(),
        root: "/".into(),
        root_uri: "file:///".into(),
        session: 1,
        git_file_stats: false,
        git_untracked_folders: false,
        git_sources_limit: false,
        default_root: false,
    };
    let server = Server::new("dev".into(), launch, &hello);
    assert_eq!(server.executable_word(), "\"$HOME\"/'VT Code/vtcode'");
    let command = server.command("echo hi").unwrap();
    assert!(command.starts_with("bash -lc "), "{command}");
    assert!(!command.contains("submitcmd"), "{command}");
    assert_eq!(server.host(), "host");
}

/// Git for Windows provides these on Windows; Linux and macOS have them.
fn has_posix_tools() -> bool {
    ["sh", "base64", "tar", "head"].iter().all(|tool| {
        std::process::Command::new(tool)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
    }) && ["sha256sum", "shasum"].iter().any(|tool| {
        std::process::Command::new(tool)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
    })
}

/// A path the POSIX shell understands, also on Windows.
fn shell_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// A server whose SSH command is the local shell.
fn local_server(executable: &Path) -> Server {
    Server {
        name: "local".into(),
        launch: Launch::new("sh".into(), vec!["-c".into(), "unused".into()]),
        executable: shell_path(executable),
        version: "0.0.1".into(),
    }
}

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn wait(script: &Script) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        while script.take_output().is_some() {}
        if let Some(result) = script.poll_result() {
            return result;
        }
        assert!(Instant::now() < deadline, "{}", script.log());
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_update_script_reports_the_exit_status_and_the_new_version() {
    if !has_posix_tools() {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let executable = folder.path().join("vtcode");
    write_script(
        &executable,
        "case \"$1\" in\n\
         --update) echo 'Updated VTCode'; exit 0 ;;\n\
         --version) echo 'vtcode 999.1.0' ;;\n\
         --update-self-test) echo 'vtcode-self-test 0.0.1 test-target' ;;\n\
         esac\n",
    );
    let server = local_server(&executable);
    let facts = Arc::new(Mutex::new(None));
    let script = server
        .start_update(Size::new(80, 24), UiWake::default(), facts.clone())
        .unwrap();
    assert_eq!(
        wait(&script),
        Ok("The server now has VTCode 999.1.0.".into())
    );
    // Kept in case the release must be sent after all.
    let found = facts.lock().unwrap().clone().unwrap();
    assert_eq!(found.target.as_deref(), Some("test-target"));
    assert_eq!(found.version, "0.0.1");

    write_script(&executable, "echo 'no network' >&2; exit 3\n");
    let script = server
        .start_update(Size::new(80, 24), UiWake::default(), Arc::default())
        .unwrap();
    let error = wait(&script).unwrap_err();
    assert!(error.contains("exit status 3"), "{error}");
}

use ratatui::layout::Size;

/// Use a Unix PTY like the one on the remote host. The Windows SSH test
/// below exercises the file-backed transport against a real Unix shell.
#[cfg(unix)]
#[test]
fn a_release_crosses_the_ssh_terminal_intact_and_the_new_build_installs_it() {
    if !has_posix_tools() {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let out = folder.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let executable = folder.path().join("vtcode");
    write_script(
        &executable,
        "[ \"$1\" = --update-self-test ] && echo 'vtcode-self-test 0.0.1 test-target'\n",
    );
    // The archive holds a "new build" that records how it was run. Random
    // bytes beside it check that every byte arrives.
    let root = "vtcode-9.0.0-test-target-portable";
    let staging = folder.path().join("staging");
    std::fs::create_dir_all(staging.join(root)).unwrap();
    write_script(
        &staging.join(root).join("vtcode"),
        &format!(
            "printf '%s\\n' \"$@\" > '{out}/args'\ncp \"$3\" '{out}/m'\ncp \"$4\" '{out}/a'\necho 'Installed over'\n",
            out = shell_path(&out)
        ),
    );
    let mut noise = vec![0u8; 300_000];
    let mut state = 0x2545_f491_4f6c_dd1du64;
    for byte in &mut noise {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *byte = state as u8;
    }
    std::fs::write(staging.join(root).join("noise"), &noise).unwrap();
    let archive = folder.path().join("release.tar.gz");
    let status = std::process::Command::new("tar")
        .current_dir(&staging)
        .args(["-czf", "../release.tar.gz", root])
        .status()
        .unwrap();
    assert!(status.success());
    let bytes = std::fs::read(&archive).unwrap();
    let sha256 = crate::update::source::hash(&mut bytes.as_slice()).unwrap();
    let signed = b"{\"signed\": \"release information\"}\n".to_vec();

    let server = local_server(&executable);
    let command = server
        .command(&upload_script(&server.executable_word()))
        .unwrap();
    let shipment_archive = archive.clone();
    let shipment_signed = signed.clone();
    let shipment_sha = sha256.clone();
    let script = server
        .launch
        .with_remote_command(command)
        .start_script(Size::new(80, 24), UiWake::default(), move |io| {
            let (executable, facts) = read_facts(io)?;
            assert!(executable.ends_with("/vtcode"));
            assert_eq!(facts.target.as_deref(), Some("test-target"));
            io.expect("READY")?;
            let shipment = Shipment {
                archive: &shipment_archive,
                size: bytes.len() as u64,
                sha256: &shipment_sha,
                root,
                signed: &shipment_signed,
            };
            let mut last = 0;
            transfer(io, &shipment, &mut |percent| last = percent)?;
            assert_eq!(last, 100);
            Ok(io.expect("DONE")?)
        })
        .unwrap();
    assert_eq!(wait(&script), Ok("0".into()), "{}", script.log());
    let args = std::fs::read_to_string(out.join("args")).unwrap();
    let args: Vec<_> = args.lines().collect();
    assert_eq!(args[0], "--install-over");
    assert!(args[1].ends_with("/vtcode"), "{args:?}");
    assert_eq!(std::fs::read(out.join("m")).unwrap(), signed);
    assert_eq!(
        std::fs::read(out.join("a")).unwrap(),
        std::fs::read(&archive).unwrap()
    );
}

/// Deliver the header, manifest and archive in a single PTY write. A
/// buffered shell read used to consume archive bytes before `head` ran.
#[cfg(unix)]
#[test]
fn a_damaged_release_is_never_run() {
    if !has_posix_tools() {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let executable = folder.path().join("vtcode");
    write_script(&executable, "");
    let archive = folder.path().join("release.tar.gz");
    std::fs::write(&archive, b"not the signed archive").unwrap();
    let server = local_server(&executable);
    let command = server
        .command(&upload_script(&server.executable_word()))
        .unwrap();
    let script = server
        .launch
        .with_remote_command(command)
        .start_script(Size::new(80, 24), UiWake::default(), move |io| {
            read_facts(io)?;
            io.expect("READY")?;
            let shipment = Shipment {
                archive: &archive,
                size: 22,
                sha256: &"0".repeat(64),
                root: "root",
                signed: b"{}",
            };
            let mut payload = Vec::new();
            encode(
                &shipment,
                &mut |data| {
                    payload.extend_from_slice(data);
                    Ok(())
                },
                &mut |_| {},
            )?;
            io.write(&payload)?;
            Ok(io.expect("DONE")?)
        })
        .unwrap();
    assert_eq!(wait(&script), Ok("1".into()), "{}", script.log());
}

/// The Windows route through a real `ssh.exe`, which reads the release from
/// a file. Needs a test server: set VT_SSH_TEST to "KEY PORT USER@HOST".
#[cfg(windows)]
#[test]
#[ignore = "Needs an SSH test server; see VT_SSH_TEST"]
fn windows_sends_the_release_as_ssh_input() {
    let Ok(server) = std::env::var("VT_SSH_TEST") else {
        return;
    };
    // Git's ssh would write a file called NUL; keep host keys in the test.
    let folder = tempfile::tempdir().unwrap();
    let known_hosts = format!(
        "UserKnownHostsFile={}",
        folder.path().join("known_hosts").display()
    );
    let [key, port, host]: [&str; 3] = server.split(' ').collect::<Vec<_>>().try_into().unwrap();
    let launch = Launch::new(
        "ssh".into(),
        [
            "-e",
            "none",
            "-tt",
            "-p",
            port,
            "-i",
            key,
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            &known_hosts,
            host,
            "unused",
        ]
        .map(Into::into)
        .to_vec(),
    );
    // A fake old VTCode on the server and a fake new build in the release.
    let remote = "/tmp/vtcode-upload-test";
    let setup = format!(
        "rm -rf {remote}; mkdir -p {remote}/out; printf '#!/bin/sh\\n' > {remote}/vtcode; chmod +x {remote}/vtcode"
    );
    assert!(
        std::process::Command::new("ssh")
            .args([
                "-p",
                port,
                "-i",
                key,
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                &known_hosts,
                host,
                &setup
            ])
            .status()
            .unwrap()
            .success()
    );
    let root = "vtcode-9.0.0-test-target-portable";
    let staging = folder.path().join("staging");
    std::fs::create_dir_all(staging.join(root)).unwrap();
    std::fs::write(
        staging.join(root).join("vtcode"),
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {remote}/out/args\ncp \"$4\" {remote}/out/a\n"),
    )
    .unwrap();
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let noise: Vec<u8> = (0..30_000_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect();
    std::fs::write(staging.join(root).join("noise"), &noise).unwrap();
    assert!(
        std::process::Command::new("sh")
            .current_dir(&staging)
            // Git's GNU tar; Windows' own tar cannot set the mode.
            .args([
                "-c",
                &format!("tar --mode=755 -czf ../release.tar.gz {root}")
            ])
            .status()
            .unwrap()
            .success()
    );
    let archive = folder.path().join("release.tar.gz");
    let bytes = std::fs::read(&archive).unwrap();
    let shipment = Shipment {
        archive: &archive,
        size: bytes.len() as u64,
        sha256: &crate::update::source::hash(&mut bytes.as_slice()).unwrap(),
        root,
        signed: b"{}",
    };
    let payload = folder.path().join("payload");
    let mut file = std::fs::File::create(&payload).unwrap();
    encode(
        &shipment,
        &mut |data| std::io::Write::write_all(&mut file, data).map_err(|e| e.to_string()),
        &mut |_| {},
    )
    .unwrap();
    drop(file);
    let server = Server {
        name: "test".into(),
        launch,
        executable: format!("{remote}/vtcode"),
        version: "0.0.1".into(),
    };
    let command = server
        .command(&upload_script(&server.executable_word()))
        .unwrap();
    let started = Instant::now();
    let script = server
        .launch
        .with_remote_command(command)
        .with_stdin_file(payload)
        .start_script(Size::new(80, 24), UiWake::default(), |io| {
            read_facts(io)?;
            io.expect("READY")?;
            io.expect("DONE")
        })
        .unwrap();
    assert_eq!(wait(&script), Ok("0".into()), "{}", script.log());
    eprintln!(
        "SENT {} bytes in {:.1}s",
        bytes.len(),
        started.elapsed().as_secs_f64()
    );
    let output = std::process::Command::new("ssh")
        .args([
            "-p",
            port,
            "-i",
            key,
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            &known_hosts,
            host,
            &format!("sha256sum < {remote}/out/a; head -n 1 {remote}/out/args; rm -rf {remote}"),
        ])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.starts_with(shipment.sha256), "{text}");
    assert!(text.contains("--install-over"), "{text}");
}
