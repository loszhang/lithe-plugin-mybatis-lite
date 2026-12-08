//! Workspace file listing for the mapper index.
//!
//! `workspace/findFiles` cannot serve an index. Its page size and its total
//! are both capped at 200 results, while a project holds thousands of
//! sources, and its `query` is a substring of the path rather than a glob.
//! The backend runs on the machine that holds the workspace, so it lists the
//! files itself — the way Lithe's own Java navigation plugin does — and keeps
//! only the Java and XML files an index can use.

use std::path::Path;
use std::process::Command;

/// Directory names a listing never enters: build outputs and dependency
/// caches hold no hand-written sources.
const SKIPPED_DIRS: [&str; 6] = [
    "target",
    "build",
    "out",
    "bin",
    "node_modules",
    ".git",
];

/// The extensions an index reads.
const SOURCE_EXTENSIONS: [&str; 2] = ["java", "xml"];

/// Lists the workspace-relative paths of every Java and XML source under
/// `root`, slash-separated and sorted.
///
/// A Git working tree answers with the tracked and untracked files, leaving
/// out what `.gitignore` ignores; anywhere else the tree is walked directly.
pub fn list_source_files(root: &Path) -> Vec<String> {
    let mut paths = git_files(root).unwrap_or_default();
    if paths.is_empty() {
        paths = walk_files(root);
    }
    paths.retain(|path| is_source_path(path));
    paths.sort();
    paths.dedup();
    paths
}

/// Asks Git for the files of a working tree. `None` when `root` is not in
/// one, or Git is not installed.
fn git_files(root: &Path) -> Option<Vec<String>> {
    let output = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(split_nul(&output.stdout))
}

/// Walks the tree, skipping hidden directories and build output.
fn walk_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            // An unreadable directory holds nothing this index can use.
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            if file_type.is_dir() {
                if name.starts_with('.') || SKIPPED_DIRS.contains(&name) {
                    continue;
                }
                pending.push(path);
            } else if file_type.is_file() {
                if let Some(relative) = relative_slash(root, &path) {
                    files.push(relative);
                }
            }
        }
    }
    files
}

/// The path of `file` under `root`, slash-separated.
fn relative_slash(root: &Path, file: &Path) -> Option<String> {
    let relative = file.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        parts.push(component.as_os_str().to_str()?);
    }
    Some(parts.join("/"))
}

fn split_nul(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

fn is_source_path(path: &str) -> bool {
    let extension = path
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .unwrap_or_default();
    SOURCE_EXTENSIONS
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_path_is_recognised_by_its_extension() {
        assert!(is_source_path("src/main/java/A.java"));
        assert!(is_source_path("src/main/resources/mapper/A.xml"));
        assert!(is_source_path("A.JAVA"));
        assert!(!is_source_path("pom.xml.bak"));
        assert!(!is_source_path("README.md"));
        assert!(!is_source_path("java"));
    }

    #[test]
    fn a_walk_skips_build_output_and_hidden_directories() {
        let root = std::env::temp_dir().join(format!(
            "mybatis-lite-files-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        for directory in ["src", "src/mapper", "target/classes", ".git", "node_modules/pkg"] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        for file in [
            "src/A.java",
            "src/mapper/A.xml",
            "target/classes/B.java",
            ".git/C.java",
            "node_modules/pkg/D.java",
            "README.md",
        ] {
            std::fs::write(root.join(file), "").unwrap();
        }
        let files = walk_files(&root);
        assert!(files.contains(&"src/A.java".to_string()), "{files:?}");
        assert!(files.contains(&"src/mapper/A.xml".to_string()), "{files:?}");
        assert!(!files.iter().any(|file| file.contains("target")));
        assert!(!files.iter().any(|file| file.contains(".git")));
        assert!(!files.iter().any(|file| file.contains("node_modules")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_listing_keeps_only_java_and_xml_sources() {
        let root = std::env::temp_dir().join(format!(
            "mybatis-lite-list-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/A.java"), "").unwrap();
        std::fs::write(root.join("src/A.xml"), "").unwrap();
        std::fs::write(root.join("src/notes.md"), "").unwrap();
        let files = list_source_files(&root);
        let sources: Vec<&String> = files.iter().filter(|path| is_source_path(path)).collect();
        assert!(sources.iter().any(|path| path.ends_with("A.java")));
        assert!(sources.iter().any(|path| path.ends_with("A.xml")));
        assert!(!files.iter().any(|path| path.ends_with(".md")));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
