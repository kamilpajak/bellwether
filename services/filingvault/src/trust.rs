//! The cut's trust file, `filing-contract/cut-trust.json` (architecture.md section 12.4). Owner
//! decision 2026-12-01: option C, structural checks without labels, so a row holds `structural`
//! counts per (`extract_version`, form, method) and every cut reads `cut_trust: unmeasured`.

use serde_json::{json, Map, Value};

use crate::error::FilingsError;

pub const TRUST_SCHEMA: &str = "filing-contract.cut-trust/1";
/// The one status a cut reads: no labelled run exists (section 12.4, `FV-Q5`).
pub const UNMEASURED: &str = "unmeasured";
const KEY: [&str; 3] = ["extract_version", "form", "method"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trust {
    rows: Vec<Map<String, Value>>,
}

fn unread(why: impl ToString) -> FilingsError {
    FilingsError::Unparseable {
        what: "the cut's trust file".to_owned(),
        why: why.to_string(),
    }
}

impl Trust {
    /// The file compiled into the binary.
    pub fn committed() -> Result<Self, FilingsError> {
        Self::parse(filing_contract::CUT_TRUST)
    }

    /// Each row an object naming its three key fields and a `structural` object; no key twice.
    pub fn parse(text: &str) -> Result<Self, FilingsError> {
        let read: Value = serde_json::from_str(text).map_err(unread)?;
        if read["schema"] != TRUST_SCHEMA {
            return Err(unread(format!("schema is not {TRUST_SCHEMA}")));
        }
        let rows = read["rows"]
            .as_array()
            .ok_or_else(|| unread("rows is not a list"))?;
        let mut kept: Vec<Map<String, Value>> = Vec::with_capacity(rows.len());
        for row in rows {
            let row = row
                .as_object()
                .ok_or_else(|| unread("a row is not an object"))?;
            let keyed = row.get("extract_version").is_some_and(Value::is_string)
                && row.get("form").is_some_and(Value::is_string)
                && row
                    .get("method")
                    .is_some_and(|method| method.is_string() || method.is_null())
                && row.get("structural").is_some_and(Value::is_object);
            if !keyed {
                return Err(unread(
                    "a row lacks extract_version, form, method or structural",
                ));
            }
            if kept
                .iter()
                .any(|other| KEY.iter().all(|key| other.get(*key) == row.get(*key)))
            {
                return Err(unread("two rows share one key"));
            }
            kept.push(row.clone());
        }
        Ok(Self { rows: kept })
    }

    /// The row of exactly this version, form and method, or none: another version's row is
    /// never read for this one.
    #[must_use]
    pub fn row(&self, extract_version: &str, form: &str, method: Option<&str>) -> Option<&Value> {
        self.rows
            .iter()
            .find(|row| {
                row["extract_version"] == extract_version
                    && row["form"] == form
                    && row["method"] == json!(method)
            })
            .and_then(|row| row.get("structural"))
    }

    /// What `filings show` prints for a cut: the status and its row's structural counts, if any.
    #[must_use]
    pub fn cut_trust(&self, extract_version: &str, form: &str, method: Option<&str>) -> Value {
        json!({
            "status": UNMEASURED,
            "extract_version": extract_version,
            "form": form,
            "method": method,
            "structural": self.row(extract_version, form, method),
        })
    }

    /// The file as read.
    #[must_use]
    pub fn file(&self) -> Value {
        json!({"schema": TRUST_SCHEMA, "rows": self.rows})
    }

    /// The file with every row of `extract_version` replaced by `rows`, other versions kept.
    #[must_use]
    pub fn with_rows(&self, extract_version: &str, rows: Vec<Value>) -> Value {
        let mut all: Vec<Value> = self
            .rows
            .iter()
            .filter(|row| row["extract_version"] != extract_version)
            .cloned()
            .map(Value::Object)
            .collect();
        all.extend(rows);
        json!({"schema": TRUST_SCHEMA, "rows": all})
    }
}
