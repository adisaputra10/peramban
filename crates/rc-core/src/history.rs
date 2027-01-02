//! The pages visited in a Standard Session, for at most [`MAX_DAYS`] days.
//!
//! The file holds one JSON object per line and a visit only appends a line, so
//! nothing large is written while browsing. A later line with the same time
//! replaces the earlier one: that is how a title that arrives late is stored.
//! A line that does not parse is skipped.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_DAYS: u32 = 30;
const MAX_VISITS: usize = 20_000;
const DAY: u64 = 86_400_000;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Visit {
    /// Milliseconds since 1970, unique within the history.
    #[serde(rename = "t")]
    pub time: u64,
    #[serde(rename = "u")]
    pub url: String,
    #[serde(rename = "n", default)]
    pub title: String,
}

pub struct History {
    path: PathBuf,
    visits: BTreeMap<u64, Visit>,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Visits before this moment are too old to keep.
pub fn cutoff(days: u32, now: u64) -> u64 {
    now.saturating_sub(u64::from(days.min(MAX_DAYS)) * DAY)
}

impl History {
    pub fn load(path: PathBuf) -> Self {
        let text = std::fs::read(&path).unwrap_or_default();
        let visits = String::from_utf8_lossy(&text)
            .lines()
            .filter_map(|l| serde_json::from_str::<Visit>(l).ok())
            .map(|v| (v.time, v))
            .collect();
        Self { path, visits }
    }

    pub fn default_path() -> PathBuf {
        crate::data_dir().join("history.jsonl")
    }

    /// Newest first.
    pub fn visits(&self) -> impl Iterator<Item = &Visit> {
        self.visits.values().rev()
    }

    /// Remember a visit and return its time, which identifies it.
    pub fn add(&mut self, now: u64, url: &str, title: &str) -> u64 {
        let mut time = now;
        while self.visits.contains_key(&time) {
            time += 1;
        }
        self.put(Visit {
            time,
            url: url.to_string(),
            title: title.to_string(),
        });
        time
    }

    /// Give the visit at `time` another address.
    pub fn replace(&mut self, time: u64, url: &str, title: &str) -> u64 {
        self.put(Visit {
            time,
            url: url.to_string(),
            title: title.to_string(),
        });
        time
    }

    pub fn set_title(&mut self, time: u64, title: &str) {
        if let Some(v) = self.visits.get(&time).filter(|v| v.title != title) {
            let v = Visit {
                title: title.to_string(),
                ..v.clone()
            };
            self.put(v);
        }
    }

    fn put(&mut self, v: Visit) {
        let _ = append(&self.path, &v);
        self.visits.insert(v.time, v);
    }

    /// Delete what is older than `days`; 0 deletes everything.
    pub fn prune(&mut self, days: u32, now: u64) {
        let mut from = cutoff(days, now);
        if days == 0 {
            from = u64::MAX;
        } else if let Some(extra) = self.visits.len().checked_sub(MAX_VISITS + 1) {
            from = from.max(self.visits.keys().nth(extra).map_or(0, |t| t + 1));
        }
        self.keep(|v| v.time >= from);
    }

    /// Delete the visits with `from <= time < to`, only those of `url` if given.
    pub fn remove(&mut self, from: u64, to: u64, url: Option<&str>) {
        self.keep(|v| v.time < from || v.time >= to || url.is_some_and(|u| u != v.url));
    }

    fn keep(&mut self, f: impl Fn(&Visit) -> bool) {
        let before = self.visits.len();
        self.visits.retain(|_, v| f(v));
        if self.visits.len() != before {
            self.rewrite();
        }
    }

    fn rewrite(&self) {
        if self.visits.is_empty() {
            let _ = std::fs::remove_file(&self.path);
            return;
        }
        let mut out = String::new();
        for v in self.visits.values() {
            if let Ok(line) = serde_json::to_string(v) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        let _ = crate::store::write_atomic(&self.path, out.as_bytes());
    }
}

fn append(path: &Path, v: &Visit) -> std::io::Result<()> {
    // The newline comes first, so a line cut short by a crash spoils only itself.
    let line = format!("\n{}", serde_json::to_string(v)?);
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("rc-history-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    fn urls(h: &History) -> Vec<String> {
        h.visits().map(|v| v.url.clone()).collect()
    }

    #[test]
    fn survives_a_restart_with_late_titles_and_broken_lines() {
        let p = temp("load");
        let mut h = History::load(p.clone());
        let a = h.add(1000, "https://a.test/", "");
        let b = h.add(1000, "https://b.test/", "B");
        assert_ne!(a, b);
        h.set_title(a, "A\nline");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&p)
            .unwrap()
            .write_all(b"\n{\"t\":5,\"u\":")
            .unwrap();
        h.add(2000, "https://c.test/", "");
        let again = History::load(p.clone());
        assert_eq!(
            urls(&again),
            ["https://c.test/", "https://b.test/", "https://a.test/"]
        );
        assert_eq!(again.visits().last().unwrap().title, "A\nline");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn old_visits_go_from_disk_too_and_30_days_is_the_most() {
        let p = temp("prune");
        let now = 100 * DAY;
        let mut h = History::load(p.clone());
        for days in [0, 6, 8, 29, 31] {
            h.add(now - days * DAY, &format!("https://{days}.test/"), "");
        }
        h.prune(365, now);
        assert_eq!(h.visits().count(), 4);
        h.prune(7, now);
        assert_eq!(urls(&h), ["https://0.test/", "https://6.test/"]);
        assert_eq!(urls(&History::load(p.clone())), urls(&h));
        h.prune(0, now);
        assert!(h.visits().next().is_none() && !p.exists());
    }

    #[test]
    fn removes_a_range_or_one_address() {
        let p = temp("remove");
        let mut h = History::load(p.clone());
        for t in 1..=5 {
            h.add(t, if t % 2 == 0 { "even" } else { "odd" }, "");
        }
        h.remove(0, 4, Some("odd"));
        assert_eq!(urls(&h), ["odd", "even", "even"]);
        h.remove(4, u64::MAX, None);
        assert_eq!(urls(&h), ["even"]);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn the_number_of_visits_is_limited() {
        let p = temp("limit");
        let mut h = History::load(p.clone());
        h.visits = (1..=MAX_VISITS as u64 + 50)
            .map(|time| {
                let (url, title) = (time.to_string(), String::new());
                (time, Visit { time, url, title })
            })
            .collect();
        h.prune(30, 1000);
        assert_eq!(h.visits().count(), MAX_VISITS);
        assert_eq!(h.visits().last().unwrap().time, 51);
        let _ = std::fs::remove_file(&p);
    }
}
