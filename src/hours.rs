//! Opening hours: when the church (or one room) is available to use, so
//! utilisation can be measured against the hours that count rather than all
//! 24 of them (docs/utilisation-reports.md).
//!
//! They're written the way people say them, one line or `;` per group of days:
//!
//! ```text
//! Mon-Fri 09:00-22:00; Sat 08:00-23:00; Sun 07:00-13:00, 17:00-22:00
//! ```
//!
//! Days not mentioned are closed. `Daily` means every day, and `Closed` on its
//! own means never open (e.g. a store room). Times are church-local wall-clock
//! times; `24:00` ends a day. Hours past midnight are split: `Sat 20:00-24:00`.

/// Every day, 08:00 to 22:00: used until the church sets its own.
pub const DEFAULT: &str = "Daily 08:00-22:00";

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// Opening times per weekday (Monday first), as sorted, non-overlapping
/// `[start, end)` minutes after midnight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hours {
    days: [Vec<(i64, i64)>; 7],
}

impl Default for Hours {
    fn default() -> Self {
        Hours::parse(DEFAULT).expect("default hours parse")
    }
}

fn day_index(s: &str) -> Option<usize> {
    const FULL: [&str; 7] = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];
    // "Mon", "Mond", "Monday" are fine; "Mo" and "Monk" are not.
    let s = s.trim().to_lowercase();
    if s.len() < 3 {
        return None;
    }
    FULL.iter().position(|full| full.starts_with(&s))
}

fn parse_days(spec: &str) -> Result<Vec<usize>, String> {
    let lower = spec.trim().to_lowercase();
    if matches!(lower.as_str(), "daily" | "every day" | "everyday" | "all week") {
        return Ok((0..7).collect());
    }
    let mut out = Vec::new();
    for part in lower.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let part = part.replace(['–', '—'], "-");
        let unknown = || format!("\"{}\" isn't a day (use Mon, Tue, … or Daily)", part.trim());
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (day_index(a).ok_or_else(unknown)?, day_index(b).ok_or_else(unknown)?);
                let mut d = a;
                loop {
                    out.push(d);
                    if d == b {
                        break;
                    }
                    d = (d + 1) % 7;
                }
            }
            None => out.push(day_index(&part).ok_or_else(unknown)?),
        }
    }
    if out.is_empty() {
        return Err("Say which days, e.g. \"Mon-Fri 09:00-17:00\"".into());
    }
    Ok(out)
}

/// "9", "09:00", "9.30", "24:00" -> minutes after midnight.
fn parse_time(s: &str) -> Option<i64> {
    let s = s.trim();
    let (h, m) = match s.split_once([':', '.']) {
        Some((h, m)) if m.len() == 2 => (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?),
        Some(_) => return None,
        None => (s.parse::<i64>().ok()?, 0),
    };
    let t = h * 60 + m;
    ((0..24).contains(&h) && (0..60).contains(&m) || t == 24 * 60).then_some(t)
}

fn parse_ranges(spec: &str) -> Result<Vec<(i64, i64)>, String> {
    if spec.trim().eq_ignore_ascii_case("closed") {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let norm = part.replace(['–', '—'], "-").replace(" to ", "-");
        let bad = || format!("\"{part}\" isn't a time range like 09:00-17:00");
        let (a, b) = norm.split_once('-').ok_or_else(bad)?;
        let (a, b) = (parse_time(a).ok_or_else(bad)?, parse_time(b).ok_or_else(bad)?);
        if b <= a {
            return Err(format!("\"{part}\" ends before it starts (split hours past midnight: 20:00-24:00)"));
        }
        out.push((a, b));
    }
    if out.is_empty() {
        return Err("Give the opening times, e.g. \"Mon-Fri 09:00-17:00\"".into());
    }
    Ok(out)
}

/// Sorts and joins overlapping or touching ranges.
fn merge(mut v: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    v.sort_unstable();
    let mut out: Vec<(i64, i64)> = Vec::with_capacity(v.len());
    for (a, b) in v {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

fn fmt_time(t: i64) -> String {
    format!("{:02}:{:02}", t / 60, t % 60)
}

impl Hours {
    pub fn parse(s: &str) -> Result<Hours, String> {
        let mut days: [Vec<(i64, i64)>; 7] = Default::default();
        let entries: Vec<&str> = s.split([';', '\n']).map(str::trim).filter(|e| !e.is_empty()).collect();
        if entries.is_empty() {
            return Err("Opening hours are empty".into());
        }
        for entry in entries {
            if entry.eq_ignore_ascii_case("closed") {
                continue;
            }
            // The days run up to the first digit (or the word "closed").
            let lower = entry.to_lowercase();
            let split = entry.find(|c: char| c.is_ascii_digit()).or_else(|| lower.find("closed")).ok_or_else(|| {
                format!("\"{entry}\" needs times, e.g. \"Mon-Fri 09:00-17:00\"")
            })?;
            let (spec, times) = entry.split_at(split);
            let ranges = parse_ranges(times)?;
            for d in parse_days(spec)? {
                days[d].extend(ranges.iter().copied());
            }
        }
        for d in &mut days {
            *d = merge(std::mem::take(d));
        }
        Ok(Hours { days })
    }

    /// The canonical way of writing these hours, grouping days that match.
    pub fn to_text(&self) -> String {
        let ranges = |d: usize| self.days[d].iter().map(|&(a, b)| format!("{}-{}", fmt_time(a), fmt_time(b))).collect::<Vec<_>>().join(", ");
        if self.days.iter().all(Vec::is_empty) {
            return "Closed".into();
        }
        if self.days.iter().all(|d| *d == self.days[0]) {
            return format!("Daily {}", ranges(0));
        }
        let mut parts = Vec::new();
        let mut d = 0;
        while d < 7 {
            if self.days[d].is_empty() {
                d += 1;
                continue;
            }
            let mut e = d;
            while e + 1 < 7 && self.days[e + 1] == self.days[d] {
                e += 1;
            }
            let span = if e == d { DAYS[d].to_string() } else { format!("{}-{}", DAYS[d], DAYS[e]) };
            parts.push(format!("{span} {}", ranges(d)));
            d = e + 1;
        }
        parts.join("; ")
    }

    /// Opening ranges on a weekday (0 = Monday).
    #[allow(dead_code)] // the reports use it
    pub fn on_weekday(&self, wd: usize) -> &[(i64, i64)] {
        &self.days[wd % 7]
    }

    /// Open minutes in a week.
    #[cfg(test)]
    pub fn weekly_minutes(&self) -> i64 {
        self.days.iter().flatten().map(|(a, b)| b - a).sum()
    }
}

/// Parses and rewrites opening hours the canonical way; "" stays "" (the
/// caller decides what empty means).
pub fn normalise(s: &str) -> Result<String, String> {
    if s.trim().is_empty() {
        return Ok(String::new());
    }
    Ok(Hours::parse(s)?.to_text())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_usual_ways_of_writing_hours() {
        let h = Hours::parse("Mon-Fri 09:00-22:00; Sat 8-23\nSun 07:00-13:00, 17:00–22:00").unwrap();
        assert_eq!(h.on_weekday(0), &[(540, 1320)]);
        assert_eq!(h.on_weekday(4), &[(540, 1320)]);
        assert_eq!(h.on_weekday(5), &[(480, 1380)]);
        assert_eq!(h.on_weekday(6), &[(420, 780), (1020, 1320)]);
        assert_eq!(h.to_text(), "Mon-Fri 09:00-22:00; Sat 08:00-23:00; Sun 07:00-13:00, 17:00-22:00");
        assert_eq!(h.weekly_minutes(), 5 * 780 + 900 + 360 + 300);
    }

    #[test]
    fn days_can_be_named_in_full_wrap_round_and_overlap() {
        let h = Hours::parse("Saturday-Monday 10:00-12:00; monday 11:00-14:00").unwrap();
        assert_eq!(h.on_weekday(0), &[(600, 840)]);
        assert_eq!(h.on_weekday(5), &[(600, 720)]);
        assert_eq!(h.on_weekday(6), &[(600, 720)]);
        assert!(h.on_weekday(2).is_empty());
        assert_eq!(Hours::parse("Wed 09:00-24:00").unwrap().on_weekday(2), &[(540, 1440)]);
        assert_eq!(Hours::parse("Mon,Wed,Fri 9-17").unwrap().to_text(), "Mon 09:00-17:00; Wed 09:00-17:00; Fri 09:00-17:00");
    }

    #[test]
    fn daily_and_closed() {
        assert_eq!(Hours::default().to_text(), DEFAULT);
        assert_eq!(Hours::parse("every day 8-22").unwrap().to_text(), DEFAULT);
        let closed = Hours::parse("Closed").unwrap();
        assert_eq!(closed.weekly_minutes(), 0);
        assert_eq!(closed.to_text(), "Closed");
        assert_eq!(Hours::parse("Mon-Sat 9-17; Sun closed").unwrap().to_text(), "Mon-Sat 09:00-17:00");
        assert_eq!(normalise("  ").unwrap(), "");
    }

    #[test]
    fn rejects_what_it_cannot_read() {
        for bad in ["", "Mon", "Funday 9-17", "Mon 17:00-09:00", "Mon 25:00-26:00", "Mon 9:5-10", "9-17", "Mo 9-17"] {
            assert!(Hours::parse(bad).is_err(), "{bad:?} should be rejected");
        }
    }
}
