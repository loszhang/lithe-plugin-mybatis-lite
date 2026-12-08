//! Measures how well the index pairs mappers in a real project.

use lithe_plugin_mybatis_lite::files::list_source_files;
use lithe_plugin_mybatis_lite::index::{parse_xml_mapper, Workspace};
use std::path::Path;

fn main() {
    let root = std::env::args().nth(1).expect("usage: bench <workspace root>");
    let root = Path::new(&root);
    let paths = list_source_files(root);
    let workspace = Workspace::build(root, &paths).expect("index builds");

    let mut with_statements = 0;
    let mut paired = 0;
    let mut no_java_type = Vec::new();
    for path in paths.iter().filter(|path| path.ends_with(".xml")) {
        let Ok(text) = std::fs::read_to_string(root.join(path)) else {
            continue;
        };
        let Some(mapper) = parse_xml_mapper(path, &text) else {
            continue;
        };
        if mapper.statements.is_empty() {
            continue;
        }
        with_statements += 1;
        let pairs = workspace.pairs_for_xml(&text);
        if pairs.is_empty() {
            no_java_type.push((path.clone(), mapper.namespace.clone()));
        } else {
            paired += 1;
        }
    }
    println!(
        "{paired} of {with_statements} mapper XMLs with statements paired with their interface"
    );
    for (path, namespace) in no_java_type.iter().take(8) {
        println!("  MISS {path} -> {namespace}");
    }

    // The other direction: a Java interface and the XML that maps it.
    let mut interfaces = 0;
    let mut mapped = 0;
    for path in paths.iter().filter(|path| path.ends_with(".java")) {
        let Ok(text) = std::fs::read_to_string(root.join(path)) else {
            continue;
        };
        let pairs = workspace.pairs_for_java(&text);
        if pairs.is_empty() {
            continue;
        }
        interfaces += 1;
        mapped += pairs.len();
    }
    println!("{interfaces} Java mapper interfaces produced {mapped} arrows");
}
