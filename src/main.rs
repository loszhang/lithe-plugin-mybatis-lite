//! MyBatis Lite — a lightweight mapper ↔ XML navigation plugin for Lithe.
//!
//! This backend registers gutter actions on `.java` and `.xml` documents.
//! Collect reads the live document text, builds/refreshes a declaration-only
//! mapper index from the workspace file list, and puts an arrow next to each
//! mapped method / XML statement. Clicking an arrow reveals the paired file at
//! the matching position. No JDK, no JDT LS, no build import.

mod index;

use index::{build_index, Mapping};
use lithe_plugin_sdk::{Backend, BackendHandle, Context, FunctionError, PluginError, Value};
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

const BACKEND_NAME: &str = "mybatis-lite-backend";

// IDs that appear in plugin.json / the host protocol.
const COLLECT_FN: &str = "mybatisLite.collect";
const INVOKE_FN: &str = "mybatisLite.invoke";
const ACTION_BINDING: &str = "mybatisLite.gutter";

// Contexts are re-synced on `didChangeContexts`; this bounds the retry window
// during startup while the host finishes opening the workspace.
const SYNC_RETRIES: usize = 20;
const SYNC_INTERVAL: Duration = Duration::from_millis(200);
/// How long a scanned file list is reused before the next collect rescans it.
const INDEX_TTL: Duration = Duration::from_secs(120);

// A single index is shared by all calls. `root` is the workspace path, so all
// mappings use workspace-relative paths and remain valid across contexts.
#[derive(Default)]
struct Cache {
    root: Option<PathBuf>,
    mappings: Vec<Mapping>,
    /// True once the first successful build completed.
    ready: bool,
    /// When the file list was last scanned, so a long session picks up mappers
    /// added after it started without rescanning on every collect.
    scanned_at: Option<Instant>,
}

struct Service {
    handle: BackendHandle,
    cache: Arc<RwLock<Cache>>,
    registrations: Arc<Mutex<HashMap<String, Registration>>>,
    closed: Arc<Mutex<bool>>,
}

struct Registration {
    generation: u64,
    subscription: lithe_plugin_sdk::Subscription,
}

fn main() {
    let mut backend = Backend::new(BACKEND_NAME).version(env!("CARGO_PKG_VERSION"));
    let handle = backend.handle();

    let cache = Arc::new(RwLock::new(Cache::default()));
    let registrations = Arc::new(Mutex::new(HashMap::new()));
    let closed = Arc::new(Mutex::new(false));

    let service = Arc::new(Service {
        handle: handle.clone(),
        cache: Arc::clone(&cache),
        registrations: Arc::clone(&registrations),
        closed: Arc::clone(&closed),
    });

    backend
        .function(COLLECT_FN, {
            let service = Arc::clone(&service);
            move |params, context| service.collect(&params, &context)
        })
        .expect("a valid collect function ID");

    // Collect is called for every Java/XML document; keep its success out of
    // the diagnostics channel so the UI is not flooded.
    let _ = backend.suppress_success_diagnostics(COLLECT_FN);

    backend
        .function(INVOKE_FN, {
            let service = Arc::clone(&service);
            move |params, context| service.invoke(&params, &context)
        })
        .expect("a valid invoke function ID");

    let sync = Arc::clone(&service);
    backend.on_initialize(move |_| {
        sync.spawn_initial_sync();
        Ok(())
    });

    let sync = Arc::clone(&service);
    backend.on_contexts_changed(move |_| {
        sync.sync_contexts();
        Ok(())
    });

    let shutdown = Arc::clone(&service);
    backend.on_shutdown(move || shutdown.shutdown());

    std::process::exit(backend.listen());
}

impl Service {
    /// Registers gutter actions for every workspace context as soon as one is
    /// available. Uses editor/registerActions, which is independent of any LSP.
    fn spawn_initial_sync(self: &Arc<Self>) {
        let service = Arc::clone(self);
        std::thread::spawn(move || {
            for _ in 0..SYNC_RETRIES {
                if service.sync_contexts() {
                    return;
                }
                std::thread::sleep(SYNC_INTERVAL);
            }
        });
    }

    /// Returns true when at least one context was registered.
    fn sync_contexts(&self) -> bool {
        if *self.closed.lock().unwrap() {
            return false;
        }
        let host = self.handle.host();
        if !host.supports("lithe/host/editor/registerActions").unwrap_or(false) {
            return false;
        }
        let contexts = match host.workspace().list_contexts() {
            Ok(value) => value,
            Err(_) => return false,
        };
        let entries = contexts["contexts"].as_array().cloned().unwrap_or_default();
        if entries.is_empty() {
            return false;
        }

        let mut seen = HashMap::new();
        for entry in &entries {
            let context = match lithe_plugin_sdk::WorkspaceContext::from_value(entry) {
                Ok(context) => context,
                Err(_) => continue,
            };
            let id = context.context_id().to_string();
            seen.insert(id.clone(), context.generation());
            {
                let mut registrations = self.registrations.lock().unwrap();
                if let Some(existing) = registrations.get(&id) {
                    if existing.generation == context.generation() {
                        continue;
                    }
                    registrations.remove(&id);
                }
            }
            match host.editor().register_actions(
                &context,
                json!({
                    "id": ACTION_BINDING,
                    "function": COLLECT_FN,
                    "selector": {
                        "fileExtensions": ["java", "xml"],
                        "fileNames": []
                    }
                }),
            ) {
                Ok(subscription) => {
                    let mut registrations = self.registrations.lock().unwrap();
                    registrations.insert(
                        id,
                        Registration {
                            generation: context.generation(),
                            subscription,
                        },
                    );
                }
                Err(_) => continue,
            }
        }

        // Drop registrations for contexts that no longer exist.
        let stale: Vec<String> = {
            let registrations = self.registrations.lock().unwrap();
            registrations
                .keys()
                .filter(|id| !seen.contains_key(*id))
                .cloned()
                .collect()
        };
        {
            let mut registrations = self.registrations.lock().unwrap();
            for id in stale {
                registrations.remove(&id);
            }
        }
        !seen.is_empty()
    }

    fn shutdown(&self) {
        *self.closed.lock().unwrap() = true;
        let registrations: Vec<Registration> = {
            let mut registrations = self.registrations.lock().unwrap();
            registrations.drain().map(|(_, value)| value).collect()
        };
        for registration in registrations {
            let _ = registration.subscription.dispose();
        }
    }

    /// Resolves the first local workspace root (path + rootID).
    fn workspace_root(context: &Context) -> Result<(PathBuf, String), FunctionError> {
        let workspace = context
            .workspace_context()
            .ok_or_else(|| PluginError::new("mybatisLite.noWorkspace", "Open a workspace first."))?;
        let host = context.host();
        let full = host
            .workspace()
            .get_context(&workspace)
            .map_err(|error| FunctionError::internal(format!("workspace context: {error}")))?;
        let roots = host
            .workspace()
            .process_roots(&full)
            .map_err(|error| FunctionError::internal(format!("workspace roots: {error}")))?;
        for root in roots {
            if let lithe_plugin_sdk::ProcessRoot::Local { root_id, path } = root {
                return Ok((path, root_id));
            }
        }
        Err(PluginError::new(
            "mybatisLite.noRoot",
            "MyBatis Lite needs a local workspace (remote is not supported).",
        )
        .into())
    }

    /// Rebuilds the index from the workspace file list when the root changes.
    fn ensure_index(&self, context: &Context) -> Result<(), FunctionError> {
        let workspace = context
            .workspace_context()
            .ok_or_else(|| PluginError::new("mybatisLite.noWorkspace", "Open a workspace first."))?;
        let host = context.host();
        let full = host
            .workspace()
            .get_context(&workspace)
            .map_err(|error| FunctionError::internal(format!("workspace context: {error}")))?;
        let mut root = None;
        for entry in host
            .workspace()
            .process_roots(&full)
            .map_err(|error| FunctionError::internal(format!("workspace roots: {error}")))?
        {
            if let lithe_plugin_sdk::ProcessRoot::Local { root_id, path } = entry {
                root = Some((path, root_id));
                break;
            }
        }
        let Some((root_path, root_id)) = root else {
            return Err(PluginError::new(
                "mybatisLite.noRoot",
                "MyBatis Lite needs a local workspace (remote is not supported).",
            )
            .into());
        };

        // The cache answers first: a collect must not rescan a large workspace
        // while the document it belongs to has not changed.
        {
            let cache = self.cache.read().unwrap();
            let fresh = cache.ready
                && cache.root.as_deref() == Some(root_path.as_path())
                && cache.scanned_at.is_some_and(|at| at.elapsed() < INDEX_TTL);
            if fresh {
                return Ok(());
            }
        }

        // `workspace/findFiles` matches a substring of the file name (query),
        // not a glob. Two queries cover Java sources and mapper XML files.
        // It must be the workspace-scoped call: a bare host request carries no
        // context and the host refuses it.
        let mut paths = Vec::new();
        for query in [".java", ".xml"] {
            let mut cursor: Option<String> = None;
            loop {
                let mut params = json!({
                    "resource": { "rootID": root_id, "path": "" },
                    "query": query,
                    "limit": 2000
                });
                if let Some(value) = cursor.as_ref() {
                    params["cursor"] = json!(value);
                }
                let page = host
                    .workspace()
                    .find_files(&workspace, params)
                    .map_err(|error| FunctionError::internal(format!("findFiles: {error}")))?;
                for hit in page["matches"].as_array().into_iter().flatten() {
                    if let Some(path) = hit["path"].as_str() {
                        paths.push(path.to_string());
                    }
                }
                cursor = page["nextCursor"].as_str().map(str::to_string);
                if cursor.is_none() || page["isTruncated"].as_bool().unwrap_or(false) {
                    break;
                }
            }
        }
        if paths.is_empty() {
            return Ok(());
        }

        let mut cache = self.cache.write().unwrap();
        if cache.ready && cache.root.as_deref() == Some(root_path.as_path()) {
            return Ok(());
        }
        let mappings = build_index(&root_path, &paths, &HashMap::new())
            .map_err(|error| FunctionError::internal(format!("index: {error}")))?;
        cache.root = Some(root_path);
        cache.mappings = mappings;
        cache.ready = true;
        cache.scanned_at = Some(Instant::now());
        Ok(())
    }

    /// Host calls this with `{document: {documentID, version, path}, text}`.
    /// Returns `{actions: [...]}`; each action's invoke carries the target.
    fn collect(&self, params: &Value, context: &Context) -> Result<Value, FunctionError> {
        context.check_cancelled()?;
        let path = params["document"]["path"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if path.is_empty() {
            return Ok(json!({ "actions": [] }));
        }
        self.ensure_index(context)?;
        let text = params["text"].as_str().unwrap_or_default();

        let mappings = self.cache.read().unwrap().mappings.clone();
        Ok(json!({ "actions": build_actions(&path, text, &mappings) }))
    }

    /// Host calls this when an arrow is clicked. Returns a reveal location.
    fn invoke(&self, params: &Value, context: &Context) -> Result<Value, FunctionError> {
        context.check_cancelled()?;
        let target_path = params["targetPath"]
            .as_str()
            .ok_or_else(|| PluginError::new("mybatisLite.invalidParams", "Missing targetPath."))?;
        let line = params["line"].as_u64().unwrap_or(1) as usize;
        let character = params["character"].as_u64().unwrap_or(1) as usize;

        // Resolve the workspace root so the target URI is absolute.
        let (root, _) = Self::workspace_root(context)?;
        let absolute = root.join(target_path);
        let uri = file_uri(&absolute);

        // Index lines/columns are 1-based; LSP reveal locations are 0-based.
        let zero_line = line.saturating_sub(1);
        let zero_character = character.saturating_sub(1);
        Ok(json!({
            "reveal": {
                "locations": [{
                    "uri": uri,
                    "range": {
                        "start": { "line": zero_line, "character": zero_character },
                        "end": { "line": zero_line, "character": zero_character }
                    }
                }]
            }
        }))
    }
}

/// Builds the gutter actions for one document from the index.
///
/// Core validates every action against the live text and discards the whole
/// batch when one entry is invalid, so each range stays inside its own line.
fn build_actions(path: &str, text: &str, mappings: &[Mapping]) -> Vec<Value> {
    let lower = path.to_ascii_lowercase();
    let is_java = lower.ends_with(".java");
    let is_xml = lower.ends_with(".xml");
    if !is_java && !is_xml {
        return Vec::new();
    }
    let document = normalize_slashes(path);
    let mut actions = Vec::new();
    for (index, mapping) in mappings.iter().enumerate() {
        let (target, source) = if is_java {
            if normalize_slashes(&mapping.java_path) != document {
                continue;
            }
            (
                (&mapping.xml_path, mapping.xml_line, mapping.xml_character),
                (mapping.java_line, mapping.java_character),
            )
        } else {
            if normalize_slashes(&mapping.xml_path) != document {
                continue;
            }
            (
                (&mapping.java_path, mapping.java_line, mapping.java_character),
                (mapping.xml_line, mapping.xml_character),
            )
        };
        let (target_path, target_line, target_character) = target;
        let (source_line, source_character) = source;
        // Index lines/columns are 1-based UTF-16, as action ranges are.
        let Some((start_line, start_column, line_len)) =
            find_position(text, source_line, source_character, &mapping.statement_id)
        else {
            continue;
        };
        let end_column = (start_column + 1).min(line_len + 1);
        let title = if is_xml {
            format!(
                "MyBatis → {}",
                java_method_name(&mapping.namespace, &mapping.statement_id)
            )
        } else {
            format!("MyBatis → {}", mapping.statement_id)
        };
        actions.push(json!({
            "id": format!("mybatis-lite-{index}"),
            "title": title,
            "icon": "run",
            "range": {
                "start": { "line": start_line, "column": start_column },
                "end": { "line": start_line, "column": end_column }
            },
            "invoke": {
                "functionID": INVOKE_FN,
                "params": {
                    "targetPath": normalize_slashes(target_path),
                    "line": target_line,
                    "character": target_character
                }
            }
        }));
    }
    // The host refuses more than 1000 actions or a 1 MiB payload.
    actions.truncate(1000);
    actions
}

fn normalize_slashes(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches('/').to_string()
}

fn java_method_name(namespace: &str, statement_id: &str) -> String {
    let _ = namespace;
    statement_id.to_string()
}

/// Locates a symbol in the live document text for a gutter action range.
///
/// The index is built from the same text the editor holds (unsaved buffers are
/// passed through `text` in future revisions), so the 1-based UTF-16 position
/// from the index is normally exact. We still verify against the live text and
/// fall back to a search for `name` on the same line, which keeps arrows
/// attached to the right token after small edits.
fn find_position(
    text: &str,
    line: usize,
    character: usize,
    name: &str,
) -> Option<(usize, usize, usize)> {
    let target_line = line.saturating_sub(1);
    for (index, text_line) in text.split('\n').enumerate() {
        if index == target_line {
            let text_line = text_line.strip_suffix('\r').unwrap_or(text_line);
            let utf16_len = text_line.encode_utf16().count();
            let wanted = character.saturating_sub(1).min(utf16_len.saturating_sub(1));
            // Verify the character at the indexed column is the start of `name`.
            let prefix: String = text_line
                .encode_utf16()
                .take(wanted)
                .map(|unit| char::from_u32(unit as u32).unwrap_or('\u{fffd}'))
                .collect();
            if prefix.starts_with(name) || text_line.find(name) == Some(wanted) {
                return Some((line, character.min(utf16_len + 1), utf16_len));
            }
            // Fallback: if the symbol moved on this line, point at its new home.
            if let Some(offset) = text_line.find(name) {
                let column = text_line[..offset].encode_utf16().count() + 1;
                return Some((line, column, utf16_len));
            }
            return Some((line, character.min(utf16_len + 1), utf16_len));
        }
    }
    None
}

/// Builds a `file://` URI from an absolute path, encoding only characters that
/// are illegal in URIs while preserving '/' and the Windows drive colon.
fn file_uri(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    let with_leading_slash = if normalized.starts_with('/') {
        normalized
    } else {
        format!("/{normalized}")
    };
    let mut encoded = String::with_capacity(with_leading_slash.len() + 8);
    for byte in with_leading_slash.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9'
            | b'/' | b'-' | b'_' | b'.' | b'~' | b':' => encoded.push(byte as char),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    format!("file://{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::build_index;

    /// Mirrors the checks Core runs on an action batch: one bad entry rejects
    /// all of them, so a silent mistake here means no arrows at all.
    fn assert_core_accepts(text: &str, actions: &[Value], target_suffix: &str) {
        let normalized = text.replace("\r\n", "\n");
        let lines: Vec<&str> = normalized.split('\n').collect();
        let mut ids = std::collections::BTreeSet::new();
        for action in actions {
            let id = action["id"].as_str().unwrap();
            assert!(!id.is_empty() && ids.insert(id), "duplicate or empty id {id}");
            assert!(!action["title"].as_str().unwrap().trim().is_empty());
            assert_eq!(action["icon"], "run", "icon must be one the host declares");
            let start_line = action["range"]["start"]["line"].as_u64().unwrap() as usize;
            let start_column = action["range"]["start"]["column"].as_u64().unwrap() as usize;
            let end_column = action["range"]["end"]["column"].as_u64().unwrap() as usize;
            assert!(start_line >= 1 && start_line <= lines.len());
            assert!(start_column >= 1 && end_column >= start_column);
            let line = lines[start_line - 1];
            assert!(
                end_column <= line.encode_utf16().count() + 1,
                "{id} ends past its line"
            );
            assert_eq!(action["invoke"]["functionID"], INVOKE_FN);
            let target = action["invoke"]["params"]["targetPath"].as_str().unwrap();
            assert!(target.ends_with(target_suffix), "{target}");
        }
    }

    #[test]
    fn a_realistic_mapper_gets_valid_actions_both_ways() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/real");
        let java_rel = "src/main/java/com/lz/dao/TFeeGasInvoiceHeaderMapper.java";
        let xml_rel = "src/main/resources/mapper/TFeeGasInvoiceHeaderMapper.xml";
        let mappings = build_index(
            &root,
            &[java_rel.to_string(), xml_rel.to_string()],
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(mappings.len(), 4, "four statements in the fixture");

        let java_text = std::fs::read_to_string(root.join(java_rel)).unwrap();
        let forward = build_actions(java_rel, &java_text, &mappings);
        assert_eq!(forward.len(), 4, "every method gets an arrow");
        assert_core_accepts(&java_text, &forward, ".xml");

        let xml_text = std::fs::read_to_string(root.join(xml_rel)).unwrap();
        let backward = build_actions(xml_rel, &xml_text, &mappings);
        assert_eq!(backward.len(), 4, "every statement gets an arrow");
        assert_core_accepts(&xml_text, &backward, ".java");
    }

    #[test]
    fn an_unrelated_document_gets_no_actions() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/real");
        let mappings = build_index(
            &root,
            &[
                "src/main/java/com/lz/dao/TFeeGasInvoiceHeaderMapper.java".to_string(),
                "src/main/resources/mapper/TFeeGasInvoiceHeaderMapper.xml".to_string(),
            ],
            &HashMap::new(),
        )
        .unwrap();
        assert!(build_actions("src/main/java/com/lz/dao/Other.java", "class Other {}", &mappings).is_empty());
        assert!(build_actions("pom.xml", "<project/>", &mappings).is_empty());
        assert!(build_actions("README.md", "# x", &mappings).is_empty());
    }

    #[test]
    fn file_uri_handles_windows_and_unicode_paths() {
        assert_eq!(
            file_uri(Path::new(r"C:\proj\中文\UserMapper.xml")),
            "file:///C:/proj/%E4%B8%AD%E6%96%87/UserMapper.xml"
        );
        assert_eq!(
            file_uri(Path::new("/home/me/UserMapper.java")),
            "file:///home/me/UserMapper.java"
        );
    }

    #[test]
    fn find_position_falls_back_to_symbol_on_line() {
        let text = "public interface Mapper {\n    int selectById(Long id);\n}\n";
        // The third value is the line length in UTF-16 units, so the caller can
        // keep the action range inside the line core validates against.
        assert_eq!(find_position(text, 2, 9, "selectById"), Some((2, 9, 28)));
        assert_eq!(find_position(text, 2, 1, "selectById"), Some((2, 9, 28)));
        assert_eq!(find_position(text, 99, 1, "x"), None);
    }

    #[test]
    fn a_position_past_the_line_end_stays_valid_for_core() {
        // Core rejects a column beyond `length + 1`, and one invalid action
        // discards the whole batch, so an out-of-range index falls back to the
        // symbol it names.
        let text = "abc\nselectById";
        let (line, column, length) = find_position(text, 2, 99, "selectById").unwrap();
        assert_eq!((line, column, length), (2, 1, 10));
        assert_eq!((column + 1).min(length + 1), 2);
    }
}
