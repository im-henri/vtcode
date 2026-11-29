//! Authenticated web services for extensions.
//!
//! The editor signs in, keeps the credential and performs every request. An
//! extension names one of its declared requests and gets the response body;
//! it never sees the credential, chooses the server or sets a header.
//!
//! An account belongs to one extension, one server, the exact Wasm module and
//! the exact request list the user approved. All four are stored inside the
//! protected secret, so editing files on disk cannot redirect or widen it, and
//! replaced code stays locked out until the user approves it.
use std::{
    collections::{HashMap, VecDeque},
    io::Read,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::{Duration, Instant},
};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::{
    extension_manifest::ExtensionManifest,
    extension_service_policy::{self as policy, Method, Request, Service},
    extension_service_vault::{self as vault, Secret},
};

pub(crate) const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_IN_FLIGHT: usize = 8;
const MAX_PER_MINUTE: usize = 240;
const REJECTED: &str = "The server did not accept the saved sign-in. Sign in again";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// Characters which can hide, reorder or restyle text. Server and extension
/// text must never be able to disguise what a trusted dialog or comment says.
fn deceptive(ch: char) -> bool {
    (ch.is_control() && ch != '\n' && ch != '\t')
        || matches!(ch,
            '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

pub(crate) fn clean_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\t', "    ")
        .chars()
        .map(|ch| if deceptive(ch) { '\u{fffd}' } else { ch })
        .collect()
}

pub(crate) fn clean_line(text: &str) -> String {
    clean_text(text).replace('\n', " ")
}

#[derive(Serialize, Deserialize)]
struct Stored {
    server: String,
    username: String,
    token: String,
    /// SHA-256 of the approved Wasm module.
    code: String,
    /// Fingerprint of the approved service declaration.
    policy: String,
}

impl Drop for Stored {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

impl Stored {
    fn to_secret(&self) -> Result<Secret, String> {
        // Reserve enough for escaping, so no partial copy is left behind.
        let mut bytes = Vec::with_capacity(8 * 1024);
        serde_json::to_writer(&mut bytes, self).map_err(|error| error.to_string())?;
        String::from_utf8(bytes)
            .map(Secret::new)
            .map_err(|_| "Could not store the account".into())
    }

    fn same_account(&self, other: &Self) -> bool {
        self.server == other.server && self.username == other.username && self.token == other.token
    }
}

/// Accounts the user chose not to save, until VTCode exits.
static SESSION: Mutex<Option<HashMap<String, Secret>>> = Mutex::new(None);

/// Read the account fresh for every use. Saved secrets stay out of this
/// process between requests, and signing out in one window affects them all.
fn load(target: &str) -> Result<Option<Stored>, String> {
    let secret = match lock(&SESSION).as_ref().and_then(|all| all.get(target)) {
        Some(secret) => Some(secret.clone()),
        None => None,
    };
    let secret = match secret {
        Some(secret) => secret,
        None => match vault::read(target)? {
            Some(secret) => secret,
            None => return Ok(None),
        },
    };
    let stored: Stored = serde_json::from_str(secret.expose())
        .map_err(|_| "The saved account is damaged. Sign in again")?;
    // Never trust a stored address more than one typed by the user.
    if policy::server(&stored.server).as_ref() != Ok(&stored.server) {
        return Err("The saved account is damaged. Sign in again".into());
    }
    Ok(Some(stored))
}

fn forget(target: &str) -> Result<(), String> {
    if let Some(all) = lock(&SESSION).as_mut() {
        all.remove(target);
    }
    vault::delete(target)
}

fn store(target: &str, account: &Stored, remember: bool) -> Result<(), String> {
    let secret = account.to_secret()?;
    if remember {
        vault::write(target, &secret)?;
        if let Some(all) = lock(&SESSION).as_mut() {
            all.remove(target);
        }
    } else {
        // Replacing a saved account with a temporary one removes the old one.
        vault::delete(target)?;
        lock(&SESSION)
            .get_or_insert_default()
            .insert(target.to_owned(), secret);
    }
    Ok(())
}

/// Uninstalling an extension signs it out.
pub(crate) fn forget_extension(extension: &str) -> Result<(), String> {
    forget_all(Some(extension)).map(|_| ())
}

/// Remove every account, whether or not its extension still works or exists.
pub(crate) fn forget_all(extension: Option<&str>) -> Result<usize, String> {
    let prefix = vault::target(extension.unwrap_or_default(), "");
    let mut targets = vault::targets(extension)?;
    if let Some(all) = lock(&SESSION).as_ref() {
        targets.extend(
            all.keys()
                .filter(|key| extension.is_none() || key.starts_with(&prefix))
                .cloned(),
        );
    }
    targets.sort();
    targets.dedup();
    for target in &targets {
        forget(target)?;
    }
    Ok(targets.len())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum State {
    SignedOut,
    /// Signed in, but this code or request list is not the approved one.
    NeedsApproval,
    Ready,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Status {
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct Pending(Mutex<Option<Result<Reply, String>>>);

impl Pending {
    fn finish(&self, result: Result<Reply, String>) {
        lock(&self.0).get_or_insert(result);
    }
    pub(crate) fn peek<T>(&self, read: impl FnOnce(Option<&Result<Reply, String>>) -> T) -> T {
        read(lock(&self.0).as_ref())
    }
}

/// Credentials a server accepted, not saved yet. Wiped when dropped.
pub(crate) struct Verified {
    pub service: usize,
    account: Stored,
}

/// A fully checked request, bound to the account it was checked against.
pub(crate) struct Prepared {
    pub service: usize,
    pub method: Method,
    pub address: String,
    pub username: String,
    pub body: Option<serde_json::Value>,
    account: Stored,
    pending: Weak<Pending>,
}

impl Prepared {
    pub(crate) fn abandoned(&self) -> bool {
        self.pending.strong_count() == 0
    }
}

pub(crate) enum Prompt {
    /// Sign in, approve changed code, or review and sign out.
    Account(usize),
    Confirm(Prepared),
}

/// Service access for one loaded copy of one extension.
pub(crate) struct Context {
    pub extension_id: String,
    pub name: String,
    pub version: String,
    /// Where the installer got it. Empty for local copies.
    pub repository: String,
    pub services: Vec<Service>,
    /// Hash of the exact bytes which were compiled and are running.
    code: String,
    /// Extensions outside the user's own folder cannot use services.
    installed: bool,
    recent: Mutex<VecDeque<Instant>>,
    in_flight: Arc<()>,
    prompts: Mutex<VecDeque<Prompt>>,
}

impl Context {
    /// `root` is the only folder whose extensions may use accounts. Opened
    /// folders can contain extensions too, and a cloned repository could reuse
    /// the id of one the user already signed in to.
    pub(crate) fn new(
        manifest: &ExtensionManifest,
        manifest_path: &Path,
        code: String,
        root: &Path,
    ) -> Option<Arc<Self>> {
        (!manifest.services.is_empty()).then(|| {
            Arc::new(Self {
                extension_id: manifest.id.clone(),
                name: clean_line(&manifest.name),
                version: clean_line(&manifest.version),
                repository: installed_from(manifest, manifest_path),
                services: manifest.services.clone(),
                code,
                installed: manifest_path.parent().and_then(Path::parent) == Some(root),
                recent: Mutex::default(),
                in_flight: Arc::default(),
                prompts: Mutex::default(),
            })
        })
    }

    fn target(&self, service: usize) -> String {
        vault::target(&self.extension_id, &self.services[service].id)
    }

    fn find(&self, id: &str) -> Result<usize, String> {
        if !self.installed {
            return Err(format!(
                "{} must be installed from the Extensions view to use accounts. Copies inside an opened folder cannot",
                self.name
            ));
        }
        self.services
            .iter()
            .position(|service| service.id == id)
            .ok_or_else(|| "The extension did not declare this service".into())
    }

    fn approved(&self, service: usize, account: &Stored) -> bool {
        account.code == self.code && account.policy == self.services[service].fingerprint()
    }

    /// Account details for the trusted dialog, approved or not.
    pub(crate) fn account(&self, service: usize) -> Result<Status, String> {
        if !self.installed {
            return Err("This extension cannot use accounts".into());
        }
        Ok(match load(&self.target(service))? {
            None => Status {
                state: State::SignedOut,
                server: None,
                username: None,
            },
            Some(account) => Status {
                state: if self.approved(service, &account) {
                    State::Ready
                } else {
                    State::NeedsApproval
                },
                server: Some(account.server.clone()),
                username: Some(account.username.clone()),
            },
        })
    }

    /// Account details for the extension. Unapproved code learns nothing.
    pub(crate) fn status(&self, service: &str) -> Result<Status, String> {
        let mut status = self.account(self.find(service)?)?;
        if status.state != State::Ready {
            status.server = None;
            status.username = None;
        }
        Ok(status)
    }

    pub(crate) fn manage(&self, service: &str, user_action: bool) -> Result<(), String> {
        let service = self.find(service)?;
        if !user_action {
            return Err("Account dialogs open only when you use the extension".into());
        }
        let mut prompts = lock(&self.prompts);
        if !prompts.iter().any(|p| matches!(p, Prompt::Account(_))) {
            prompts.push_back(Prompt::Account(service));
        }
        Ok(())
    }

    pub(crate) fn take_prompt(&self) -> Option<Prompt> {
        let mut prompts = lock(&self.prompts);
        loop {
            match prompts.pop_front()? {
                Prompt::Confirm(request) if request.abandoned() => {}
                prompt => return Some(prompt),
            }
        }
    }

    /// Check a request and start it, or queue it for the user's approval.
    pub(crate) fn request(
        self: &Arc<Self>,
        request: Request,
        user_action: bool,
    ) -> Result<Arc<Pending>, String> {
        let service = self.find(&request.service)?;
        let confirm = self.services[service].rule(&request)?.confirm;
        // Background work only reads. Every change follows a key press, a
        // click or a command in this extension.
        if !user_action && (confirm || request.method != Method::Get) {
            return Err("Background tasks can only read from the service".into());
        }
        if request.body.as_ref().is_some_and(|body| {
            serde_json::to_vec(body).map_or(true, |bytes| bytes.len() > policy::MAX_BODY_BYTES)
        }) {
            return Err("The request is too large".into());
        }
        let account = load(&self.target(service))?.ok_or("Sign in first")?;
        if !self.approved(service, &account) {
            return Err("Approve this version of the extension first".into());
        }
        {
            let mut recent = lock(&self.recent);
            let now = Instant::now();
            while recent
                .front()
                .is_some_and(|at| now.duration_since(*at) > Duration::from_secs(60))
            {
                recent.pop_front();
            }
            // Each running or unapproved request holds one clone of `in_flight`.
            let queued = lock(&self.prompts).len();
            if recent.len() >= MAX_PER_MINUTE
                || Arc::strong_count(&self.in_flight) - 1 + queued >= MAX_IN_FLIGHT
            {
                return Err("Too many requests. Wait a moment and try again".into());
            }
            recent.push_back(now);
        }
        let pending = Arc::new(Pending::default());
        let prepared = Prepared {
            service,
            method: request.method,
            address: policy::url(&account.server, &request.path, &request.query)?,
            username: account.username.clone(),
            body: request.body,
            account,
            pending: Arc::downgrade(&pending),
        };
        if confirm {
            lock(&self.prompts).push_back(Prompt::Confirm(prepared));
        } else {
            self.send(prepared);
        }
        Ok(pending)
    }

    /// Run an approved request. Both ends recheck the account, so signing out
    /// or switching accounts meanwhile neither sends it nor returns its data.
    pub(crate) fn send(self: &Arc<Self>, request: Prepared) {
        let Some(pending) = request.pending.upgrade() else {
            return;
        };
        let context = self.clone();
        let slot = self.in_flight.clone();
        let failed = pending.clone();
        let spawned = std::thread::Builder::new()
            .name("extension-service".into())
            .spawn(move || {
                let _slot = slot;
                let current = |context: &Self| {
                    load(&context.target(request.service)).is_ok_and(|account| {
                        account.is_some_and(|account| {
                            context.approved(request.service, &account)
                                && account.same_account(&request.account)
                        })
                    })
                };
                let result = if current(&context) {
                    perform(
                        request.method,
                        &request.address,
                        &request.account.username,
                        &request.account.token,
                        request.body.as_ref(),
                    )
                    .and_then(|reply| match reply.status {
                        401 => Err(REJECTED.into()),
                        _ if !current(&context) => Err("The account changed".into()),
                        _ => Ok(reply),
                    })
                } else {
                    Err("The account changed".into())
                };
                pending.finish(result);
            });
        if spawned.is_err() {
            failed.finish(Err("Could not start the request".into()));
        }
    }

    pub(crate) fn decline(request: &Prepared) {
        if let Some(pending) = request.pending.upgrade() {
            pending.finish(Err("Cancelled".into()));
        }
    }

    /// Page the extension may open in the browser after a user action.
    pub(crate) fn page(
        &self,
        service: &str,
        path: &str,
        user_action: bool,
    ) -> Result<String, String> {
        let service = self.find(service)?;
        if !user_action || !self.services[service].can_browse(path) {
            return Err("The extension cannot open this page".into());
        }
        let account = load(&self.target(service))?.ok_or("Sign in first")?;
        if !self.approved(service, &account) {
            return Err("Approve this version of the extension first".into());
        }
        policy::url(&account.server, path, &[])
    }

    /// Check new credentials with the server. Nothing is kept until `save`, so
    /// cancelling the dialog meanwhile leaves the user signed out.
    pub(crate) fn verify(
        &self,
        service: usize,
        server: &str,
        username: &str,
        token: &Secret,
    ) -> Result<Verified, String> {
        if !self.installed {
            return Err("This extension cannot use accounts".into());
        }
        let username = username.trim();
        // Basic authentication splits the pair at the first colon.
        if username.is_empty()
            || username.len() > 256
            || username.contains(':')
            || username.chars().any(deceptive_or_space)
        {
            return Err("Enter your user name, without spaces or colons".into());
        }
        if token.is_empty() {
            return Err("Enter your token".into());
        }
        let account = Stored {
            server: policy::server(server)?,
            username: username.to_owned(),
            token: token.expose().to_owned(),
            code: self.code.clone(),
            policy: self.services[service].fingerprint(),
        };
        let address = policy::url(&account.server, &self.services[service].verify, &[])?;
        let reply = perform(Method::Get, &address, username, &account.token, None)?;
        match reply.status {
            200 => Ok(Verified { service, account }),
            401 | 403 => Err("The server did not accept this user name and token".into()),
            404 => Err("No such service at this address. Check the server address".into()),
            status => Err(format!("The server answered with status {status}")),
        }
    }

    pub(crate) fn save(&self, verified: &Verified, remember: bool) -> Result<(), String> {
        store(&self.target(verified.service), &verified.account, remember)
    }

    /// Let this exact code and request list use the existing account.
    pub(crate) fn approve(&self, service: usize) -> Result<(), String> {
        if !self.installed {
            return Err("This extension cannot use accounts".into());
        }
        let target = self.target(service);
        let mut account = load(&target)?.ok_or("Sign in first")?;
        account.code = self.code.clone();
        account.policy = self.services[service].fingerprint();
        let temporary = lock(&SESSION)
            .as_ref()
            .is_some_and(|all| all.contains_key(&target));
        store(&target, &account, !temporary)
    }

    pub(crate) fn sign_out(&self, service: usize) -> Result<(), String> {
        forget(&self.target(service))
    }
}

/// Trusted dialogs name the repository recorded by the installer. The one in
/// the manifest is only a claim, which any local copy could make. Packages
/// cannot contain this record.
fn installed_from(manifest: &ExtensionManifest, manifest_path: &Path) -> String {
    manifest_path
        .parent()
        .and_then(|directory| std::fs::read(directory.join(".vtcode-source.json")).ok())
        .and_then(|json| {
            serde_json::from_slice::<crate::extension_install::InstalledExtension>(&json).ok()
        })
        .filter(|record| record.id == manifest.id && record.version == manifest.version)
        .map(|record| clean_line(&record.repository))
        .unwrap_or_default()
}

fn deceptive_or_space(ch: char) -> bool {
    deceptive(ch) || ch.is_whitespace()
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(!cfg!(test))
        // A redirect could carry the request to a server nobody approved.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(45)))
        .user_agent(concat!("VTCode/", env!("CARGO_PKG_VERSION")))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

/// Errors are fixed sentences: request details never reach logs or guests.
fn network_error(error: &ureq::Error) -> String {
    crate::marketplace_http::certificate_message(error).unwrap_or_else(|| {
        match error {
            ureq::Error::HostNotFound => "The server was not found",
            ureq::Error::Timeout(_) => "The server took too long to answer",
            ureq::Error::Rustls(_) | ureq::Error::Tls(_) => {
                "A secure connection to the server failed"
            }
            _ => "Could not reach the server",
        }
        .into()
    })
}

fn perform(
    method: Method,
    address: &str,
    username: &str,
    token: &str,
    body: Option<&serde_json::Value>,
) -> Result<Reply, String> {
    use ureq::http::{Request as HttpRequest, header::HeaderValue};

    let encoded = {
        let pair = Zeroizing::new(format!("{username}:{token}"));
        Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(pair.as_bytes()))
    };
    let mut authorization =
        HeaderValue::try_from(Zeroizing::new(format!("Basic {}", &*encoded)).as_str())
            .map_err(|_| "The saved account is damaged. Sign in again")?;
    // Debug output of this header, including ureq's own, prints "Sensitive".
    authorization.set_sensitive(true);
    let builder = HttpRequest::builder()
        .method(method.as_str())
        .uri(address)
        .header("Accept", "application/json")
        .header("Authorization", authorization);
    let response = match body {
        Some(body) => builder
            .header("Content-Type", "application/json; charset=UTF-8")
            .body(serde_json::to_vec(body).map_err(|error| error.to_string())?)
            .map_err(|_| "Invalid request")
            .map(|request| agent().run(request)),
        // Without this, ureq sends an empty chunked body, which some servers
        // refuse. This sends the usual `Content-Length: 0`.
        None if matches!(method, Method::Put | Method::Post) => builder
            .body(Vec::new())
            .map_err(|_| "Invalid request")
            .map(|request| agent().run(request)),
        None => builder
            .body(())
            .map_err(|_| "Invalid request")
            .map(|request| agent().run(request)),
    }?;
    let mut response = response.map_err(|error| network_error(&error))?;
    let status = response.status().as_u16();
    if (300..400).contains(&status) {
        return Err(
            "The server tried to redirect this request, which is not allowed. Check the server address"
                .into(),
        );
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "The server's answer was interrupted")?;
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return Err("The server's answer is too large".into());
    }
    if echoes_credential(&bytes, token, &encoded) {
        bytes.zeroize();
        return Err("The server's answer contained your credential, so it was discarded".into());
    }
    Ok(Reply {
        status,
        body: bytes,
    })
}

/// A last defense against error pages that print the request back. JSON may
/// escape the padding, so the encoded form is compared without it.
fn echoes_credential(body: &[u8], token: &str, encoded: &str) -> bool {
    let contains =
        |text: &str| text.len() >= 8 && memchr::memmem::find(body, text.as_bytes()).is_some();
    contains(token) || contains(encoded.trim_end_matches('='))
}

#[cfg(test)]
#[path = "extension_services_tests.rs"]
pub(crate) mod tests;
