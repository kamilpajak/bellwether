//! The CPU time of the cgroup a run is in, read from cgroup v2's `cpu.stat` as the run ends
//! (architecture.md section 12.2, "CPU time"). In the units' containers, run with
//! `--cgroupns private`, that file is the container's own cgroup: tini and `filingvault`.

use std::path::Path;

use serde_json::{json, Map, Value};

/// Where cgroup v2 mounts the reader's own cgroup when its cgroup namespace is private.
pub const CPU_STAT: &str = "/sys/fs/cgroup/cpu.stat";
/// The counters kept, in microseconds, as `cpu.stat` names them.
pub const COUNTERS: [&str; 3] = ["usage_usec", "user_usec", "system_usec"];

/// `source` and the three counters, or `source` and `unread`, the reason none was read: an
/// unreadable file is never a 0 (section 8 row R6).
#[must_use]
pub fn read(path: &Path) -> Value {
    let source = path.display().to_string();
    let counted = std::fs::read_to_string(path)
        .map_err(|why| why.to_string())
        .and_then(|text| counters(&text));
    let mut object = match counted {
        Ok(counters) => counters,
        Err(why) => Map::from_iter([("unread".to_owned(), json!(why))]),
    };
    object.insert("source".to_owned(), json!(source));
    Value::Object(object)
}

/// The three counters of a `cpu.stat` text; a counter absent or not a whole number is an error.
pub fn counters(text: &str) -> Result<Map<String, Value>, String> {
    let mut found = Map::new();
    for line in text.lines() {
        let Some((name, value)) = line.split_once(' ') else {
            continue;
        };
        if COUNTERS.contains(&name) {
            let count: u64 = value
                .trim()
                .parse()
                .map_err(|_| format!("{name} {value:?} is not a whole number"))?;
            found.insert(name.to_owned(), json!(count));
        }
    }
    match COUNTERS.iter().find(|name| !found.contains_key(**name)) {
        Some(name) => Err(format!("cpu.stat holds no {name}")),
        None => Ok(found),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A container's `cpu.stat` under cgroup v2, as docker 29.8 gave it 2026-12-02.
    const STAT: &str = "usage_usec 270738\nuser_usec 222961\nsystem_usec 47777\nnice_usec 0\n\
                        nr_periods 0\nnr_throttled 0\nthrottled_usec 0\n";

    #[test]
    fn the_three_counters_are_read_by_name_and_the_rest_ignored() {
        assert_eq!(
            counters(STAT).map(Value::Object),
            Ok(json!({"usage_usec": 270_738, "user_usec": 222_961, "system_usec": 47_777}))
        );
    }

    #[test]
    fn a_missing_or_unparseable_counter_is_an_error_never_a_zero() {
        assert_eq!(
            (
                counters("usage_usec 5\nuser_usec 3\n"),
                counters("usage_usec 5\nuser_usec x\nsystem_usec 2\n"),
            ),
            (
                Err("cpu.stat holds no system_usec".to_owned()),
                Err("user_usec \"x\" is not a whole number".to_owned()),
            )
        );
    }

    #[test]
    fn an_absent_file_is_unread_with_its_reason_and_source() {
        let read = read(Path::new("/nonexistent/filingvault/cpu.stat"));
        assert_eq!(
            (
                read["source"].as_str(),
                read["unread"].is_string(),
                read.get("usage_usec").is_none(),
            ),
            (Some("/nonexistent/filingvault/cpu.stat"), true, true)
        );
    }
}
