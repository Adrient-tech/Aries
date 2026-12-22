// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `time_call`: time on the web, time in Work, and focus sessions.
//!
//! Ported from the upstream UI `upstream-core/src/time.rs` and `upstream-app/src/shell/time.rs`
//! (MPL-2.0). Time is kept as milliseconds per local hour and place (a site,
//! or Work), so a report is a sum over hours. The browser feeds it through
//! `record_*`; this crate does not watch tabs itself.

use rusqlite::params;
use serde_json::{Value, json};

use crate::WorkStore;
use crate::ids::now_ms;

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
/// Buckets one report may hold: a month of days, or a day of hours.
const MAX_REPORT_BUCKETS: i64 = 31;
/// Sites a report ranks.
const MAX_REPORT_SITES: usize = 50;
/// Leading sites whose time is also given bucket by bucket, for a chart.
const HIGHLIGHTED_SITES: usize = 4;
/// Longest site name kept.
const MAX_SITE_BYTES: usize = 253;
/// The `place` of time spent in Work.
const WORK_PLACE: &str = "";
/// Longest focus day range one call reads.
const MAX_FOCUS_DAYS: i64 = 400;

/// Seconds east of UTC for the local zone, read from `date` and kept for ten
/// minutes. 0 when it cannot be read.
pub fn local_offset_secs() -> i64 {
    static CACHE: parking_lot::Mutex<Option<(std::time::Instant, i64)>> = parking_lot::Mutex::new(None);
    let mut cache = CACHE.lock();
    if let Some((at, value)) = *cache {
        if at.elapsed() < std::time::Duration::from_secs(600) {
            return value;
        }
    }
    let value = std::process::Command::new("date")
        .arg("+%z")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| {
            let t = text.trim();
            let sign = match t.as_bytes().first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let digits = t.get(1..5)?;
            let hours: i64 = digits.get(0..2)?.parse().ok()?;
            let minutes: i64 = digits.get(2..4)?.parse().ok()?;
            Some(sign * (hours * 3600 + minutes * 60))
        })
        .unwrap_or(0);
    *cache = Some((std::time::Instant::now(), value));
    value
}

/// Wall-clock milliseconds as the local zone reads them.
pub fn local_ms(utc_ms: i64) -> i64 {
    utc_ms + local_offset_secs() * 1000
}

/// Lower-cases a typed site and reduces it to its host (`https://www.x.com/a`
/// becomes `x.com`); a leading `www.` names the same site.
pub fn normalize_site(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return None;
    }
    let rest = trimmed.split_once("://").map_or(trimmed, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit('@').next()?.split(':').next()?.trim_end_matches('.').to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_owned();
    (!host.is_empty() && host.len() <= MAX_SITE_BYTES && !host.chars().any(|c| c.is_whitespace() || c.is_control()))
        .then_some(host)
}

impl WorkStore {
    /// Adds `duration_ms` of time ending at local wall-clock `end_local_ms`
    /// to `site` (`None` for Work), spread over the hours it covers.
    pub fn record_time(&self, site: Option<&str>, end_local_ms: i64, duration_ms: i64) {
        let place = match site {
            Some(site) => match normalize_site(site) {
                Some(site) => site,
                None => return,
            },
            None => WORK_PLACE.to_owned(),
        };
        let mut conn = self.conn.lock();
        let Ok(tx) = conn.transaction() else { return };
        let mut end = end_local_ms;
        let mut left = duration_ms.clamp(0, 24 * HOUR_MS);
        while left > 0 {
            let hour = (end - 1).div_euclid(HOUR_MS);
            let within = end - hour * HOUR_MS;
            let taken = left.min(within);
            let _ = tx.execute(
                "INSERT INTO time_hours(hour,place,spent_ms,opens) VALUES(?1,?2,?3,0)
                 ON CONFLICT(hour,place) DO UPDATE SET spent_ms=spent_ms+excluded.spent_ms",
                params![hour, place, taken],
            );
            left -= taken;
            end -= taken;
        }
        let _ = tx.commit();
    }

    /// Counts one coming to `site` (rather than a return to it) at local `local_ms`.
    pub fn record_open(&self, site: &str, local_ms: i64) {
        let Some(site) = normalize_site(site) else { return };
        let _ = self.conn.lock().execute(
            "INSERT INTO time_hours(hour,place,spent_ms,opens) VALUES(?1,?2,0,1)
             ON CONFLICT(hour,place) DO UPDATE SET opens=opens+1",
            params![local_ms.div_euclid(HOUR_MS), site],
        );
    }

    /// Records a finished focus session: when it began (UTC ms), how long
    /// the person focused, and whether the round ran to its end.
    pub fn record_focus(&self, start_utc_ms: i64, focused_ms: i64, completed: bool) {
        let day = local_ms(start_utc_ms).div_euclid(DAY_MS);
        let _ = self.conn.lock().execute(
            "INSERT INTO focus_sessions(day,start_ms,focused_ms,completed) VALUES(?1,?2,?3,?4)",
            params![day, start_utc_ms, focused_ms.max(0), completed],
        );
    }

    /// Drops time older than `days` (the retention setting).
    pub fn prune_time(&self, days: i64) {
        let conn = self.conn.lock();
        let cutoff = local_ms(now_ms()).div_euclid(HOUR_MS) - days.max(1) * 24;
        let _ = conn.execute("DELETE FROM time_hours WHERE hour<?1", [cutoff]);
        let _ = conn.execute("DELETE FROM focus_sessions WHERE day<?1", [cutoff.div_euclid(24)]);
    }

    /// Answers a `time_call`.
    pub fn time_call(&self, call: &Value) -> Value {
        let int = |key: &str| call.get(key).and_then(Value::as_i64);
        match call.get("kind").and_then(Value::as_str) {
            Some("report") => {
                let (Some(from), Some(size), Some(buckets)) = (int("from_hour"), int("bucket_hours"), int("buckets")) else {
                    return json!({ "kind": "error", "error": "invalid" });
                };
                let site = match call.get("site") {
                    Some(Value::String(s)) if !s.is_empty() && s.len() <= MAX_SITE_BYTES => Some(s.as_str()),
                    Some(Value::Null) | None => None,
                    _ => return json!({ "kind": "error", "error": "invalid" }),
                };
                if !matches!(size, 1 | 24) || !(1..=MAX_REPORT_BUCKETS).contains(&buckets) || from.abs() >= 1 << 40 {
                    return json!({ "kind": "error", "error": "invalid" });
                }
                self.report(from, size, buckets, site)
            }
            Some("focus_days") => {
                let (Some(from), Some(days)) = (int("from_day"), int("days")) else {
                    return json!({ "kind": "error", "error": "invalid" });
                };
                if !(1..=MAX_FOCUS_DAYS).contains(&days) {
                    return json!({ "kind": "error", "error": "invalid" });
                }
                let conn = self.conn.lock();
                let rows = conn
                    .prepare("SELECT day,sum(focused_ms),count(*),sum(completed) FROM focus_sessions WHERE day>=?1 AND day<?2 GROUP BY day ORDER BY day")
                    .and_then(|mut s| {
                        s.query_map(params![from, from + days], |r| {
                            Ok(json!({
                                "day": r.get::<_, i64>(0)?,
                                "seconds": r.get::<_, i64>(1)? / 1000,
                                "sessions": r.get::<_, i64>(2)?,
                                "completed": r.get::<_, i64>(3)?,
                            }))
                        })
                        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
                    });
                match rows {
                    Ok(days) => json!({ "kind": "focus_days", "days": days }),
                    Err(_) => json!({ "kind": "error", "error": "unavailable" }),
                }
            }
            _ => json!({ "kind": "error", "error": "invalid" }),
        }
    }

    fn report(&self, from: i64, size: i64, buckets: i64, site: Option<&str>) -> Value {
        let span = size * buckets;
        let conn = self.conn.lock();
        let wanted = site.map(|s| normalize_site(s).unwrap_or_else(|| s.to_owned()));
        let rows = conn
            .prepare("SELECT hour,place,spent_ms,opens FROM time_hours WHERE hour>=?1 AND hour<?2")
            .and_then(|mut s| {
                s.query_map(params![from - span, from + span], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))
                })
                .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
            });
        let Ok(rows) = rows else { return json!({ "kind": "error", "error": "unavailable" }) };
        let mut browse = vec![0_i64; buckets as usize];
        let mut work = vec![0_i64; buckets as usize];
        let mut previous = (0_i64, 0_i64);
        // site -> (spent, opens, per-bucket)
        let mut sites: std::collections::HashMap<String, (i64, i64, Vec<i64>)> = std::collections::HashMap::new();
        for (hour, place, spent, opens) in rows {
            let is_work = place == WORK_PLACE;
            if wanted.as_deref().is_some_and(|w| is_work || place != w) {
                continue;
            }
            if hour >= from {
                let index = ((hour - from) / size) as usize;
                if index >= browse.len() {
                    continue;
                }
                if is_work {
                    work[index] += spent;
                } else {
                    browse[index] += spent;
                    let entry = sites.entry(place).or_insert_with(|| (0, 0, vec![0; buckets as usize]));
                    entry.0 += spent;
                    entry.1 += opens;
                    entry.2[index] += spent;
                }
            } else if is_work {
                previous.1 += spent;
            } else {
                previous.0 += spent;
            }
        }
        let mut ranked: Vec<(String, (i64, i64, Vec<i64>))> = sites.into_iter().collect();
        ranked.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(&b.0)));
        ranked.truncate(MAX_REPORT_SITES);
        let secs = |ms: i64| ms / 1000;
        json!({
            "kind": "report",
            "buckets": browse.iter().zip(&work).map(|(b, w)| json!({ "browse": secs(*b), "work": secs(*w) })).collect::<Vec<_>>(),
            "previous": { "browse": secs(previous.0), "work": secs(previous.1) },
            "sites": ranked.iter().enumerate().map(|(i, (site, (spent, opens, series)))| json!({
                "site": site,
                "icon": null,
                "seconds": secs(*spent),
                "opens": opens,
                "series": if i < HIGHLIGHTED_SITES { series.iter().map(|ms| secs(*ms)).collect::<Vec<_>>() } else { Vec::new() },
            })).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_buckets_sites_and_previous() {
        let dir = std::path::Path::new("/nonexistent");
        let store = WorkStore::open_memory(dir, dir).unwrap();
        // Hour 100: 30 min on a.com; hour 99 (the span before): 10 min.
        store.record_time(Some("https://www.a.com/x"), 100 * HOUR_MS + 30 * 60_000, 30 * 60_000);
        store.record_time(Some("a.com"), 99 * HOUR_MS + 10 * 60_000, 10 * 60_000);
        store.record_open("a.com", 100 * HOUR_MS);
        store.record_time(None, 101 * HOUR_MS, 20 * 60_000);
        let report = store.time_call(&json!({ "kind": "report", "from_hour": 100, "bucket_hours": 1, "buckets": 2, "site": null }));
        assert_eq!(report["buckets"][0]["browse"], 1800);
        assert_eq!(report["buckets"][1]["work"], 1200);
        assert_eq!(report["previous"]["browse"], 600);
        assert_eq!(report["sites"][0]["site"], "a.com");
        assert_eq!(report["sites"][0]["opens"], 1);
    }

    #[test]
    fn focus_days_group_by_day() {
        let dir = std::path::Path::new("/nonexistent");
        let store = WorkStore::open_memory(dir, dir).unwrap();
        store.record_focus(0, 25 * 60_000, true);
        store.record_focus(1000, 10 * 60_000, false);
        let day = local_ms(0).div_euclid(DAY_MS);
        let reply = store.time_call(&json!({ "kind": "focus_days", "from_day": day, "days": 3 }));
        assert_eq!(reply["days"][0]["sessions"], 2);
        assert_eq!(reply["days"][0]["completed"], 1);
    }
}
