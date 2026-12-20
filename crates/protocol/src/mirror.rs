//! File mirrors: members who downloaded a file keep serving it, so it stays available after
//! its sender left and others can pull it from whoever they reach.
//!
//! The card (`RoomBody::FileOffer`) carries the SHA-256 of the file (`hash`), signed with
//! the card by its author. A member that downloaded the file and found that hash announces
//! it holds a copy (`RoomBody::Mirrors`, its whole list each time); anyone may then ask it
//! for the file instead of the author, with the same request, chunks and acknowledgements.
//! The downloader hashes the bytes as they are written in order and keeps the file only if
//! the result is the card's hash: a mirror can waste a download, never alter a file.
//! Cards without a hash (very large files, files listed in a folder) are served by their
//! author only, as before.

use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

/// A member announces at most this many mirrored files (its newest); longer lists are refused.
pub const MAX_MIRRORED: usize = 64;
/// Longest file id in a `Mirrors` list (ids are UUIDs).
pub const MAX_FILE_ID_CHARS: usize = 64;
/// A content hash as cards carry it: lowercase hex SHA-256.
pub const HASH_HEX_CHARS: usize = 64;

/// Whether `hash` is a well-formed content hash.
pub fn valid_hash(hash: &str) -> bool {
    hash.len() == HASH_HEX_CHARS && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether a `Mirrors` list may be applied: bounded, sane ids, none twice.
pub fn valid_mirrors(files: &[String]) -> bool {
    let mut seen = HashSet::new();
    files.len() <= MAX_MIRRORED
        && files.iter().all(|id| !id.is_empty() && id.len() <= MAX_FILE_ID_CHARS && seen.insert(id.as_str()))
}

/// The hash of a file, fed in order.
#[derive(Clone, Default)]
pub struct ContentHasher(Sha256);

impl ContentHasher {
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    /// The hash as cards carry it.
    pub fn finish(self) -> String {
        hex::encode(self.0.finalize())
    }
}

/// Who announced which copies, as one member sees it.
#[derive(Debug, Default)]
pub struct MirrorBoard {
    by_member: HashMap<String, (u64, HashSet<String>)>,
}

impl MirrorBoard {
    /// `member` announced its list with sequence number `seq`. Returns whether anything
    /// changed; an older or repeated announcement changes nothing.
    pub fn set(&mut self, member: &str, seq: u64, files: &[String]) -> bool {
        if !valid_mirrors(files) || self.by_member.get(member).is_some_and(|(known, _)| *known >= seq) {
            return false;
        }
        self.by_member.insert(member.to_string(), (seq, files.iter().cloned().collect()));
        true
    }

    /// `member` is gone: its copies with it.
    pub fn remove(&mut self, member: &str) -> bool {
        self.by_member.remove(member).is_some()
    }

    /// Members that announced a copy of `file_id`, lowest pubkey first.
    pub fn holders(&self, file_id: &str) -> Vec<&str> {
        let mut holders: Vec<&str> =
            self.by_member.iter().filter(|(_, (_, files))| files.contains(file_id)).map(|(pk, _)| pk.as_str()).collect();
        holders.sort_unstable();
        holders
    }

    /// Every mirrored file with the members that announced a copy of it.
    pub fn by_file(&self) -> HashMap<String, Vec<String>> {
        let mut by_file: HashMap<String, Vec<String>> = HashMap::new();
        for (member, (_, files)) in &self.by_member {
            for file in files {
                by_file.entry(file.clone()).or_default().push(member.clone());
            }
        }
        for holders in by_file.values_mut() {
            holders.sort_unstable();
        }
        by_file
    }

    /// Whom to ask for `file_id`: its author when `usable` (an open direct link, not known to
    /// be bad), otherwise the first usable member holding a copy. `None`: nobody right now.
    pub fn source(&self, file_id: &str, author: &str, usable: impl Fn(&str) -> bool) -> Option<String> {
        if usable(author) {
            return Some(author.to_string());
        }
        self.holders(file_id).into_iter().find(|pk| *pk != author && usable(pk)).map(str::to_string)
    }

    /// Everyone to ask for `file_id` at once, at most `max`: its author first when `usable`,
    /// then the usable members holding a copy, lowest pubkey first.
    pub fn sources(&self, file_id: &str, author: &str, max: usize, usable: impl Fn(&str) -> bool) -> Vec<String> {
        let first = usable(author).then_some(author);
        let holders = self.holders(file_id);
        first.into_iter().chain(holders.into_iter().filter(|pk| *pk != author && usable(pk))).take(max).map(str::to_string).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn hashes_and_lists_are_checked() {
        let mut hasher = ContentHasher::default();
        hasher.update(b"ab");
        hasher.update(b"c");
        let hash = hasher.finish();
        assert_eq!(hash, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(valid_hash(&hash));
        assert!(!valid_hash(&hash.to_uppercase()));
        assert!(!valid_hash(&hash[1..]));
        assert!(!valid_hash(&format!("{}g", &hash[1..])));

        assert!(valid_mirrors(&ids(&["a", "b"])));
        assert!(valid_mirrors(&[]));
        assert!(!valid_mirrors(&ids(&["a", "a"])));
        assert!(!valid_mirrors(&ids(&[""])));
        assert!(!valid_mirrors(&["x".repeat(MAX_FILE_ID_CHARS + 1)]));
        assert!(!valid_mirrors(&(0..=MAX_MIRRORED).map(|i| i.to_string()).collect::<Vec<_>>()));
    }

    #[test]
    fn the_board_keeps_each_members_latest_list() {
        let mut board = MirrorBoard::default();
        assert!(board.set("m2", 1, &ids(&["f1", "f2"])));
        assert!(board.set("m1", 1, &ids(&["f1"])));
        assert_eq!(board.holders("f1"), ["m1", "m2"]);
        assert_eq!(board.by_file()["f1"], ["m1", "m2"]);
        assert_eq!(board.by_file()["f2"], ["m2"]);
        // An older or repeated list changes nothing; a newer one replaces the whole list.
        assert!(!board.set("m2", 1, &ids(&[])));
        assert!(board.set("m2", 2, &ids(&["f2"])));
        assert_eq!(board.holders("f1"), ["m1"]);
        // A malformed list is refused and the known one stays.
        assert!(!board.set("m1", 5, &ids(&["f1", "f1"])));
        assert_eq!(board.holders("f1"), ["m1"]);
        assert!(board.remove("m1"));
        assert!(!board.remove("m1"));
        assert!(board.holders("f1").is_empty());
    }

    #[test]
    fn the_author_is_asked_first_then_a_holder_we_reach() {
        let mut board = MirrorBoard::default();
        board.set("m1", 1, &ids(&["f"]));
        board.set("m2", 1, &ids(&["f"]));
        assert_eq!(board.source("f", "author", |_| true).as_deref(), Some("author"));
        assert_eq!(board.source("f", "author", |pk| pk != "author").as_deref(), Some("m1"));
        assert_eq!(board.source("f", "author", |pk| pk == "m2").as_deref(), Some("m2"));
        assert_eq!(board.source("f", "author", |_| false), None);
        // Nobody holds a copy of this one: the author or nobody.
        assert_eq!(board.source("other", "author", |pk| pk != "author"), None);
    }
}
