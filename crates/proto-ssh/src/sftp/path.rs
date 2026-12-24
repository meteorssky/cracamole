//! Remote paths are POSIX: `/` is the only separator and a backslash is an ordinary character.

use guac_session::FileError;

const MAX_PATH: usize = 4096;

/// An absolute path without NUL and of acceptable length.
pub(super) fn validate(path: &str) -> Result<&str, FileError> {
    if path.starts_with('/') && path.len() <= MAX_PATH && !path.contains('\0') {
        Ok(path)
    } else {
        Err(FileError::Invalid)
    }
}

/// The last component, `/` for the root.
pub(super) fn name(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or("/")
}

/// The directory and name of a file that is to be written.
pub(super) fn split_file(path: &str) -> Result<(&str, &str), FileError> {
    let (dir, name) = validate(path)?.rsplit_once('/').ok_or(FileError::Invalid)?;
    if matches!(name, "" | "." | "..") {
        return Err(FileError::Invalid);
    }
    Ok((if dir.is_empty() { "/" } else { dir }, name))
}

pub(super) fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

/// Whether a name received from the server can be sent back unchanged.
pub(super) fn operable(name: &str) -> bool {
    // Bytes that are not UTF-8 were replaced with U+FFFD.
    !name.contains(['\u{FFFD}', '/', '\0'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_posix() {
        assert_eq!(split_file("/a"), Ok(("/", "a")));
        assert_eq!(split_file("/d/a\\b"), Ok(("/d", "a\\b")));
        for bad in ["a", "", "/", "/d/", "/d/.", "/d/..", "/d\0", "C:\\x"] {
            assert_eq!(split_file(bad), Err(FileError::Invalid), "{bad:?}");
        }
        assert!(validate(&format!("/{}", "a".repeat(4095))).is_ok());
        assert!(validate(&format!("/{}", "a".repeat(4096))).is_err());
        assert_eq!([name("/"), name("/a/b/"), name("/a")], ["/", "b", "a"]);
        assert_eq!([join("/", "a"), join("/d", "a")], ["/a", "/d/a"]);
        assert!(operable("a\\b !"));
        for bad in ["a/b", "a\0", "a\u{FFFD}"] {
            assert!(!operable(bad));
        }
    }
}
