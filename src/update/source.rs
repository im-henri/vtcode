//! Where updates come from. Public release downloads need no account, so no
//! GitHub token is ever read or sent, and API rate limits do not apply.
use super::manifest::{self, Package, Release};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    time::Duration,
};

const RELEASES: &str = "https://github.com/im-henri/vtcode/releases";
/// Each part has its own deadline, so a slow connection can take as long as
/// it needs while a stalled one is noticed. 4 MiB in 4 minutes is 17 KiB/s.
const PART_BYTES: u64 = 4 * 1024 * 1024;
const PART_TIMEOUT: Duration = Duration::from_secs(240);
const ATTEMPTS: u32 = 4;
pub(crate) const CANCELLED: &str = "Update download cancelled";

pub(crate) struct Source {
    /// The folder that holds `latest/` and `download/`.
    base: String,
    pub keys: Vec<Vec<u8>>,
    agent: ureq::Agent,
}

impl Source {
    #[cfg(not(feature = "update-test"))]
    pub(crate) fn new() -> Self {
        Self {
            base: RELEASES.into(),
            keys: embedded_keys(),
            agent: crate::marketplace_http::agent_with(PART_TIMEOUT, true),
        }
    }

    /// Signatures are checked exactly as in a release, with the test's key.
    #[cfg(feature = "update-test")]
    pub(crate) fn new() -> Self {
        let server = std::env::var("VTCODE_UPDATE_TEST_SERVER").ok();
        Self {
            keys: std::env::var("VTCODE_UPDATE_TEST_KEY")
                .map_or_else(|_| embedded_keys(), |key| manifest::parse_keys(&key)),
            agent: crate::marketplace_http::agent_with(PART_TIMEOUT, server.is_none()),
            base: server.unwrap_or_else(|| RELEASES.into()),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(base: String, keys: Vec<Vec<u8>>) -> Self {
        Self {
            base,
            keys,
            agent: crate::marketplace_http::agent_with(Duration::from_secs(5), false),
        }
    }

    /// The newest release and the signed bytes it came from. Cache the bytes,
    /// never the parsed result, so a cached release is verified again.
    pub(crate) fn latest(&self) -> Result<(Release, Vec<u8>), String> {
        self.manifest(
            &format!("{}/latest/download/{}", self.base, manifest::FILE_NAME),
            "The latest release has no update information yet",
        )
    }

    /// The release of one version, such as the one running here.
    pub(crate) fn version(&self, version: &str) -> Result<(Release, Vec<u8>), String> {
        let (release, bytes) = self.manifest(
            &format!("{}/download/v{version}/{}", self.base, manifest::FILE_NAME),
            "That version has no release",
        )?;
        if release.version != version {
            return Err("The release information names another version".into());
        }
        Ok((release, bytes))
    }

    fn manifest(&self, url: &str, missing: &str) -> Result<(Release, Vec<u8>), String> {
        let mut response = self.agent.get(url).call().map_err(|error| match error {
            ureq::Error::StatusCode(404) => missing.into(),
            error => describe(error),
        })?;
        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(manifest::MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(describe)?;
        let release = manifest::verify(&bytes, &self.keys)?;
        Ok((release, bytes))
    }

    /// Download the archive to `path`, continuing an interrupted download.
    /// The result is only kept if its size and hash match the signed values.
    pub(crate) fn download(
        &self,
        release: &Release,
        package: &Package,
        path: &Path,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<(), String> {
        let url = format!(
            "{}/download/v{}/{}",
            self.base, release.version, package.archive
        );
        self.download_file(&url, package.size, &package.sha256, path, progress)
    }

    pub(crate) fn download_model(
        &self,
        release: &Release,
        path: &Path,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<(), String> {
        let model = release
            .vtcomplete_model
            .as_ref()
            .ok_or("The latest VTCode release has no VTComplete model")?;
        let url = format!(
            "{}/download/v{}/{}",
            self.base,
            release.version,
            manifest::MODEL_FILE
        );
        self.download_file(&url, model.size, &model.sha256, path, progress)
    }

    fn download_file(
        &self,
        url: &str,
        size: u64,
        sha256: &str,
        path: &Path,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<(), String> {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(write_error)?;
        let mut received = file.metadata().map_err(write_error)?.len();
        if received > size {
            received = 0;
        }
        let mut failures = 0;
        while received < size {
            if !progress(received) {
                return Err(CANCELLED.into());
            }
            let before = received;
            match self.part(url, size, &mut file, &mut received, progress) {
                Ok(()) => failures = 0,
                Err(PartError::Final(error)) => return Err(error),
                Err(PartError::Retry(error)) => {
                    failures = if received > before { 1 } else { failures + 1 };
                    if failures >= ATTEMPTS {
                        return Err(error);
                    }
                    std::thread::sleep(Duration::from_secs(1 << failures.min(4)));
                }
            }
        }
        file.set_len(size).map_err(write_error)?;
        file.sync_all().map_err(write_error)?;
        file.seek(SeekFrom::Start(0)).map_err(write_error)?;
        if hash(&mut file).map_err(write_error)? != sha256 {
            drop(file);
            // A damaged part would fail every later attempt as well.
            let _ = std::fs::remove_file(path);
            return Err(
                "The download does not match the signed release, so it was deleted. Try again."
                    .into(),
            );
        }
        progress(received);
        Ok(())
    }

    fn part(
        &self,
        url: &str,
        size: u64,
        file: &mut std::fs::File,
        received: &mut u64,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<(), PartError> {
        let end = (*received + PART_BYTES).min(size);
        let mut response = self
            .agent
            .get(url)
            .header("Range", format!("bytes={}-{}", *received, end - 1))
            .call()
            .map_err(|error| match error {
                // Waiting does not help when the file is missing or refused.
                ureq::Error::StatusCode(code) if code < 500 && code != 408 && code != 429 => {
                    PartError::Final(describe(error))
                }
                error => PartError::Retry(describe(error)),
            })?;
        let expected = format!("bytes {}-{}/{}", *received, end - 1, size);
        let range = response
            .headers()
            .get("content-range")
            .and_then(|value| value.to_str().ok());
        let length = match response.status().as_u16() {
            206 if range == Some(&expected) => end - *received,
            // Some proxies ignore ranges and always send the whole file.
            200 => {
                *received = 0;
                size
            }
            status => {
                return Err(PartError::Final(format!(
                    "The server sent an unexpected reply ({status}). Try again later."
                )));
            }
        };
        file.seek(SeekFrom::Start(*received))
            .map_err(|error| PartError::Final(write_error(error)))?;
        let mut body = response.body_mut().as_reader().take(length);
        let mut buffer = vec![0; 64 * 1024];
        let target = *received + length;
        while *received < target {
            let count = body
                .read(&mut buffer)
                .map_err(|error| PartError::Retry(describe(error)))?;
            if count == 0 {
                return Err(PartError::Retry("The download was interrupted".into()));
            }
            file.write_all(&buffer[..count])
                .map_err(|error| PartError::Final(write_error(error)))?;
            *received += count as u64;
            if !progress(*received) {
                return Err(PartError::Final(CANCELLED.into()));
            }
        }
        Ok(())
    }
}

enum PartError {
    Retry(String),
    Final(String),
}

fn embedded_keys() -> Vec<Vec<u8>> {
    manifest::parse_keys(include_str!("../../assets/update-keys.txt"))
}

pub(crate) fn hash(reader: &mut impl Read) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            return Ok(format!("{:x}", hasher.finalize()));
        }
        hasher.update(&buffer[..count]);
    }
}

fn describe(error: impl Into<ureq::Error>) -> String {
    let error = error.into();
    if let Some(message) = crate::marketplace_http::certificate_message(&error) {
        return message;
    }
    match error {
        ureq::Error::StatusCode(404) => "The update is no longer available".into(),
        ureq::Error::StatusCode(code) => format!("The download server replied with error {code}"),
        ureq::Error::Timeout(_) => "The connection is too slow or stopped responding".into(),
        error => format!("Could not download ({error}). Check your connection and proxy settings."),
    }
}

pub(crate) fn write_error(error: std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::StorageFull {
        "There is not enough disk space for the update".into()
    } else {
        format!("Could not write the update: {error}")
    }
}

/// Unpack one file. Nothing else in the archive is written, so its other
/// paths and links cannot matter. Returns false if it has no such file.
pub(crate) fn extract(
    archive: &Path,
    name: &str,
    limit: u64,
    output: &mut impl Write,
) -> Result<bool, String> {
    let damaged = |error: &dyn std::fmt::Display| format!("The update is damaged: {error}");
    let file = std::fs::File::open(archive).map_err(|error| damaged(&error))?;
    #[cfg(target_os = "linux")]
    {
        let mut entries = tar::Archive::new(flate2::read::GzDecoder::new(file));
        for entry in entries.entries().map_err(|error| damaged(&error))? {
            let mut entry = entry.map_err(|error| damaged(&error))?;
            let matches = entry.header().entry_type().is_file()
                && entry.path().is_ok_and(|path| path == Path::new(name));
            if matches {
                copy_limited(&mut entry, limit, output)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut archive = zip::ZipArchive::new(file).map_err(|error| damaged(&error))?;
        let mut entry = match archive.by_name(name) {
            Ok(entry) if entry.is_file() => entry,
            Ok(_) | Err(zip::result::ZipError::FileNotFound) => return Ok(false),
            Err(error) => return Err(damaged(&error)),
        };
        copy_limited(&mut entry, limit, output)?;
        Ok(true)
    }
}

/// Archive headers can understate sizes, so count the unpacked bytes.
fn copy_limited(input: &mut impl Read, limit: u64, output: &mut impl Write) -> Result<(), String> {
    let copied = std::io::copy(&mut input.take(limit + 1), output).map_err(write_error)?;
    if copied > limit {
        return Err("The update is larger than its signed size".into());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::{
            Arc, Mutex,
            atomic::{AtomicU64, Ordering},
        },
    };

    /// How a test server answers ranged requests.
    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        Ranges,
        /// Ignore ranges, as some proxies do.
        Whole,
        /// Drop the first connection halfway through its part.
        DropOnce,
        Missing,
    }

    fn serve(data: Vec<u8>, mode: Mode) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let count = AtomicU64::new(0);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut range = None;
                let mut headers = String::new();
                for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                    let Ok(line) = line else { break };
                    if line.is_empty() {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("range: bytes=") {
                        let (start, end) = value.split_once('-').unwrap();
                        range = Some((
                            start.parse::<usize>().unwrap(),
                            end.parse::<usize>().unwrap() + 1,
                        ));
                    }
                    headers.push_str(&lower);
                    headers.push('\n');
                }
                seen.lock().unwrap().push(headers);
                let first = count.fetch_add(1, Ordering::Relaxed) == 0;
                let (status, extra, body) = match (mode, range) {
                    (Mode::Missing, _) => ("404 Not Found", String::new(), &data[..0]),
                    (Mode::Ranges | Mode::DropOnce, Some((start, end))) => (
                        "206 Partial Content",
                        format!(
                            "Content-Range: bytes {start}-{}/{}\r\n",
                            end - 1,
                            data.len()
                        ),
                        &data[start..end],
                    ),
                    _ => ("200 OK", String::new(), &data[..]),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
                    body.len()
                );
                let sent = if mode == Mode::DropOnce && first {
                    body.len() / 2
                } else {
                    body.len()
                };
                let _ = stream.write_all(&body[..sent]);
            }
        });
        (base, requests)
    }

    fn package(data: &[u8]) -> (Release, Package) {
        let mut release = manifest::tests::release("1.2.3", "x86_64-pc-windows-msvc");
        let package = release.packages.values_mut().next().unwrap();
        package.size = data.len() as u64;
        package.sha256 = format!("{:x}", Sha256::digest(data));
        let package = package.clone();
        (release, package)
    }

    #[test]
    fn downloads_resume_and_survive_dropped_connections_and_proxies() {
        let data: Vec<u8> = (0..PART_BYTES as usize + 100_000)
            .map(|index| (index * 31 % 251) as u8)
            .collect();
        let (mut release, package) = package(&data);
        // The application updater must still fetch only the archive.
        release.vtcomplete_model = Some(manifest::ModelAsset {
            size: 60_000_000,
            sha256: "f".repeat(64),
        });
        for (mode, existing) in [
            (Mode::Ranges, 0),
            (Mode::Ranges, 1_000_000),
            (Mode::Ranges, data.len()),
            (Mode::Whole, 1_000_000),
            (Mode::DropOnce, 0),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().join("download");
            std::fs::write(&path, &data[..existing]).unwrap();
            let (base, requests) = serve(data.clone(), mode);
            Source::for_test(base, Vec::new())
                .download(&release, &package, &path, &mut |_| true)
                .unwrap();
            assert!(std::fs::read(&path).unwrap() == data);
            let requests = requests.lock().unwrap();
            assert_eq!(requests.is_empty(), existing == data.len());
            for request in requests.iter() {
                assert!(!request.contains("authorization"), "{request}");
                assert!(
                    request.contains(
                        "/download/v1.2.3/vtcode-1.2.3-x86_64-pc-windows-msvc-portable.zip"
                    )
                );
            }
        }
    }

    #[test]
    fn damaged_missing_and_cancelled_downloads_fail_without_a_usable_file() {
        let data = vec![7; 200_000];
        let (release, package) = package(&data);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("download");

        let mut changed = data.clone();
        changed[100_000] ^= 1;
        let (base, _) = serve(changed, Mode::Ranges);
        let error = Source::for_test(base, Vec::new())
            .download(&release, &package, &path, &mut |_| true)
            .unwrap_err();
        assert!(error.contains("does not match"), "{error}");
        assert!(!path.exists());

        let (base, requests) = serve(data.clone(), Mode::Missing);
        assert!(
            Source::for_test(base, Vec::new())
                .download(&release, &package, &path, &mut |_| true)
                .is_err()
        );
        assert_eq!(requests.lock().unwrap().len(), 1, "404 is not retried");

        let (base, _) = serve(data, Mode::Ranges);
        let error = Source::for_test(base, Vec::new())
            .download(&release, &package, &path, &mut |received| received == 0)
            .unwrap_err();
        assert_eq!(error, CANCELLED);
    }

    #[test]
    fn release_information_is_verified_before_use() {
        let (private, public) = manifest::generate_key().unwrap();
        let expected = manifest::tests::release("1.2.3", "x86_64-pc-windows-msvc");
        let signed = manifest::sign(&serde_json::to_vec(&expected).unwrap(), &[private]).unwrap();
        let keys = manifest::parse_keys(&public);
        let (base, requests) = serve(signed.clone(), Mode::Ranges);
        let (release, bytes) = Source::for_test(base.clone(), keys).latest().unwrap();
        assert_eq!((release, bytes), (expected, signed));
        assert!(requests.lock().unwrap()[0].contains("/latest/download/vtcode-update.json"));
        assert!(Source::for_test(base, Vec::new()).latest().is_err());
    }

    /// An archive in this platform's format with one executable inside.
    pub(crate) fn archive(path: &Path, name: &str, data: &[u8]) {
        let file = std::fs::File::create(path).unwrap();
        #[cfg(target_os = "linux")]
        {
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut builder = tar::Builder::new(encoder);
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, name, data).unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(data).unwrap();
            writer.finish().unwrap();
        }
    }

    #[test]
    fn only_the_named_file_is_unpacked_and_never_past_its_size() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("archive");
        archive(&path, "root/vtcode", b"0123456789");
        let mut output = Vec::new();
        assert!(extract(&path, "root/vtcode", 10, &mut output).unwrap());
        assert_eq!(output, b"0123456789");
        assert!(!extract(&path, "vtcode", 10, &mut Vec::new()).unwrap());
        assert!(extract(&path, "root/vtcode", 9, &mut Vec::new()).is_err());
        std::fs::write(&path, b"not an archive").unwrap();
        assert!(extract(&path, "root/vtcode", 10, &mut Vec::new()).is_err());
    }
}
