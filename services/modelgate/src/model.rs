//! A model id that names one dated build. An alias is refused here, before any row or socket:
//! `docs/design/architecture.md` section 3.5, row `model`.

use chrono::{DateTime, NaiveDate, Utc};

/// The vendor's marker of a floating alias.
const ALIAS_PREFIX: char = '~';
const DATE_DIGITS: usize = 8;
const DATE_FORMAT: &str = "%Y%m%d";
/// The dashed form's three segments: `-YYYY-MM-DD`, as OpenRouter's `canonical_slug` spells some.
const DASHED_DIGITS: [usize; 3] = [4, 2, 2];
/// Bounds the request envelope beside the state and question budgets (`request.rs`).
pub const MAX_MODEL_ID_BYTES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelIdError {
    #[error("the model id is an alias (leading `~`); name a dated build, `<id>-YYYYMMDD` or `<id>-YYYY-MM-DD`")]
    Alias,
    #[error("the model id does not end in `-YYYYMMDD` or `-YYYY-MM-DD` with a real date, so it names no one build")]
    Undated,
    #[error("the model id is longer than {MAX_MODEL_ID_BYTES} bytes or holds a character outside `[A-Za-z0-9._/-]`")]
    Malformed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelId {
    text: String,
    build_date: NaiveDate,
}

impl ModelId {
    pub fn parse(text: &str) -> Result<Self, ModelIdError> {
        if text.starts_with(ALIAS_PREFIX) {
            return Err(ModelIdError::Alias);
        }
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"._/-".contains(&byte);
        if text.len() > MAX_MODEL_ID_BYTES || !text.bytes().all(plain) {
            return Err(ModelIdError::Malformed);
        }
        let build_date = compact_date(text)
            .or_else(|| dashed_date(text))
            .ok_or(ModelIdError::Undated)?;
        Ok(Self {
            text: text.to_owned(),
            build_date,
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether the build's date is before the UTC day the story was observed on. A build dated
    /// on or after that day may have read the story, so it does not label it (section 3.5).
    /// The date is the id's suffix, not a vendor statement of a knowledge cutoff.
    #[must_use]
    pub fn predates(&self, observed_at: DateTime<Utc>) -> bool {
        self.build_date < observed_at.date_naive()
    }
}

fn digits(text: &str, count: usize) -> bool {
    text.len() == count && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// `<name>-YYYYMMDD`.
fn compact_date(text: &str) -> Option<NaiveDate> {
    let (name, date) = text.rsplit_once('-')?;
    (!name.is_empty() && digits(date, DATE_DIGITS))
        .then(|| NaiveDate::parse_from_str(date, DATE_FORMAT).ok())
        .flatten()
}

/// `<name>-YYYY-MM-DD`: the last three segments, each all digits of its own length.
fn dashed_date(text: &str) -> Option<NaiveDate> {
    let mut segments = text.rsplitn(4, '-');
    let [day, month, year] = [segments.next()?, segments.next()?, segments.next()?];
    let name = segments.next()?;
    let shaped = [year, month, day]
        .iter()
        .zip(DASHED_DIGITS)
        .all(|(segment, count)| digits(segment, count));
    if name.is_empty() || !shaped {
        return None;
    }
    NaiveDate::from_ymd_opt(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?)
}

#[cfg(test)]
mod tests {
    use super::{ModelId, ModelIdError};
    use chrono::{DateTime, Utc};

    const DATED: &str = "example/decide-1-20260917";

    /// Section 8 row MG2. Mutation 2026-11-23, the suffix check replaced by a fixed date: red.
    #[test]
    fn an_alias_or_an_undated_model_id_is_refused() {
        let refused = [
            "~example/decide-latest",
            "example/decide-1",
            "example/decide-1-20261340",
            "example/decide-1-2026091",
            "-20260917",
        ]
        .map(|text| ModelId::parse(text).err());
        assert_eq!(
            refused,
            [
                Some(ModelIdError::Alias),
                Some(ModelIdError::Undated),
                Some(ModelIdError::Undated),
                Some(ModelIdError::Undated),
                Some(ModelIdError::Undated),
            ]
        );
        assert_eq!(
            ModelId::parse(DATED).map(|id| id.as_str().to_owned()),
            Ok(DATED.to_owned())
        );
    }

    /// Section 8 row MG2, the `canonical_slug` form (step 15b). The refused ids are OpenRouter's
    /// own shapes of 2026-12-03: an undated route, a `-MM-DD` preview and a `-MM-DD` release.
    #[test]
    fn a_dashed_build_date_is_accepted_and_a_two_segment_or_impossible_one_is_not() {
        let accepted = [
            "openai/gpt-4.1-mini-2025-04-14",
            "deepseek/deepseek-v4.1-flash-20260910",
        ]
        .map(|text| ModelId::parse(text).map(|id| id.as_str().to_owned()));
        assert_eq!(
            accepted,
            [
                Ok("openai/gpt-4.1-mini-2025-04-14".to_owned()),
                Ok("deepseek/deepseek-v4.1-flash-20260910".to_owned()),
            ]
        );
        for refused in [
            "openai/gpt-4.1-mini",
            "google/gemini-2.5-pro-preview-06-05",
            "qwen/qwen3.6-plus-04-02",
            "x-2025-13-01",
            "x-2025-02-30",
            "-2025-04-14",
            "x-2025-4-14",
        ] {
            assert_eq!(
                ModelId::parse(refused),
                Err(ModelIdError::Undated),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_dashed_build_date_is_the_date_predates_reads() -> Result<(), Box<dyn std::error::Error>> {
        let build = ModelId::parse("openai/gpt-4.1-mini-2025-04-14")?;
        let verdicts = ["2025-04-14T23:59:59Z", "2025-04-15T00:00:00Z"]
            .map(|at| at.parse::<DateTime<Utc>>().map(|at| build.predates(at)));
        assert_eq!(verdicts, [Ok(false), Ok(true)]);
        Ok(())
    }

    #[test]
    fn a_model_id_holding_a_space_or_a_quote_is_malformed() {
        let refused = ["example/a b-20260917", "example/\"-20260917"].map(ModelId::parse);
        assert_eq!(
            refused,
            [Err(ModelIdError::Malformed), Err(ModelIdError::Malformed)]
        );
    }

    /// Section 8 row MG2b. Mutation 2026-11-23, `<` to `<=`: red on the same-day case.
    #[test]
    fn a_build_dated_on_or_after_the_observation_day_does_not_predate_the_story(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let build = ModelId::parse(DATED)?;
        let verdicts = [
            "2026-09-16T23:59:59Z",
            "2026-09-17T00:00:00Z",
            "2026-09-17T23:59:59Z",
            "2026-09-18T00:00:00Z",
        ]
        .map(|at| at.parse::<DateTime<Utc>>().map(|at| build.predates(at)));
        assert_eq!(verdicts, [Ok(false), Ok(false), Ok(false), Ok(true)]);
        Ok(())
    }
}
