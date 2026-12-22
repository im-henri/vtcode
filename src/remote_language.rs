//! The Wasm guest stays on the client. Resolve source lists on their native
//! host (including absolute entries) and transfer only bounded text batches.
use super::*;
use crate::{
    background::CancellationToken,
    lsp::wasm::{
        Choice, MAX_INDEX, MAX_SOURCE,
        projects::{self, Project},
        related::{self, Answer, Ask, Found, Held, Root, Search, Seed, Stamp},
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
    /// The project, settings and sources that open files relate to.
    Related(Box<RelatedQuery>),
}

/// `related::Ask` with remote paths.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RelatedQuery {
    focus: Option<RemotePath>,
    seeds: Vec<(RemotePath, Vec<String>)>,
    starts: Vec<RemotePath>,
    search: Option<Search>,
    have: Vec<(RemotePath, Stamp, u32)>,
    have_settings: Vec<(RemotePath, Stamp)>,
    /// `true` marks a file list.
    picked: Vec<(RemotePath, bool)>,
    patterns: Vec<String>,
    list_patterns: Vec<String>,
    settings: Vec<String>,
    fresh: bool,
    budget: usize,
    patience: u32,
}

impl RelatedQuery {
    /// Whether this may read a whole project rather than one include chain.
    pub(super) fn searches(&self) -> bool {
        self.search.is_some()
    }
}

/// `related::Answer` with remote paths.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RelatedReply {
    scope: Option<u32>,
    choices: Vec<(RemotePath, bool)>,
    roots: Vec<(RemotePath, bool, Vec<RemotePath>)>,
    targets: Vec<RemotePath>,
    files: Vec<RelatedFile>,
    gone: Vec<RemotePath>,
    settings: Vec<(RemotePath, Stamp, String)>,
    matched: Vec<RemotePath>,
    more: bool,
    limited: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RelatedFile {
    path: RemotePath,
    root: u32,
    stamp: Stamp,
    text: Option<String>,
    links: Option<Vec<(String, u32)>>,
    links_hash: u32,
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
    Related(Box<RelatedReply>),
}

/// Answer a question about related sources on the host that has them.
fn execute_related(
    root: &Path,
    query: RelatedQuery,
    cancel: &CancellationToken,
) -> io::Result<RelatedReply> {
    let native = |path: &RemotePath| relative(path, root);
    let all = |paths: &[RemotePath]| paths.iter().map(native).collect::<io::Result<Vec<_>>>();
    let ask = Ask {
        focus: query.focus.as_ref().map(native).transpose()?,
        seeds: query
            .seeds
            .into_iter()
            .map(|(path, includes)| {
                Ok(Seed {
                    path: native(&path)?,
                    includes,
                })
            })
            .collect::<io::Result<_>>()?,
        starts: all(&query.starts)?,
        search: query.search,
        have: query
            .have
            .iter()
            .map(|(path, stamp, links)| {
                Ok((
                    native(path)?,
                    Held {
                        stamp: *stamp,
                        links: *links,
                    },
                ))
            })
            .collect::<io::Result<_>>()?,
        have_settings: query
            .have_settings
            .iter()
            .map(|(path, stamp)| Ok((native(path)?, *stamp)))
            .collect::<io::Result<_>>()?,
        picked: query
            .picked
            .iter()
            .map(|(path, list)| {
                let path = native(path)?;
                Ok(if *list {
                    Choice::List(path)
                } else {
                    Choice::Folder(path)
                })
            })
            .collect::<io::Result<_>>()?,
        patterns: query.patterns,
        list_patterns: query.list_patterns,
        settings: query.settings,
        fresh: query.fresh,
        // Even worst-case JSON escaping must fit a single frame.
        budget: query.budget.min(MAX_SOURCE / 2),
        patience: query.patience.min(60_000),
    };
    let answer = related::gather(root, &ask, cancel)
        .ok_or_else(|| io::Error::from(io::ErrorKind::Interrupted))?;
    let wire = |path: &Path| git::from_native(path, root);
    let wires = |paths: &[PathBuf]| {
        paths
            .iter()
            .map(|p| wire(p))
            .collect::<io::Result<Vec<_>>>()
    };
    Ok(RelatedReply {
        scope: answer.scope,
        choices: answer
            .choices
            .iter()
            .map(|c| Ok((wire(c.path())?, matches!(c, Choice::List(_)))))
            .collect::<io::Result<_>>()?,
        roots: answer
            .roots
            .iter()
            .map(|r| Ok((wire(&r.path)?, r.list, wires(&r.settings)?)))
            .collect::<io::Result<_>>()?,
        targets: wires(&answer.targets)?,
        gone: wires(&answer.gone)?,
        matched: wires(&answer.matched)?,
        settings: answer
            .settings
            .into_iter()
            .map(|(path, stamp, text)| Ok((wire(&path)?, stamp, text)))
            .collect::<io::Result<_>>()?,
        files: answer
            .files
            .into_iter()
            .map(|f| {
                Ok(RelatedFile {
                    path: wire(&f.path)?,
                    root: f.root,
                    stamp: f.stamp,
                    text: f.text,
                    links: f.links,
                    links_hash: f.links_hash,
                })
            })
            .collect::<io::Result<_>>()?,
        more: answer.more,
        limited: answer.limited,
    })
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
        Query::Related(query) => {
            return execute_related(root, *query, cancel).map(|r| Reply::Related(Box::new(r)));
        }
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
    /// Ask the host about related sources, in one round trip.
    pub(crate) fn language_related(
        &self,
        ask: &Ask,
        cancel: &CancellationToken,
    ) -> io::Result<Answer> {
        let path = |p: &PathBuf| self.remote_path(p);
        let choice = |c: &Choice| Ok((self.remote_path(c.path())?, matches!(c, Choice::List(_))));
        let query = RelatedQuery {
            focus: ask.focus.as_ref().map(path).transpose()?,
            seeds: ask
                .seeds
                .iter()
                .map(|s| Ok((path(&s.path)?, s.includes.clone())))
                .collect::<io::Result<_>>()?,
            starts: ask.starts.iter().map(path).collect::<io::Result<_>>()?,
            search: ask.search.clone(),
            have: ask
                .have
                .iter()
                .map(|(p, h)| Ok((path(p)?, h.stamp, h.links)))
                .collect::<io::Result<_>>()?,
            have_settings: ask
                .have_settings
                .iter()
                .map(|(p, stamp)| Ok((path(p)?, *stamp)))
                .collect::<io::Result<_>>()?,
            picked: ask.picked.iter().map(choice).collect::<io::Result<_>>()?,
            patterns: ask.patterns.clone(),
            list_patterns: ask.list_patterns.clone(),
            settings: ask.settings.clone(),
            fresh: ask.fresh,
            budget: ask.budget,
            patience: ask.patience,
        };
        let Reply::Related(reply) = self.language_query(Query::Related(Box::new(query)), cancel)?
        else {
            return Err(io::Error::other("Missing related language sources"));
        };
        let reply = *reply;
        let keys = |paths: Vec<RemotePath>| paths.iter().map(|p| self.view_key(p)).collect();
        let roots: Vec<Root> = reply
            .roots
            .into_iter()
            .map(|(path, list, settings)| Root {
                path: self.view_key(&path),
                list,
                settings: keys(settings),
            })
            .collect();
        let targets: Vec<PathBuf> = keys(reply.targets);
        // Indexes come from the host: a wrong one must not reach a lookup.
        let valid = reply.scope.is_none_or(|i| (i as usize) < roots.len())
            && reply.files.iter().all(|f| {
                (f.root as usize) < roots.len()
                    && f.links
                        .iter()
                        .flatten()
                        .all(|(_, i)| (*i as usize) < targets.len())
            });
        if !valid {
            return Err(io::Error::other("Invalid related language sources"));
        }
        Ok(Answer {
            scope: reply.scope,
            choices: reply
                .choices
                .iter()
                .map(|(path, list)| {
                    let key = self.view_key(path);
                    if *list {
                        Choice::List(key)
                    } else {
                        Choice::Folder(key)
                    }
                })
                .collect(),
            roots,
            targets,
            files: reply
                .files
                .into_iter()
                .map(|f| Found {
                    path: self.view_key(&f.path),
                    root: f.root,
                    stamp: f.stamp,
                    text: f.text,
                    links: f.links,
                    links_hash: f.links_hash,
                })
                .collect(),
            gone: keys(reply.gone),
            settings: reply
                .settings
                .into_iter()
                .map(|(path, stamp, text)| (self.view_key(&path), stamp, text))
                .collect(),
            matched: keys(reply.matched),
            more: reply.more,
            limited: reply.limited,
        })
    }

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
