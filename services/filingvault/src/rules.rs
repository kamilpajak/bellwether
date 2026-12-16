//! The context's rules file: the forms an index day is read for and the exhibits a manifest
//! selects (architecture.md section 12.3), how far back the first runs fill and how many filings
//! a run plans (section 12.2). Its sha256 is `attempts.rules_version` on every manifest attempt.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use crate::error::FilingsError;

pub const RULES_SCHEMA: &str = "filingvault.rules/3";
const KEYS: [&str; 6] = [
    "schema",
    "forms",
    "exhibits",
    "text_extensions",
    "fill_days",
    "filing_budget",
];
const AMENDMENT: &str = "/A";
/// Every exhibit type SEC lists starts so, and no form of the list does.
const EXHIBIT_PREFIX: &str = "EX-";

/// The form less a trailing `/A`: a `10-K/A` reads the `10-K` exhibit list (section 12.3).
#[must_use]
pub fn form_family(form: &str) -> &str {
    form.strip_suffix(AMENDMENT).unwrap_or(form)
}

/// Which manifest entries beside the primary document are stored (section 12.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exhibits {
    /// Per form family, the exhibit types it selects: an entry `T` selects `T` and `T.<suffix>`.
    pub by_family: BTreeMap<String, Vec<String>>,
    /// The file extensions read as text, with no dot; a file's is compared ignoring case.
    pub text_extensions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    /// The form list, as the index's `Form Type` column spells each form.
    pub forms: Vec<String>,
    pub exhibits: Exhibits,
    /// Days before the first collect run's UTC date the fill reaches back to.
    pub fill_days: u32,
    /// No older day, before the first collect run's UTC date, is asked once this many filings are
    /// open; the trailing and forward days are asked whatever the count.
    pub filing_budget: u32,
    /// sha256 of the file's bytes as read.
    pub version: String,
}

/// An absent file is `input_absent`; anything this reader cannot take whole is
/// `input_unparseable`, never a default.
pub fn read(path: &Path) -> Result<Rules, FilingsError> {
    let text = match std::fs::read(path) {
        Ok(text) => text,
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => {
            return Err(FilingsError::Absent(path.to_path_buf()))
        }
        Err(why) => return Err(why.into()),
    };
    let refused = |why: String| FilingsError::Unparseable {
        what: path.display().to_string(),
        why,
    };
    let read: Value = serde_json::from_slice(&text).map_err(|why| refused(why.to_string()))?;
    let object = read
        .as_object()
        .ok_or_else(|| refused("not an object".to_owned()))?;
    if let Some(extra) = object.keys().find(|key| !KEYS.contains(&key.as_str())) {
        return Err(refused(format!("unknown key {extra}")));
    }
    if read["schema"] != RULES_SCHEMA {
        return Err(refused(format!("schema is not {RULES_SCHEMA}")));
    }
    let forms = read["forms"]
        .as_array()
        .and_then(|forms| {
            forms
                .iter()
                .map(|form| form.as_str().map(str::to_owned))
                .collect::<Option<Vec<String>>>()
        })
        .filter(|forms| !forms.is_empty())
        .ok_or_else(|| refused("forms is not a list of form names".to_owned()))?;
    // `discover::index_read` refuses a line it cannot read by a listed form among its words, so a
    // form is one word; one over `FORM_TYPE_WIDTH` would match no row of the index read.
    if let Some(spaced) = forms
        .iter()
        .find(|form| form.is_empty() || form.contains(char::is_whitespace))
    {
        return Err(refused(format!("the form {spaced:?} is not one word")));
    }
    if let Some(long) = forms
        .iter()
        .find(|form| form.chars().count() > sec_edgar::FORM_TYPE_WIDTH)
    {
        return Err(refused(format!(
            "the form {long:?} is longer than the {} characters the daily index holds",
            sec_edgar::FORM_TYPE_WIDTH
        )));
    }
    let exhibits = exhibits(&read, &forms).map_err(refused)?;
    let fill_days = read["fill_days"]
        .as_u64()
        .and_then(|days| u32::try_from(days).ok())
        .ok_or_else(|| refused("fill_days is not a count of days".to_owned()))?;
    let filing_budget = read["filing_budget"]
        .as_u64()
        .and_then(|count| u32::try_from(count).ok())
        .ok_or_else(|| refused("filing_budget is not a count of filings".to_owned()))?;
    Ok(Rules {
        forms,
        exhibits,
        fill_days,
        filing_budget,
        version: canon::FileDigest::of(&text).hex().to_owned(),
    })
}

/// `exhibits` holds one key per family of `forms` and no other (so none ends `/A`), each a list
/// of distinct `EX-` types; `text_extensions` a non-empty list of distinct extensions, ignoring
/// case. A missing key is refused, never read as an empty list.
fn exhibits(read: &Value, forms: &[String]) -> Result<Exhibits, String> {
    let listed = read["exhibits"]
        .as_object()
        .ok_or_else(|| "exhibits is not an object of form families".to_owned())?;
    let mut by_family = BTreeMap::new();
    for form in forms {
        let family = form_family(form);
        if !listed.contains_key(family) {
            return Err(format!("exhibits has no key for the family {family:?}"));
        }
    }
    for (family, types) in listed {
        if !forms.iter().any(|form| form_family(form) == family) {
            return Err(format!("exhibits key {family:?} is no family of forms"));
        }
        let types = names(types, |kind| {
            kind.starts_with(EXHIBIT_PREFIX) && kind.len() > EXHIBIT_PREFIX.len()
        })
        .ok_or_else(|| format!("exhibits of {family:?} is not a list of distinct EX- types"))?;
        by_family.insert(family.clone(), types);
    }
    let text_extensions = names(&read["text_extensions"], |extension| {
        !extension.contains('.')
    })
    .filter(|extensions| !extensions.is_empty())
    .ok_or_else(|| "text_extensions is not a list of distinct extensions".to_owned())?;
    Ok(Exhibits {
        by_family,
        text_extensions,
    })
}

/// A list of distinct non-empty strings with no whitespace, each passing `shaped`.
fn names(value: &Value, shaped: impl Fn(&str) -> bool) -> Option<Vec<String>> {
    let read = value
        .as_array()?
        .iter()
        .map(|name| name.as_str().map(str::to_owned))
        .collect::<Option<Vec<String>>>()?;
    let mut seen = BTreeSet::new();
    read.iter()
        .all(|name| {
            !name.is_empty()
                && !name.contains(char::is_whitespace)
                && shaped(name)
                && seen.insert(name.to_ascii_lowercase())
        })
        .then_some(read)
}
