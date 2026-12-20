//! Polls: a question with a few options, as one card in the chat. Each member's latest vote
//! counts (one option, or none to take it back), like reactions (`protocol::chat_log`).
//! Pure Rust; every member applies the same limits, so all keep the same polls.

pub const MIN_OPTIONS: usize = 2;
pub const MAX_OPTIONS: usize = 10;
pub const MAX_QUESTION_CHARS: usize = 300;
pub const MAX_OPTION_CHARS: usize = 100;

fn tidy(text: &str, max_chars: usize) -> bool {
    !text.is_empty() && text.trim() == text && text.chars().count() <= max_chars && !text.chars().any(char::is_control)
}

/// Whether every member shows and keeps this poll: a question, 2 to 10 different options,
/// none empty, padded with spaces, or over its length.
pub fn valid_poll(question: &str, options: &[String]) -> bool {
    tidy(question, MAX_QUESTION_CHARS)
        && (MIN_OPTIONS..=MAX_OPTIONS).contains(&options.len())
        && options.iter().all(|o| tidy(o, MAX_OPTION_CHARS))
        && options.iter().enumerate().all(|(i, o)| !options[..i].contains(o))
}

/// What a person typed, made into a poll that passes `valid_poll`: trimmed, empty and
/// repeated options left out. `None` when no valid poll is left.
pub fn from_input(question: &str, options: &[String]) -> Option<(String, Vec<String>)> {
    let one_line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let question = one_line(question);
    let mut kept: Vec<String> = Vec::new();
    for option in options.iter().map(|o| one_line(o)) {
        if !option.is_empty() && !kept.contains(&option) {
            kept.push(option);
        }
    }
    valid_poll(&question, &kept).then_some((question, kept))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(list: &[&str]) -> Vec<String> {
        list.iter().map(|o| o.to_string()).collect()
    }

    #[test]
    fn polls_within_the_limits_are_valid() {
        assert!(valid_poll("Lunch?", &options(&["Pizza", "Soup"])));
        assert!(valid_poll(&"q".repeat(MAX_QUESTION_CHARS), &options(&["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"])));
        assert!(valid_poll("É assim?", &options(&["sim", "não", &"ã".repeat(MAX_OPTION_CHARS)])));
    }

    #[test]
    fn polls_outside_the_limits_are_not() {
        assert!(!valid_poll("", &options(&["a", "b"])));
        assert!(!valid_poll(" padded", &options(&["a", "b"])));
        assert!(!valid_poll(&"q".repeat(MAX_QUESTION_CHARS + 1), &options(&["a", "b"])));
        assert!(!valid_poll("q", &options(&["only"])));
        assert!(!valid_poll("q", &options(&["a"; 11])));
        assert!(!valid_poll("q", &options(&["a", "a"])));
        assert!(!valid_poll("q", &options(&["a", ""])));
        assert!(!valid_poll("q", &options(&["a", "b "])));
        assert!(!valid_poll("q", &options(&["a", &"o".repeat(MAX_OPTION_CHARS + 1)])));
        assert!(!valid_poll("two\nlines", &options(&["a", "b"])));
    }

    #[test]
    fn typed_input_is_tidied_into_a_valid_poll() {
        assert_eq!(
            from_input("  Where   to? ", &options(&[" Park ", "", "Beach", "Park", "  "])),
            Some(("Where to?".to_string(), options(&["Park", "Beach"])))
        );
        assert_eq!(from_input("Where?", &options(&["Park", " park", "Park "])), Some(("Where?".to_string(), options(&["Park", "park"]))));
        assert_eq!(from_input("Where?", &options(&["Park", "", "Park"])), None);
        assert_eq!(from_input("   ", &options(&["a", "b"])), None);
    }
}
