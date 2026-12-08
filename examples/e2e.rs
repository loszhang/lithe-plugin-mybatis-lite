//! Drives the packaged plugin backend over the real host protocol.
//!
//! It speaks the same JSON-RPC frames Lithe's desktop sends — `initialize`,
//! the workspace calls, and `lithe/function/invoke` for a collection — and
//! checks that the answers carry the gutter actions a mapper needs.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

/// The workspace the fake host offers.
struct Host {
    root: PathBuf,
    /// The documents the backend may read back, as the host holds them.
    documents: Vec<OpenDocument>,
}

/// One open document: the id the host names it with, its path and its text.
struct OpenDocument {
    id: String,
    path: String,
    text: String,
}

/// A plugin backend under test.
struct Backend {
    #[allow(dead_code)]
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    host: Host,
    /// The host requests the backend made, in order.
    asked: Vec<(String, Value)>,
}

impl Backend {
    fn spawn(binary: &Path, root: PathBuf) -> Self {
        let mut child = Command::new(binary)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the backend starts");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let mut stderr = child.stderr.take().expect("stderr");
        // The error stream is read on its own thread: it ends when the
        // backend exits, which is after the harness is done with it.
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            if !text.trim().is_empty() {
                eprintln!("[backend stderr] {text}");
            }
        });
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
            host: Host {
                root,
                documents: Vec::new(),
            },
            asked: Vec::new(),
        }
    }

    /// Tells the fake host that a document is open, so a provider that reads
    /// it back gets the same text the collection saw.
    fn remember(&mut self, id: &str, path: &str, text: &str) {
        self.host.documents.push(OpenDocument {
            id: id.to_string(),
            path: path.to_string(),
            text: text.to_string(),
        });
    }

    fn send(&mut self, message: Value) {
        let body = serde_json::to_vec(&message).expect("the message encodes");
        self.stdin
            .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
            .expect("the header is written");
        self.stdin.write_all(&body).expect("the body is written");
        self.stdin.flush().expect("the frame is flushed");
    }

    fn receive(&mut self) -> Value {
        let mut length = 0usize;
        loop {
            let mut line = String::new();
            let read = self.stdout.read_line(&mut line).expect("a header line");
            assert!(read > 0, "the backend closed the stream");
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.trim().eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().expect("a length");
                }
            }
        }
        let mut body = vec![0u8; length];
        self.stdout.read_exact(&mut body).expect("the body arrives");
        serde_json::from_slice(&body).expect("the body is a JSON message")
    }

    /// The answer of a host request the backend makes.
    fn host_answer(&self, method: &str) -> Value {
        let context = json!({
            "contextID": "ctx-1",
            "generation": 1,
            "authority": {"kind": "local"},
            "folders": [{"rootID": "root-1", "path": self.host.root.to_string_lossy()}]
        });
        match method {
            "lithe/host/workspace/listContexts" => json!({"contexts": [context]}),
            "lithe/host/workspace/getContext" => context,
            "lithe/host/workspace/getFolders" => json!({
                "folders": [{"rootID": "root-1", "path": self.host.root.to_string_lossy()}]
            }),
            "lithe/host/editor/registerActions" => json!({
                "subscriptionID": "sub-1"
            }),
            "lithe/host/editor/registerProviders" => json!({
                "subscriptionID": "sub-2"
            }),
            "lithe/log" => json!({}),
            "lithe/host/getCapabilities" => json!({
                "services": {
                    "editor": {
                        "methods": [
                            "lithe/host/editor/registerActions",
                            "lithe/host/editor/registerProviders"
                        ],
                        "options": {
                            "actionIcons": HOST_ICONS,
                            "providerTypes": ["definition"]
                        }
                    },
                    "documents": {
                        "methods": ["lithe/host/documents/getSnapshot"]
                    },
                    "workspace": {
                        "methods": [
                            "lithe/host/workspace/listContexts",
                            "lithe/host/workspace/getContext",
                            "lithe/host/workspace/getFolders"
                        ]
                    }
                },
                "limits": {"editorActionSourceBytes": 1024 * 1024}
            }),
            other => panic!("the backend asked for an unsupported method: {other}"),
        }
    }

    /// The answer to `documents/getSnapshot`: the document and its live text.
    fn snapshot_answer(&self, params: &Value) -> Value {
        let id = params["documentID"].as_str().unwrap_or_default();
        let document = self
            .host
            .documents
            .iter()
            .find(|document| document.id == id)
            .unwrap_or_else(|| panic!("the backend read an unknown document: {id}"));
        json!({
            "document": {
                "documentID": document.id,
                "version": 1,
                "path": document.path,
                "languageID": "java"
            },
            "text": document.text
        })
    }

    /// Sends a request and returns the answer, answering the host requests
    /// that arrive in between.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let message = self.receive();
            if message.get("id").and_then(Value::as_i64) == Some(id) {
                if let Some(error) = message.get("error") {
                    panic!("{method} failed: {error}");
                }
                return message["result"].clone();
            }
            self.answer_host_request(message);
        }
    }

    /// Handles a message that is not the answer of an outstanding request:
    /// a host request from the backend is answered, a notification is logged.
    fn answer_host_request(&mut self, message: Value) {
        let Some(request_method) = message.get("method").and_then(Value::as_str) else {
            return;
        };
        // A notification has no id; the host only logs it.
        let Some(request_id) = message.get("id").cloned() else {
            println!("[notification] {request_method}: {}", message["params"]);
            return;
        };
        self.asked.push((request_method.to_string(), message["params"].clone()));
        let result = if request_method == "lithe/host/documents/getSnapshot" {
            self.snapshot_answer(&message["params"])
        } else {
            self.host_answer(request_method)
        };
        self.send(json!({"jsonrpc": "2.0", "id": request_id, "result": result}));
    }

    /// Waits until the backend asked the host for `method`, answering the
    /// host requests that arrive in the meantime.
    fn wait_for_host_request(&mut self, method: &str) -> Value {
        for _ in 0..200 {
            if let Some((_, params)) = self
                .asked
                .iter()
                .find(|(asked, _)| asked == method)
                .map(|(asked, params)| (asked.clone(), params.clone()))
            {
                return params;
            }
            let message = self.receive();
            if let Some(error) = message.get("error") {
                panic!("the backend failed while waiting for {method}: {error}");
            }
            self.answer_host_request(message);
        }
        panic!("the backend never asked the host for {method}");
    }
}

/// The icons Lithe's desktop declares; Core rejects any other.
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

/// The checks Core runs on a collected action batch.
///
/// Core rejects the whole batch when one entry is invalid, so a silent
/// mistake here means no arrows at all.
fn assert_core_accepts(text: &str, actions: &[Value]) {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    assert!(actions.len() <= 1000, "Core accepts at most 1000 actions");
    let mut ids = std::collections::BTreeSet::new();
    for action in actions {
        let id = action["id"].as_str().expect("an action has an id");
        assert!(!id.is_empty() && ids.insert(id), "duplicate id {id}");
        let title = action["title"].as_str().expect("an action has a title");
        assert!(!title.trim().is_empty() && title.chars().count() <= 200);
        let icon = action["icon"].as_str().expect("an action has an icon");
        assert!(
            HOST_ICONS.contains(&icon),
            "the host does not declare the icon {icon}"
        );
        let start_line = action["range"]["start"]["line"].as_u64().unwrap() as usize;
        let start_column = action["range"]["start"]["column"].as_u64().unwrap() as usize;
        let end_line = action["range"]["end"]["line"].as_u64().unwrap() as usize;
        let end_column = action["range"]["end"]["column"].as_u64().unwrap() as usize;
        assert!(start_line >= 1 && start_line <= lines.len());
        assert!(end_line >= 1 && end_line <= lines.len());
        assert!(start_column >= 1 && end_column >= 1);
        assert!(
            (start_line, start_column) <= (end_line, end_column),
            "{id} has an inverted range"
        );
        for (line, column) in [(start_line, start_column), (end_line, end_column)] {
            let text_line = lines[line - 1];
            let length = text_line.encode_utf16().count();
            assert!(
                column <= length + 1,
                "{id} sits past its line ({column} > {length})"
            );
        }
        let function = action["invoke"]["functionID"].as_str().expect("an invocation");
        assert!(
            function.split('.').all(|segment| {
                let mut characters = segment.chars();
                characters
                    .next()
                    .is_some_and(|first| first.is_ascii_lowercase())
                    && characters.all(|character| character.is_ascii_alphanumeric())
            }),
            "{function} is not a function id"
        );
        assert!(action["invoke"]["params"].is_object());
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let binary = PathBuf::from(args.next().expect(
        "usage: e2e <backend binary> <workspace root> [java file] [xml file]",
    ));
    let root = args
        .next()
        .map(PathBuf::from)
        .expect("usage: e2e <backend binary> <workspace root> [java file] [xml file]");
    // The default fixture; any project can be checked by naming its files.
    let java_rel = args
        .next()
        .unwrap_or_else(|| "src/main/java/com/lz/dao/TFeeGasInvoiceHeaderMapper.java".to_string());
    let xml_rel = args
        .next()
        .unwrap_or_else(|| "src/main/resources/mapper/TFeeGasInvoiceHeaderMapper.xml".to_string());
    let service_rel = args.next().unwrap_or_else(|| {
        "src/main/java/com/lz/service/impl/GasInvoiceServiceImpl.java".to_string()
    });
    // The host names a folder with an absolute path.
    let root = root
        .canonicalize()
        .expect("the workspace root exists");

    let mut backend = Backend::spawn(&binary, root.clone());

    let initialized = backend.request(
        "initialize",
        json!({
            "processId": null,
            "capabilities": {
                "experimental": {
                    "litheLogging": {"versions": [0]},
                    "litheFunctions": {"versions": [0]}
                }
            }
        }),
    );
    assert!(initialized.is_object(), "initialize answers an object");
    println!("initialize ok");

    // The backend must register its gutter actions with the host, or the
    // host never asks it to collect anything.
    let registration = backend.wait_for_host_request("lithe/host/editor/registerActions");
    assert_eq!(
        registration["function"], "mybatisLite.collect",
        "the registration names the collect function"
    );
    assert_eq!(
        registration["selector"]["fileExtensions"],
        json!(["java", "xml"]),
        "the registration selects Java and XML documents"
    );
    println!("registerActions ok: {}", registration);

    // The definition provider is the keyboard half: the host merges its
    // locations into the language server's answer for Go to Declaration.
    let providers = backend.wait_for_host_request("lithe/host/editor/registerProviders");
    assert_eq!(
        providers["providers"]["definition"]["function"], "mybatisLite.definition",
        "the provider names the definition function"
    );
    assert_eq!(
        providers["selector"]["fileExtensions"],
        json!(["java"]),
        "the provider selects Java documents"
    );
    println!("registerProviders ok: {}", providers);

    let java_text = std::fs::read_to_string(root.join(&java_rel)).expect("the java file");
    let xml_text = std::fs::read_to_string(root.join(&xml_rel)).expect("the xml file");
    backend.remember("doc-1", &java_rel, &java_text);

    // Core plans the invocation as `{functionID, operationID, params, context}`,
    // where `params` carries the host's argument map.
    let collect = |backend: &mut Backend, document_id: &str, path: &str, text: &str| -> Vec<Value> {
        let answer = backend.request(
            "lithe/function/invoke",
            json!({
                "functionID": "mybatisLite.collect",
                "operationID": "op-1",
                "params": {
                    "document": {"documentID": document_id, "version": 1, "path": path},
                    "text": text
                },
                "context": {"contextID": "ctx-1", "generation": 1}
            }),
        );
        answer["actions"]
            .as_array()
            .expect("the answer carries actions")
            .clone()
    };

    let forward = collect(&mut backend, "doc-1", &java_rel, &java_text);
    println!("java document -> {} actions", forward.len());
    assert_core_accepts(&java_text, &forward);
    for action in &forward {
        println!(
            "  {} | {} | line {} | -> {}",
            action["title"].as_str().unwrap_or_default(),
            action["icon"].as_str().unwrap_or_default(),
            action["range"]["start"]["line"],
            action["invoke"]["params"]["targetPath"]
                .as_str()
                .unwrap_or_default()
        );
    }

    let backward = collect(&mut backend, "doc-1", &xml_rel, &xml_text);
    println!("xml document -> {} actions", backward.len());
    assert_core_accepts(&xml_text, &backward);
    for action in &backward {
        println!(
            "  {} | {} | line {} | -> {}",
            action["title"].as_str().unwrap_or_default(),
            action["icon"].as_str().unwrap_or_default(),
            action["range"]["start"]["line"],
            action["invoke"]["params"]["targetPath"]
                .as_str()
                .unwrap_or_default()
        );
    }

    // Clicking an arrow: the backend answers with a reveal location. The
    // host wraps the action's own parameters in a `data` envelope.
    if let Some(action) = backward.first() {
        let invoked = backend.request(
            "lithe/function/invoke",
            json!({
                "functionID": "mybatisLite.invoke",
                "operationID": "op-2",
                "params": {
                    "documentID": "doc-1",
                    "expectedVersion": 1,
                    "actionID": action["id"],
                    "data": action["invoke"]["params"]
                },
                "context": {"contextID": "ctx-1", "generation": 1}
            }),
        );
        let location = &invoked["reveal"]["locations"][0];
        let uri = location["uri"].as_str().expect("a uri");
        assert!(uri.starts_with("file:///"), "{uri}");
        println!("invoke -> {uri} at line {}", location["range"]["start"]["line"]);
    }

    // The service half: a mapper call in a service gets an arrow, and the
    // definition provider answers at the same place, which is what puts the
    // jump on a keyboard shortcut.
    let service_rel = service_rel;
    if let Ok(service_text) = std::fs::read_to_string(root.join(&service_rel)) {
        backend.remember("doc-3", &service_rel, &service_text);
        let calls = collect(&mut backend, "doc-3", &service_rel, &service_text);
        println!("service document -> {} actions", calls.len());
        assert_core_accepts(&service_text, &calls);
        assert!(!calls.is_empty(), "a mapper call in a service gets an arrow");

        let call = &calls[0];
        let line = call["range"]["start"]["line"].as_u64().expect("a line");
        let column = call["range"]["start"]["column"].as_u64().expect("a column");
        let defined = backend.request(
            "lithe/function/invoke",
            json!({
                "functionID": "mybatisLite.definition",
                "operationID": "op-3",
                "params": {
                    "document": {"documentID": "doc-3", "version": 1},
                    "position": {"line": line - 1, "character": column - 1}
                },
                "context": {"contextID": "ctx-1", "generation": 1}
            }),
        );
        let locations = defined
            .as_array()
            .expect("the provider answers locations")
            .clone();
        assert_eq!(locations.len(), 1, "one XML statement per call");
        let target = locations[0]["uri"].as_str().expect("a uri");
        assert!(
            target.starts_with("file:///") && target.ends_with(".xml"),
            "{target}"
        );
        println!(
            "definition -> {target} at line {}",
            locations[0]["range"]["start"]["line"]
        );

        // A position that names no call answers nothing, so the host keeps
        // the language server's own answer.
        let elsewhere = backend.request(
            "lithe/function/invoke",
            json!({
                "functionID": "mybatisLite.definition",
                "operationID": "op-4",
                "params": {
                    "document": {"documentID": "doc-3", "version": 1},
                    "position": {"line": 0, "character": 0}
                },
                "context": {"contextID": "ctx-1", "generation": 1}
            }),
        );
        assert!(elsewhere.is_null(), "an unrelated caret answers null");
        println!("definition away from a call -> null");
    }

    // Go to Declaration on a mapper interface method names its statement too,
    // so the shortcut works from the interface as well as from a service.
    if let Some(action) = forward.first() {
        let line = action["range"]["start"]["line"].as_u64().expect("a line");
        let column = action["range"]["start"]["column"].as_u64().expect("a column");
        let defined = backend.request(
            "lithe/function/invoke",
            json!({
                "functionID": "mybatisLite.definition",
                "operationID": "op-5",
                "params": {
                    "document": {"documentID": "doc-1", "version": 1},
                    "position": {"line": line - 1, "character": column - 1}
                },
                "context": {"contextID": "ctx-1", "generation": 1}
            }),
        );
        let locations = defined.as_array().expect("the provider answers locations").clone();
        assert_eq!(locations.len(), 1, "one XML statement per mapper method");
        let target = locations[0]["uri"].as_str().expect("a uri");
        assert!(target.ends_with(".xml"), "{target}");
        println!(
            "definition from the interface -> {target} at line {}",
            locations[0]["range"]["start"]["line"]
        );
    }

    backend.request("shutdown", json!({}));
    println!("e2e ok");
}
