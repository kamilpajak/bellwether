//! A second reading of a primary document's text, written apart from the cut's tokenizer
//! (architecture.md section 12.4, "How the cut is trusted"): the structural checks read the cut
//! through it, so a fault of the tokenizer is not also the checks' fault. It names nothing of
//! `filing-contract`: `repo_invariants::renderer` fails the gate on a line that does.

/// Tags after which a new line starts.
const BREAKS: [&str; 16] = [
    "p",
    "div",
    "tr",
    "li",
    "table",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "body",
    "title",
    "hr",
    "center",
    "blockquote",
];
/// Tags read as a space between words.
const SPACES: [&str; 3] = ["td", "th", "br"];
/// Tags whose content is skipped.
const SKIPPED: [&str; 2] = ["script", "style"];
const COMMENT: &str = "<!--";
const COMMENT_END: &str = "-->";
/// A heading line holds at most this many words.
pub const HEADING_WORDS: usize = 15;

/// One rendered line: `start` is the byte of its first visible character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub start: usize,
    pub text: String,
}

impl Line {
    #[must_use]
    pub fn words(&self) -> usize {
        self.text.split_whitespace().count()
    }
}

fn named(tag: &str) -> String {
    tag.trim_start_matches('/')
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase()
}

fn decoded(entity: &str) -> Option<char> {
    match entity {
        "nbsp" | "#160" | "#xa0" | "#xA0" => Some(' '),
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "#8217" | "rsquo" => Some('\u{2019}'),
        "#8220" | "ldquo" => Some('\u{201c}'),
        "#8212" | "mdash" => Some('\u{2014}'),
        "#8211" | "ndash" => Some('\u{2013}'),
        _ => None,
    }
}

/// The document's lines, in order. A tag with no `>`, or a comment with no `-->`, ends the reading:
/// what follows is not text. A `<` before no letter, `/`, `!` or `?` is text.
#[must_use]
pub fn lines(bytes: &[u8]) -> Vec<Line> {
    let (text, starts) = decoded_text(bytes);
    let mut found = Vec::new();
    let mut current = String::new();
    let mut start = None;
    let mut chars = text.char_indices().peekable();
    let mut skipping: Option<String> = None;
    while let Some((at, character)) = chars.next() {
        let markup = character == '<'
            && text[at + 1..]
                .chars()
                .next()
                .is_some_and(|next| next.is_ascii_alphabetic() || "/!?".contains(next));
        if character == '<' && text[at..].starts_with(COMMENT) {
            let Some(close) = text[at..].find(COMMENT_END) else {
                break;
            };
            let last = at + close + COMMENT_END.len() - 1;
            while chars.peek().is_some_and(|(next, _)| *next <= last) {
                chars.next();
            }
            continue;
        }
        if markup {
            let Some(close) = text[at..].find('>') else {
                break;
            };
            let tag = &text[at + 1..at + close];
            while chars.peek().is_some_and(|(next, _)| *next <= at + close) {
                chars.next();
            }
            let name = named(tag);
            if let Some(open) = &skipping {
                if tag.starts_with('/') && name == *open {
                    skipping = None;
                }
                continue;
            }
            if SKIPPED.contains(&name.as_str()) && !tag.starts_with('/') {
                skipping = Some(name);
            } else if BREAKS.contains(&name.as_str()) {
                end_line(&mut current, &mut start, &mut found);
            } else if SPACES.contains(&name.as_str()) {
                current.push(' ');
            }
            continue;
        }
        if skipping.is_some() {
            continue;
        }
        let entity = (character == '&')
            .then(|| text[at + 1..].find(';').filter(|semi| *semi < 10))
            .flatten()
            .and_then(|semi| decoded(&text[at + 1..at + 1 + semi]).map(|shown| (shown, semi)));
        let shown = match entity {
            Some((shown, semi)) => {
                for _ in 0..=semi {
                    chars.next();
                }
                shown
            }
            None => character,
        };
        if !shown.is_whitespace() && start.is_none() {
            start = Some(byte_of(&starts, at));
        }
        current.push(shown);
    }
    end_line(&mut current, &mut start, &mut found);
    found
}

fn end_line(current: &mut String, start: &mut Option<usize>, found: &mut Vec<Line>) {
    let collapsed = current.split_whitespace().collect::<Vec<&str>>().join(" ");
    if let (Some(at), false) = (start.take(), collapsed.is_empty()) {
        found.push(Line {
            start: at,
            text: collapsed,
        });
    }
    current.clear();
}

/// The bytes as text, each undecodable run a replacement character, and per valid run the
/// (text offset, raw byte) it starts at, so a text offset maps back to its raw byte.
fn decoded_text(bytes: &[u8]) -> (String, Vec<(usize, usize)>) {
    let mut text = String::with_capacity(bytes.len());
    let mut starts = Vec::new();
    let mut raw = 0;
    for chunk in bytes.utf8_chunks() {
        starts.push((text.len(), raw));
        text.push_str(chunk.valid());
        raw += chunk.valid().len();
        if !chunk.invalid().is_empty() {
            starts.push((text.len(), raw));
            text.push(char::REPLACEMENT_CHARACTER);
            raw += chunk.invalid().len();
        }
    }
    (text, starts)
}

fn byte_of(starts: &[(usize, usize)], at: usize) -> usize {
    let index = starts
        .partition_point(|(text, _)| *text <= at)
        .saturating_sub(1);
    starts
        .get(index)
        .map_or(at, |(text, raw)| raw + (at - text))
}

/// The item a line heads: `Item 7.`, `ITEM 1A —`, `Items 1 and 2.`, the first number named; a
/// quoted line, or one of more than [`HEADING_WORDS`] words, heads none.
#[must_use]
pub fn heading_item(line: &str) -> Option<String> {
    if line.split_whitespace().count() > HEADING_WORDS {
        return None;
    }
    let lower = line.trim().to_lowercase();
    let rest = lower
        .strip_prefix("items")
        .or_else(|| lower.strip_prefix("item"))?;
    if !rest.starts_with(|character: char| character.is_whitespace()) {
        return None;
    }
    let rest = rest.trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let after = &rest[digits.len()..];
    let letter = after
        .chars()
        .next()
        .filter(char::is_ascii_lowercase)
        .filter(|_| !after.chars().nth(1).is_some_and(char::is_alphanumeric));
    let number = format!("{digits}{}", letter.map(String::from).unwrap_or_default());
    let ends = after[letter.map_or(0, char::len_utf8)..]
        .chars()
        .next()
        .is_none_or(|next| !next.is_alphanumeric());
    ((1..=2).contains(&digits.len()) && ends).then_some(number)
}
