//! A small Markdown for chat messages: bold, italic, strikethrough, inline code, fenced
//! code blocks, quotes, lists, headings and plain web links. Display only: the message on
//! the wire stays the text its author typed, and nothing here ever becomes HTML source
//! (every piece is rendered as a text node or an element built by the view).

use leptos::prelude::*;

/// Nested emphasis deeper than this is shown as typed.
const MAX_DEPTH: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    Code(String),
    Bold(Vec<Inline>),
    Italic(Vec<Inline>),
    Strike(Vec<Inline>),
    /// A web address, `http://` or `https://` only.
    Link(String),
    Break,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Paragraph(Vec<Inline>),
    Heading(Vec<Inline>),
    Quote(Vec<Inline>),
    /// Items, and the first number of an ordered list.
    List { items: Vec<Vec<Inline>>, ordered: Option<u32> },
    Code { lang: String, text: String },
}

/// What a line starts when it isn't plain text.
enum Start<'a> {
    Fence(&'a str),
    Quote(&'a str),
    Bullet(&'a str),
    Numbered(u32, &'a str),
    Heading(&'a str),
    Blank,
    Text,
}

fn classify(line: &str) -> Start<'_> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() {
        return Start::Blank;
    }
    if let Some(rest) = trimmed.strip_prefix("```") {
        return Start::Fence(rest);
    }
    if let Some(rest) = trimmed.strip_prefix('>') {
        return Start::Quote(rest.strip_prefix(' ').unwrap_or(rest));
    }
    if let Some(rest) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
        if !rest.trim().is_empty() {
            return Start::Bullet(rest);
        }
    }
    let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
    if (1..=3).contains(&hashes) {
        if let Some(rest) = trimmed[hashes..].strip_prefix(' ') {
            if !rest.trim().is_empty() {
                return Start::Heading(rest);
            }
        }
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=6).contains(&digits) {
        if let Some(rest) = trimmed[digits..].strip_prefix(". ") {
            if let (Ok(number), false) = (trimmed[..digits].parse(), rest.trim().is_empty()) {
                return Start::Numbered(number, rest);
            }
        }
    }
    Start::Text
}

/// Lines of one block joined by line breaks.
fn joined(lines: &[&str]) -> Vec<Inline> {
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push(Inline::Break);
        }
        out.extend(inlines(line));
    }
    out
}

pub fn parse(text: &str) -> Vec<Block> {
    let lines: Vec<&str> = text.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        match classify(lines[i]) {
            Start::Blank => i += 1,
            Start::Fence(info) => {
                let lang: String = info.trim().chars().take_while(|c| c.is_alphanumeric() || "+-#_.".contains(*c)).take(24).collect();
                let mut end = i + 1;
                while end < lines.len() && !matches!(classify(lines[end]), Start::Fence(rest) if rest.trim().is_empty()) {
                    end += 1;
                }
                blocks.push(Block::Code { lang, text: lines[i + 1..end.min(lines.len())].join("\n") });
                i = end + 1;
            }
            Start::Quote(_) => {
                let mut quoted = Vec::new();
                while let Some(Start::Quote(rest)) = lines.get(i).map(|l| classify(l)) {
                    quoted.push(rest);
                    i += 1;
                }
                blocks.push(Block::Quote(joined(&quoted)));
            }
            Start::Bullet(_) => {
                let mut items = Vec::new();
                while let Some(Start::Bullet(rest)) = lines.get(i).map(|l| classify(l)) {
                    items.push(inlines(rest));
                    i += 1;
                }
                blocks.push(Block::List { items, ordered: None });
            }
            Start::Numbered(first, _) => {
                let mut items = Vec::new();
                while let Some(Start::Numbered(_, rest)) = lines.get(i).map(|l| classify(l)) {
                    items.push(inlines(rest));
                    i += 1;
                }
                blocks.push(Block::List { items, ordered: Some(first) });
            }
            Start::Heading(rest) => {
                blocks.push(Block::Heading(inlines(rest)));
                i += 1;
            }
            Start::Text => {
                let from = i;
                while i < lines.len() && matches!(classify(lines[i]), Start::Text) {
                    i += 1;
                }
                blocks.push(Block::Paragraph(joined(&lines[from..i])));
            }
        }
    }
    blocks
}

pub fn inlines(text: &str) -> Vec<Inline> {
    let chars: Vec<char> = text.chars().collect();
    parse_inlines(&chars, 0)
}

/// Where each kind of marker has no closing partner left, so a long run of unclosed
/// markers costs one scan, not one per marker.
#[derive(Default)]
struct Dead {
    code: bool,
    bold: bool,
    strike: bool,
    star: bool,
    underscore: bool,
}

fn starts_with(chars: &[char], at: usize, pattern: &str) -> bool {
    let mut i = at;
    for expected in pattern.chars() {
        if chars.get(i) != Some(&expected) {
            return false;
        }
        i += 1;
    }
    true
}

/// The closing `marker` after an opening one at `open`: content in between, not starting
/// or ending with a space.
fn closing(chars: &[char], open: usize, marker: &str) -> Option<usize> {
    let len = marker.chars().count();
    let start = open + len;
    if chars.get(start).is_none_or(|c| c.is_whitespace()) {
        return None;
    }
    let word = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric());
    (start + 1..chars.len()).find(|&at| {
        starts_with(chars, at, marker)
            && !chars[at - 1].is_whitespace()
            // `snake_case_names` stay as typed; a single star never closes on a double one.
            && !(marker == "_" && word(chars.get(at + len)))
            && !(marker == "*" && chars.get(at + len) == Some(&'*'))
    })
}

fn link_end(chars: &[char], from: usize) -> usize {
    let mut end = from;
    while end < chars.len() && !chars[end].is_whitespace() && !"<>\"`".contains(chars[end]) {
        end += 1;
    }
    // Punctuation that ends the sentence, not the address.
    while end > from {
        let last = chars[end - 1];
        let unopened = last == ')' && !chars[from..end].contains(&'(');
        if ".,;:!?'*_~".contains(last) || unopened {
            end -= 1;
        } else {
            break;
        }
    }
    end
}

fn parse_inlines(chars: &[char], depth: usize) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut dead = Dead::default();
    let mut i = 0;
    let flush = |text: &mut String, out: &mut Vec<Inline>| {
        if !text.is_empty() {
            out.push(Inline::Text(std::mem::take(text)));
        }
    };
    while i < chars.len() {
        let c = chars[i];
        let prev_word = i > 0 && chars[i - 1].is_alphanumeric();
        if c == '`' && !dead.code {
            match (i + 1..chars.len()).find(|&at| chars[at] == '`') {
                Some(end) if end > i + 1 => {
                    flush(&mut text, &mut out);
                    out.push(Inline::Code(chars[i + 1..end].iter().collect()));
                    i = end + 1;
                    continue;
                }
                Some(_) => {}
                None => dead.code = true,
            }
        }
        let nested = depth < MAX_DEPTH;
        let marker = match c {
            '*' if nested && starts_with(chars, i, "**") && !dead.bold => Some(("**", 0)),
            '~' if nested && starts_with(chars, i, "~~") && !dead.strike => Some(("~~", 1)),
            '*' if nested && !starts_with(chars, i, "**") && !dead.star => Some(("*", 2)),
            '_' if nested && !prev_word && !dead.underscore => Some(("_", 3)),
            _ => None,
        };
        if let Some((marker, kind)) = marker {
            let len = marker.len();
            match closing(chars, i, marker) {
                Some(end) => {
                    flush(&mut text, &mut out);
                    let inner = parse_inlines(&chars[i + len..end], depth + 1);
                    out.push(match kind {
                        0 => Inline::Bold(inner),
                        1 => Inline::Strike(inner),
                        _ => Inline::Italic(inner),
                    });
                    i = end + len;
                    continue;
                }
                // Only an opener followed by text says anything about the rest of the line.
                None if chars.get(i + len).is_some_and(|c| !c.is_whitespace()) => match kind {
                    0 => dead.bold = true,
                    1 => dead.strike = true,
                    2 => dead.star = true,
                    _ => dead.underscore = true,
                },
                None => {}
            }
        }
        if c == 'h' && !prev_word && (starts_with(chars, i, "https://") || starts_with(chars, i, "http://")) {
            let end = link_end(chars, i);
            let url: String = chars[i..end].iter().collect();
            if url.split_once("://").is_some_and(|(_, rest)| !rest.is_empty()) {
                flush(&mut text, &mut out);
                out.push(Inline::Link(url));
                i = end;
                continue;
            }
        }
        text.push(c);
        i += 1;
    }
    flush(&mut text, &mut out);
    out
}

fn inline_views(items: Vec<Inline>) -> Vec<AnyView> {
    items
        .into_iter()
        .map(|item| match item {
            Inline::Text(text) => text.into_any(),
            Inline::Code(code) => view! { <code class="md-code">{code}</code> }.into_any(),
            Inline::Bold(inner) => view! { <strong>{inline_views(inner)}</strong> }.into_any(),
            Inline::Italic(inner) => view! { <em>{inline_views(inner)}</em> }.into_any(),
            Inline::Strike(inner) => view! { <s>{inline_views(inner)}</s> }.into_any(),
            Inline::Link(url) => {
                let href = url.clone();
                view! { <a class="md-link" href=href target="_blank" rel="noopener noreferrer">{url}</a> }.into_any()
            }
            Inline::Break => view! { <br/> }.into_any(),
        })
        .collect()
}

/// A message's text as elements. `copy_title` labels the button on a code block.
pub fn render(text: &str, copy_title: impl Fn() -> &'static str + Copy + Send + Sync + 'static) -> impl IntoView {
    parse(text)
        .into_iter()
        .map(|block| match block {
            Block::Paragraph(inner) => view! { <p class="md-p">{inline_views(inner)}</p> }.into_any(),
            Block::Heading(inner) => view! { <p class="md-p md-heading">{inline_views(inner)}</p> }.into_any(),
            Block::Quote(inner) => view! { <blockquote class="md-quote">{inline_views(inner)}</blockquote> }.into_any(),
            Block::List { items, ordered } => {
                let items = items.into_iter().map(|item| view! { <li>{inline_views(item)}</li> }).collect_view();
                match ordered {
                    Some(first) => view! { <ol class="md-list" start=first.to_string()>{items}</ol> }.into_any(),
                    None => view! { <ul class="md-list">{items}</ul> }.into_any(),
                }
            }
            Block::Code { lang, text } => {
                let copied = text.clone();
                view! {
                    <div class="md-block" dir="ltr">
                        <button
                            class="md-copy"
                            title=copy_title
                            on:click=move |_| {
                                if let Some(win) = web_sys::window() {
                                    let _ = win.navigator().clipboard().write_text(&copied);
                                }
                            }
                        >
                            "📋"
                        </button>
                        <pre class="md-pre" data-lang=lang><code>{text}</code></pre>
                    </div>
                }
                .into_any()
            }
        })
        .collect_view()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Inline {
        Inline::Text(s.to_string())
    }

    #[test]
    fn plain_text_is_one_paragraph() {
        assert_eq!(parse("hello there"), vec![Block::Paragraph(vec![text("hello there")])]);
        assert_eq!(parse(""), vec![]);
    }

    #[test]
    fn emphasis_code_and_strike() {
        assert_eq!(
            inlines("a **b** *c* _d_ ~~e~~ `f*g`"),
            vec![
                text("a "),
                Inline::Bold(vec![text("b")]),
                text(" "),
                Inline::Italic(vec![text("c")]),
                text(" "),
                Inline::Italic(vec![text("d")]),
                text(" "),
                Inline::Strike(vec![text("e")]),
                text(" "),
                Inline::Code("f*g".into()),
            ]
        );
        assert_eq!(inlines("**a *b* c**"), vec![Inline::Bold(vec![text("a "), Inline::Italic(vec![text("b")]), text(" c")])]);
    }

    #[test]
    fn everyday_text_stays_as_typed() {
        for plain in ["2 * 3 * 4", "snake_case_name here", "a * b", "5 ** 2", "~ ~~", "``", "*", "**", "a_b_c", "* lone", "cost: 3*4 = 12"] {
            assert_eq!(inlines(plain), vec![text(plain)], "{plain}");
        }
    }

    #[test]
    fn links_are_web_addresses_only() {
        assert_eq!(
            inlines("see https://example.org/a_b?x=1, ok"),
            vec![text("see "), Inline::Link("https://example.org/a_b?x=1".into()), text(", ok")]
        );
        assert_eq!(inlines("(http://a.b/c)"), vec![text("("), Inline::Link("http://a.b/c".into()), text(")")]);
        assert_eq!(inlines("https://en.wikipedia.org/wiki/A_(b)"), vec![Inline::Link("https://en.wikipedia.org/wiki/A_(b)".into())]);
        for plain in ["javascript:alert(1)", "data:text/html,x", "xhttps://a.b", "https://", "ftp://a.b"] {
            assert_eq!(inlines(plain), vec![text(plain)], "{plain}");
        }
    }

    #[test]
    fn fenced_code_keeps_its_lines() {
        assert_eq!(
            parse("look:\n```rust\nlet a = **1**;\n\n  b\n```\nafter"),
            vec![
                Block::Paragraph(vec![text("look:")]),
                Block::Code { lang: "rust".into(), text: "let a = **1**;\n\n  b".into() },
                Block::Paragraph(vec![text("after")]),
            ]
        );
        // Never closed: the rest is code.
        assert_eq!(parse("```\na\nb"), vec![Block::Code { lang: String::new(), text: "a\nb".into() }]);
        assert_eq!(parse("```"), vec![Block::Code { lang: String::new(), text: String::new() }]);
    }

    #[test]
    fn quotes_lists_headings_and_breaks() {
        assert_eq!(
            parse("# Title\n> one\n> two\n- a\n- b\n3. c\n4. d\nline 1\nline 2"),
            vec![
                Block::Heading(vec![text("Title")]),
                Block::Quote(vec![text("one"), Inline::Break, text("two")]),
                Block::List { items: vec![vec![text("a")], vec![text("b")]], ordered: None },
                Block::List { items: vec![vec![text("c")], vec![text("d")]], ordered: Some(3) },
                Block::Paragraph(vec![text("line 1"), Inline::Break, text("line 2")]),
            ]
        );
        // Not a list, a heading or a number.
        assert_eq!(parse("-"), vec![Block::Paragraph(vec![text("-")])]);
        assert_eq!(parse("#hashtag"), vec![Block::Paragraph(vec![text("#hashtag")])]);
        assert_eq!(parse("3.14 is pi"), vec![Block::Paragraph(vec![text("3.14 is pi")])]);
    }

    #[test]
    fn long_runs_of_markers_end() {
        let hostile = "**a ".repeat(20_000) + &"_b ".repeat(20_000) + &"`".repeat(3) + &"*c ".repeat(20_000);
        assert!(!parse(&hostile).is_empty());
        let nested = "*".repeat(5_000) + "x" + &"*".repeat(5_000);
        assert!(!inlines(&nested).is_empty());
    }
}
