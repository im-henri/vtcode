//! The Wasm guest stays on the client. Resolve source lists on their native
//! host (including absolute entries) and transfer only bounded text batches.
use super::*;
use crate::{
    background::CancellationToken,
    lsp::wasm::{
        Choice, MAX_INDEX, MAX_SOURCE,
        projects::{self, Project},
    },
};

const BATCH: usize = 512;

#[cfg(test)]
#[path = "remote_language_tests.rs"]
mod tests;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Query {
    Choices {
        file: RemotePath,
        patterns: Vec<String>,
    },
    Folder {
        dir: RemotePath,
        patterns: Vec<String>,
    },
    List {
        list: RemotePath,
        file: Option<RemotePath>,
        independent: bool,
        patterns: Vec<String>,
    },
    Read {
        paths: Vec<RemotePath>,
        patterns: Vec<String>,
        budget: usize,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Catalog {
    paths: Vec<RemotePath>,
    skipped: usize,
    limited: bool,
    relocated: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Source {
    Text(String),
    Missing,
    Skipped,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Reply {
    Choices(Vec<(RemotePath, bool)>),
    Catalog(Option<Catalog>),
    Sources(Vec<Source>),
}

fn relative(path: &RemotePath, root: &Path) -> io::Result<PathBuf> {
    if path.is_absolute() {
        return Err(io::Error::other(
            "Language sources must be inside the workspace",
        ));
    }
    path.resolve(root)
}

pub(super) fn execute(root: &Path, query: Query, cancel: &CancellationToken) -> io::Result<Reply> {
    let check = || {
        if cancel.is_cancelled() {
            Err(io::Error::from(io::ErrorKind::Interrupted))
        } else {
            Ok(())
        }
    };
    check()?;
    let project = match query {
        Query::Choices { file, patterns } => {
            let mut options = Vec::new();
            for choice in projects::choices(root, &relative(&file, root)?, &patterns) {
                options.push((
                    git::from_native(choice.path(), root)?,
                    matches!(choice, Choice::List(_)),
                ));
            }
            return Ok(Reply::Choices(options));
        }
        Query::Folder { dir, patterns } => {
            projects::scan_folder(root, &relative(&dir, root)?, &patterns, cancel)
        }
        Query::List {
            list,
            file,
            independent,
            patterns,
        } => {
            let file = file.as_ref().map(|p| relative(p, root)).transpose()?;
            Project::read(
                root,
                file.as_deref(),
                &relative(&list, root)?,
                &patterns,
                independent,
            )
        }
        Query::Read {
            paths,
            patterns,
            budget,
        } => {
            if paths.len() > BATCH {
                return Err(io::Error::other("Too many language source paths"));
            }
            let mut remaining = budget.min(MAX_INDEX);
            let mut files = Vec::new();
            let mut checks = projects::SourceChecks::default();
            for path in paths {
                check()?;
                let path = relative(&path, root)?;
                let read =
                    projects::read_source_with(root, &path, &patterns, remaining, &mut checks);
                let source = if let Some(text) = read {
                    // Even worst-case JSON escaping must fit a single frame.
                    // Leave a file that would straddle pages for the next call.
                    if budget.min(MAX_INDEX) - remaining + text.len() > MAX_SOURCE {
                        break;
                    }
                    remaining -= text.len();
                    Source::Text(text)
                } else if projects::allowed_path(root, &path)
                    && projects::source_name_allowed(&path)
                    && path.exists()
                {
                    Source::Skipped
                } else {
                    Source::Missing
                };
                files.push(source);
            }
            return Ok(Reply::Sources(files));
        }
    };
    check()?;
    let Some(project) = project else {
        return Ok(Reply::Catalog(None));
    };
    let mut catalog = Catalog {
        paths: Vec::with_capacity(project.paths.len()),
        skipped: project.skipped,
        limited: project.limited,
        relocated: project.relocated,
    };
    let mut bytes = 0;
    for path in project.paths {
        let path = git::from_native(&path, root)?;
        bytes += path.0.len();
        if bytes > MAX_PAYLOAD_BYTES / 4 {
            catalog.limited = true;
            break;
        }
        catalog.paths.push(path);
    }
    Ok(Reply::Catalog(Some(catalog)))
}

impl workspace::Workspace {
    fn language_query(&self, query: Query, cancel: &CancellationToken) -> io::Result<Reply> {
        match self
            .client
            .call_cancellable(super::Command::Language(query), cancel)?
        {
            super::Reply::Language(reply) => Ok(reply),
            _ => Err(io::Error::other("Invalid language source response")),
        }
    }

    pub(crate) fn language_choices(
        &self,
        file: &Path,
        patterns: &[String],
        cancel: &CancellationToken,
    ) -> io::Result<Vec<Choice>> {
        let Reply::Choices(options) = self.language_query(
            Query::Choices {
                file: self.remote_path(file)?,
                patterns: patterns.to_vec(),
            },
            cancel,
        )?
        else {
            return Err(io::Error::other("Missing language source choices"));
        };
        Ok(options
            .into_iter()
            .map(|(path, list)| {
                let key = self.view_key(&path);
                if list {
                    Choice::List(key)
                } else {
                    Choice::Folder(key)
                }
            })
            .collect())
    }

    pub(crate) fn language_project(
        &self,
        choice: Choice,
        file: Option<&Path>,
        patterns: &[String],
        independent: bool,
        cancel: &CancellationToken,
    ) -> io::Result<Option<Project>> {
        let path = self.remote_path(choice.path())?;
        if path.is_absolute() {
            return Ok(None);
        }
        let query = match &choice {
            Choice::Folder(_) => Query::Folder {
                dir: path,
                patterns: patterns.to_vec(),
            },
            Choice::List(_) => Query::List {
                list: path,
                file: file.map(|p| self.remote_path(p)).transpose()?,
                independent,
                patterns: patterns.to_vec(),
            },
        };
        let Reply::Catalog(catalog) = self.language_query(query, cancel)? else {
            return Err(io::Error::other("Missing language source catalog"));
        };
        Ok(catalog.map(|catalog| {
            let paths: Vec<_> = catalog.paths.iter().map(|p| self.view_key(p)).collect();
            let mut members = std::collections::HashSet::new();
            if matches!(choice, Choice::List(_)) {
                members.extend(
                    paths
                        .iter()
                        .filter_map(|path| url::Url::from_file_path(path).ok())
                        .map(String::from),
                );
            }
            Project {
                choice,
                paths,
                members: std::sync::Arc::new(members),
                skipped: catalog.skipped,
                limited: catalog.limited,
                relocated: catalog.relocated,
            }
        }))
    }

    pub(crate) fn language_sources<'a>(
        &self,
        paths: impl Iterator<Item = &'a Path>,
        patterns: &[String],
        budget: usize,
        cancel: &CancellationToken,
    ) -> io::Result<Vec<Source>> {
        let paths = paths
            .take(BATCH)
            .map(|p| self.remote_path(p))
            .collect::<io::Result<Vec<_>>>()?;
        let count = paths.len();
        let Reply::Sources(sources) = self.language_query(
            Query::Read {
                paths,
                patterns: patterns.to_vec(),
                budget,
            },
            cancel,
        )?
        else {
            return Err(io::Error::other("Missing language sources"));
        };
        if sources.is_empty() || sources.len() > count {
            return Err(io::Error::other("Invalid language source batch"));
        }
        Ok(sources)
    }
}
