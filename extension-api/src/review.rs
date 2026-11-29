//! Authenticated services, repository facts and review comments.
//!
//! The editor signs the user in, stores the credential and sends every
//! request. Extensions never receive a credential, choose a server or set
//! headers, and can only make requests declared in their manifest.
use serde::{Deserialize, Serialize};

#[link(wasm_import_module = "vtcode")]
#[cfg(target_arch = "wasm32")]
unsafe extern "C" {
    fn host_service_status(id: *const u8, len: i32, out: *mut u8, max: i32) -> i32;
    fn host_service_manage(id: *const u8, len: i32) -> i32;
    fn host_service_request(json: *const u8, len: i32) -> i32;
    fn host_service_poll(id: i32) -> i32;
    fn host_service_read(id: i32, out: *mut u8, max: i32) -> i32;
    fn host_service_release(id: i32);
    fn host_service_open_page(
        id: *const u8,
        len: i32,
        path: *const u8,
        path_len: i32,
    ) -> i32;
    fn host_repository_info(out: *mut u8, max: i32) -> i32;
    fn host_publish_comments(json: *const u8, len: i32) -> i32;
    fn host_notify(text: *const u8, len: i32, failed: i32);
    fn host_register_event_handler(export: *const u8, len: i32);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccountState {
    #[default]
    SignedOut,
    /// The extension or its requests changed; the user has to allow them.
    NeedsApproval,
    Ready,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Account {
    pub state: AccountState,
    /// Only present when `Ready`.
    pub server: Option<String>,
    pub username: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Request<'a> {
    pub service: &'a str,
    /// `GET`, `POST`, `PUT` or `DELETE`.
    pub method: &'a str,
    /// Percent-encoded path below the server address.
    pub path: String,
    /// Names must be declared. The editor encodes the values.
    pub query: Vec<(&'a str, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<serde_json::Value>,
}

#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Remote {
    pub name: String,
    pub host: String,
    pub path: String,
}

/// The checked-out commit. Remote addresses never include credentials.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Repository {
    pub head: String,
    pub branch: Option<String>,
    pub message: String,
    pub remotes: Vec<Remote>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub time: String,
    pub text: String,
    /// Private to the user, so it can be edited or deleted.
    pub draft: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    /// Repository-relative path with `/` separators.
    pub path: String,
    /// Line in `CommentSet::revision`, from 1. Zero is the whole file.
    pub line: usize,
    pub unresolved: bool,
    pub comments: Vec<Comment>,
}

/// Threads shown in the editor. The editor follows local edits by itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentSet {
    pub label: String,
    /// Full commit hash whose lines the threads refer to.
    pub revision: String,
    pub can_comment: bool,
    pub threads: Vec<Thread>,
}

/// Delivered to the event handler; read it with [`event`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Event {
    Create {
        revision: String,
        path: String,
        line: usize,
        text: String,
    },
    Reply {
        thread: String,
        text: String,
        unresolved: bool,
    },
    Edit {
        thread: String,
        comment: String,
        text: String,
    },
    Delete {
        thread: String,
        comment: String,
    },
    /// The user signed in, allowed a new version or signed out. This is not a
    /// user action: start read requests here, never changes.
    AccountChanged {
        service: String,
    },
}

#[cfg(target_arch = "wasm32")]
mod guest {
    use super::*;
    use crate::editor::last_error;

    fn checked(result: i32) -> Result<i32, String> {
        if result < 0 {
            Err(last_error())
        } else {
            Ok(result)
        }
    }

    fn read(call: impl Fn(*mut u8, i32) -> i32) -> Result<Vec<u8>, String> {
        let size = checked(call(std::ptr::null_mut(), 0))?;
        let mut bytes = vec![0; size as usize];
        if size > 0 {
            let count = checked(call(bytes.as_mut_ptr(), size))?;
            bytes.truncate(count as usize);
        }
        Ok(bytes)
    }

    pub fn account(service: &str) -> Result<Account, String> {
        let json = read(|out, max| unsafe {
            host_service_status(service.as_ptr(), service.len() as i32, out, max)
        })?;
        serde_json::from_slice(&json).map_err(|error| error.to_string())
    }

    /// Open the editor's dialog to sign in, allow a new version or sign out.
    /// Works only while handling a key, a click or a command.
    pub fn manage_account(service: &str) -> Result<(), String> {
        checked(unsafe { host_service_manage(service.as_ptr(), service.len() as i32) }).map(drop)
    }

    /// Start a request and return its id. Changes need a user action, and
    /// requests declared with `confirm` wait for the user's approval.
    pub fn send(request: &Request<'_>) -> Result<i32, String> {
        let json = serde_json::to_string(request).map_err(|error| error.to_string())?;
        checked(unsafe { host_service_request(json.as_ptr(), json.len() as i32) })
    }

    /// `None` while the request runs. Otherwise its result, after which the
    /// id is no longer valid. HTTP error statuses are ordinary responses.
    pub fn poll(id: i32) -> Option<Result<Response, String>> {
        match checked(unsafe { host_service_poll(id) }) {
            Ok(0) => None,
            Ok(status) => {
                let body = read(|out, max| unsafe { host_service_read(id, out, max) });
                cancel(id);
                Some(body.map(|body| Response {
                    status: status as u16,
                    body,
                }))
            }
            Err(error) => Some(Err(error)),
        }
    }

    /// Forget a request. One still waiting for approval is never sent.
    pub fn cancel(id: i32) {
        unsafe { host_service_release(id) }
    }

    /// Open a declared page of the signed-in server in the browser.
    pub fn open_page(service: &str, path: &str) -> Result<(), String> {
        checked(unsafe {
            host_service_open_page(
                service.as_ptr(),
                service.len() as i32,
                path.as_ptr(),
                path.len() as i32,
            )
        })
        .map(drop)
    }

    /// Needs the `repository` permission.
    pub fn repository() -> Result<Repository, String> {
        let json = read(|out, max| unsafe { host_repository_info(out, max) })?;
        serde_json::from_slice(&json).map_err(|error| error.to_string())
    }

    /// Replace this extension's comments. `None` removes them.
    pub fn publish_comments(comments: Option<&CommentSet>) -> Result<(), String> {
        let json = match comments {
            Some(comments) => serde_json::to_string(comments).map_err(|error| error.to_string())?,
            None => String::new(),
        };
        checked(unsafe { host_publish_comments(json.as_ptr(), json.len() as i32) }).map(drop)
    }

    /// Show a short message, labelled with the extension's name. The last
    /// one from each call is shown.
    pub fn notify(text: &str, failed: bool) {
        unsafe { host_notify(text.as_ptr(), text.len() as i32, i32::from(failed)) }
    }

    /// Set the export called for every [`Event`].
    pub fn register_event_handler(export: &str) {
        unsafe { host_register_event_handler(export.as_ptr(), export.len() as i32) }
    }

    /// The event being handled.
    pub fn event() -> Result<Event, String> {
        let json = crate::current_view_event().ok_or("No current event")?;
        serde_json::from_str(&json).map_err(|error| error.to_string())
    }
}

#[cfg(target_arch = "wasm32")]
pub use guest::*;
