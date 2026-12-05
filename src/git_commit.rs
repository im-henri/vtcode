//! Run commit hooks on the repository host. Keeping ref publication separate
//! lets Amend recheck and lock the exact branch and commit the user reviewed.
use git2::{Repository, Signature};
use std::{ffi::OsStr, io::Write, path::Path};

enum Runner {
    Git,
    Traditional,
    NoGit,
}

pub(crate) struct Hooks<'a> {
    repo: &'a Repository,
    author: Signature<'a>,
    runner: Runner,
}

// A plain repository can still use the bundled Git library on a host without
// a Git executable. Require Git whenever it may need to dispatch a hook.
fn hooks_configured(repo: &Repository) -> Result<bool, String> {
    let config = repo.config().map_err(|error| error.to_string())?;
    if config
        .get_bool("extensions.worktreeConfig")
        .unwrap_or(false)
        || config
            .entries(Some(r"^hook\..*\.event$"))
            .map_err(|error| error.to_string())?
            .next()
            .is_some()
        || std::env::var_os("GIT_CONFIG_PARAMETERS").is_some()
        || std::env::var_os("GIT_CONFIG_COUNT").is_some()
    {
        return Ok(true);
    }
    let directory = match config.get_path("core.hooksPath") {
        Ok(path) => repo.workdir().ok_or("Missing Git worktree")?.join(path),
        Err(error) if error.code() == git2::ErrorCode::NotFound => repo.commondir().join("hooks"),
        Err(error) => return Err(error.to_string()),
    };
    for name in [
        "pre-commit",
        "prepare-commit-msg",
        "commit-msg",
        "post-commit",
        "post-rewrite",
    ] {
        match std::fs::metadata(directory.join(name)) {
            Ok(metadata) if metadata.is_file() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if metadata.permissions().mode() & 0o111 == 0 {
                        continue;
                    }
                }
                return Ok(true);
            }
            Err(error)
                if !matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Err(error.to_string());
            }
            _ => {}
        }
    }
    Ok(false)
}

fn git_command(repo: &Repository) -> Result<std::process::Command, String> {
    let command = crate::git_repositories::git_command_for(repo)?;
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        let mut command = command;
        command.creation_flags(0x08000000);
        command
    };
    Ok(command)
}

impl<'a> Hooks<'a> {
    pub(crate) fn new(repo: &'a Repository, author: Signature<'a>) -> Result<Self, String> {
        let mut command = git_command(repo)?;
        let probe = command.args(["hook", "run", "-h"]).output();
        let runner = match probe {
            Ok(output)
                if [&output.stdout, &output.stderr]
                    .iter()
                    .any(|text| memchr::memmem::find(text, b"--to-stdin").is_some()) =>
            {
                Runner::Git
            }
            Ok(_) => Runner::Traditional,
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound && !hooks_configured(repo)? =>
            {
                Runner::NoGit
            }
            Err(error) => return Err(format!("Could not run Git to check commit hooks: {error}")),
        };
        Ok(Self {
            repo,
            author,
            runner,
        })
    }

    fn run(&self, name: &str, args: &[&OsStr], input: Option<&Path>) -> Result<(), String> {
        let mut command = git_command(self.repo)?;
        match self.runner {
            Runner::Git => {
                command.args(["hook", "run", "--ignore-missing"]);
                if let Some(input) = input {
                    command.arg("--to-stdin").arg(input);
                }
                command.arg(name);
                if !args.is_empty() {
                    command.arg("--").args(args);
                }
            }
            Runner::Traditional => {
                // Older Git versions support filesystem hooks only. Let Git
                // resolve hooksPath and use its shell (also on Git for Windows).
                // All hook names and paths are positional arguments.
                const ALIAS: &str = r#"alias.vtcode-hook=!f() { hook=$(git rev-parse --git-path "hooks/$1") || exit; shift; if test -x "$hook"; then exec "$hook" "$@"; fi; }; f"#;
                command.args(["-c", ALIAS, "vtcode-hook", name]).args(args);
                if let Some(input) = input {
                    command.stdin(std::fs::File::open(input).map_err(|error| error.to_string())?);
                }
            }
            Runner::NoGit => return Ok(()),
        }
        let time = self.author.when();
        let minutes = time.offset_minutes();
        let date = format!(
            "@{} {}{:02}{:02}",
            time.seconds(),
            if minutes < 0 { '-' } else { '+' },
            minutes.unsigned_abs() / 60,
            minutes.unsigned_abs() % 60
        );
        command
            .env("GIT_EDITOR", ":")
            .env("GIT_AUTHOR_NAME", self.author.name().unwrap_or_default())
            .env("GIT_AUTHOR_EMAIL", self.author.email().unwrap_or_default())
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_INDEX_FILE", self.repo.path().join("index"))
            .env("GIT_TERMINAL_PROMPT", "0");
        let output = command
            .output()
            .map_err(|error| format!("Could not run {name} hook: {error}"))?;
        if output.status.success() {
            return Ok(());
        }
        let details = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
        let details = details.trim();
        if details.is_empty() {
            Err(format!("{name} hook failed ({})", output.status))
        } else {
            Err(format!(
                "{name}: {}",
                details.chars().take(6000).collect::<String>()
            ))
        }
    }

    pub(crate) fn prepare(&self, draft: &[u8], reuse_head: bool) -> Result<Vec<u8>, String> {
        self.run("pre-commit", &[], None)?;
        // A separate file per submission keeps simultaneous editor instances
        // from overwriting one another's hook input.
        let mut file = tempfile::Builder::new()
            .prefix("COMMIT_EDITMSG-")
            .tempfile_in(self.repo.path())
            .map_err(|error| error.to_string())?;
        file.write_all(draft).map_err(|error| error.to_string())?;
        let file = file.into_temp_path();
        let path = file.as_os_str();
        if reuse_head {
            self.run(
                "prepare-commit-msg",
                &[path, OsStr::new("commit"), OsStr::new("HEAD")],
                None,
            )?;
        } else {
            self.run("prepare-commit-msg", &[path, OsStr::new("message")], None)?;
        }
        self.run("commit-msg", &[path], None)?;
        // Hooks can replace the file by rename, so reopen it by path.
        let message = std::fs::read(path).map_err(|error| error.to_string())?;
        if message.contains(&0) {
            return Err("Remove NUL characters from the commit message.".into());
        }
        if message.is_empty() && !draft.is_empty() {
            return Err("The commit hook left an empty commit message.".into());
        }
        Ok(message)
    }

    pub(crate) fn finish(&self, outcome: &mut String, rewrite: Option<(git2::Oid, git2::Oid)>) {
        // Notification hooks run after publication. Report their diagnostics
        // while keeping the successful outcome and its UI refresh.
        let mut report = |result: Result<(), String>| {
            if let Err(error) = result {
                outcome.push('\n');
                outcome.push_str(&error);
            }
        };
        report(self.run("post-commit", &[], None));
        if let Some((old, new)) = rewrite {
            let notify = || -> Result<(), String> {
                let mut input =
                    tempfile::NamedTempFile::new().map_err(|error| error.to_string())?;
                writeln!(input, "{old} {new}").map_err(|error| error.to_string())?;
                self.run("post-rewrite", &[OsStr::new("amend")], Some(input.path()))
            };
            report(notify());
        }
    }
}
