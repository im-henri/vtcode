//! Guest calls for authenticated services, repository facts and comments.
//! Policy and credentials live in `extension_services`; this file only copies
//! validated values across the Wasm boundary.
use std::{path::Path, sync::Arc};

use wasmtime::{Caller, Linker};

use crate::{
    extension_comments::{self, CommentSet},
    extension_editor_host::{fail, write_payload},
    extension_services::{Context, Pending},
    extension_wasm::{HostState, read_guest_string},
};

/// Finished and running requests a guest may keep before releasing some.
const MAX_HELD: usize = 16;

#[derive(Default)]
pub(crate) struct Requests {
    next: i32,
    held: std::collections::HashMap<i32, Arc<Pending>>,
}

fn context(host: &HostState) -> Result<Arc<Context>, String> {
    host.services
        .clone()
        .ok_or_else(|| "The extension did not declare any services".into())
}

fn size_or_write(caller: &mut Caller<'_, HostState>, bytes: &[u8], ptr: i32, max: i32) -> i32 {
    if max == 0 {
        bytes.len() as i32
    } else {
        write_payload(caller, ptr, max, bytes)
    }
}

pub(crate) fn define(linker: &mut Linker<HostState>) -> Result<(), String> {
    define_services(linker).map_err(|error| error.to_string())?;
    define_comments(linker).map_err(|error| error.to_string())
}

fn define_services(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    linker.func_wrap(
        "vtcode",
        "host_service_status",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32, out: i32, max: i32| -> i32 {
            let Some(service) = read_guest_string(&mut caller, ptr, len) else {
                return fail(caller.data_mut(), "Invalid service");
            };
            let result = context(caller.data())
                .and_then(|context| context.status(&service))
                .and_then(|status| serde_json::to_vec(&status).map_err(|e| e.to_string()));
            match result {
                Ok(json) => size_or_write(&mut caller, &json, out, max),
                Err(error) => fail(caller.data_mut(), error),
            }
        },
    )?;
    linker.func_wrap(
        "vtcode",
        "host_service_manage",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> i32 {
            let Some(service) = read_guest_string(&mut caller, ptr, len) else {
                return fail(caller.data_mut(), "Invalid service");
            };
            let host = caller.data_mut();
            match context(host).and_then(|context| context.manage(&service, host.user_action)) {
                Ok(()) => 0,
                Err(error) => fail(host, error),
            }
        },
    )?;
    linker.func_wrap(
        "vtcode",
        "host_service_request",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> i32 {
            let Some(json) = read_guest_string(&mut caller, ptr, len) else {
                return fail(caller.data_mut(), "Invalid request");
            };
            let host = caller.data_mut();
            if host.service_requests.held.len() >= MAX_HELD {
                return fail(host, "Release finished requests before starting more");
            }
            let result = serde_json::from_str(&json)
                .map_err(|_| "Invalid request".to_owned())
                .and_then(|request| context(host)?.request(request, host.user_action));
            match result {
                Ok(pending) => {
                    let requests = &mut host.service_requests;
                    // Ids stay positive and are not reused while still held.
                    loop {
                        requests.next = requests.next.checked_add(1).unwrap_or(1);
                        if !requests.held.contains_key(&requests.next) {
                            break;
                        }
                    }
                    requests.held.insert(requests.next, pending);
                    requests.next
                }
                Err(error) => fail(host, error),
            }
        },
    )?;
    linker.func_wrap(
        "vtcode",
        "host_service_poll",
        |mut caller: Caller<'_, HostState>, id: i32| -> i32 {
            let host = caller.data_mut();
            let Some(pending) = host.service_requests.held.get(&id).cloned() else {
                return fail(host, "Unknown request");
            };
            let state = pending.peek(|result| match result {
                None => Ok(0),
                Some(Ok(reply)) => Ok(i32::from(reply.status)),
                Some(Err(error)) => Err(error.clone()),
            });
            state.unwrap_or_else(|error| {
                host.service_requests.held.remove(&id);
                fail(host, error)
            })
        },
    )?;
    linker.func_wrap(
        "vtcode",
        "host_service_read",
        |mut caller: Caller<'_, HostState>, id: i32, ptr: i32, max: i32| -> i32 {
            let Some(pending) = caller.data().service_requests.held.get(&id).cloned() else {
                return fail(caller.data_mut(), "Unknown request");
            };
            pending.peek(|result| match result {
                Some(Ok(reply)) => size_or_write(&mut caller, &reply.body, ptr, max),
                _ => fail(caller.data_mut(), "The request has not finished"),
            })
        },
    )?;
    linker.func_wrap(
        "vtcode",
        "host_service_release",
        |mut caller: Caller<'_, HostState>, id: i32| {
            caller.data_mut().service_requests.held.remove(&id);
        },
    )?;
    linker.func_wrap(
        "vtcode",
        "host_service_open_page",
        |mut caller: Caller<'_, HostState>,
         ptr: i32,
         len: i32,
         path_ptr: i32,
         path_len: i32|
         -> i32 {
            let service = read_guest_string(&mut caller, ptr, len);
            let path = read_guest_string(&mut caller, path_ptr, path_len);
            let (Some(service), Some(path)) = (service, path) else {
                return fail(caller.data_mut(), "Invalid page");
            };
            let host = caller.data_mut();
            match context(host).and_then(|context| context.page(&service, &path, host.user_action))
            {
                Ok(address) => {
                    // One page per action: a loop cannot open many tabs.
                    host.requested_page = Some(address);
                    0
                }
                Err(error) => fail(host, error),
            }
        },
    )?;
    Ok(())
}

fn define_comments(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    linker.func_wrap(
        "vtcode",
        "host_repository_info",
        |mut caller: Caller<'_, HostState>, ptr: i32, max: i32| -> i32 {
            let host = caller.data_mut();
            if !host.repository_access {
                return fail(
                    host,
                    "The extension did not declare the repository permission",
                );
            }
            // The size query and the read that follows see the same snapshot.
            if host.repository_info.is_none() {
                let root = host.workspace_root.clone();
                match extension_comments::repository_info(root.as_deref().map(Path::new)) {
                    Ok(json) => host.repository_info = Some(json),
                    Err(error) => return fail(host, error),
                }
            }
            let json = host.repository_info.clone().unwrap_or_default();
            size_or_write(&mut caller, &json, ptr, max)
        },
    )?;
    linker.func_wrap(
        "vtcode",
        "host_publish_comments",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> i32 {
            if len == 0 {
                caller.data_mut().comments = None;
                return 0;
            }
            if len as usize > extension_comments::MAX_JSON_BYTES {
                return fail(caller.data_mut(), "Comments are limited to 4 MiB");
            }
            let Some(json) = read_guest_string(&mut caller, ptr, len) else {
                return fail(caller.data_mut(), "Invalid comments");
            };
            let host = caller.data_mut();
            let root = host.workspace_root.clone();
            match CommentSet::parse(&json, root.as_deref().map(Path::new)) {
                Ok(set) => {
                    host.comments = Some(Arc::new(set));
                    0
                }
                Err(error) => fail(host, error),
            }
        },
    )?;
    linker.func_wrap(
        "vtcode",
        "host_notify",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32, failed: i32| {
            if let Some(text) = read_guest_string(&mut caller, ptr, len.min(4096)) {
                let text: String = crate::extension_services::clean_line(&text)
                    .chars()
                    .take(300)
                    .collect();
                // One per call, so a guest cannot flood the user.
                caller.data_mut().notice = Some((text, failed != 0));
            }
        },
    )?;
    linker.func_wrap(
        "vtcode",
        "host_register_event_handler",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| {
            if let Some(export) = read_guest_string(&mut caller, ptr, len) {
                caller.data_mut().event_handler = Some(export);
            }
        },
    )?;
    Ok(())
}
