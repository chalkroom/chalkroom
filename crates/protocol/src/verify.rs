//! Verify a member: a short code two members can compare aloud (in voice, or over any other
//! channel they trust) to know that the name on screen is the person they think it is.
//!
//! The code is made from both members' session keys and the room's admin key, so both tabs
//! show the same one, a third member sees a different one with each of them, and someone who
//! only took a name can't show the right code. Nothing is sent for it.

use sha2::{Digest, Sha256};

/// Emoji in a code. Each carries 6 bits: 42 bits, far more than someone can try while two
/// people talk.
pub const CODE_LENGTH: usize = 7;

/// 64 pictures that are easy to tell apart and to name aloud.
pub const EMOJI: [&str; 64] = [
    "🐶", "🐱", "🦁", "🐎", "🦄", "🐷", "🐘", "🐰", "🐼", "🐔", "🐧", "🐢", "🐟", "🐙", "🦋", "🌷",
    "🌳", "🌵", "🍄", "🌍", "🌙", "☁️", "🔥", "🍌", "🍎", "🍓", "🌽", "🍕", "🎂", "❤️", "😀", "🤖",
    "🎩", "👓", "🔧", "🎅", "👍", "☂️", "⌛", "⏰", "🎁", "💡", "📕", "✏️", "📎", "✂️", "🔒", "🔑",
    "🔨", "☎️", "🏁", "🚂", "🚲", "✈️", "🚀", "🏆", "⚽", "🎸", "🎺", "🔔", "⚓", "🎧", "📁", "📌",
];

/// The code members `a` and `b` (session pubkeys, either order) share in the room whose
/// admin pubkey is `adm` (`""` without one).
pub fn safety_code(adm: &str, a: &str, b: &str) -> [&'static str; CODE_LENGTH] {
    let (low, high) = if a <= b { (a, b) } else { (b, a) };
    let mut hasher = Sha256::new();
    for part in ["dchat:verify:v1", adm, low, high] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    // Six bits at a time from the front of the digest.
    let bits = u64::from_be_bytes(digest[..8].try_into().expect("eight bytes"));
    std::array::from_fn(|i| EMOJI[((bits >> (58 - 6 * i)) & 63) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn both_members_see_the_same_code() {
        let code = safety_code("adm", "aa", "bb");
        assert_eq!(code, safety_code("adm", "bb", "aa"));
        assert_eq!(code.len(), CODE_LENGTH);
    }

    #[test]
    fn another_member_another_room_another_code() {
        let code = safety_code("adm", "aa", "bb");
        assert_ne!(code, safety_code("adm", "aa", "cc"));
        assert_ne!(code, safety_code("adm", "cc", "bb"));
        assert_ne!(code, safety_code("other", "aa", "bb"));
        // Parts can't be shifted into each other.
        assert_ne!(safety_code("", "aab", "b"), safety_code("", "aa", "bb"));
    }

    #[test]
    fn the_pictures_are_all_different() {
        assert_eq!(EMOJI.iter().collect::<HashSet<_>>().len(), 64);
    }

    #[test]
    fn codes_spread_over_the_table() {
        let mut seen = HashSet::new();
        for i in 0..200 {
            seen.extend(safety_code("adm", "me", &format!("member{i}")));
        }
        assert_eq!(seen.len(), 64);
    }
}
