//! `manifest(bytes)`: SEC's `<accession>-index-headers.html` page read into its header fields,
//! one filer per `FILER` block and the typed document list, or a named refusal. The page's shape,
//! measured on 7 accessions 2026-11-28: architecture.md section 12.10, the manifest probe.
//!
//! The header is read from the raw SGML inside the HTML comment, whose values are not escaped;
//! the document list exists only inside `<PRE>`, as escaped SGML. Every loop walks the page's
//! finite lines once.

use std::collections::BTreeSet;

mod version;

pub use version::manifest_version;

const COMMENT_OPEN: &str = "<!--";
const COMMENT_CLOSE: &str = "-->";
const HEADER_OPEN: &str = "<SEC-HEADER>";
const HEADER_CLOSE: &str = "</SEC-HEADER>";
const PRE_OPEN: &str = "<PRE>";
const PRE_CLOSE: &str = "</PRE>";
const LIST_START: &str = "&lt;/SEC-HEADER&gt;";
const LIST_END: &str = "&lt;/SEC-DOCUMENT&gt;";
const DOCUMENT_OPEN: &str = "&lt;DOCUMENT&gt;";
const DOCUMENT_CLOSE: &str = "&lt;/DOCUMENT&gt;";
const ENTRY_TYPE: &str = "&lt;TYPE&gt;";
const ENTRY_SEQUENCE: &str = "&lt;SEQUENCE&gt;";
const ENTRY_FILENAME: &str = "&lt;FILENAME&gt;";

const ACCEPTANCE: &str = "ACCEPTANCE-DATETIME";
const ACCESSION: &str = "ACCESSION-NUMBER";
const FORM: &str = "TYPE";
const PERIOD: &str = "PERIOD";
const FILED: &str = "FILING-DATE";
const FILER: &str = "FILER";
const COMPANY_DATA: &str = "COMPANY-DATA";
const NAME: &str = "CONFORMED-NAME";
const CIK: &str = "CIK";
const SIC: &str = "ASSIGNED-SIC";
const INCORPORATED: &str = "STATE-OF-INCORPORATION";
const FORMER_COMPANY: &str = "FORMER-COMPANY";
const FORMER_NAME: &str = "FORMER-CONFORMED-NAME";
const DATE_CHANGED: &str = "DATE-CHANGED";

/// `##########-##-######`.
const ACCESSION_GROUPS: [usize; 3] = [10, 2, 6];
/// Characters no entry's file name holds: path separators and markup.
const UNSAFE_IN_FILE: [char; 5] = ['/', '\\', '<', '>', '"'];
/// `YYYYMMDD`, as `FILING-DATE`, `PERIOD` and `DATE-CHANGED` spell a day; whether it is a
/// calendar day is the caller's to read (no parsing dependency).
const DAY_DIGITS: usize = 8;
/// A CIK is at most 10 digits; the header pads it with zeros to 10.
const CIK_DIGITS: usize = 10;

/// What the page states, as text: no date or instant is read here (section 12.1: no parsing
/// dependency). Days are `YYYYMMDD`; the acceptance is the raw `ACCEPTANCE-DATETIME` digits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub accession: String,
    /// `TYPE`, the form as the header spells it.
    pub form: String,
    pub period: Option<String>,
    pub filed: String,
    /// `None` when the header carries no `ACCEPTANCE-DATETIME` or an empty one; its shape is not
    /// checked here.
    pub acceptance: Option<String>,
    pub filers: Vec<Filer>,
    pub documents: Vec<Document>,
}

/// One `FILER` block's `COMPANY-DATA` and `FORMER-COMPANY` entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filer {
    /// Digits with no leading zero, as `listings.cik` holds a CIK.
    pub cik: String,
    pub name: String,
    pub sic: Option<String>,
    pub state_of_incorporation: Option<String>,
    /// In page order, which was newest first on the one page holding two.
    pub former_names: Vec<FormerName>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormerName {
    pub name: String,
    /// `YYYYMMDD`.
    pub date_changed: String,
}

/// One entry of the document list. The page states no size for any entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// The entry's `TYPE`: `10-K`, `EX-21`, `GRAPHIC`.
    pub kind: String,
    pub sequence: u32,
    pub file: String,
}

/// Why a page is not read as a manifest. Never an empty filing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// A byte that is not UTF-8: never read with a replacement character.
    NotUtf8,
    /// No `<SEC-HEADER>` inside an HTML comment: an error page, S3's `AccessDenied`, another file.
    NotAManifest,
    /// A header line that is no tag, a block closed out of order or never closed, or one CIK in
    /// two `FILER` blocks.
    HeaderUnreadable(String),
    FieldMissing(&'static str),
    /// A field of another shape than its own, a required one empty, or one stated twice where one
    /// is read.
    FieldUnreadable(&'static str),
    NoFiler,
    /// No `<PRE>` block holding at least one entry after the header.
    NoDocumentList,
    /// An entry without its type, sequence or file, nested, a file name that is not one path
    /// segment, a sequence or file two entries state, or a list with no end.
    DocumentUnreadable(String),
}

impl Refusal {
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::NotUtf8 => "page_not_utf8",
            Self::NotAManifest => "not_a_manifest",
            Self::HeaderUnreadable(_) => "header_unreadable",
            Self::FieldMissing(_) => "header_field_missing",
            Self::FieldUnreadable(_) => "header_field_unreadable",
            Self::NoFiler => "no_filer",
            Self::NoDocumentList => "no_document_list",
            Self::DocumentUnreadable(_) => "document_unreadable",
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HeaderUnreadable(why) | Self::DocumentUnreadable(why) => {
                write!(f, "{}: {why}", self.name())
            }
            Self::FieldMissing(field) | Self::FieldUnreadable(field) => {
                write!(f, "{}: {field}", self.name())
            }
            _ => f.write_str(self.name()),
        }
    }
}

/// The page read whole, or the first reason it cannot be.
pub fn manifest(bytes: &[u8]) -> Result<Manifest, Refusal> {
    let page = std::str::from_utf8(bytes).map_err(|_| Refusal::NotUtf8)?;
    let header = read_header(header_text(page)?)?;
    let documents = read_documents(page)?;
    Ok(Manifest {
        accession: header.accession,
        form: header.form,
        period: header.period,
        filed: header.filed,
        acceptance: header.acceptance,
        filers: header.filers,
        documents,
    })
}

/// The lines between `<SEC-HEADER>` and `</SEC-HEADER>` inside the first HTML comment.
fn header_text(page: &str) -> Result<&str, Refusal> {
    let comment = page
        .split_once(COMMENT_OPEN)
        .and_then(|(_, rest)| rest.split_once(COMMENT_CLOSE))
        .map(|(inside, _)| inside)
        .ok_or(Refusal::NotAManifest)?;
    let (_, opened) = comment
        .split_once(HEADER_OPEN)
        .ok_or(Refusal::NotAManifest)?;
    let (_, body) = opened.split_once('\n').unwrap_or((opened, ""));
    body.split_once(HEADER_CLOSE)
        .map(|(inside, _)| inside)
        .ok_or_else(|| Refusal::HeaderUnreadable(format!("no {HEADER_CLOSE}")))
}

struct Header {
    accession: String,
    form: String,
    period: Option<String>,
    filed: String,
    acceptance: Option<String>,
    filers: Vec<Filer>,
}

/// A filer block as it is read, before its required fields are checked.
#[derive(Default)]
struct OpenFiler {
    cik: Option<String>,
    name: Option<String>,
    sic: Option<String>,
    state_of_incorporation: Option<String>,
    former_names: Vec<FormerName>,
    former: (Option<String>, Option<String>),
}

/// `<TAG>value`, `<TAG>` opening a block that a later `</TAG>` closes, or `</TAG>`.
fn read_header(text: &str) -> Result<Header, Refusal> {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let closed: BTreeSet<&str> = lines
        .iter()
        .filter_map(|line| line.trim().strip_prefix("</")?.strip_suffix('>'))
        .collect();
    let mut open: Vec<&str> = Vec::new();
    let mut top: Vec<(&str, &str)> = Vec::new();
    let mut filers = Vec::new();
    let mut filer: Option<OpenFiler> = None;
    for line in lines {
        let line = line.trim();
        if let Some(tag) = line
            .strip_prefix("</")
            .and_then(|rest| rest.strip_suffix('>'))
        {
            if open.pop() != Some(tag) {
                return Err(Refusal::HeaderUnreadable(format!(
                    "</{tag}> closes no open block"
                )));
            }
            match (tag, open.as_slice()) {
                (FILER, []) => {
                    let read = close_filer(filer.take().unwrap_or_default())?;
                    if filers.iter().any(|held: &Filer| held.cik == read.cik) {
                        return Err(Refusal::HeaderUnreadable(format!(
                            "CIK {} in two {FILER} blocks",
                            read.cik
                        )));
                    }
                    filers.push(read);
                }
                (FORMER_COMPANY, [FILER]) => {
                    if let Some(reading) = filer.as_mut() {
                        let (name, date) = std::mem::take(&mut reading.former);
                        let name = name.ok_or(Refusal::FieldMissing(FORMER_NAME))?;
                        let name = filled(name, FORMER_NAME)?;
                        let date = date.ok_or(Refusal::FieldMissing(DATE_CHANGED))?;
                        let date = day(&date).ok_or(Refusal::FieldUnreadable(DATE_CHANGED))?;
                        reading.former_names.push(FormerName {
                            name,
                            date_changed: date,
                        });
                    }
                }
                _ => {}
            }
            continue;
        }
        let (tag, value) = line
            .strip_prefix('<')
            .and_then(|rest| rest.split_once('>'))
            .ok_or_else(|| Refusal::HeaderUnreadable(format!("{line:?} is no tag")))?;
        let value = value.trim();
        if value.is_empty() && closed.contains(&tag) {
            if tag == FILER && open.is_empty() {
                filer = Some(OpenFiler::default());
            }
            open.push(tag);
            continue;
        }
        match (open.as_slice(), filer.as_mut()) {
            ([], _) => top.push((tag, value)),
            ([FILER, COMPANY_DATA], Some(reading)) => {
                let slot = match tag {
                    CIK => &mut reading.cik,
                    NAME => &mut reading.name,
                    SIC => &mut reading.sic,
                    INCORPORATED => &mut reading.state_of_incorporation,
                    _ => continue,
                };
                set_once(slot, tag, value)?;
            }
            ([FILER, FORMER_COMPANY], Some(reading)) => {
                let slot = match tag {
                    FORMER_NAME => &mut reading.former.0,
                    DATE_CHANGED => &mut reading.former.1,
                    _ => continue,
                };
                set_once(slot, tag, value)?;
            }
            _ => {}
        }
    }
    if let Some(block) = open.last() {
        return Err(Refusal::HeaderUnreadable(format!(
            "<{block}> is never closed"
        )));
    }
    let one = |field: &'static str| -> Result<Option<String>, Refusal> {
        let mut found = top.iter().filter(|(tag, _)| *tag == field);
        match (found.next(), found.next()) {
            (Some(_), Some(_)) => Err(Refusal::FieldUnreadable(field)),
            (first, _) => Ok(first.map(|(_, value)| (*value).to_owned())),
        }
    };
    let required = |field: &'static str| one(field)?.ok_or(Refusal::FieldMissing(field));
    let accession = required(ACCESSION)?;
    if !accession_shaped(&accession) {
        return Err(Refusal::FieldUnreadable(ACCESSION));
    }
    let form = filled(required(FORM)?, FORM)?;
    let filed = day(&required(FILED)?).ok_or(Refusal::FieldUnreadable(FILED))?;
    let period = match one(PERIOD)?.and_then(present) {
        Some(text) => Some(day(&text).ok_or(Refusal::FieldUnreadable(PERIOD))?),
        None => None,
    };
    if filers.is_empty() {
        return Err(Refusal::NoFiler);
    }
    Ok(Header {
        accession,
        form,
        period,
        filed,
        acceptance: one(ACCEPTANCE)?.and_then(present),
        filers,
    })
}

fn set_once(slot: &mut Option<String>, tag: &str, value: &str) -> Result<(), Refusal> {
    if slot.is_some() {
        return Err(Refusal::HeaderUnreadable(format!(
            "<{tag}> twice in one block"
        )));
    }
    *slot = Some(value.to_owned());
    Ok(())
}

/// A required value: an empty one is unreadable, never stored as a name or a form.
fn filled(value: String, field: &'static str) -> Result<String, Refusal> {
    if value.is_empty() {
        return Err(Refusal::FieldUnreadable(field));
    }
    Ok(value)
}

/// An optional value: an empty one is absent (row R6), never `Some("")`.
fn present(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

fn close_filer(read: OpenFiler) -> Result<Filer, Refusal> {
    let cik = read.cik.ok_or(Refusal::FieldMissing(CIK))?;
    let shaped =
        !cik.is_empty() && cik.len() <= CIK_DIGITS && cik.bytes().all(|byte| byte.is_ascii_digit());
    let cik = cik.trim_start_matches('0');
    if !shaped || cik.is_empty() {
        return Err(Refusal::FieldUnreadable(CIK));
    }
    Ok(Filer {
        cik: cik.to_owned(),
        name: filled(read.name.ok_or(Refusal::FieldMissing(NAME))?, NAME)?,
        sic: read.sic.and_then(present),
        state_of_incorporation: read.state_of_incorporation.and_then(present),
        former_names: read.former_names,
    })
}

fn day(text: &str) -> Option<String> {
    (text.len() == DAY_DIGITS && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.to_owned())
}

fn accession_shaped(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == ACCESSION_GROUPS.len()
        && groups.iter().zip(ACCESSION_GROUPS).all(|(group, width)| {
            group.len() == width && group.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// A document entry as it is read, before its required fields are checked.
#[derive(Default)]
struct OpenDocument {
    kind: Option<String>,
    sequence: Option<String>,
    file: Option<String>,
}

/// The entries after `&lt;/SEC-HEADER&gt;` inside `<PRE>`, up to `&lt;/SEC-DOCUMENT&gt;`.
fn read_documents(page: &str) -> Result<Vec<Document>, Refusal> {
    let pre = page
        .split_once(PRE_OPEN)
        .map(|(_, rest)| {
            rest.split_once(PRE_CLOSE)
                .map_or(rest, |(inside, _)| inside)
        })
        .ok_or(Refusal::NoDocumentList)?;
    let (_, list) = pre.split_once(LIST_START).ok_or(Refusal::NoDocumentList)?;
    let mut documents = Vec::new();
    let mut entry: Option<OpenDocument> = None;
    let mut ended = false;
    for line in list.lines().map(str::trim) {
        if line.starts_with(LIST_END) {
            ended = true;
            break;
        }
        if line == DOCUMENT_OPEN {
            if entry.is_some() {
                return Err(Refusal::DocumentUnreadable(
                    "an entry inside an entry".to_owned(),
                ));
            }
            entry = Some(OpenDocument::default());
        } else if line == DOCUMENT_CLOSE {
            let read = entry
                .take()
                .ok_or_else(|| Refusal::DocumentUnreadable("an entry closed twice".to_owned()))?;
            let document = close_document(read, documents.len())?;
            let repeated = documents.iter().any(|held: &Document| {
                held.sequence == document.sequence || held.file == document.file
            });
            if repeated {
                return Err(Refusal::DocumentUnreadable(format!(
                    "entry {} repeats a sequence or a file",
                    documents.len() + 1
                )));
            }
            documents.push(document);
        } else if let Some(reading) = entry.as_mut() {
            let (slot, value) = if let Some(value) = line.strip_prefix(ENTRY_TYPE) {
                (&mut reading.kind, value)
            } else if let Some(value) = line.strip_prefix(ENTRY_SEQUENCE) {
                (&mut reading.sequence, value)
            } else if let Some(value) = line.strip_prefix(ENTRY_FILENAME) {
                (&mut reading.file, value)
            } else {
                continue;
            };
            if slot.replace(unescape(value.trim())).is_some() {
                return Err(Refusal::DocumentUnreadable(format!(
                    "entry {} states a field twice",
                    documents.len() + 1
                )));
            }
        }
    }
    if !ended || entry.is_some() {
        return Err(Refusal::DocumentUnreadable(format!("no {LIST_END}")));
    }
    if documents.is_empty() {
        return Err(Refusal::NoDocumentList);
    }
    Ok(documents)
}

fn close_document(read: OpenDocument, before: usize) -> Result<Document, Refusal> {
    let unreadable =
        |what: &str| Refusal::DocumentUnreadable(format!("entry {}: {what}", before + 1));
    let sequence = read.sequence.ok_or_else(|| unreadable("no sequence"))?;
    let sequence = (!sequence.is_empty() && sequence.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| sequence.parse::<u32>().ok())
        .flatten()
        .ok_or_else(|| unreadable("a sequence that is no number"))?;
    Ok(Document {
        kind: read
            .kind
            .filter(|kind| !kind.is_empty())
            .ok_or_else(|| unreadable("no type"))?,
        sequence,
        file: read
            .file
            .filter(|file| one_segment(file))
            .ok_or_else(|| unreadable("no file name of one path segment"))?,
    })
}

/// A name a folder url can end in: not empty, not `.` or `..`, and holding no separator,
/// whitespace, control character or markup.
fn one_segment(file: &str) -> bool {
    !file.is_empty()
        && file != "."
        && file != ".."
        && !file.chars().any(|letter| {
            letter.is_whitespace() || letter.is_control() || UNSAFE_IN_FILE.contains(&letter)
        })
}

/// The five entities HTML escapes text with; `&amp;` last, so `&amp;lt;` reads `&lt;`.
fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}
