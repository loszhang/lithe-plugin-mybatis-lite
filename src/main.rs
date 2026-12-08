//! MyBatis Lite — a lightweight mapper ↔ XML navigation plugin for Lithe.
//!
//! This backend registers gutter actions on `.java` and `.xml` documents.
//! Collect reads the live document text, pairs it with the workspace index,
//! and puts an arrow next to each mapped method / XML statement. Clicking an
//! arrow reveals the paired file at the matching position. No JDK, no JDT LS,
//! no build import.

use lithe_plugin_mybatis_lite::files;
use lithe_plugin_mybatis_lite::index::{Pair, Workspace};
use lithe_plugin_sdk::{
    Backend, BackendHandle, Context, FunctionError, PluginError, Value, WorkspaceContext,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

const BACKEND_NAME: &str = "mybatis-lite-backend";

// IDs that appear in plugin.json / the host protocol.
const COLLECT_FN: &str = "mybatisLite.collect";
const INVOKE_FN: &str = "mybatisLite.invoke";
const DEFINITION_FN: &str = "mybatisLite.definition";
const ACTION_BINDING: &str = "mybatisLite.gutter";
/// The id of the `definition` provider registration, unique per context.
const PROVIDER_BINDING: &str = "mybatis-lite-definitions";

// Contexts are re-synced on `didChangeContexts`; this bounds the retry window
// during startup while the host finishes opening the workspace.
const SYNC_RETRIES: usize = 20;
const SYNC_INTERVAL: Duration = Duration::from_millis(200);

/// How long an index is reused before the next collect refreshes it.
const INDEX_TTL: Duration = Duration::from_secs(300);

// A single index is shared by all calls. `root` is the workspace path, so all
// mappings use workspace-relative paths and remain valid across contexts.
#[derive(Default)]
struct Cache {
    root: Option<PathBuf>,
    workspace: Option<Arc<Workspace>>,
    /// When the index was built, so a long session picks up mappers added
    /// after it started.
    scanned_at: Option<Instant>,
    /// True while a refresh runs in the background.
    refreshing: bool,
}

struct Service {
    handle: BackendHandle,
    cache: Arc<RwLock<Cache>>,
    /// Serialises index builds, so two collects never build at once.
    build_lock: Arc<Mutex<()>>,
    registrations: Arc<Mutex<HashMap<String, Registration>>>,
    closed: Arc<Mutex<bool>>,
    /// The action icons the host declares; Core refuses any other.
    icons: Arc<Mutex<Option<Vec<String>>>>,
}

struct Registration {
    generation: u64,
    subscription: lithe_plugin_sdk::Subscription,
    /// The `editor/registerProviders` subscription of the same context.
    providers: Option<String>,
}

use std::collections::HashMap;

fn main() {
    let mut backend = Backend::new(BACKEND_NAME).version(env!("CARGO_PKG_VERSION"));
    let handle = backend.handle();

    let cache = Arc::new(RwLock::new(Cache::default()));
    let registrations = Arc::new(Mutex::new(HashMap::new()));
    let closed = Arc::new(Mutex::new(false));

    let service = Arc::new(Service {
        handle: handle.clone(),
        cache: Arc::clone(&cache),
        build_lock: Arc::new(Mutex::new(())),
        registrations: Arc::clone(&registrations),
        closed: Arc::clone(&closed),
        icons: Arc::new(Mutex::new(None)),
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

    backend
        .function(DEFINITION_FN, {
            let service = Arc::clone(&service);
            move |params, context| service.definition(&params, &context)
        })
        .expect("a valid definition function ID");
    let _ = backend.suppress_success_diagnostics(DEFINITION_FN);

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
    fn sync_contexts(self: &Arc<Self>) -> bool {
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
            let context = match WorkspaceContext::from_value(entry) {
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
            let subscription = match host.editor().register_actions(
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
                Ok(subscription) => subscription,
                Err(_) => continue,
            };

            // A `definition` provider is what puts the arrow on the keyboard:
            // the host merges plugin locations into its own answer for
            // Go to Declaration. A host without the method keeps the arrows.
            let providers = self.register_providers(&host, &context);

            let mut registrations = self.registrations.lock().unwrap();
            registrations.insert(
                id,
                Registration {
                    generation: context.generation(),
                    subscription,
                    providers,
                },
            );
        }

        // Index the workspace while the user is still opening files, so the
        // first collect does not have to wait for the listing.
        if let Ok(root) = Self::root_of(&host, &Self::first_context(&entries)) {
            self.warm_up(root);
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

    /// Registers the `definition` provider for Java documents.
    ///
    /// The host merges plugin locations into the language server's answer for
    /// Go to Declaration, so a mapper call in a service resolves to its XML
    /// statement even though no language server knows about MyBatis.
    fn register_providers(
        &self,
        host: &lithe_plugin_sdk::Host,
        context: &WorkspaceContext,
    ) -> Option<String> {
        if !host
            .supports("lithe/host/editor/registerProviders")
            .unwrap_or(false)
        {
            diag("registerProviders supports=false");
            return None;
        }
        let answer = host.request(
            "lithe/host/editor/registerProviders",
            json!({
                "context": {
                    "contextID": context.context_id(),
                    "generation": context.generation()
                },
                "id": PROVIDER_BINDING,
                "selector": { "fileExtensions": ["java"], "fileNames": [], "languages": [] },
                "providers": { "definition": { "function": DEFINITION_FN } }
            }),
        );
        match answer {
            Ok(answer) => {
                let id = answer["subscriptionID"].as_str().map(str::to_string);
                diag(format!("registerProviders ok subscription={id:?}"));
                id
            }
            Err(error) => {
                diag(format!("registerProviders failed: {error}"));
                eprintln!("mybatis-lite: definition provider not registered: {error}");
                None
            }
        }
    }

    fn shutdown(&self) {
        *self.closed.lock().unwrap() = true;
        let registrations: Vec<Registration> = {
            let mut registrations = self.registrations.lock().unwrap();
            registrations.drain().map(|(_, value)| value).collect()
        };
        let subscriptions = self.handle.host().subscriptions();
        for registration in registrations {
            if let Some(id) = registration.providers {
                let _ = subscriptions.dispose(&id);
            }
            let _ = registration.subscription.dispose();
        }
    }

    /// The first workspace context that names a local folder.
    fn first_context(entries: &[Value]) -> WorkspaceContext {
        entries
            .iter()
            .filter_map(|entry| WorkspaceContext::from_value(entry).ok())
            .next()
            .expect("the caller checked that a context exists")
    }

    /// The workspace's local folder, as the host names it.
    fn workspace_root(context: &Context) -> Result<PathBuf, FunctionError> {
        let workspace = context
            .workspace_context()
            .ok_or_else(|| PluginError::new("mybatisLite.noWorkspace", "Open a workspace first."))?;
        Self::root_of(context.host(), &workspace)
    }

    /// The local folder of a workspace context.
    fn root_of(
        host: &lithe_plugin_sdk::Host,
        workspace: &WorkspaceContext,
    ) -> Result<PathBuf, FunctionError> {
        let full = host
            .workspace()
            .get_context(workspace)
            .map_err(|error| {
                PluginError::new(
                    "mybatisLite.workspaceUnavailable",
                    format!("The workspace context is unavailable: {error}"),
                )
            })?;
        let folder = full["folders"]
            .as_array()
            .and_then(|folders| folders.first())
            .and_then(|folder| folder["path"].as_str())
            .filter(|path| !path.is_empty())
            .ok_or_else(|| {
                PluginError::new(
                    "mybatisLite.noRoot",
                    "MyBatis Lite needs a local workspace (remote is not supported).",
                )
            })?;
        Ok(PathBuf::from(folder))
    }

    /// The index of the workspace, building it when it is missing.
    ///
    /// A build lists the workspace's Java and XML files and reads the mapper
    /// XMLs. It runs once; later collects reuse the index.
    fn index(&self, context: &Context) -> Result<Arc<Workspace>, FunctionError> {
        let root = Self::workspace_root(context)?;

        // The cache answers first: a collect must not rebuild a large
        // workspace while the document it belongs to has not changed.
        {
            let cache = self.cache.read().unwrap();
            if let Some(workspace) = cache.workspace.as_ref() {
                if cache.root.as_deref() == Some(root.as_path()) {
                    return Ok(Arc::clone(workspace));
                }
            }
        }

        // One build at a time; a collect that waits for another one reuses
        // its result instead of building the same index twice.
        let _guard = self.build_lock.lock().unwrap();
        {
            let cache = self.cache.read().unwrap();
            if let Some(workspace) = cache.workspace.as_ref() {
                if cache.root.as_deref() == Some(root.as_path()) {
                    return Ok(Arc::clone(workspace));
                }
            }
        }

        let workspace = Arc::new(build_workspace(&root)?);
        let mut cache = self.cache.write().unwrap();
        cache.root = Some(root);
        cache.workspace = Some(Arc::clone(&workspace));
        cache.scanned_at = Some(Instant::now());
        cache.refreshing = false;
        Ok(workspace)
    }

    /// Builds the index in the background, before the first document asks.
    ///
    /// Listing a large workspace takes a moment; doing it here keeps the
    /// first collect, which the host bounds tightly, short.
    fn warm_up(self: &Arc<Self>, root: PathBuf) {
        {
            let cache = self.cache.read().unwrap();
            if cache.workspace.is_some() && cache.root.as_deref() == Some(root.as_path()) {
                return;
            }
        }
        let service = Arc::clone(self);
        std::thread::spawn(move || {
            let Ok(workspace) = build_workspace(&root) else {
                return;
            };
            let mut cache = service.cache.write().unwrap();
            if cache.root.as_deref() == Some(root.as_path()) {
                return;
            }
            cache.root = Some(root);
            cache.workspace = Some(Arc::new(workspace));
            cache.scanned_at = Some(Instant::now());
        });
    }

    /// Refreshes the index in the background when it grew stale.
    ///
    /// A collect never waits for this: it answers with the index it has, and
    /// the next collect uses the refreshed one.
    fn refresh_in_background(self: &Arc<Self>, context: &Context) {
        let stale = {
            let cache = self.cache.read().unwrap();
            cache.scanned_at.is_none_or(|at| at.elapsed() >= INDEX_TTL)
        };
        if !stale {
            return;
        }
        {
            let mut cache = self.cache.write().unwrap();
            if cache.refreshing {
                return;
            }
            cache.refreshing = true;
        }
        let service = Arc::clone(self);
        let root = match Self::workspace_root(context) {
            Ok(root) => root,
            Err(_) => {
                self.cache.write().unwrap().refreshing = false;
                return;
            }
        };
        std::thread::spawn(move || {
            match build_workspace(&root) {
                Ok(workspace) => {
                    let mut cache = service.cache.write().unwrap();
                    if cache.root.as_deref() == Some(root.as_path()) {
                        cache.workspace = Some(Arc::new(workspace));
                        cache.scanned_at = Some(Instant::now());
                    }
                }
                Err(error) => {
                    eprintln!("mybatis-lite: index refresh failed: {error}");
                }
            }
            service.cache.write().unwrap().refreshing = false;
        });
    }

    /// The action icons the host declares.
    ///
    /// Core refuses any icon the host does not draw, and it refuses the whole
    /// batch when one icon is unknown, so the list is read once from the host
    /// and every action uses an icon from it.
    fn host_icons(self: &Arc<Self>) -> Vec<String> {
        let mut cached = self.icons.lock().unwrap();
        if let Some(icons) = cached.as_ref() {
            return icons.clone();
        }
        let icons = self
            .handle
            .host()
            .capabilities()
            .ok()
            .and_then(|capabilities| {
                capabilities["services"]["editor"]["options"]["actionIcons"]
                    .as_array()
                    .map(|icons| {
                        icons
                            .iter()
                            .filter_map(|icon| icon.as_str().map(str::to_string))
                            .collect::<Vec<String>>()
                    })
            })
            .filter(|icons| !icons.is_empty())
            .unwrap_or_default();
        *cached = Some(icons.clone());
        icons
    }

    /// The icon a gutter action draws.
    ///
    /// The host draws a navigation arrow for `navigate-implementations` and
    /// `navigate-super`; a host that declares neither still needs an icon it
    /// knows, so the first declared one is the last resort.
    fn action_icon(self: &Arc<Self>, preferred: &[&str]) -> String {
        let icons = self.host_icons();
        for name in preferred {
            if icons.iter().any(|icon| icon == name) {
                return (*name).to_string();
            }
        }
        icons.first().cloned().unwrap_or_else(|| "run".to_string())
    }

    /// Host calls this with `{document: {documentID, version, path}, text}`.
    /// Returns `{actions: [...]}`; each action's invoke carries the target.
    fn collect(self: &Arc<Self>, params: &Value, context: &Context) -> Result<Value, FunctionError> {
        context.check_cancelled()?;
        let path = params["document"]["path"].as_str().unwrap_or_default();
        let text = params["text"].as_str().unwrap_or_default();
        if !is_source_path(path) {
            return Ok(json!({ "actions": [] }));
        }

        let workspace = self.index(context)?;
        let is_java = path.to_ascii_lowercase().ends_with(".java");
        let pairs = if is_java {
            // A mapper interface declares the statements; a service calls them.
            // Both point at the same XML.
            let mut pairs = workspace.pairs_for_java(text);
            pairs.extend(workspace.calls_for_java(text));
            pairs
        } else {
            workspace.pairs_for_xml(text)
        };

        self.refresh_in_background(context);

        // The arrow points from the Java interface down to its XML statement,
        // and from the XML statement up to the interface. `navigate-implementations`
        // is the host's downward navigation lane, which is what Go to
        // Implementation (Ctrl+Alt+B) triggers when no server answers.
        let icon = if is_java {
            self.action_icon(&["navigate-implementations", "run"])
        } else {
            self.action_icon(&["navigate-super", "run"])
        };
        Ok(json!({ "actions": build_actions(path, text, &pairs, &icon) }))
    }

    /// The `definition` provider: where an XML statement sits for a position.
    ///
    /// The host calls this with `{document: {documentID, version}, position:
    /// {line, character}}`, both zero-based, and merges the answer into the
    /// language server's. The document text is read from the live buffer, so
    /// an unsaved call site still resolves.
    fn definition(self: &Arc<Self>, params: &Value, context: &Context) -> Result<Value, FunctionError> {
        context.check_cancelled()?;
        let document_id = params["document"]["documentID"].as_str().unwrap_or_default();
        if document_id.is_empty() {
            return Ok(Value::Null);
        }
        let line = params["position"]["line"].as_u64().unwrap_or(0) as usize;
        let character = params["position"]["character"].as_u64().unwrap_or(0) as usize;

        let workspace = context.workspace_context().ok_or_else(|| {
            PluginError::new("mybatisLite.noWorkspace", "Open a workspace first.")
        })?;
        let snapshot = context
            .host()
            .documents()
            .get_snapshot(&workspace, json!({ "documentID": document_id }))
            .map_err(|error| {
                PluginError::new(
                    "mybatisLite.snapshotFailed",
                    format!("MyBatis Lite could not read the document: {error}"),
                )
            })?;
        let text = snapshot["text"].as_str().unwrap_or_default();
        if text.is_empty() {
            diag("definition without document text");
            return Ok(Value::Null);
        }
        let path = snapshot["document"]["path"].as_str().unwrap_or_default().to_string();

        // Provider positions are zero-based; the index speaks 1-based UTF-16.
        let line = line + 1;
        let character = character + 1;
        let index = self.index(context)?;
        // Two places name an XML statement: a mapper interface declares it, and
        // a service calls it. Both answer, so the shortcut works from either.
        let mut candidates = index.pairs_for_java(text);
        candidates.extend(index.calls_for_java(text));
        let hit = pair_at(&candidates, line, character);
        diag(format!(
            "definition {path} at {line}:{character} candidates={} hit={} | {}",
            candidates.len(),
            hit.is_some(),
            index.debug_java(text)
        ));
        let Some(pair) = hit else {
            return Ok(Value::Null);
        };

        let root = Self::workspace_root(context)?;
        let absolute = root.join(Path::new(&pair.target_path));
        let target_line = pair.target_line.saturating_sub(1);
        let target_column = pair.target_column.saturating_sub(1);
        Ok(json!([{
            "uri": file_uri(&absolute),
            "range": {
                "start": { "line": target_line, "character": target_column },
                "end": {
                    "line": target_line,
                    "character": target_column + pair.statement_id.encode_utf16().count()
                }
            }
        }]))
    }

    /// Host calls this when an arrow is clicked. Returns a reveal location.
    ///
    /// The host wraps the action's own parameters in a `data` envelope and
    /// adds the document it came from, so the target is read from there.
    fn invoke(&self, params: &Value, context: &Context) -> Result<Value, FunctionError> {
        context.check_cancelled()?;
        let (target_path, line, character) = read_invoke_target(params)?;

        // Resolve the workspace root so the target URI is absolute.
        let root = Self::workspace_root(context)?;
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

/// The pairing a caret position names, when one covers it.
///
/// The character may sit anywhere on the method name, including one past its
/// last letter, so the cursor just after `selectById` still resolves.
fn pair_at(pairs: &[Pair], line: usize, character: usize) -> Option<&Pair> {
    pairs.iter().find(|pair| {
        pair.source_line == line
            && character >= pair.source_column
            && character <= pair.source_end_column
    })
}

/// Reads the target of a clicked arrow from the host's invoke parameters.
///
/// The host wraps the action's own parameters in a `data` envelope and adds
/// the document the action came from; the target lives inside that envelope.
fn read_invoke_target(params: &Value) -> Result<(&str, usize, usize), FunctionError> {
    let data = &params["data"];
    let target_path = data["targetPath"]
        .as_str()
        .ok_or_else(|| PluginError::new("mybatisLite.invalidParams", "Missing targetPath."))?;
    let line = data["line"].as_u64().unwrap_or(1) as usize;
    let character = data["character"].as_u64().unwrap_or(1) as usize;
    Ok((target_path, line, character))
}

/// Appends a diagnostic line to the OS temp directory.
///
/// A provider that answers nothing leaves the host with nothing to show and
/// no log line either, which makes a silent `null` the hardest failure to
/// diagnose from outside. The file is bounded and is written only when a
/// document is collected or a definition is asked for.
fn diag(message: impl AsRef<str>) {
    use std::io::Write;
    let path = std::env::temp_dir().join("mybatis-lite-diag.log");
    let large = std::fs::metadata(&path).map(|meta| meta.len() > 200_000).unwrap_or(false);
    if large {
        let _ = std::fs::write(&path, "");
    }
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{seconds} {}", message.as_ref());
    }
}

/// Builds the index of a workspace root.
fn build_workspace(root: &Path) -> Result<Workspace, FunctionError> {
    let paths = files::list_source_files(root);
    Workspace::build(root, &paths).map_err(|error| {
        PluginError::new(
            "mybatisLite.indexFailed",
            format!("MyBatis Lite could not index the workspace: {error}"),
        )
        .into()
    })
}

/// Builds the gutter actions for one document from its pairings.
///
/// Core validates every action against the live text and discards the whole
/// batch when one entry is invalid, so each range stays inside its own line.
fn build_actions(path: &str, text: &str, pairs: &[Pair], icon: &str) -> Vec<Value> {
    if pairs.is_empty() {
        return Vec::new();
    }
    let lower = path.to_ascii_lowercase();
    let is_java = lower.ends_with(".java");
    let is_xml = lower.ends_with(".xml");
    if !is_java && !is_xml {
        return Vec::new();
    }
    let mut actions = Vec::new();
    for (index, pair) in pairs.iter().enumerate() {
        // The pairing was read from this text, so the position is exact; a
        // range outside its line would make Core discard the whole batch.
        let Some((line, column, end_column)) = clamp_to_line(text, pair.source_line, pair.source_column, pair.source_end_column) else {
            continue;
        };
        let title = if is_xml {
            format!("MyBatis → {}", pair.statement_id)
        } else {
            format!("MyBatis → {}", pair.statement_id)
        };
        actions.push(json!({
            "id": format!("mybatis-lite-{index}"),
            "title": title,
            "icon": icon,
            "range": {
                "start": { "line": line, "column": column },
                "end": { "line": line, "column": end_column }
            },
            "invoke": {
                "functionID": INVOKE_FN,
                "params": {
                    "targetPath": pair.target_path.replace('\\', "/"),
                    "line": pair.target_line,
                    "character": pair.target_column
                }
            }
        }));
    }
    // The host refuses more than 1000 actions or a 1 MiB payload.
    actions.truncate(1000);
    actions
}

/// Keeps a range inside the line it names, as Core validates it.
///
/// The pairing was read from the same text the editor holds, so the position
/// is normally exact; this keeps a stale index from rejecting the batch.
fn clamp_to_line(
    text: &str,
    line: usize,
    column: usize,
    end_column: usize,
) -> Option<(usize, usize, usize)> {
    let text_line = text.split('\n').nth(line.checked_sub(1)?)?;
    let text_line = text_line.strip_suffix('\r').unwrap_or(text_line);
    let length = text_line.encode_utf16().count();
    if length == 0 {
        return None;
    }
    let column = column.clamp(1, length + 1);
    let end_column = end_column.clamp(column, length + 1);
    Some((line, column, end_column))
}

fn is_source_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".java") || lower.ends_with(".xml")
}

/// Builds a `file://` URI from an absolute path, encoding only characters that
/// are illegal in URIs while preserving '/' and the Windows drive colon.
fn file_uri(path: &Path) -> String {
    let mut normalized = path.to_string_lossy().replace('\\', "/");
    // Windows names a path verbatim as `\\?\D:\…`; the prefix has no place
    // in a URI, and the `?` would be read as its query separator.
    if let Some(stripped) = normalized.strip_prefix("//?/") {
        normalized = stripped.to_string();
    }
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
    use lithe_plugin_mybatis_lite::index::Workspace;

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
            let icon = action["icon"].as_str().unwrap();
            assert!(
                HOST_ICONS.contains(&icon),
                "the host does not declare the icon {icon}"
            );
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

    /// The icons the Lithe desktop declares; Core refuses any other.
    const HOST_ICONS: [&str; 13] = [
        "run",
        "run-all",
        "debug",
        "test",
        "test-passed",
        "test-failed",
        "test-skipped",
        "navigate-super",
        "navigate-implementations",
        "navigate-implemented",
        "navigate-implementing",
        "navigate-overridden",
        "navigate-overriding",
    ];

    fn fixture_workspace() -> (PathBuf, Workspace) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/real");
        let workspace = Workspace::build(
            &root,
            &[
                "src/main/java/com/lz/dao/TFeeGasInvoiceHeaderMapper.java".to_string(),
                "src/main/resources/mapper/TFeeGasInvoiceHeaderMapper.xml".to_string(),
            ],
        )
        .unwrap();
        (root, workspace)
    }

    #[test]
    fn a_realistic_mapper_gets_valid_actions_both_ways() {
        let (root, workspace) = fixture_workspace();

        let java_rel = "src/main/java/com/lz/dao/TFeeGasInvoiceHeaderMapper.java";
        let java_text = std::fs::read_to_string(root.join(java_rel)).unwrap();
        let forward = build_actions(java_rel, &java_text, &workspace.pairs_for_java(&java_text), "navigate-implementations");
        assert_eq!(forward.len(), 4, "every method gets an arrow");
        assert_core_accepts(&java_text, &forward, ".xml");

        let xml_rel = "src/main/resources/mapper/TFeeGasInvoiceHeaderMapper.xml";
        let xml_text = std::fs::read_to_string(root.join(xml_rel)).unwrap();
        let backward = build_actions(xml_rel, &xml_text, &workspace.pairs_for_xml(&xml_text), "navigate-super");
        assert_eq!(backward.len(), 4, "every statement gets an arrow");
        assert_core_accepts(&xml_text, &backward, ".java");
    }

    #[test]
    fn a_service_document_gets_arrows_on_its_calls() {
        let (root, workspace) = fixture_workspace();
        let service_rel = "src/main/java/com/lz/service/impl/GasInvoiceServiceImpl.java";
        let text = std::fs::read_to_string(root.join(service_rel)).unwrap();
        let pairs = workspace.calls_for_java(&text);
        let actions = build_actions(service_rel, &text, &pairs, "navigate-implementations");
        assert_eq!(actions.len(), 4, "every mapper call gets an arrow");
        assert_core_accepts(&text, &actions, ".xml");
        // The downward navigation lane is what Go to Implementation triggers.
        assert_eq!(actions[0]["icon"], "navigate-implementations");
    }

    #[test]
    fn a_caret_on_a_call_names_it() {
        let (root, workspace) = fixture_workspace();
        let text = std::fs::read_to_string(
            root.join("src/main/java/com/lz/service/impl/GasInvoiceServiceImpl.java"),
        )
        .unwrap();
        let calls = workspace.calls_for_java(&text);
        let call = calls
            .iter()
            .find(|call| call.statement_id == "selectByCompany")
            .expect("the fixture calls selectByCompany");

        assert!(pair_at(&calls, call.source_line, call.source_column).is_some());
        assert!(
            pair_at(&calls, call.source_line, call.source_end_column).is_some(),
            "the caret just after the name still resolves"
        );
        assert!(
            pair_at(&calls, call.source_line, call.source_column - 1).is_none(),
            "the receiver is not the call"
        );
        assert!(pair_at(&calls, call.source_line + 1, call.source_column).is_none());
    }

    #[test]
    fn a_caret_on_an_interface_method_also_names_its_statement() {
        let (root, workspace) = fixture_workspace();
        let rel = "src/main/java/com/lz/dao/TFeeGasInvoiceHeaderMapper.java";
        let text = std::fs::read_to_string(root.join(rel)).unwrap();
        let mut pairs = workspace.pairs_for_java(&text);
        pairs.extend(workspace.calls_for_java(&text));
        assert_eq!(pairs.len(), 4, "an interface declares, it does not call");

        let pair = pairs
            .iter()
            .find(|pair| pair.statement_id == "selectById")
            .expect("the fixture declares selectById");
        let found = pair_at(&pairs, pair.source_line, pair.source_column)
            .expect("Go to Declaration on a mapper method resolves");
        assert_eq!(
            found.target_path,
            "src/main/resources/mapper/TFeeGasInvoiceHeaderMapper.xml"
        );
    }

    #[test]
    fn an_unrelated_document_gets_no_actions() {
        assert!(build_actions("src/main/java/com/lz/dao/Other.java", "class Other {}", &[], "run").is_empty());
        assert!(build_actions("pom.xml", "<project/>", &[], "run").is_empty());
        assert!(build_actions("README.md", "# x", &[], "run").is_empty());
    }

    #[test]
    fn a_range_is_kept_inside_its_line() {
        let text = "abc\nselectById";
        // The line is ten UTF-16 units long, so Core accepts a column up to
        // eleven — one past the last character.
        let (line, column, end) = clamp_to_line(text, 2, 99, 120).unwrap();
        assert_eq!(line, 2);
        assert_eq!(column, 11);
        assert_eq!(end, 11);
        assert!(clamp_to_line(text, 99, 1, 1).is_none());
        // An empty line holds no position Core accepts.
        assert!(clamp_to_line("a\n\nb", 2, 1, 1).is_none());
    }

    #[test]
    fn an_invoke_reads_its_target_from_the_data_envelope() {
        // The host wraps the action's parameters and names the document.
        let params = json!({
            "documentID": "doc-1",
            "expectedVersion": 3,
            "actionID": "mybatis-lite-0",
            "data": {
                "targetPath": "src/main/resources/mapper/UserMapper.xml",
                "line": 12,
                "character": 5
            }
        });
        let (path, line, character) = read_invoke_target(&params).unwrap();
        assert_eq!(path, "src/main/resources/mapper/UserMapper.xml");
        assert_eq!((line, character), (12, 5));

        // Without the envelope the target is missing, and the click fails
        // with a named error rather than jumping somewhere random.
        let bare = json!({"targetPath": "a.xml", "line": 1, "character": 1});
        assert!(read_invoke_target(&bare).is_err());
    }

    #[test]
    fn file_uri_handles_windows_and_unicode_paths() {
        assert_eq!(
            file_uri(Path::new(r"C:\proj\中文\UserMapper.xml")),
            "file:///C:/proj/%E4%B8%AD%E6%96%87/UserMapper.xml"
        );
        assert_eq!(
            file_uri(Path::new(r"\\?\C:\proj\UserMapper.xml")),
            "file:///C:/proj/UserMapper.xml"
        );
        assert_eq!(
            file_uri(Path::new("/home/me/UserMapper.java")),
            "file:///home/me/UserMapper.java"
        );
    }
}
