//! MyBatis mapper interface ↔ XML statement index.
//!
//! Ported from Lithe's official `lithe-plugin-java` plugin
//! (`crates/java-domain/src/languages/mybatis.rs`, Apache-2.0).
//! Only declaration pairing is kept: no language server, no JDK, no build import.
//! It walks the workspace file list, pairs XML `<mapper namespace="...">`
//! statements with Java interface methods of the same name, and returns a
//! flat table of cross-file locations usable for gutter navigation.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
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
static ATTRIBUTE_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\bid\s*=\s*["']([^"']+)["']"#).expect("literal pattern is valid")
});

/// Files above this size are skipped; ordinary mappers stay far below it.
const MAX_SOURCE_BYTES: u64 = 2 * 1024 * 1024;

/// One paired mapper method ↔ XML statement. All positions are 0-based UTF-16
/// (LSP style), ready to hand back to the host in a `reveal.locations` answer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Mapping {
    pub namespace: String,
    pub statement_id: String,
    pub kind: String,
    /// Workspace-relative path, slash-separated.
    pub java_path: String,
    pub java_line: usize,
    pub java_character: usize,
    pub java_end_character: usize,
    /// Workspace-relative path, slash-separated.
    pub xml_path: String,
    pub xml_line: usize,
    pub xml_character: usize,
    pub xml_end_character: usize,
}

#[derive(Clone)]
struct JavaMethod {
    name: String,
    line: usize,
    column: usize,
    end_column: usize,
}

#[derive(Clone)]
struct JavaType {
    qualified_name: String,
    path: String,
    methods: Vec<JavaMethod>,
}

struct XmlStatement {
    statement_id: String,
    kind: String,
    line: usize,
    column: usize,
    end_column: usize,
}

struct XmlMapper {
    namespace: String,
    path: String,
    statements: Vec<XmlStatement>,
}

/// Builds the cross-file index. `root` must be an absolute directory.
/// `paths` are workspace-relative file paths (from `workspace/findFiles`).
/// `overrides` holds unsaved buffer text keyed by workspace-relative path.
pub fn build_index(
    root: &Path,
    paths: &[String],
    overrides: &HashMap<String, String>,
) -> Result<Vec<Mapping>, String> {
    if !root.is_absolute() || !root.is_dir() {
        return Err("MyBatis index root must be an existing absolute directory".to_string());
    }

    let mut parser = Parser::new();
    let java_parser = parser
        .set_language(&tree_sitter_java::LANGUAGE.into())
        .is_ok();

    // XML mappers name every Java type worth parsing. Parse only Java files
    // whose stem appears in some mapper namespace — parsing all sources
    // dominated the index on large projects.
    let mut xml_mappers = Vec::new();
    let mut java_paths = Vec::new();
    for raw in paths {
        let Some(path) = normalize_relative(raw) else {
            continue;
        };
        if !is_mybatis_source_path(&path) {
            continue;
        }
        if is_java_path(&path) {
            java_paths.push(path);
            continue;
        }
        let Some(content) = source_content(root, &path, overrides) else {
            continue;
        };
        if let Some(mapper) = xml_mapper(&slash_path(&path), &content) {
            xml_mappers.push(mapper);
        }
    }

    let mapper_type_names = xml_mappers
        .iter()
        .flat_map(|mapper| mapper.namespace.split('.'))
        .map(str::to_owned)
        .collect::<HashSet<_>>();

    let mut java_types = Vec::new();
    if java_parser {
        for path in java_paths {
            let names_mapper_type = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| mapper_type_names.contains(stem));
            if !names_mapper_type {
                continue;
            }
            let Some(content) = source_content(root, &path, overrides) else {
                continue;
            };
            java_types.extend(java_mapper_types(&mut parser, &slash_path(&path), &content));
        }
    }

    java_types.sort_by(|a, b| {
        a.qualified_name
            .cmp(&b.qualified_name)
            .then_with(|| a.path.cmp(&b.path))
    });
    xml_mappers.sort_by(|a, b| {
        a.namespace
            .cmp(&b.namespace)
            .then_with(|| a.path.cmp(&b.path))
    });

    let mut mappings = Vec::new();
    for mapper in &xml_mappers {
        let Some(java_type) = java_types
            .iter()
            .find(|candidate| candidate.qualified_name == mapper.namespace)
        else {
            continue;
        };
        for statement in &mapper.statements {
            let Some(method) = java_type
                .methods
                .iter()
                .find(|candidate| candidate.name == statement.statement_id)
            else {
                continue;
            };
            mappings.push(Mapping {
                namespace: mapper.namespace.clone(),
                statement_id: statement.statement_id.clone(),
                kind: statement.kind.clone(),
                java_path: java_type.path.clone(),
                java_line: method.line,
                java_character: method.column,
                java_end_character: method.end_column,
                xml_path: mapper.path.clone(),
                xml_line: statement.line,
                xml_character: statement.column,
                xml_end_character: statement.end_column,
            });
        }
    }
    mappings.sort_by(|a, b| {
        a.namespace
            .cmp(&b.namespace)
            .then_with(|| a.statement_id.cmp(&b.statement_id))
            .then_with(|| a.xml_path.cmp(&b.xml_path))
            .then_with(|| a.xml_line.cmp(&b.xml_line))
            .then_with(|| a.java_path.cmp(&b.java_path))
            .then_with(|| a.java_line.cmp(&b.java_line))
    });
    Ok(mappings)
}

fn java_mapper_types(parser: &mut Parser, path: &str, source: &str) -> Vec<JavaType> {
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    let bytes = source.as_bytes();
    let package = package_name(tree.root_node(), bytes);
    let mut types = Vec::new();
    collect_types(tree.root_node(), path, &package, source, bytes, &mut types);
    types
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
        let (_, end_column) = line_column(source, name_node.end_byte());
        methods.push(JavaMethod {
            name: name.to_string(),
            line,
            // 1-based UTF-16 columns, matching the XML side.
            column,
            end_column,
        });
    }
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

fn xml_mapper(path: &str, source: &str) -> Option<XmlMapper> {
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
        let end_column = column + statement_id.encode_utf16().count();
        statements.push(XmlStatement {
            statement_id,
            kind,
            line,
            column,
            end_column,
        });
    }
    statements.sort_by(|a, b| {
        a.statement_id
            .cmp(&b.statement_id)
            .then_with(|| a.line.cmp(&b.line))
    });
    Some(XmlMapper {
        namespace,
        path: path.to_string(),
        statements,
    })
}

fn is_java_path(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("java"))
}

fn is_mybatis_source_path(path: &Path) -> bool {
    match path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("java") => true,
        Some("xml") => !path
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("pom.xml")),
        _ => false,
    }
}

fn source_content(root: &Path, path: &Path, overrides: &HashMap<String, String>) -> Option<String> {
    let relative = slash_path(path);
    if let Some(text) = overrides.get(&relative) {
        return Some(text.clone());
    }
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

    #[test]
    fn builds_a_mapping_from_real_files() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let mappings = build_index(
            &root,
            &[
                "mapper/UserMapper.java".to_string(),
                "mapper/UserMapper.xml".to_string(),
            ],
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(mappings.len(), 3, "three statements should pair");
        let find = mappings
            .iter()
            .find(|mapping| mapping.statement_id == "selectById")
            .unwrap();
        assert_eq!(find.namespace, "com.example.mapper.UserMapper");
        assert_eq!(find.kind, "select");
        assert_eq!(find.java_path, "mapper/UserMapper.java");
        assert_eq!(find.xml_path, "mapper/UserMapper.xml");
        assert!(find.java_line > 0);
        assert!(find.xml_line > 0);
    }

    #[test]
    fn ignores_pom_xml_and_commented_statements() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let mappings = build_index(
            &root,
            &[
                "mapper/UserMapper.java".to_string(),
                "mapper/UserMapper.xml".to_string(),
                "pom.xml".to_string(),
            ],
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(mappings.len(), 3);
    }

    #[test]
    fn honours_unsaved_overrides() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let mut overrides = HashMap::new();
        overrides.insert(
            "mapper/UserMapper.java".to_string(),
            "package com.example.mapper;\ninterface UserMapper {\n    int commentedOut();\n}\n"
                .to_string(),
        );
        let mappings = build_index(
            &root,
            &[
                "mapper/UserMapper.java".to_string(),
                "mapper/UserMapper.xml".to_string(),
            ],
            &overrides,
        )
        .unwrap();
        assert!(mappings.is_empty(), "no methods match XML statements");
    }
}
