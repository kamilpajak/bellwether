//! The cut's tokenizer (architecture.md section 12.4, method step 1): raw bytes into text blocks,
//! anchors and same-document links, each with its byte offset. Written here, with no parsing
//! dependency, so a bump in `Cargo.lock` cannot move a span. Every loop walks the bytes once.

/// Tags that end one block of text and start another. `td` and `th` are not among them: a
/// contents row or a heading split across cells reads as one block.
const BLOCK_TAGS: [&str; 27] = [
    "address",
    "article",
    "blockquote",
    "body",
    "center",
    "dd",
    "div",
    "dl",
    "dt",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "li",
    "ol",
    "p",
    "pre",
    "section",
    "table",
    "tr",
];
/// Tags that separate words inside a block: a row's cells, a line break.
const SPACE_TAGS: [&str; 3] = ["br", "td", "th"];
/// Their content is never text.
const RAW_TAGS: [&str; 2] = ["script", "style"];

/// One run of text between block boundaries: `start` is its first non-space byte and `end` the
/// byte after its last; `text` has its entities decoded and its spaces collapsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// An element a link can name: `id="…"` on any tag, or `name="…"` on an `a`; `at` is the byte of
/// its `<`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    pub name: String,
    pub at: usize,
}

/// `<a href="#target">`; `at` is the byte of its `<`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub target: String,
    pub at: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tokens {
    pub blocks: Vec<Block>,
    pub anchors: Vec<Anchor>,
    pub links: Vec<Link>,
}

/// A tag's `<` no `>` closes, a comment with no end, or a raw element never closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Malformed {
    pub at: usize,
}

#[derive(Default)]
struct Building {
    tokens: Tokens,
    text: String,
    start: Option<usize>,
    end: usize,
    space: bool,
}

impl Building {
    fn flush(&mut self) {
        if let Some(start) = self.start.take() {
            self.tokens.blocks.push(Block {
                start,
                end: self.end,
                text: std::mem::take(&mut self.text),
            });
        }
        self.text.clear();
        self.space = false;
    }

    fn push(&mut self, character: char, from: usize, to: usize) {
        if character.is_whitespace() {
            self.space = self.start.is_some();
            return;
        }
        if self.space {
            self.text.push(' ');
            self.space = false;
        }
        self.start.get_or_insert(from);
        self.text.push(character);
        self.end = to;
    }

    fn text(&mut self, bytes: &[u8], from: usize, to: usize) {
        let mut at = from;
        while at < to {
            let (character, next) = if bytes[at] == b'&' {
                entity(bytes, at, to).unwrap_or(('&', at + 1))
            } else {
                one_character(bytes, at, to)
            };
            self.push(character, at, next);
            at = next;
        }
    }
}

/// One UTF-8 character at `at`, or the byte as Latin-1 when it starts none: filings written in
/// Windows-1252 then still yield their letters.
fn one_character(bytes: &[u8], at: usize, to: usize) -> (char, usize) {
    let width = match bytes[at] {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 0,
    };
    let decoded = (width > 0 && at + width <= to)
        .then(|| std::str::from_utf8(&bytes[at..at + width]).ok())
        .flatten()
        .and_then(|text| text.chars().next());
    match decoded {
        Some(character) => (character, at + width),
        None => (char::from(bytes[at]), at + 1),
    }
}

/// `&name;` or `&#n;` / `&#xh;` starting at `at`; non-breaking spaces read as spaces.
fn entity(bytes: &[u8], at: usize, to: usize) -> Option<(char, usize)> {
    let limit = to.min(at + 12);
    let close = (at + 1..limit).find(|index| bytes[*index] == b';')?;
    let name = std::str::from_utf8(&bytes[at + 1..close]).ok()?;
    let character = match name {
        "nbsp" | "#160" | "#xa0" | "#xA0" | "ensp" | "emsp" | "thinsp" => ' ',
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "rsquo" => '\u{2019}',
        "lsquo" => '\u{2018}',
        "ldquo" => '\u{201c}',
        "rdquo" => '\u{201d}',
        "mdash" => '\u{2014}',
        "ndash" => '\u{2013}',
        "bull" => '\u{2022}',
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            let character = char::from_u32(code)?;
            if character == '\u{a0}' {
                ' '
            } else {
                character
            }
        }
    };
    Some((character, close + 1))
}

fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle))
        .map(|offset| from + offset)
}

/// Whether the `<` at `at` opens markup: a letter, `/`, `!` or `?` follows it, as in HTML. Any
/// other `<` is text: `margins < 5%`.
fn opens_tag(bytes: &[u8], at: usize) -> bool {
    bytes
        .get(at + 1)
        .is_some_and(|next| next.is_ascii_alphabetic() || b"/!?".contains(next))
}

/// The `>` closing the tag that opens at `at`, outside quoted attribute values. A quote opens a
/// value only right after `=`: the `'` of a bare `class=o'brien` is a letter.
fn tag_end(bytes: &[u8], at: usize) -> Option<usize> {
    let mut quote = None;
    let mut value = false;
    for (index, byte) in bytes.iter().enumerate().skip(at + 1) {
        match (quote, *byte) {
            (Some(open), close) if open == close => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') if value => quote = Some(*byte),
            (None, b'>') => return Some(index),
            (None, b'=') => {
                value = true;
                continue;
            }
            (None, space) if space.is_ascii_whitespace() => continue,
            _ => {}
        }
        value = false;
    }
    None
}

/// The lowercase name of the tag in `inner` (the bytes between `<` and `>`), and whether it closes.
fn tag_name(inner: &[u8]) -> (String, bool) {
    let closing = inner.first() == Some(&b'/');
    let name: String = inner
        .iter()
        .skip(usize::from(closing))
        .take_while(|byte| byte.is_ascii_alphanumeric() || **byte == b':' || **byte == b'-')
        .map(|byte| char::from(byte.to_ascii_lowercase()))
        .collect();
    (name, closing)
}

/// The value of attribute `wanted` in `inner`, quoted or bare; names compared ignoring case.
fn attribute(inner: &[u8], wanted: &str) -> Option<String> {
    let mut at = inner.iter().position(|byte| byte.is_ascii_whitespace())?;
    while at < inner.len() {
        while at < inner.len() && (inner[at].is_ascii_whitespace() || inner[at] == b'/') {
            at += 1;
        }
        let name_start = at;
        while at < inner.len() && !b"= \t\r\n/>".contains(&inner[at]) {
            at += 1;
        }
        let name = &inner[name_start..at];
        while at < inner.len() && inner[at].is_ascii_whitespace() {
            at += 1;
        }
        if inner.get(at) != Some(&b'=') {
            if name.is_empty() {
                at += 1;
            }
            continue;
        }
        at += 1;
        while at < inner.len() && inner[at].is_ascii_whitespace() {
            at += 1;
        }
        let (value_start, value_end, next) = match inner.get(at) {
            Some(quote @ (b'"' | b'\'')) => {
                let close = inner[at + 1..].iter().position(|byte| byte == quote)?;
                (at + 1, at + 1 + close, at + close + 2)
            }
            _ => {
                let end = inner[at..]
                    .iter()
                    .position(u8::is_ascii_whitespace)
                    .map_or(inner.len(), |offset| at + offset);
                (at, end, end)
            }
        };
        if name.eq_ignore_ascii_case(wanted.as_bytes()) {
            return Some(String::from_utf8_lossy(&inner[value_start..value_end]).into_owned());
        }
        at = next;
    }
    None
}

/// The document's blocks, anchors and links, or the byte of the first tag it cannot place.
pub fn tokenize(bytes: &[u8]) -> Result<Tokens, Malformed> {
    let mut building = Building::default();
    let mut at = 0;
    while at < bytes.len() {
        let Some(open) = bytes[at..].iter().position(|byte| *byte == b'<') else {
            building.text(bytes, at, bytes.len());
            break;
        };
        let open = at + open;
        building.text(bytes, at, open);
        if !opens_tag(bytes, open) {
            building.text(bytes, open, open + 1);
            at = open + 1;
            continue;
        }
        if bytes[open..].starts_with(b"<!--") {
            let close = find(bytes, open + 4, b"-->").ok_or(Malformed { at: open })?;
            at = close + 3;
            continue;
        }
        let close = tag_end(bytes, open).ok_or(Malformed { at: open })?;
        let inner = &bytes[open + 1..close];
        at = close + 1;
        let (name, closing) = tag_name(inner);
        if name.is_empty() {
            continue;
        }
        if BLOCK_TAGS.contains(&name.as_str()) {
            building.flush();
        } else if SPACE_TAGS.contains(&name.as_str()) {
            building.push(' ', open, open);
        }
        if closing {
            continue;
        }
        if RAW_TAGS.contains(&name.as_str()) && !inner.ends_with(b"/") {
            let end =
                find(bytes, at, format!("</{name}").as_bytes()).ok_or(Malformed { at: open })?;
            at = tag_end(bytes, end).ok_or(Malformed { at: end })? + 1;
            continue;
        }
        if let Some(id) = attribute(inner, "id") {
            building.tokens.anchors.push(Anchor { name: id, at: open });
        }
        if name == "a" {
            if let Some(named) = attribute(inner, "name") {
                building.tokens.anchors.push(Anchor {
                    name: named,
                    at: open,
                });
            }
            if let Some(target) = attribute(inner, "href").and_then(|href| {
                href.strip_prefix('#')
                    .filter(|target| !target.is_empty())
                    .map(str::to_owned)
            }) {
                building.tokens.links.push(Link { target, at: open });
            }
        }
    }
    building.flush();
    Ok(building.tokens)
}
