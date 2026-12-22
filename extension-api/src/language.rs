//! Stateful language providers for API 3. Positions in LSP requests and results
//! use UTF-16. Edits use byte ranges into the previous UTF-8 snapshot.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Default, Deserialize)]
pub struct Update {
    pub uri: String,
    /// None for a workspace file, Some for a live editor snapshot.
    pub version: Option<i32>,
    /// None replaces the whole document.
    pub range: Option<[usize; 2]>,
    /// A project settings file named by the manifest's `configFiles`, such as
    /// `compile_commands.json`, rather than a source.
    #[serde(default)]
    pub config: bool,
    /// The folder or source list this file is built from, as a URI. Sent to
    /// providers with `onDemand`, whose sources can come from many projects.
    #[serde(default)]
    pub project: Option<String>,
    /// Where the file's includes lead, with `onDemand`: the spelling after
    /// its opening `"` or `<`, that character included, and the target URI.
    #[serde(default)]
    pub includes: Vec<(String, String)>,
}

/// What a provider with `onDemand` can ask the host to look for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Look {
    /// Files that seem to define the words, the nearest first.
    Definitions,
    /// Files with one of the words, in this project and those it includes from.
    Uses,
    /// The same, and in every project that includes from where the words are
    /// found. Slower: for explicit requests, not for views at the cursor.
    Everywhere,
    /// Files containing the text in any letter case.
    Text,
    /// Files whose include directives name these files.
    Includes,
    /// Paths of the headers in reach. They are listed, not loaded.
    Headers,
    /// Hardware sources that seem to instantiate the named modules.
    Instances,
}

/// Return this from `request` when the answer needs sources that are not
/// loaded. The host searches the project of the document and the projects it
/// includes from, sends the files it finds as updates, then calls
/// `vtcode/searched` with the same `look` and `words` and repeats the
/// request. `limited: true` there means files may be missing. Remember what was searched and do not ask for it again until
/// `vtcode/searched` arrives with `reset: true`. A request with
/// `vtcodeFinal: true` must be answered with what is there.
pub fn needs(look: Look, words: &[String]) -> Value {
    serde_json::json!({"vtcodeNeeds": {"look": look, "words": words}})
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "vtcode")]
unsafe extern "C" {
    fn language_fuel() -> i64;
}

/// Fuel left for the current call. Each call is metered, roughly one unit per
/// Wasm instruction. Ordinary queries and updates get 250 million plus 900
/// per byte that may need parsing. Workspace queries (references, rename,
/// hierarchies, implementation, workspace symbols, diagnostics and sidebar
/// views) get 2.5 billion. A call that runs out traps and the host restarts
/// the provider, so stop early and return partial results when this is low.
/// Native builds, such as unit tests, are unmetered.
pub fn fuel_remaining() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        unsafe { language_fuel() }.max(0) as u64
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        u64::MAX
    }
}

impl Update {
    pub fn apply(&self, source: &mut String, text: &str) {
        if let Some([start, end]) = self.range {
            source.replace_range(start..end, text);
        } else {
            source.clear();
            source.push_str(text);
        }
    }
}

pub trait LanguageServer: Default {
    fn update(&mut self, update: Update, text: &str);
    /// Return the LSP result only. Notifications ignore the return value.
    fn request(&mut self, method: &str, params: &Value) -> Value;
}

/// Secondary actions appear on right-click. The host adds "Copy" to copy titles.
#[derive(Debug, Serialize)]
pub struct RowAction {
    pub title: String,
    pub action: Action,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    Location(Value),
    Command(String),
    Copy(String),
}

/// Navigate inside an inspect view, independently of the editor cursor.
/// The host sends pushed tokens back in the next request's `trail` array.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Navigation {
    Push(String),
    Back(usize),
}

fn is_zero(depth: &u8) -> bool {
    *depth == 0
}

/// Sidebar rows use theme-aware host rendering. A location is an LSP Location.
#[derive(Debug, Default, Serialize)]
pub struct Row {
    pub label: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// Start a section folded. Users can expand it, or search through it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub collapsed: bool,
    /// Optional percentage (0–100) drawn next to the row detail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meter: Option<u8>,
    /// Enter follows this link. F12 opens the optional source location.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub navigation: Option<Navigation>,
    /// Opaque key for an expandable branch, unique within this inspect result.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Child rows immediately follow the expanded parent. Root rows use zero.
    #[serde(skip_serializing_if = "is_zero")]
    pub depth: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<RowAction>,
}

/// Publish a sidebar from a regular extension. Language providers instead
/// return rows directly in response to vtcode/sidebar and vtcode/inspect.
#[cfg(target_arch = "wasm32")]
pub fn publish_sidebar(id: &str, title: &str, rows: &[Row]) {
    if let Ok(content) = serde_json::to_string(rows) {
        crate::register_view(id, title, &content);
    }
}

#[doc(hidden)]
#[derive(Default)]
pub struct Runtime<S> {
    server: S,
    input: Vec<u8>,
    output: Vec<u8>,
}

impl<S: LanguageServer> Runtime<S> {
    pub fn reserve(&mut self, len: u32) -> *mut u8 {
        self.input.resize(len as usize, 0);
        self.input.as_mut_ptr()
    }

    pub fn handle(&mut self, header_len: u32) -> u64 {
        let (header, bytes) = self.input.split_at(header_len as usize);
        let mut message: Value = serde_json::from_slice(header).expect("language header");
        if message["method"] == "vtcode/update" {
            let update = serde_json::from_value(message["params"].take()).expect("document update");
            self.server
                .update(update, std::str::from_utf8(bytes).expect("UTF-8 source"));
            return 0;
        }
        let result = self.server.request(
            message["method"].as_str().unwrap_or_default(),
            &message["params"],
        );
        if result.is_null() {
            return 0;
        }
        self.output.clear();
        serde_json::to_writer(&mut self.output, &result).expect("language result");
        ((self.output.as_ptr() as u64) << 32) | self.output.len() as u64
    }
}

/// Export the two entry points for the isolated language worker. The normal
/// vtcode_activate export remains the UI entry point of the same module.
#[macro_export]
macro_rules! language_server {
    ($server:ty) => {
        #[cfg(target_arch = "wasm32")]
        mod vtcode_language_exports {
            use super::*;
            std::thread_local! {
                static SERVER: std::cell::RefCell<$crate::language::Runtime<$server>> = Default::default();
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn vtcode_language_reserve(len: u32) -> *mut u8 {
                SERVER.with(|s| s.borrow_mut().reserve(len))
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn vtcode_language_handle(header: u32) -> u64 {
                SERVER.with(|s| s.borrow_mut().handle(header))
            }
        }
    };
}
