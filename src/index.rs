//! MyBatis mapper interface ↔ XML statement index.
//!
//! Ported from Lithe's official `lithe-plugin-java` plugin
//! (`crates/java-domain/src/languages/mybatis.rs`, Apache-2.0).
//! Only declaration pairing is kept: no language server, no JDK, no build import.
//!
//! The workspace index holds the XML half of every pairing: which mapper XML
//! declares which namespace, and where its statements sit. The Java half is
//! resolved on demand, because a mapper interface names a namespace that only
//! one file can match — parsing every source of a large project dominated the
//! index.
//!
//! A collection parses the text the editor holds, so an unsaved change keeps
//! its arrows and a position always fits the text Core validates against.

use regex::Regex;
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::LazyLock;
use tree_sitter::{Node, Parser};

static XML_COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").expect("literal pattern is valid"));
static MAPPER_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?is)<mapper\b([^>]*)>"#).expect("literal pattern is valid"));
static STATEMENT_TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<(select|insert|update|delete)\b([^>]*)>"#).expect("literal pattern is valid")
});
static ATTRIBUTE_NAMESPACE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"namespace\s*=\s*["']([^"']+)["']"#).expect("literal pattern is valid")
});
static ATTRIBUTE_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\bid\s*=\s*["']([^"']+)["']"#).expect("literal pattern is valid"));

/// Files above this size are skipped; ordinary mappers stay far below it.
const MAX_SOURCE_BYTES: u64 = 2 * 1024 * 1024;

/// One statement of a mapper XML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlStatement {
    pub statement_id: String,
    pub kind: String,
    /// 1-based UTF-16 line of the statement id.
    pub line: usize,
    /// 1-based UTF-16 column of the statement id.
    pub column: usize,
}

/// A mapper XML: the namespace it declares and the statements it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlMapper {
    pub namespace: String,
    /// Workspace-relative path, slash-separated.
    pub path: String,
    pub statements: Vec<XmlStatement>,
}

/// One method a mapper XML can bind to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaMethod {
    pub name: String,
    /// 1-based UTF-16 line of the method name.
    pub line: usize,
    /// 1-based UTF-16 column of the method name.
    pub column: usize,
}

/// A Java type a mapper namespace can name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaType {
    pub qualified_name: String,
    /// Workspace-relative path, slash-separated.
    pub path: String,
    pub methods: Vec<JavaMethod>,
}

/// A pairing of a mapper method and an XML statement, as one document sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pair {
    pub statement_id: String,
    pub kind: String,
    /// Where the pairing sits in the collected document.
    pub source_line: usize,
    pub source_column: usize,
    pub source_end_column: usize,
    /// The file the arrow points at, workspace-relative.
    pub target_path: String,
    pub target_line: usize,
    pub target_column: usize,
}

/// The index of one workspace root.
///
/// The XML half is built once; the Java half is parsed when a document asks
/// for it and then kept, so a repeated collection costs nothing.
pub struct Workspace {
    root: PathBuf,
    /// Mapper XMLs by the namespace they declare.
    xml_by_namespace: HashMap<String, Vec<XmlMapper>>,
    /// Java sources by their file stem.
    java_by_stem: HashMap<String, Vec<String>>,
    /// The Java types parsed so far, by their path.
    java_types: Mutex<HashMap<String, Vec<JavaType>>>,
}

impl Workspace {
    /// Builds the index of `root` from the workspace's Java and XML files.
    ///
    /// `paths` are workspace-relative file paths.
    pub fn build(root: &Path, paths: &[String]) -> Result<Self, String> {
        if !root.is_absolute() || !root.is_dir() {
            return Err("MyBatis index root must be an existing absolute directory".to_string());
        }

        let mut xml_by_namespace: HashMap<String, Vec<XmlMapper>> = HashMap::new();
        let mut java_by_stem: HashMap<String, Vec<String>> = HashMap::new();
        for raw in paths {
            let Some(path) = normalize_relative(raw) else {
                continue;
            };
            let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
                continue;
            };
            if extension.eq_ignore_ascii_case("java") {
                let stem = path
                    .file_stem()
                    .and_then(|value| value.to_str())
                    .unwrap_or_default()
                    .to_string();
                java_by_stem
                    .entry(stem)
                    .or_default()
                    .push(slash_path(&path));
            } else if extension.eq_ignore_ascii_case("xml") {
                let Some(content) = source_content(root, &path) else {
                    continue;
                };
                if let Some(mapper) = parse_xml_mapper(&slash_path(&path), &content) {
                    xml_by_namespace
                        .entry(mapper.namespace.clone())
                        .or_default()
                        .push(mapper);
                }
            }
        }
        for mappers in xml_by_namespace.values_mut() {
            mappers.sort_by(|left, right| left.path.cmp(&right.path));
        }

        Ok(Self {
            root: root.to_path_buf(),
            xml_by_namespace,
            java_by_stem,
            java_types: Mutex::new(HashMap::new()),
        })
    }

    /// How many mapper XMLs the index holds.
    pub fn mapper_count(&self) -> usize {
        self.xml_by_namespace.values().map(Vec::len).sum()
    }

    /// How many namespaces the index holds.
    pub fn namespace_count(&self) -> usize {
        self.xml_by_namespace.len()
    }

    /// The pairings a Java document shows.
    ///
    /// `text` is the source the editor holds; its types name the namespaces
    /// the mapper XMLs declare.
    pub fn pairs_for_java(&self, text: &str) -> Vec<Pair> {
        let Some(mut parser) = java_parser() else {
            return Vec::new();
        };
        let mut pairs = Vec::new();
        for java_type in parse_java_types(&mut parser, "", text) {
            let Some(mappers) = self.xml_by_namespace.get(&java_type.qualified_name) else {
                continue;
            };
            for mapper in mappers {
                for statement in &mapper.statements {
                    let Some(method) = java_type
                        .methods
                        .iter()
                        .find(|method| method.name == statement.statement_id)
                    else {
                        continue;
                    };
                    pairs.push(Pair {
                        statement_id: statement.statement_id.clone(),
                        kind: statement.kind.clone(),
                        source_line: method.line,
                        source_column: method.column,
                        source_end_column: method.column
                            + statement.statement_id.encode_utf16().count(),
                        target_path: mapper.path.clone(),
                        target_line: statement.line,
                        target_column: statement.column,
                    });
                }
            }
        }
        pairs
    }

    /// The pairings an XML document shows.
    ///
    /// The namespace of the mapper names the Java interface; only the file
    /// whose stem matches a segment of that namespace can hold it.
    pub fn pairs_for_xml(&self, text: &str) -> Vec<Pair> {
        let Some(mapper) = parse_xml_mapper("", text) else {
            return Vec::new();
        };
        let Some(java_type) = self.java_type_of(&mapper.namespace) else {
            return Vec::new();
        };
        let mut pairs = Vec::new();
        for statement in &mapper.statements {
            let Some(method) = java_type
                .methods
                .iter()
                .find(|method| method.name == statement.statement_id)
            else {
                continue;
            };
            pairs.push(Pair {
                statement_id: statement.statement_id.clone(),
                kind: statement.kind.clone(),
                source_line: statement.line,
                source_column: statement.column,
                source_end_column: statement.column
                    + statement.statement_id.encode_utf16().count(),
                target_path: java_type.path.clone(),
                target_line: method.line,
                target_column: method.column,
            });
        }
        pairs
    }

    /// The mapper calls a Java document makes.
    ///
    /// A service names a mapper with a field, a parameter or a local variable
    /// and calls one of its methods; each call pairs with the XML statement
    /// that mapper declares. The namespace comes from the declared type and
    /// the imports, so this needs no JDK, no build import and no language
    /// server — a `service` / `serviceImpl` file is enough.
    pub fn calls_for_java(&self, text: &str) -> Vec<Pair> {
        if self.xml_by_namespace.is_empty() {
            return Vec::new();
        }
        let Some(mut parser) = java_parser() else {
            return Vec::new();
        };
        let Some(tree) = parser.parse(text, None) else {
            return Vec::new();
        };
        let root = tree.root_node();
        let bytes = text.as_bytes();
        let package = package_name(root, bytes);
        let (imports, wildcards) = import_names(root, bytes);
        let receivers = mapper_receivers(
            root,
            &package,
            &imports,
            &wildcards,
            bytes,
            &self.xml_by_namespace,
        );
        if receivers.is_empty() {
            return Vec::new();
        }
        let mut calls = Vec::new();
        for site in invocation_sites(root, text) {
            let Some(namespace) = receivers.get(&site.receiver) else {
                continue;
            };
            let Some((mapper, statement)) = self.statement_of(namespace, &site.method) else {
                continue;
            };
            calls.push(Pair {
                statement_id: statement.statement_id.clone(),
                kind: statement.kind.clone(),
                source_line: site.line,
                source_column: site.column,
                source_end_column: site.end_column,
                target_path: mapper.path.clone(),
                target_line: statement.line,
                target_column: statement.column,
            });
        }
        calls.sort_by(|left, right| {
            left.source_line
                .cmp(&right.source_line)
                .then_with(|| left.source_column.cmp(&right.source_column))
        });
        calls.dedup_by(|left, right| {
            left.source_line == right.source_line && left.source_column == right.source_column
        });
        calls
    }

    /// What the index can see in one Java source, on a single line.
    ///
    /// A provider that answers nothing leaves the host with nothing to show,
    /// so a silent `null` is the hardest failure to diagnose from the outside.
    /// This names the package, every mapper-typed variable and every call with
    /// the statement it reached, or `-` when it reached none.
    pub fn debug_java(&self, text: &str) -> String {
        let Some(mut parser) = java_parser() else {
            return "unparsable".to_string();
        };
        let Some(tree) = parser.parse(text, None) else {
            return "unparsable".to_string();
        };
        let root = tree.root_node();
        let bytes = text.as_bytes();
        let package = package_name(root, bytes);
        let (imports, wildcards) = import_names(root, bytes);
        let receivers = mapper_receivers(
            root,
            &package,
            &imports,
            &wildcards,
            bytes,
            &self.xml_by_namespace,
        );
        let mut variables: Vec<String> = receivers
            .iter()
            .map(|(name, namespace)| format!("{name}:{namespace}"))
            .collect();
        variables.sort();
        let mut sites: Vec<String> = Vec::new();
        for site in invocation_sites(root, text) {
            if !receivers.contains_key(&site.receiver) {
                continue;
            }
            let statement = self
                .statement_of(&receivers[&site.receiver], &site.method)
                .map(|(_, statement)| statement.statement_id.clone())
                .unwrap_or_else(|| "-".to_string());
            sites.push(format!(
                "{}:{} {}->{}",
                site.line, site.column, site.method, statement
            ));
        }
        let summary = format!(
            "pkg={package} vars=[{}] calls=[{}] namespaces={}",
            variables.join(" "),
            sites.join(" "),
            self.xml_by_namespace.len()
        );
        summary
    }

    /// The XML mapper and statement a namespace and method id name.
    fn statement_of(&self, namespace: &str, method: &str) -> Option<(&XmlMapper, &XmlStatement)> {
        for mapper in self.xml_by_namespace.get(namespace)? {
            for statement in &mapper.statements {
                if statement.statement_id == method {
                    return Some((mapper, statement));
                }
            }
        }
        None
    }

    /// The Java type a namespace names.
    fn java_type_of(&self, namespace: &str) -> Option<JavaType> {
        for segment in namespace.split('.') {
            let Some(paths) = self.java_by_stem.get(segment) else {
                continue;
            };
            for path in paths {
                for java_type in self.java_types_of(path) {
                    if java_type.qualified_name == namespace {
                        return Some(java_type);
                    }
                }
            }
        }
        None
    }

    /// The types a Java file declares, parsed once and then kept.
    fn java_types_of(&self, path: &str) -> Vec<JavaType> {
        {
            let cache = self.java_types.lock().unwrap();
            if let Some(types) = cache.get(path) {
                return types.clone();
            }
        }
        let types = match source_content(&self.root, Path::new(path)) {
            Some(content) => match java_parser() {
                Some(mut parser) => parse_java_types(&mut parser, path, &content),
                None => Vec::new(),
            },
            None => Vec::new(),
        };
        self.java_types
            .lock()
            .unwrap()
            .insert(path.to_string(), types.clone());
        types
    }
}

/// Parses a mapper XML. `None` when the text is not a mapper.
pub fn parse_xml_mapper(path: &str, source: &str) -> Option<XmlMapper> {
    let comments = XML_COMMENT
        .find_iter(source)
        .map(|matched| matched.range())
        .collect::<Vec<_>>();
    let mapper = MAPPER_TAG.captures_iter(source).find(|capture| {
        capture
            .get(0)
            .is_some_and(|matched| !in_ranges(&comments, matched.start()))
    })?;
    let attributes = mapper.get(1)?.as_str();
    let namespace = ATTRIBUTE_NAMESPACE
        .captures(attributes)
        .and_then(|capture| capture.get(1))
        .map(|value| value.as_str().trim().to_string())
        .filter(|value| !value.is_empty())?;
    let mapper_end = mapper.get(0)?.end();
    let mut statements = Vec::new();
    for capture in STATEMENT_TAG.captures_iter(source) {
        let Some(full) = capture.get(0) else {
            continue;
        };
        if full.start() < mapper_end || in_ranges(&comments, full.start()) {
            continue;
        }
        let kind = capture
            .get(1)
            .map(|value| value.as_str().to_ascii_lowercase())?;
        let attributes = capture.get(2).map(|value| value.as_str()).unwrap_or_default();
        let Some(id_capture) = ATTRIBUTE_ID.captures(attributes) else {
            continue;
        };
        let statement_id = id_capture.get(1)?.as_str().trim().to_string();
        if statement_id.is_empty() {
            continue;
        }
        let id_start_in_attributes = id_capture.get(1)?.start();
        let attribute_start = capture
            .get(2)
            .map(|value| value.start())
            .unwrap_or(full.start());
        let id_start = attribute_start + id_start_in_attributes;
        let (line, column) = line_column(source, id_start);
        statements.push(XmlStatement {
            statement_id,
            kind,
            line,
            column,
        });
    }
    statements.sort_by(|left, right| {
        left.statement_id
            .cmp(&right.statement_id)
            .then_with(|| left.line.cmp(&right.line))
    });
    Some(XmlMapper {
        namespace,
        path: path.to_string(),
        statements,
    })
}

/// Parses the types a Java source declares.
pub fn parse_java_types(parser: &mut Parser, path: &str, source: &str) -> Vec<JavaType> {
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    let bytes = source.as_bytes();
    let package = package_name(tree.root_node(), bytes);
    let mut types = Vec::new();
    collect_types(tree.root_node(), path, &package, source, bytes, &mut types);
    types
}

/// A parser for Java sources.
pub fn java_parser() -> Option<Parser> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_java::LANGUAGE.into())
        .ok()?;
    Some(parser)
}

fn collect_types(
    root: Node<'_>,
    path: &str,
    package: &str,
    source: &str,
    bytes: &[u8],
    types: &mut Vec<JavaType>,
) {
    // Java expression trees can be thousands of nodes deep; keep traversal
    // state on the heap instead of consuming the backend thread's stack.
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if matches!(node.kind(), "class_declaration" | "interface_declaration") {
            if let Some(java_type) = java_type(node, path, package, source, bytes) {
                types.push(java_type);
            }
        }
        for index in (0..node.child_count()).rev() {
            if let Some(child) = node.child(index) {
                pending.push(child);
            }
        }
    }
}

fn java_type(
    node: Node<'_>,
    path: &str,
    package: &str,
    source: &str,
    bytes: &[u8],
) -> Option<JavaType> {
    let qualified_name = qualified_type_name(node, package, bytes)?;
    let mut methods = Vec::new();
    if let Some(body) = node.child_by_field_name("body") {
        collect_abstract_methods(body, source, bytes, &mut methods);
    }
    Some(JavaType {
        qualified_name,
        path: path.to_string(),
        methods,
    })
}

fn collect_abstract_methods(
    body: Node<'_>,
    source: &str,
    bytes: &[u8],
    methods: &mut Vec<JavaMethod>,
) {
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        if child.kind() != "method_declaration" {
            continue;
        }
        // Methods with a body, including default methods, are not XML-mapped.
        if child.child_by_field_name("body").is_some() {
            continue;
        }
        let Some(name_node) = child.child_by_field_name("name") else {
            continue;
        };
        let Ok(name) = name_node.utf8_text(bytes) else {
            continue;
        };
        if methods.iter().any(|existing| existing.name == name) {
            continue;
        }
        let (line, column) = line_column(source, name_node.start_byte());
        methods.push(JavaMethod {
            name: name.to_string(),
            line,
            // 1-based UTF-16 columns, matching the XML side.
            column,
        });
    }
}

/// The names a Java source imports: `simple` → `fully.qualified`, plus the
/// packages a wildcard import covers.
fn import_names(root: Node<'_>, bytes: &[u8]) -> (HashMap<String, String>, Vec<String>) {
    let mut explicit = HashMap::new();
    let mut wildcards = Vec::new();
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.kind() != "import_declaration" {
            continue;
        }
        let text = child.utf8_text(bytes).unwrap_or_default().trim().to_string();
        let name = text
            .trim_start_matches("import")
            .trim()
            .trim_end_matches(';')
            .trim();
        let name = name.strip_prefix("static").unwrap_or(name).trim();
        if let Some(prefix) = name.strip_suffix(".*") {
            if !prefix.is_empty() {
                wildcards.push(prefix.to_string());
            }
        } else if let Some(simple) = name.rsplit('.').next() {
            if !simple.is_empty() {
                explicit.insert(simple.to_string(), name.to_string());
            }
        }
    }
    (explicit, wildcards)
}

/// Every variable of the source whose declared type is a mapper interface,
/// mapped to that mapper's namespace.
fn mapper_receivers(
    root: Node<'_>,
    package: &str,
    imports: &HashMap<String, String>,
    wildcards: &[String],
    bytes: &[u8],
    xml: &HashMap<String, Vec<XmlMapper>>,
) -> HashMap<String, String> {
    let mut receivers = HashMap::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        match node.kind() {
            "field_declaration" | "local_variable_declaration" => {
                if let Some(namespace) = node
                    .child_by_field_name("type")
                    .and_then(|node| first_type_identifier(node))
                    .and_then(|node| node.utf8_text(bytes).ok())
                    .and_then(|name| mapper_namespace(name, package, imports, wildcards, xml))
                {
                    let mut cursor = node.walk();
                    for declarator in node.children_by_field_name("declarator", &mut cursor) {
                        if let Some(name) = declarator
                            .child_by_field_name("name")
                            .and_then(|node| node.utf8_text(bytes).ok())
                        {
                            receivers.insert(name.to_string(), namespace.clone());
                        }
                    }
                }
            }
            "formal_parameter" => {
                if let Some(namespace) = node
                    .child_by_field_name("type")
                    .and_then(|node| first_type_identifier(node))
                    .and_then(|node| node.utf8_text(bytes).ok())
                    .and_then(|name| mapper_namespace(name, package, imports, wildcards, xml))
                {
                    if let Some(name) = node
                        .child_by_field_name("name")
                        .and_then(|node| node.utf8_text(bytes).ok())
                    {
                        receivers.insert(name.to_string(), namespace);
                    }
                }
            }
            _ => {}
        }
        for index in (0..node.child_count()).rev() {
            if let Some(child) = node.child(index) {
                pending.push(child);
            }
        }
    }
    receivers
}

/// The mapper namespace a simple type name names, when one exists.
///
/// An explicit import wins, then the file's own package, then a wildcard
/// import, and only then any namespace whose last segment matches — a project
/// that keeps mappers in one package needs no imports at all.
fn mapper_namespace(
    simple: &str,
    package: &str,
    imports: &HashMap<String, String>,
    wildcards: &[String],
    xml: &HashMap<String, Vec<XmlMapper>>,
) -> Option<String> {
    if let Some(qualified) = imports.get(simple) {
        if xml.contains_key(qualified) {
            return Some(qualified.clone());
        }
    }
    if !package.is_empty() {
        let qualified = format!("{package}.{simple}");
        if xml.contains_key(&qualified) {
            return Some(qualified);
        }
    }
    for prefix in wildcards {
        let qualified = format!("{prefix}.{simple}");
        if xml.contains_key(&qualified) {
            return Some(qualified);
        }
    }
    xml.keys()
        .filter(|namespace| namespace.rsplit('.').next() == Some(simple))
        .min()
        .cloned()
}

/// The first `type_identifier` inside a type node, so `List<UserMapper>` and
/// `UserMapper` both name their raw type.
fn first_type_identifier(node: Node<'_>) -> Option<Node<'_>> {
    let mut pending = vec![node];
    while let Some(current) = pending.pop() {
        if current.kind() == "type_identifier" {
            return Some(current);
        }
        for index in (0..current.child_count()).rev() {
            if let Some(child) = current.child(index) {
                pending.push(child);
            }
        }
    }
    None
}

/// One `receiver.method(...)` call site in a Java source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub receiver: String,
    pub method: String,
    /// 1-based UTF-16 position of the method name.
    pub line: usize,
    pub column: usize,
    pub end_column: usize,
}

/// Every `receiver.method(...)` call site of a source, in document order.
fn invocation_sites(root: Node<'_>, text: &str) -> Vec<Site> {
    let bytes = text.as_bytes();
    let mut sites = Vec::new();
    // Java expression trees can be thousands of nodes deep; keep traversal
    // state on the heap instead of consuming the backend thread's stack.
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node.kind() == "method_invocation" {
            if let Some(site) = site_of(node, text, bytes) {
                sites.push(site);
            }
        }
        for index in (0..node.child_count()).rev() {
            if let Some(child) = node.child(index) {
                pending.push(child);
            }
        }
    }
    sites
}

/// The receiver, method name and position of one invocation.
fn site_of(node: Node<'_>, text: &str, bytes: &[u8]) -> Option<Site> {
    let name_node = node.child_by_field_name("name")?;
    let method = name_node.utf8_text(bytes).ok()?.to_string();
    let object = node.child_by_field_name("object")?;
    let receiver = match object.kind() {
        "identifier" => object.utf8_text(bytes).ok()?.to_string(),
        // `this.userMapper.selectById(..)`
        "field_access" => {
            let field = object.child_by_field_name("field")?;
            if field.kind() != "identifier" {
                return None;
            }
            field.utf8_text(bytes).ok()?.to_string()
        }
        _ => return None,
    };
    let (line, column) = line_column(text, name_node.start_byte());
    Some(Site {
        end_column: column + method.encode_utf16().count(),
        receiver,
        method,
        line,
        column,
    })
}

fn package_name(root: Node<'_>, bytes: &[u8]) -> String {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.kind() != "package_declaration" {
            continue;
        }
        let mut inner = child.walk();
        for part in child.children(&mut inner) {
            if matches!(part.kind(), "identifier" | "scoped_identifier") {
                return part.utf8_text(bytes).unwrap_or_default().to_string();
            }
        }
    }
    String::new()
}

fn qualified_type_name(mut node: Node<'_>, package: &str, bytes: &[u8]) -> Option<String> {
    let mut parts = Vec::new();
    loop {
        if matches!(node.kind(), "class_declaration" | "interface_declaration") {
            let name = node.child_by_field_name("name")?.utf8_text(bytes).ok()?;
            parts.push(name.to_string());
        }
        match node.parent() {
            Some(parent) => node = parent,
            None => break,
        }
    }
    parts.reverse();
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join(".");
    Some(if package.is_empty() {
        joined
    } else {
        format!("{package}.{joined}")
    })
}

fn source_content(root: &Path, path: &Path) -> Option<String> {
    let absolute = root.join(path);
    let metadata = fs::metadata(&absolute).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_SOURCE_BYTES {
        return None;
    }
    fs::read_to_string(absolute).ok()
}

fn normalize_relative(value: &str) -> Option<PathBuf> {
    let path = Path::new(value);
    if path.is_absolute() || value.contains('\0') {
        return None;
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => normalized.push(value),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!normalized.as_os_str().is_empty()).then_some(normalized)
}

fn slash_path(path: &Path) -> String {
    path.components()
        .filter_map(|part| match part {
            Component::Normal(value) => value.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn in_ranges(ranges: &[std::ops::Range<usize>], offset: usize) -> bool {
    ranges.iter().any(|range| range.contains(&offset))
}

/// Returns 1-based UTF-16 line/column, matching the official index.
fn line_column(source: &str, byte_offset: usize) -> (usize, usize) {
    let prefix = source.get(..byte_offset).unwrap_or(source);
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let last_line_start = prefix.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let column = source
        .get(last_line_start..byte_offset)
        .map(|value| value.encode_utf16().count() + 1)
        .unwrap_or(1);
    (line, column)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    #[test]
    fn a_mapper_and_its_interface_pair_both_ways() {
        let root = fixture_root();
        let workspace = Workspace::build(
            &root,
            &[
                "mapper/UserMapper.java".to_string(),
                "mapper/UserMapper.xml".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(workspace.mapper_count(), 1);
        assert_eq!(workspace.namespace_count(), 1);

        let java = std::fs::read_to_string(root.join("mapper/UserMapper.java")).unwrap();
        let pairs = workspace.pairs_for_java(&java);
        assert_eq!(pairs.len(), 3, "three statements pair with methods");
        assert!(pairs
            .iter()
            .all(|pair| pair.target_path == "mapper/UserMapper.xml"));

        let xml = std::fs::read_to_string(root.join("mapper/UserMapper.xml")).unwrap();
        let pairs = workspace.pairs_for_xml(&xml);
        assert_eq!(pairs.len(), 3);
        assert!(pairs
            .iter()
            .all(|pair| pair.target_path == "mapper/UserMapper.java"));
    }

    fn real_workspace() -> (PathBuf, Workspace) {
        let root = fixture_root().join("real");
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
    fn a_service_call_pairs_with_the_xml_statement() {
        let (root, workspace) = real_workspace();
        let service = std::fs::read_to_string(
            root.join("src/main/java/com/lz/service/impl/GasInvoiceServiceImpl.java"),
        )
        .unwrap();
        let calls = workspace.calls_for_java(&service);

        let ids: Vec<&str> = calls.iter().map(|call| call.statement_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["selectById", "selectByCompany", "insertHeader", "updateHeader"],
            "a field, a `this.` call and a local all reach the XML"
        );
        assert!(calls
            .iter()
            .all(|call| call.target_path == "src/main/resources/mapper/TFeeGasInvoiceHeaderMapper.xml"));

        // Each position names the method the caller wrote, not the XML id.
        for call in &calls {
            let line = service.split('\n').nth(call.source_line - 1).unwrap();
            let start = call.source_column - 1;
            let end = start + call.statement_id.len();
            assert_eq!(&line[start..end], call.statement_id, "{}", call.statement_id);
        }
    }

    #[test]
    fn a_call_on_something_that_is_not_a_mapper_is_ignored() {
        let (_, workspace) = real_workspace();
        let service = std::fs::read_to_string(
            fixture_root().join("real/src/main/java/com/lz/service/impl/GasInvoiceServiceImpl.java"),
        )
        .unwrap();
        // `other.update(null)` calls the service's own type, not a mapper.
        let unrelated = service
            .split('\n')
            .position(|line| line.contains("other.update"))
            .map(|index| index + 1)
            .expect("the fixture calls another service");
        assert!(!workspace
            .calls_for_java(&service)
            .iter()
            .any(|call| call.source_line == unrelated));
        // A mapper method the XML does not declare has nothing to point at.
        let unknown = "class S {\n  private TFeeGasInvoiceHeaderMapper m;\n  void f() { m.missing(); }\n}";
        assert!(workspace.calls_for_java(unknown).is_empty());
    }

    #[test]
    fn a_pom_is_not_a_mapper() {
        let root = fixture_root();
        let workspace = Workspace::build(&root, &["pom.xml".to_string()]).unwrap();
        assert_eq!(workspace.mapper_count(), 0);
    }

    #[test]
    fn commented_statements_are_ignored() {
        let source = r#"<mapper namespace="com.example.M">
    <!-- <select id="ghost"/> -->
    <select id="real"/>
</mapper>"#;
        let mapper = parse_xml_mapper("M.xml", source).unwrap();
        assert_eq!(mapper.statements.len(), 1);
        assert_eq!(mapper.statements[0].statement_id, "real");
    }

    #[test]
    fn a_statement_records_where_its_id_sits() {
        let source =
            "<mapper namespace=\"com.example.M\">\n    <select id=\"selectById\"/>\n</mapper>";
        let mapper = parse_xml_mapper("M.xml", source).unwrap();
        let statement = &mapper.statements[0];
        assert_eq!(statement.line, 2);
        let line = source.split('\n').nth(1).unwrap();
        assert_eq!(
            &line[statement.column - 1..statement.column - 1 + "selectById".len()],
            "selectById"
        );
    }
}
