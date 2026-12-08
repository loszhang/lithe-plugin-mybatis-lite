//! Measures the index build against a real project.

use lithe_plugin_mybatis_lite::files::list_source_files;
use lithe_plugin_mybatis_lite::index::Workspace;
use std::path::Path;
use std::time::Instant;

fn main() {
    let root = std::env::args().nth(1).expect("usage: bench <workspace root>");
    let root = Path::new(&root);

    let started = Instant::now();
    let paths = list_source_files(root);
    let listed = started.elapsed();
    println!(
        "listed {} source files in {:?} ({} java, {} xml)",
        paths.len(),
        listed,
        paths.iter().filter(|path| path.ends_with(".java")).count(),
        paths.iter().filter(|path| path.ends_with(".xml")).count(),
    );

    let started = Instant::now();
    let workspace = Workspace::build(root, &paths).expect("index builds");
    println!(
        "indexed {} mappers over {} namespaces in {:?}",
        workspace.mapper_count(),
        workspace.namespace_count(),
        started.elapsed()
    );

    // The cost a collect pays: parse the document, pair it with the index.
    let mapper = paths
        .iter()
        .find(|path| path.ends_with("Mapper.xml"))
        .or_else(|| paths.iter().find(|path| path.ends_with(".xml")))
        .expect("a mapper XML");
    let text = std::fs::read_to_string(root.join(mapper)).expect("mapper text");
    let started = Instant::now();
    let pairs = workspace.pairs_for_xml(&text);
    println!("paired {} statements in {:?}", pairs.len(), started.elapsed());
    for pair in pairs.iter().take(3) {
        println!(
            "  {} -> {}:{}",
            pair.statement_id, pair.target_path, pair.target_line
        );
    }
}
