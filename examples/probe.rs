//! Prints exactly what the `definition` provider answers for one position.
//!
//! A host that refuses the answer says only "not a local file", so this shows
//! the URI and range the host actually received, decoded back to a path.

use lithe_plugin_mybatis_lite::files::list_source_files;
use lithe_plugin_mybatis_lite::index::Workspace;
use lithe_plugin_mybatis_lite::paths::file_uri;
use std::path::Path;

fn main() {
    let mut args = std::env::args().skip(1);
    let root = Path::new(
        &args
            .next()
            .expect("usage: probe <workspace root> <relative java file> <1-based line> <1-based column>"),
    )
    .canonicalize()
    .expect("the workspace root exists");
    let relative = args.next().expect("a relative Java file");
    let line: usize = args.next().expect("a 1-based line").parse().expect("a line");
    let column: usize = args
        .next()
        .expect("a 1-based column")
        .parse()
        .expect("a column");

    let paths = list_source_files(&root);
    let workspace = Workspace::build(&root, &paths).expect("the index builds");
    let text = std::fs::read_to_string(root.join(&relative)).expect("the document text");

    let mut candidates = workspace.pairs_for_java(&text);
    candidates.extend(workspace.calls_for_java(&text));
    println!("root        = {}", root.display());
    println!("document    = {relative}");
    println!("candidates  = {}", candidates.len());
    println!("lookup      = {line}:{column}");
    println!("summary     = {}", workspace.debug_java(&text));

    let hit = candidates.iter().find(|pair| {
        pair.source_line == line && column >= pair.source_column && column <= pair.source_end_column
    });
    let Some(pair) = hit else {
        println!("RESULT      = null (no pair at that position)");
        return;
    };
    let absolute = root.join(Path::new(&pair.target_path));
    let uri = file_uri(&absolute);
    println!("statement   = {}", pair.statement_id);
    println!("target path = {}", pair.target_path);
    println!("joined path = {}", absolute.display());
    println!("exists      = {}", absolute.exists());
    println!("URI         = {uri}");
    println!(
        "range       = {}:{} - {}:{} (0-based)",
        pair.target_line - 1,
        pair.target_column - 1,
        pair.target_line - 1,
        pair.target_column - 1 + pair.statement_id.encode_utf16().count()
    );
}
