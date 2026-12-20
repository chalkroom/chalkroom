//! Shared folders: a member offers a folder as one card (`FileOffer.folder`); the others
//! browse it by asking its author directory by directory over their direct link
//! (`FolderList` → `FolderPage`), and pull single files with the usual `FileRequest`. The
//! listing never enters the chat log: only the card (name, file count, total size) does.
//!
//! The rules here are applied alike by every member and are part of the wire fingerprint.

use serde::{Deserialize, Serialize};

/// The most entries in one `FolderPage`.
pub const FOLDER_PAGE: usize = 200;
/// A page also ends once its names take this many bytes, so it always fits one message.
pub const FOLDER_PAGE_NAME_BYTES: usize = 24 * 1024;
/// Longest file or directory name, in bytes (what common file systems allow).
pub const MAX_NAME_BYTES: usize = 255;
/// Deepest directory a listing may name, and the longest path in bytes.
pub const MAX_DEPTH: usize = 64;
pub const MAX_PATH_BYTES: usize = 4096;

/// What a folder card says about its folder, besides the name and total size every file
/// card carries.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct FolderInfo {
    /// Files in the whole tree when it was shared.
    pub files: u32,
    /// The sharer's browser reads the folder again at every listing, so files added or
    /// changed later are seen. Otherwise the folder is as it was when shared (or when the
    /// sharer last refreshed it).
    #[serde(default)]
    pub live: bool,
}

/// One line of a directory listing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FolderEntry {
    pub name: String,
    /// Bytes (0 for a directory).
    pub size: u64,
    /// Last change, ms since the epoch (0 when unknown, and for a directory).
    pub modified: u64,
    /// The id to pull this file with (`FileRequest`); `None` for a directory.
    pub file_id: Option<String>,
}

impl FolderEntry {
    pub fn is_dir(&self) -> bool {
        self.file_id.is_none()
    }

    pub fn is_valid(&self) -> bool {
        valid_name(&self.name) && self.file_id.as_ref().is_none_or(|id| !id.is_empty() && id.len() <= 64)
    }
}

/// Whether `name` can be one file or directory: never a path, never `.` or `..`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name != "."
        && name != ".."
        && !name.chars().any(|c| c == '/' || c == '\\' || c.is_control())
}

/// Files and directories that are never listed (`.git`, `.env`, `.ssh`, …).
pub fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
}

/// The directories of `path` (`""` is the folder itself, else names joined by `/`), when it
/// is one a member may ask for: valid names only, nothing hidden, not too deep.
pub fn path_segments(path: &str) -> Option<Vec<&str>> {
    if path.is_empty() {
        return Some(Vec::new());
    }
    if path.len() > MAX_PATH_BYTES {
        return None;
    }
    let segments: Vec<&str> = path.split('/').collect();
    let ok = segments.len() <= MAX_DEPTH && segments.iter().all(|s| valid_name(s) && !is_hidden(s));
    ok.then_some(segments)
}

/// `name` inside directory `path`.
pub fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_string()
    } else {
        format!("{path}/{name}")
    }
}

/// The directory holding `path` (`""` for a top-level one).
pub fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// Listing order: directories first, then by name (bytes), so pages never overlap.
pub fn sort_entries<T>(entries: &mut [T], key: impl Fn(&T) -> (bool, &str)) {
    entries.sort_by(|a, b| {
        let (a_dir, a_name) = key(a);
        let (b_dir, b_name) = key(b);
        b_dir.cmp(&a_dir).then_with(|| a_name.cmp(b_name))
    });
}

/// How many of the entries with these name lengths, in order, go in one page (at least one).
pub fn page_len(name_bytes: impl Iterator<Item = usize>) -> usize {
    let mut taken = 0;
    let mut bytes = 0;
    for len in name_bytes.take(FOLDER_PAGE) {
        bytes += len;
        if taken > 0 && bytes > FOLDER_PAGE_NAME_BYTES {
            break;
        }
        taken += 1;
    }
    taken
}

/// Whether a `FolderPage` holds what a page may: few enough valid entries.
pub fn valid_page(entries: &[FolderEntry]) -> bool {
    entries.len() <= FOLDER_PAGE && entries.iter().all(FolderEntry::is_valid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_names_are_never_paths() {
        for ok in ["a", "photo 1.jpg", "ünï", "a.b.c", "..."] {
            assert!(valid_name(ok), "{ok}");
        }
        let long = "x".repeat(MAX_NAME_BYTES + 1);
        for bad in ["", ".", "..", "a/b", "a\\b", "a\0", "line\nbreak", long.as_str()] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        assert!(valid_name(&"x".repeat(MAX_NAME_BYTES)));
    }

    #[test]
    fn test_paths_stay_inside_the_folder() {
        assert_eq!(path_segments(""), Some(vec![]));
        assert_eq!(path_segments("a/b c"), Some(vec!["a", "b c"]));
        for bad in ["/", "a/", "/a", "a//b", "..", "a/../b", "a/./b", "a\\b", ".git", "a/.ssh", "a/.hidden/b"] {
            assert_eq!(path_segments(bad), None, "{bad:?}");
        }
        let deep = vec!["d"; MAX_DEPTH].join("/");
        assert!(path_segments(&deep).is_some());
        assert!(path_segments(&format!("{deep}/d")).is_none());
        assert!(path_segments(&"x/".repeat(MAX_PATH_BYTES)).is_none());
    }

    #[test]
    fn test_join_and_parent() {
        assert_eq!(join("", "a"), "a");
        assert_eq!(join("a", "b"), "a/b");
        assert_eq!(parent("a/b/c"), "a/b");
        assert_eq!(parent("a"), "");
        assert_eq!(parent(""), "");
    }

    #[test]
    fn test_directories_come_first_then_names() {
        let mut entries = vec![(false, "b"), (true, "z"), (false, "B"), (true, "a"), (false, "a")];
        sort_entries(&mut entries, |e| (e.0, e.1));
        assert_eq!(entries, vec![(true, "a"), (true, "z"), (false, "B"), (false, "a"), (false, "b")]);
    }

    #[test]
    fn test_pages_are_bounded_by_count_and_bytes() {
        assert_eq!(page_len(std::iter::empty()), 0);
        assert_eq!(page_len(std::iter::repeat_n(10, 5)), 5);
        assert_eq!(page_len(std::iter::repeat_n(10, 1000)), FOLDER_PAGE);
        assert_eq!(page_len(std::iter::repeat_n(MAX_NAME_BYTES, 1000)), FOLDER_PAGE_NAME_BYTES / MAX_NAME_BYTES);
        // A single entry always goes through.
        assert_eq!(page_len(std::iter::once(FOLDER_PAGE_NAME_BYTES + 1)), 1);
    }

    #[test]
    fn test_pages_refuse_bad_entries() {
        let file = |name: &str| FolderEntry { name: name.into(), size: 1, modified: 2, file_id: Some("id".into()) };
        assert!(valid_page(&[file("a"), FolderEntry { name: "d".into(), size: 0, modified: 0, file_id: None }]));
        assert!(!valid_page(&[file("../a")]));
        assert!(!valid_page(&[FolderEntry { file_id: Some(String::new()), ..file("a") }]));
        assert!(!valid_page(&[FolderEntry { file_id: Some("x".repeat(65)), ..file("a") }]));
        assert!(!valid_page(&vec![file("a"); FOLDER_PAGE + 1]));
    }
}
