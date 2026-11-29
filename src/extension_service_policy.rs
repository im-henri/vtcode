//! What an extension may ask an authenticated service to do.
//!
//! The manifest lists every request up front. Matching is an allowlist over
//! the method, each path segment and each query name, so signing in to a
//! service does not hand its whole API to an extension: many servers can mint
//! passwords or register keys through ordinary authenticated requests.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

const MAX_SERVICES: usize = 4;
const MAX_RULES: usize = 64;
const MAX_PATH_BYTES: usize = 2048;
const MAX_QUERY_BYTES: usize = 4096;
pub(crate) const MAX_BODY_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub(crate) enum Method {
    Get,
    Post,
    Put,
    Delete,
}

impl Method {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Rule {
    pub method: Method,
    /// Literal segments, or `{}` for exactly one segment.
    pub path: String,
    /// Query names the request may carry. Values are encoded by the host.
    #[serde(default)]
    pub query: Vec<String>,
    /// Show the user the exact request and wait for approval, every time.
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Service {
    pub id: String,
    pub title: String,
    /// Read-only path which succeeds only with valid credentials.
    pub verify: String,
    pub requests: Vec<Rule>,
    /// Page paths the extension may open in the browser, on the same server.
    #[serde(default)]
    pub browse: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    pub service: String,
    pub method: Method,
    pub path: String,
    #[serde(default)]
    pub query: Vec<(String, String)>,
    #[serde(default)]
    pub body: Option<serde_json::Value>,
}

fn identifier(value: &str) -> bool {
    (1..=40).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Check one path segment as both the server and a decoding proxy would see it.
fn safe_segment(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%' {
            let Some(value) = bytes
                .get(index + 1..index + 3)
                .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            else {
                return false;
            };
            // An encoded percent sign could decode into anything a second time.
            // `;` starts path parameters on servlet containers.
            if value < 0x20 || matches!(value, 0x7f | b'%' | b'\\' | b';' | b'?' | b'#') {
                return false;
            }
            decoded.push(value);
            index += 3;
        } else {
            if !(byte.is_ascii_alphanumeric() || b"-._~+@:,=".contains(&byte)) {
                return false;
            }
            decoded.push(byte);
            index += 1;
        }
    }
    // Servers and proxies may decode `%2F` before they resolve dot segments.
    std::str::from_utf8(&decoded).is_ok()
        && (!decoded.contains(&b'/')
            || decoded
                .split(|&byte| byte == b'/')
                .all(|part| !part.is_empty()))
        && decoded
            .split(|&byte| byte == b'/')
            .all(|part| part != b"." && part != b"..")
}

fn safe_path(path: &str) -> bool {
    if path.len() > MAX_PATH_BYTES || !path.starts_with('/') {
        return false;
    }
    let mut segments = path[1..].split('/').peekable();
    while let Some(segment) = segments.next() {
        // Only a trailing slash may leave an empty segment.
        if (segment.is_empty() && segments.peek().is_some()) || !safe_segment(segment) {
            return false;
        }
    }
    true
}

fn valid_pattern(pattern: &str) -> bool {
    pattern != "/" && safe_path(&pattern.replace("{}", "x"))
        // A placeholder is a whole segment, never part of one.
        && pattern
            .split('/')
            .all(|segment| segment == "{}" || !segment.contains(['{', '}']))
}

fn matches(pattern: &str, path: &str) -> bool {
    let mut pattern = pattern.split('/');
    let mut path = path.split('/');
    loop {
        match (pattern.next(), path.next()) {
            (None, None) => return true,
            (Some("{}"), Some(segment)) if !segment.is_empty() => {}
            (Some(expected), Some(segment)) if expected == segment && expected != "{}" => {}
            _ => return false,
        }
    }
}

pub(crate) fn validate(services: &[Service]) -> Result<(), String> {
    if services.len() > MAX_SERVICES {
        return Err(format!(
            "An extension can use at most {MAX_SERVICES} services"
        ));
    }
    for (index, service) in services.iter().enumerate() {
        let fail = |what: &str| Err(format!("Service `{}`: {what}", service.id));
        if !identifier(&service.id) || services[..index].iter().any(|other| other.id == service.id)
        {
            return fail("ids must be unique and use letters, digits, - and _");
        }
        if service.title.trim().is_empty()
            || service.title.chars().count() > 40
            || crate::extension_services::clean_line(&service.title) != service.title
        {
            return fail("the title must be 1 to 40 visible characters");
        }
        if service.requests.len() > MAX_RULES || service.browse.len() > MAX_RULES {
            return fail("too many rules");
        }
        if !safe_path(&service.verify) || service.verify == "/" {
            return fail("invalid verify path");
        }
        for rule in &service.requests {
            if !valid_pattern(&rule.path) {
                return fail(&format!("invalid path `{}`", rule.path));
            }
            if rule.query.len() > 16 || !rule.query.iter().all(|name| identifier(name)) {
                return fail("query names use letters, digits, - and _");
            }
        }
        if let Some(path) = service.browse.iter().find(|path| !valid_pattern(path)) {
            return fail(&format!("invalid page `{path}`"));
        }
    }
    Ok(())
}

impl Service {
    /// Identity of everything the user approved. Any edit needs new approval.
    pub(crate) fn fingerprint(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("plain service declaration");
        hex(&Sha256::digest(bytes))
    }

    pub(crate) fn rule(&self, request: &Request) -> Result<&Rule, String> {
        const DENIED: &str = "The extension did not declare this request";
        if !safe_path(&request.path) {
            return Err("Invalid request path".into());
        }
        let rule = self
            .requests
            .iter()
            .find(|rule| rule.method == request.method && matches(&rule.path, &request.path))
            .ok_or(DENIED)?;
        if request
            .query
            .iter()
            .map(|(name, value)| name.len() + value.len() + 2)
            .sum::<usize>()
            > MAX_QUERY_BYTES
        {
            return Err("The request query is too long".into());
        }
        if !request
            .query
            .iter()
            .all(|(name, _)| rule.query.contains(name))
        {
            return Err(DENIED.into());
        }
        if request.body.is_some() && matches!(request.method, Method::Get | Method::Delete) {
            return Err("GET and DELETE requests cannot have a body".into());
        }
        Ok(rule)
    }

    pub(crate) fn can_browse(&self, path: &str) -> bool {
        safe_path(path) && self.browse.iter().any(|pattern| matches(pattern, path))
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}"); // Error OK: writing to a String cannot fail
        out
    })
}

/// A server address the user typed, reduced to `https://host[:port][/path]`.
/// Hosts come back in ASCII form, so look-alike characters become visible.
pub(crate) fn server(input: &str) -> Result<String, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("Enter the server address".into());
    }
    if input.len() > 512 || input.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("This is not a valid server address".into());
    }
    let with_scheme = if input.contains("://") {
        input.to_owned()
    } else {
        format!("https://{input}")
    };
    let url = Url::parse(&with_scheme).map_err(|_| "This is not a valid server address")?;
    // Unit tests talk to a plain loopback server. Builds never do.
    let test_server = cfg!(test) && url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
    if url.scheme() != "https" && !test_server {
        return Err(
            "Only https:// servers are supported. Anything else would expose your token".into(),
        );
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Leave the user name and password out of the address".into());
    }
    if url.query().is_some() || url.fragment().is_some() || with_scheme.contains('\\') {
        return Err("Enter only the server address, without ? or #".into());
    }
    let path = url.path().trim_end_matches('/');
    if url.host_str().is_none_or(str::is_empty) || (!path.is_empty() && !safe_path(path)) {
        return Err("This is not a valid server address".into());
    }
    Ok(format!("{}{path}", url.origin().ascii_serialization()))
}

/// Join an approved path to the approved server. Reparsing proves that URL
/// normalization neither left the server nor changed the path we matched.
pub(crate) fn url(server: &str, path: &str, query: &[(String, String)]) -> Result<String, String> {
    const INVALID: &str = "Invalid request address";
    if !safe_path(path) {
        return Err(INVALID.into());
    }
    let base = Url::parse(server).map_err(|_| INVALID)?;
    let mut address = format!("{server}{path}");
    let expected_path = address
        .strip_prefix(&base.origin().ascii_serialization())
        .ok_or(INVALID)?
        .to_owned();
    if !query.is_empty() {
        address.push('?');
        address.push_str(
            &url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(query)
                .finish(),
        );
    }
    let parsed = Url::parse(&address).map_err(|_| INVALID)?;
    if parsed.origin() != base.origin()
        || parsed.path() != expected_path
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err(INVALID.into());
    }
    Ok(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service() -> Service {
        serde_json::from_value(serde_json::json!({
            "id": "review", "title": "Review", "verify": "/a/accounts/self",
            "requests": [
                {"method": "GET", "path": "/a/changes/", "query": ["q", "n"]},
                {"method": "GET", "path": "/a/changes/{}/comments"},
                {"method": "PUT", "path": "/a/changes/{}/revisions/{}/drafts"},
                {"method": "POST", "path": "/a/changes/{}/review", "confirm": true}
            ],
            "browse": ["/c/{}"]
        }))
        .unwrap()
    }

    fn request(method: &str, path: &str) -> Request {
        serde_json::from_value(
            serde_json::json!({"service": "review", "method": method, "path": path}),
        )
        .unwrap()
    }

    #[test]
    fn only_declared_requests_match() {
        let service = service();
        validate(std::slice::from_ref(&service)).unwrap();
        for (method, path) in [
            ("GET", "/a/changes/"),
            ("GET", "/a/changes/group%2Fproject~12/comments"),
            ("PUT", "/a/changes/12/revisions/3/drafts"),
        ] {
            assert!(service.rule(&request(method, path)).is_ok(), "{path}");
        }
        assert!(
            service
                .rule(&request("POST", "/a/changes/12/review"))
                .unwrap()
                .confirm
        );
        for (method, path) in [
            // Endpoints that would turn a session into lasting access.
            ("PUT", "/a/accounts/self/password.http"),
            ("POST", "/a/accounts/self/sshkeys"),
            ("GET", "/a/accounts/self/password.http"),
            ("GET", "/a/changes"),
            ("DELETE", "/a/changes/12/comments"),
            ("GET", "/a/changes//comments"),
            ("GET", "/a/changes/{}/comments/extra"),
            ("GET", "/a/changes/1/2/comments"),
        ] {
            assert!(service.rule(&request(method, path)).is_err(), "{path}");
        }
    }

    #[test]
    fn traversal_and_decoding_tricks_never_match() {
        let service = service();
        for id in [
            "..",
            ".",
            "%2e%2e",
            "%2E.",
            "x%2F..%2F..%2Faccounts%2Fself",
            "x%2f%2e%2e%2faccounts",
            "x%252F..",
            "x%5C..",
            "x\\..",
            "x%00",
            "x%0d%0aHost:evil",
            "x;y",
            "x%3By",
            "x%3Fq",
            "x?q=1",
            "x#f",
            "x%2",
            "x%zz",
            "%2F%2Fevil",
            "x y",
            "é",
            "%ff",
        ] {
            let path = format!("/a/changes/{id}/comments");
            assert!(service.rule(&request("GET", &path)).is_err(), "{path}");
            assert!(url("https://review.example", &path, &[]).is_err(), "{path}");
        }
    }

    #[test]
    fn query_names_are_allowlisted_and_values_are_encoded() {
        let service = service();
        let mut query = request("GET", "/a/changes/");
        query.query = vec![("q".into(), "a b&$m=DELETE#".into())];
        assert!(service.rule(&query).is_ok());
        assert_eq!(
            url("https://review.example/r", &query.path, &query.query).unwrap(),
            "https://review.example/r/a/changes/?q=a+b%26%24m%3DDELETE%23"
        );
        for name in ["$m", "$ct", "access_token", "Q"] {
            query.query = vec![(name.into(), "x".into())];
            assert!(service.rule(&query).is_err(), "{name}");
        }
        let mut body = request("GET", "/a/changes/");
        body.body = Some(serde_json::json!({}));
        assert!(service.rule(&body).is_err());
    }

    #[test]
    fn servers_must_be_plain_https_addresses() {
        for (input, expected) in [
            ("review.example", "https://review.example"),
            (" https://Review.Example:443/ ", "https://review.example"),
            (
                "https://review.example:8443/gerrit/",
                "https://review.example:8443/gerrit",
            ),
            (
                "https://revi\u{435}w.example",
                "https://xn--reviw-5of.example",
            ),
        ] {
            let parsed = server(input).unwrap();
            if input.is_ascii() {
                assert_eq!(parsed, expected);
            } else {
                assert!(parsed.is_ascii() && parsed.contains("xn--"), "{parsed}");
            }
        }
        for input in [
            "",
            "http://review.example",
            "http://localhost",
            "file:///etc/passwd",
            "ftp://review.example",
            "https://user@review.example",
            "https://user:pass@review.example",
            "https://review.example?x=1",
            "https://review.example/#x",
            "https://review.example\\@evil.example",
            "https://review.example\n.evil",
            "https://",
            "javascript:alert(1)",
        ] {
            assert!(server(input).is_err(), "{input}");
        }
    }

    #[test]
    fn manifests_reject_ambiguous_rules_and_changes_alter_the_fingerprint() {
        let original = service();
        for path in ["/", "a", "/a{}", "/{}{}", "/a//b", "/../a", "/a?b", "/{x}"] {
            let mut bad = original.clone();
            bad.requests[0].path = path.into();
            assert!(validate(&[bad]).is_err(), "{path}");
        }
        let mut bad = original.clone();
        bad.requests[0].query = vec!["$m".into()];
        assert!(validate(&[bad]).is_err());
        assert!(validate(&[original.clone(), original.clone()]).is_err());

        let mut changed = original.clone();
        changed.requests[3].confirm = false;
        assert_ne!(original.fingerprint(), changed.fingerprint());
        assert!(original.can_browse("/c/12"));
        assert!(!original.can_browse("/logout"));
        // Unknown keys fail, so a typo cannot silently drop a restriction.
        assert!(
            serde_json::from_str::<Rule>(r#"{"method":"GET","path":"/a","confrim":true}"#).is_err()
        );
    }
}
