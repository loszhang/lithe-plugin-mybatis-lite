//! Turning workspace paths into the URIs a host resolves back to files.

use std::path::Path;

/// Builds a `file://` URI from an absolute path, encoding only characters that
/// are illegal in URIs while preserving `/` and the Windows drive colon.
pub fn file_uri(path: &Path) -> String {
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
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' | b':' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    format!("file://{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uri_keeps_the_drive_colon_and_encodes_only_the_rest() {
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
