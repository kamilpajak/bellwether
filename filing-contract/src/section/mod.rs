//! `section(bytes, form, truncated, rules)`: a document's business section as a byte span over
//! its raw bytes, or a named refusal (architecture.md section 12.4, method version 4). The text is
//! never stored: [`render`] gives it back from the bytes and the span.

mod tokens;
mod version;

pub use tokens::{tokenize, Anchor, Block, Link, Malformed, Tokens};
pub use version::{extract_version, RULES_TEXT};

/// Under it, a section is `too_short` or `incorporated_by_reference` (set 2026-11-24, before any
/// run of this method).
pub const MIN_WORDS: usize = 150;
/// Over this share of the document's words, in percent, a section is `overrun` (set 2026-11-24).
pub const OVERRUN_PERCENT: usize = 60;
/// A heading inside a run of this many item lines is a contents line (method step 3).
pub const CONTENTS_RUN: usize = 5;
/// An item heading holds at most this many words; a longer block is prose that names an item.
pub const MAX_HEADING_WORDS: usize = 15;
const INCORPORATED: [&str; 2] = ["incorporated by reference", "incorporated herein"];
const QUOTES: [char; 4] = ['"', '\u{201c}', '\'', '\u{2018}'];
const AMENDMENT: &str = "/A";
const ITEM_WORDS: [&str; 2] = ["items", "item"];
/// `item` and `1a` typed with a letter for a digit. Measured 2026-12-12 over the 9,075 stored
/// primaries (section 12.4): `ltem 1A.` (2 cuts), `Item lA.` and `ITEM IA.` ran through Risk Factors.
const MISTYPED_ITEM: [&str; 2] = ["ltem", "1tem"];
const MISTYPED_1A: [&str; 2] = ["la", "ia"];
const ONE_A: &str = "1a";
const ITEM: &str = "item";
const LETTERED: &str = "lettered";
const HTML_TAG: &[u8] = b"<html";
const ROMAN_DIGITS: &str = "ivx";
/// `xviii` is the longest numeral of an item 1 to 20 written in roman digits.
const ROMAN_LETTERS: usize = 5;
const EXHIBIT_SUFFIX: char = '.';

/// One form family's rule: the item the section is, its headings and the items that may follow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub families: Vec<String>,
    pub item: String,
    /// Each as [`normalized`] words joined by one space.
    pub headings: Vec<String>,
    pub next: Vec<String>,
    /// The item has lettered parts (20-F `Item 4.A`): a letter set apart from the number names
    /// a part of that item, and only a letter joined to it (`4A`) another item.
    pub lettered_parts: bool,
    /// A next item's number and title with no `Item` before them (`1A. Risk Factors`), each as
    /// [`normalized`] words joined by one space.
    pub titles: Vec<String>,
    /// A rule with no item numbers (the 40-F's Annual Information Form): the headings that end
    /// the section, each as [`normalized`] words joined by one space. Empty in a numbered rule.
    pub ends: Vec<String>,
    /// Exhibit types read besides the primary document: the type and every `<type>.<suffix>`,
    /// ignoring ASCII case, as `filingvault`'s exhibit list selects them.
    pub exhibits: Vec<String>,
}

impl Rule {
    fn names_section(&self, words: &[String]) -> bool {
        self.headings
            .iter()
            .any(|heading| *heading == words.join(" "))
    }

    /// A rule whose section and ends are item numbers (10-K, 20-F); else its ends are `ends`.
    #[must_use]
    pub fn is_numbered(&self) -> bool {
        !self.item.is_empty()
    }

    /// Whether a document of a filing of `form` is read: its primary document, typed exactly as
    /// the form, or an exhibit of a listed type.
    #[must_use]
    pub fn reads(&self, form: &str, kind: &str) -> bool {
        let upper = kind.to_ascii_uppercase();
        kind == form
            || self.exhibits.iter().any(|listed| {
                let listed = listed.to_ascii_uppercase();
                upper.strip_prefix(&listed).is_some_and(|rest| {
                    rest.is_empty() || rest.len() > 1 && rest.starts_with(EXHIBIT_SUFFIX)
                })
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    pub rules: Vec<Rule>,
}

/// A rules line this reader cannot take, by its 1-based number; 0 for the file as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RulesUnreadable {
    pub line: usize,
    pub why: &'static str,
}

impl core::fmt::Display for RulesUnreadable {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(formatter, "section rules line {}: {}", self.line, self.why)
    }
}

impl Rules {
    /// The committed rules, compiled into the binary.
    pub fn committed() -> Result<Self, RulesUnreadable> {
        Self::parse(RULES_TEXT)
    }

    pub fn parse(text: &str) -> Result<Self, RulesUnreadable> {
        let mut rules: Vec<Rule> = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let refused = |why| RulesUnreadable {
                line: index + 1,
                why,
            };
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (directive, rest) = line.split_once(' ').ok_or(refused("no value"))?;
            let words: Vec<String> = rest.split_whitespace().map(str::to_owned).collect();
            if directive == "form" {
                rules.push(Rule {
                    families: words,
                    item: String::new(),
                    headings: Vec::new(),
                    next: Vec::new(),
                    lettered_parts: false,
                    titles: Vec::new(),
                    ends: Vec::new(),
                    exhibits: Vec::new(),
                });
                continue;
            }
            let rule = rules
                .last_mut()
                .ok_or(refused("a directive before any form"))?;
            match directive {
                "item" if words.len() == 1 && rule.item.is_empty() => rule.item = rest.to_owned(),
                "heading" => rule.headings.push(normalized(rest).join(" ")),
                "next" if rule.next.is_empty() => rule.next = words,
                "parts" if rest == LETTERED && !rule.lettered_parts => rule.lettered_parts = true,
                "title" if words.len() >= 2 => rule.titles.push(normalized(rest).join(" ")),
                "end" if !normalized(rest).is_empty() => {
                    rule.ends.push(normalized(rest).join(" "));
                }
                "exhibit" if words.len() == 1 && !rule.exhibits.contains(&words[0]) => {
                    rule.exhibits.push(rest.to_owned());
                }
                _ => return Err(refused("an unknown or repeated directive")),
            }
        }
        let numbered =
            |rule: &Rule| !rule.item.is_empty() && !rule.next.is_empty() && rule.ends.is_empty();
        let unnumbered = |rule: &Rule| {
            rule.item.is_empty()
                && rule.next.is_empty()
                && rule.titles.is_empty()
                && !rule.lettered_parts
                && !rule.ends.is_empty()
        };
        let whole = |rule: &Rule| !rule.headings.is_empty() && (numbered(rule) || unnumbered(rule));
        if rules.is_empty() || !rules.iter().all(whole) {
            return Err(RulesUnreadable {
                line: 0,
                why: "a form with no heading, or neither an item with a next list nor ends alone",
            });
        }
        Ok(Self { rules })
    }

    /// The rule of the form's family, the form less a trailing `/A`.
    #[must_use]
    pub fn rule_for(&self, form: &str) -> Option<&Rule> {
        let family = form.strip_suffix(AMENDMENT).unwrap_or(form);
        self.rules
            .iter()
            .find(|rule| rule.families.iter().any(|named| named == family))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Method {
    ContentsAnchor,
    Heading,
}

impl Method {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ContentsAnchor => "contents_anchor",
            Self::Heading => "heading",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Refusal {
    NoRuleForForm,
    NotHtml,
    DocumentTruncated,
    MalformedDocument,
    HeadingNotFound,
    AmbiguousStart,
    EndNotFound,
    IncorporatedByReference,
    TooShort,
    Overrun,
}

impl Refusal {
    pub const ALL: [Self; 10] = [
        Self::NoRuleForForm,
        Self::NotHtml,
        Self::DocumentTruncated,
        Self::MalformedDocument,
        Self::HeadingNotFound,
        Self::AmbiguousStart,
        Self::EndNotFound,
        Self::IncorporatedByReference,
        Self::TooShort,
        Self::Overrun,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NoRuleForForm => "no_rule_for_form",
            Self::NotHtml => "not_html",
            Self::DocumentTruncated => "document_truncated",
            Self::MalformedDocument => "malformed_document",
            Self::HeadingNotFound => "heading_not_found",
            Self::AmbiguousStart => "ambiguous_start",
            Self::EndNotFound => "end_not_found",
            Self::IncorporatedByReference => "incorporated_by_reference",
            Self::TooShort => "too_short",
            Self::Overrun => "overrun",
        }
    }
}

/// `start` is the first byte of the section's first block: the block the contents anchor sits in
/// or precedes, or the heading's; `end` the same byte of what follows the section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub method: Method,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cut {
    pub span: Span,
    pub text: String,
    /// sha256 of `text`'s UTF-8 bytes.
    pub text_sha256: String,
    pub text_bytes: usize,
    pub words: usize,
    pub document_words: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Cut(Cut),
    /// `method` is the one that placed the span, for the refusals made after it.
    Refused {
        refusal: Refusal,
        method: Option<Method>,
    },
}

/// Lowercase words of letters and digits; every other character separates.
#[must_use]
pub fn normalized(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `1` to `99`, with at most one trailing letter: `1`, `1a`, `4a`.
fn is_item_number(word: &str) -> bool {
    let digits = word.bytes().take_while(u8::is_ascii_digit).count();
    let rest = &word[digits..];
    (1..=2).contains(&digits)
        && rest.len() <= 1
        && rest.bytes().all(|byte| byte.is_ascii_lowercase())
}

fn is_item_word(word: &str) -> bool {
    ITEM_WORDS.contains(&word)
}

/// `Item 1(a)`: the first character after the text's first number opens a parenthesis.
fn letter_in_parentheses(text: &str) -> bool {
    text.trim_start_matches(|character: char| !character.is_ascii_digit())
        .trim_start_matches(|character: char| character.is_ascii_digit())
        .trim_start()
        .starts_with('(')
}

/// A block's [`normalized`] words with its item label in one spelling: `Item1A.`, `Item 1.A.`
/// and `Item 1 A.` all read `item 1a`. With `lettered_parts`, or in parentheses (`Item 1(a)`),
/// a letter set apart stays a word. A block that is a `title` of the rule, a trailing page number
/// dropped (`1A. Risk Factors`), reads with `item` before it.
fn heading_words(text: &str, rule: &Rule) -> Vec<String> {
    let lettered_parts = rule.lettered_parts;
    let mut words = normalized(text);
    if let Some(first) = words.first_mut() {
        if MISTYPED_ITEM.contains(&first.as_str()) {
            ITEM.clone_into(first);
        }
    }
    let glued = words.first().and_then(|first| {
        ITEM_WORDS.iter().find_map(|item| {
            let number = first.strip_prefix(item)?;
            is_item_number(number).then(|| [(*item).to_owned(), number.to_owned()])
        })
    });
    if let Some(label) = glued {
        words.splice(0..1, label);
    }
    if let [first, number, ..] = words.as_mut_slice() {
        if is_item_word(first) && MISTYPED_1A.contains(&number.as_str()) {
            ONE_A.clone_into(number);
        }
    }
    if rule.titles.contains(&without_page(words.clone()).join(" ")) {
        words.insert(0, ITEM.to_owned());
    }
    let apart = !lettered_parts
        && matches!(words.as_slice(), [first, number, letter, ..]
            if is_item_word(first)
                && is_item_number(number)
                && number.bytes().all(|byte| byte.is_ascii_digit())
                && matches!(letter.as_bytes(), [only] if only.is_ascii_lowercase()))
        && !letter_in_parentheses(text);
    if apart {
        let letter = words.remove(2);
        words[1].push_str(&letter);
    }
    words
}

fn is_roman(word: &str) -> bool {
    (1..=ROMAN_LETTERS).contains(&word.len())
        && word.chars().all(|letter| ROMAN_DIGITS.contains(letter))
}

/// A block's [`normalized`] words in a rule with no item numbers, a leading label dropped:
/// `Item 4:`, `Item III.` or `4.` before `Description of the Business`.
fn unlabelled(text: &str) -> Vec<String> {
    let mut words = normalized(text);
    let label = match words.as_slice() {
        [first, number, _, ..]
            if is_item_word(first) && (is_item_number(number) || is_roman(number)) =>
        {
            2
        }
        [number, _, ..]
            if is_item_number(number) && number.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            1
        }
        _ => 0,
    };
    words.drain(..label);
    words
}

/// A block's words as the rule compares them.
fn words_of(text: &str, rule: &Rule) -> Vec<String> {
    if rule.is_numbered() {
        heading_words(text, rule)
    } else {
        unlabelled(text)
    }
}

/// A block that is an item label and nothing else: `Item 1.`, `Items 1 and 2.`
fn is_label(words: &[String]) -> bool {
    matches!(words, [first, number, more @ ..]
        if is_item_word(first)
            && is_item_number(number)
            && more.iter().all(|word| word == "and" || is_item_number(word)))
}

/// The second pass's blocks: a label alone in its block and the block after it are one block
/// when together they are a heading of the rule. No other block changes.
fn joined(tokens: &Tokens, rule: &Rule) -> Tokens {
    let mut blocks = Vec::with_capacity(tokens.blocks.len());
    let mut rest = tokens.blocks.iter().peekable();
    while let Some(block) = rest.next() {
        let label = heading_words(&block.text, rule);
        let title = rest.peek().copied().filter(|title| {
            is_label(&label)
                && rule.names_section(&[label.clone(), normalized(&title.text)].concat())
        });
        match title {
            Some(title) => {
                blocks.push(Block {
                    start: block.start,
                    end: title.end,
                    text: format!("{} {}", block.text, title.text),
                });
                rest.next();
            }
            None => blocks.push(block.clone()),
        }
    }
    Tokens {
        blocks,
        anchors: tokens.anchors.clone(),
        links: tokens.links.clone(),
    }
}

/// The item a block heads, when its whole text is `Item <n> …` of at most [`MAX_HEADING_WORDS`].
fn item_of(words: &[String]) -> Option<&str> {
    match words {
        [first, number, ..]
            if (first == "item" || first == "items")
                && is_item_number(number)
                && words.len() <= MAX_HEADING_WORDS =>
        {
            Some(number)
        }
        _ => None,
    }
}

fn is_page_number(words: &[String]) -> bool {
    matches!(words, [only] if only.bytes().all(|byte| byte.is_ascii_digit()))
}

/// A contents row's words: a trailing page number dropped.
fn without_page(mut words: Vec<String>) -> Vec<String> {
    if words.len() > 2
        && words
            .last()
            .is_some_and(|last| last.bytes().all(|byte| byte.is_ascii_digit()))
    {
        words.pop();
    }
    words
}

struct Read<'a> {
    tokens: &'a Tokens,
    words: Vec<Vec<String>>,
    rule: &'a Rule,
}

impl<'a> Read<'a> {
    fn over(tokens: &'a Tokens, rule: &'a Rule) -> Self {
        let words = tokens
            .blocks
            .iter()
            .map(|block| words_of(&block.text, rule))
            .collect();
        Self {
            tokens,
            words,
            rule,
        }
    }

    fn names_section(&self, words: &[String]) -> bool {
        self.rule.names_section(words)
    }

    /// The first block whose text ends after `at`: the block a tag at `at` sits in or precedes.
    fn block_at(&self, at: usize) -> Option<usize> {
        self.tokens.blocks.iter().position(|block| block.end > at)
    }

    /// The first byte of the block the named anchor sits in or precedes: an anchor inside a
    /// heading's block starts the span at that heading, not in the middle of it.
    fn anchor(&self, name: &str) -> Option<usize> {
        self.tokens
            .anchors
            .iter()
            .find(|anchor| anchor.name == name)
            .map(|anchor| {
                self.block_at(anchor.at)
                    .map_or(anchor.at, |block| self.tokens.blocks[block].start)
            })
    }

    /// Words heading what follows the section: an item other than the section's, or an `end`.
    fn is_other(&self, words: &[String]) -> bool {
        if self.rule.is_numbered() {
            item_of(words).is_some_and(|item| item != self.rule.item)
        } else {
            self.rule.ends.contains(&words.join(" "))
        }
    }

    /// The first block after `after` heading what follows the section.
    fn following_heading(&self, after: usize) -> Option<usize> {
        (after + 1..self.words.len())
            .find(|index| self.is_other(&self.words[*index]))
            .map(|index| self.tokens.blocks[index].start)
    }

    /// The first block after `after` heading an item of the rule's `next` list.
    fn following_next(&self, after: usize) -> Option<usize> {
        (after + 1..self.words.len())
            .find(|index| {
                item_of(&self.words[*index])
                    .is_some_and(|item| self.rule.next.iter().any(|next| next == item))
            })
            .map(|index| self.tokens.blocks[index].start)
    }

    /// Method step 2: the contents list's link naming the section; its end the next entry's target
    /// or the first heading of a `next` item after the start, whichever comes first; with no next
    /// entry, the following item heading.
    fn by_contents(&self) -> Option<Result<Span, Refusal>> {
        let entry = |link: &Link| {
            self.block_at(link.at)
                .map(|block| without_page(self.words[block].clone()))
        };
        let (index, link, start) =
            self.tokens
                .links
                .iter()
                .enumerate()
                .find_map(|(index, link)| {
                    let named = entry(link).is_some_and(|words| self.names_section(&words));
                    named
                        .then(|| self.anchor(&link.target))
                        .flatten()
                        .map(|start| (index, link, start))
                })?;
        let next = self.tokens.links[index + 1..].iter().find_map(|later| {
            let words = entry(later)?;
            let other = later.target != link.target
                && item_of(&words).is_some_and(|item| item != self.rule.item);
            other
                .then(|| self.anchor(&later.target))
                .flatten()
                .filter(|end| *end > start)
        });
        let body = self.block_at(start);
        let end = match next {
            Some(next) => Some(
                body.and_then(|block| self.following_next(block))
                    .map_or(next, |heading| heading.min(next)),
            ),
            None => body.and_then(|block| self.following_heading(block)),
        };
        Some(
            end.map(|end| Span {
                method: Method::ContentsAnchor,
                start,
                end,
            })
            .ok_or(Refusal::EndNotFound),
        )
    }

    /// Per block, the number of item lines in its run: item lines with only page-number lines
    /// between them, the run ending before a line naming an item it already named, so the real
    /// heading right after a contents list starts a run of its own. 0 for a block heading no item.
    fn runs(&self) -> Vec<usize> {
        let item = |index: usize| {
            item_of(&self.words[index])
                .map(str::to_owned)
                .or_else(|| item_of(&without_page(self.words[index].clone())).map(str::to_owned))
        };
        let mut runs = vec![0; self.words.len()];
        let mut members: Vec<usize> = Vec::new();
        let mut named: Vec<String> = Vec::new();
        for index in 0..=self.words.len() {
            let here = (index < self.words.len()).then(|| item(index)).flatten();
            let ends = match &here {
                Some(here) => named.contains(here),
                None => index == self.words.len() || !is_page_number(&self.words[index]),
            };
            if ends {
                for member in members.drain(..) {
                    runs[member] = named.len();
                }
                named.clear();
            }
            if let Some(here) = here {
                members.push(index);
                named.push(here);
            }
        }
        runs
    }

    /// In a rule with no item numbers, a heading is a contents line when another heading or an
    /// `end` of the rule comes before [`MIN_WORDS`] more words: a span that short is refused.
    fn in_contents(&self, at: usize) -> bool {
        let mut words = 0;
        (at + 1..self.words.len())
            .take_while(|index| {
                let before = words;
                words += word_count(&self.tokens.blocks[*index].text);
                before < MIN_WORDS
            })
            .any(|index| {
                self.names_section(&self.words[index]) || self.is_other(&self.words[index])
            })
    }

    /// Method step 3: exactly one block whose whole text is the heading and no contents line. A
    /// rule with no item numbers reads its headings in file order: the first that names a block.
    fn by_heading(&self) -> Result<Span, Refusal> {
        let page = |index: usize| is_page_number(&self.words[index]);
        let runs = self.runs();
        let named = |headings: &[String]| -> Vec<usize> {
            (0..self.words.len())
                .filter(|index| headings.contains(&self.words[*index].join(" ")))
                .filter(|index| {
                    !self.tokens.blocks[*index]
                        .text
                        .starts_with(|first: char| QUOTES.contains(&first))
                })
                .filter(|index| !(index + 1 < self.words.len() && page(index + 1)))
                .filter(|index| runs[*index] < CONTENTS_RUN)
                .filter(|index| self.rule.is_numbered() || !self.in_contents(*index))
                .collect()
        };
        let candidates = if self.rule.is_numbered() {
            named(&self.rule.headings)
        } else {
            self.rule
                .headings
                .chunks(1)
                .map(named)
                .find(|found| !found.is_empty())
                .unwrap_or_default()
        };
        let start = match candidates.as_slice() {
            [] => return Err(Refusal::HeadingNotFound),
            [only] => *only,
            _ => return Err(Refusal::AmbiguousStart),
        };
        let end = self.following_heading(start).ok_or(Refusal::EndNotFound)?;
        Ok(Span {
            method: Method::Heading,
            start: self.tokens.blocks[start].start,
            end,
        })
    }
}

/// The span each method gives on its own; `None` where it places none. For section 12.4's
/// structural check C5, which compares the two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Methods {
    pub contents_anchor: Option<Span>,
    pub heading: Option<Span>,
}

fn read<'a>(
    bytes: &[u8],
    form: &str,
    truncated: bool,
    rules: &'a Rules,
) -> Result<(&'a Rule, Tokens), Refusal> {
    let rule = rules.rule_for(form).ok_or(Refusal::NoRuleForForm)?;
    let html = bytes
        .windows(HTML_TAG.len())
        .any(|window| window.eq_ignore_ascii_case(HTML_TAG));
    if !html {
        return Err(Refusal::NotHtml);
    }
    if truncated {
        return Err(Refusal::DocumentTruncated);
    }
    let tokens = tokenize(bytes).map_err(|_| Refusal::MalformedDocument)?;
    Ok((rule, tokens))
}

/// Both methods' spans, before the length refusals; the heading's is the second pass's when the
/// first pass found no heading.
pub fn methods(bytes: &[u8], form: &str, rules: &Rules) -> Result<Methods, Refusal> {
    let (rule, tokens) = read(bytes, form, false, rules)?;
    let first = Read::over(&tokens, rule);
    let contents_anchor = rule
        .is_numbered()
        .then(|| first.by_contents())
        .flatten()
        .and_then(Result::ok);
    let heading = place(&tokens, rule)
        .ok()
        .filter(|span| span.method == Method::Heading)
        .or_else(|| first.by_heading().ok());
    Ok(Methods {
        contents_anchor,
        heading,
    })
}

/// Method steps 2 and 3, and step 3a, the heading rule over [`joined`] blocks, only when they
/// find no heading: a document the first pass places is never read by the second. A rule with
/// no item numbers is read by step 3 alone.
fn place(tokens: &Tokens, rule: &Rule) -> Result<Span, Refusal> {
    let first = Read::over(tokens, rule);
    if !rule.is_numbered() {
        return first.by_heading();
    }
    match first.by_contents().unwrap_or_else(|| first.by_heading()) {
        Err(Refusal::HeadingNotFound) => Read::over(&joined(tokens, rule), rule).by_heading(),
        placed => placed,
    }
}

/// The section, or the first refusal in the order of section 12.4's table.
#[must_use]
pub fn section(bytes: &[u8], form: &str, truncated: bool, rules: &Rules) -> Outcome {
    let refused = |refusal, method| Outcome::Refused { refusal, method };
    let (rule, tokens) = match read(bytes, form, truncated, rules) {
        Ok(read) => read,
        Err(refusal) => return refused(refusal, None),
    };
    let span = match place(&tokens, rule) {
        Ok(span) => span,
        Err(refusal) => return refused(refusal, None),
    };
    let text = text_of(&tokens, span.start, span.end);
    let words = word_count(&text);
    let document_words: usize = tokens
        .blocks
        .iter()
        .map(|block| word_count(&block.text))
        .sum();
    if words < MIN_WORDS {
        let lower = text.to_lowercase();
        let pointer = INCORPORATED.iter().any(|phrase| lower.contains(phrase));
        let refusal = if pointer {
            Refusal::IncorporatedByReference
        } else {
            Refusal::TooShort
        };
        return refused(refusal, Some(span.method));
    }
    if words * 100 > document_words * OVERRUN_PERCENT {
        return refused(Refusal::Overrun, Some(span.method));
    }
    Outcome::Cut(Cut {
        span,
        text_sha256: canon::FileDigest::of(text.as_bytes()).hex().to_owned(),
        text_bytes: text.len(),
        text,
        words,
        document_words,
    })
}

#[must_use]
pub fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

/// The blocks that start inside `[start, end)`, one per line.
fn text_of(tokens: &Tokens, start: usize, end: usize) -> String {
    tokens
        .blocks
        .iter()
        .filter(|block| block.start >= start && block.start < end)
        .map(|block| block.text.as_str())
        .collect::<Vec<&str>>()
        .join("\n")
}

/// A stored span's text, rendered again from the document's bytes.
pub fn render(bytes: &[u8], start: usize, end: usize) -> Result<String, Malformed> {
    Ok(text_of(&tokenize(bytes)?, start, end))
}
