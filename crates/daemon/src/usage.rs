//! How much the Claude subscription was used lately, counted from Claude Code's own logs.
//! Claude Code writes every conversation to `~/.claude/projects/<folder>/<conversation>.jsonl`, with the
//! tokens of each answer. This counts tokens used. The count cannot know the plan's limit.
//! The share of the limit that is used comes from Claude Code itself: every run reports it, as a `rate_limit_event`
//! line with each of the subscription's windows. `hold` decides from those whether new work should wait.
//! The idea comes from Flokr (github.com/stackedlol/flokr, MIT). No code of it is used here.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const HOUR: i64 = 3_600_000;
/// Claude's shorter limit counts over five hours, its longer one over a week.
const SHORT: i64 = 5 * HOUR;
const LONG: i64 = 7 * 24 * HOUR;

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Tokens in and out over the last five hours, without those read back from the cache.
    pub five_hours: u64,
    pub week: u64,
}

/// One window of the subscription's limit, as Claude Code reported it during a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// Claude's name for it, such as `five_hour` or `seven_day`.
    pub name: String,
    /// The share that is used, where 1 is all of it.
    pub share: f64,
    /// When the window starts again, in milliseconds.
    pub resets_at: i64,
}

/// What one `rate_limit_event` line of a run tells.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    pub windows: Vec<Window>,
    /// Every window this run has named so far, when the line lists all that count for its model. None when it names only one.
    pub named: Option<Vec<String>>,
}

/// Why no new work starts: a window is nearly used up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hold {
    /// The window as a person calls it, such as `5-hour limit`.
    pub window: String,
    pub percent: u32,
    /// When that window starts again, and work with it.
    pub until: i64,
}

/// The windows in the `rate_limit_info` of one `rate_limit_event` line. Empty when it names no share, as older versions of Claude Code do.
pub fn windows(info: &Value) -> Vec<Window> {
    let window = |name: &str, w: &Value| Some(Window { name: name.into(), share: w["utilization"].as_f64()?, resets_at: w["resetsAt"].as_i64()? * 1000 });
    // Paid extra use is left out. `seven_day_overage_included` is not that: runs on Fable report it with no paid use at all,
    // and Claude Code names it as the limit that is near. It looks like Fable's own weekly limit, though that is not documented.
    let each = info["unifiedWindows"].as_object().into_iter().flatten().filter(|(name, _)| *name != "overage");
    let found: Vec<Window> = each.filter_map(|(name, w)| window(name, w)).collect();
    if found.is_empty() { info["rateLimitType"].as_str().and_then(|name| window(name, info)).into_iter().collect() } else { found }
}

/// Takes in a run's report. The limits of one model count only while runs use that model, so those the run does not name
/// are forgotten. A run's subagents can use another model than the run itself, so what the run named before still counts.
pub fn learn(known: &mut Vec<Window>, report: Report) {
    if let Some(named) = &report.named {
        known.retain(|w| matches!(w.name.as_str(), "five_hour" | "seven_day") || named.contains(&w.name));
    }
    for window in report.windows {
        known.retain(|w| w.name != window.name);
        known.push(window);
    }
    known.sort_by(|a, b| a.name.cmp(&b.name));
}

/// Whether new work should wait: a window that has not started again is used to `at` percent or more.
/// With several such windows, the one that starts again last decides. With no window known, nothing is held.
pub fn hold(windows: &[Window], at: u32, now: i64) -> Option<Hold> {
    // In whole percent, as a person reads it: 85% shown is 85% held.
    let percent = |w: &Window| (w.share * 100.0).round() as u32;
    let near = windows.iter().filter(|w| w.resets_at > now && percent(w) >= at);
    let w = near.max_by_key(|w| w.resets_at)?;
    let window = match w.name.as_str() {
        "five_hour" => "5-hour limit".to_string(),
        "seven_day" => "weekly limit".to_string(),
        "seven_day_overage_included" => "weekly Fable limit".to_string(),
        other => format!("{} limit", other.replace("seven_day_", "weekly ").replace('_', " ")),
    };
    Some(Hold { window, percent: percent(w), until: w.resets_at })
}

/// Remembers how far each log was read, so that a look reads only what was added since the last one.
#[derive(Default)]
pub struct Reader {
    read: HashMap<PathBuf, u64>,
    seen: HashSet<String>,
    answers: Vec<(i64, u64)>,
}

impl Reader {
    /// Claude Code's folder, which `CLAUDE_CONFIG_DIR` can move.
    pub fn folder() -> Option<PathBuf> {
        std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| std::env::home_dir().map(|h| h.join(".claude")))
    }

    pub fn look(&mut self, claude: &Path, now: i64) -> Usage {
        let folders = std::fs::read_dir(claude.join("projects")).into_iter().flatten().flatten();
        // Only the top level of each folder: the logs of subagents lie deeper and repeat what the main log counts.
        for log in folders.flat_map(|f| std::fs::read_dir(f.path()).into_iter().flatten().flatten()) {
            let path = log.path();
            let Ok(meta) = log.metadata() else { continue };
            let changed = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(now, |d| d.as_millis() as i64);
            if path.extension().is_some_and(|e| e == "jsonl") && meta.is_file() && changed > now - LONG {
                self.read_more(path, meta.len(), now);
            }
        }
        self.answers.retain(|(at, _)| *at > now - LONG);
        let sum = |since: i64| self.answers.iter().filter(|(at, _)| *at > since).map(|(_, tokens)| tokens).sum();
        Usage { five_hours: sum(now - SHORT), week: sum(now - LONG) }
    }

    fn read_more(&mut self, path: PathBuf, size: u64, now: i64) {
        let from = self.read.get(&path).copied().filter(|from| *from <= size).unwrap_or(0);
        if from == size {
            return;
        }
        let Ok(mut file) = File::open(&path) else { return };
        if file.seek(SeekFrom::Start(from)).is_err() {
            return;
        }
        let mut reader = BufReader::new(file);
        let (mut done, mut line) = (from, String::new());
        loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap_or(0);
            // A line without its end is still being written. It is read whole the next time.
            if n == 0 || !line.ends_with('\n') {
                break;
            }
            done += n as u64;
            if let Some((id, at, tokens)) = answer(&line)
                && at > now - LONG
                && self.seen.insert(id)
            {
                self.answers.push((at, tokens));
            }
        }
        self.read.insert(path, done);
    }
}

/// One answer of Claude's: what names it, when it came, and its tokens. One answer can fill several lines, all with the same name.
fn answer(line: &str) -> Option<(String, i64, u64)> {
    if !line.contains("\"usage\"") {
        return None;
    }
    let line: Value = serde_json::from_str(line).ok()?;
    let usage = line["message"]["usage"].as_object().filter(|_| line["type"] == "assistant")?;
    let id = line["requestId"].as_str().or(line["uuid"].as_str())?;
    let tokens = ["input_tokens", "output_tokens", "cache_creation_input_tokens"].iter().filter_map(|k| usage.get(*k)?.as_u64()).sum();
    Some((id.to_string(), time(line["timestamp"].as_str()?)?, tokens))
}

/// Milliseconds since 1970 for a time such as `2026-12-30T14:05:09.123Z`.
fn time(text: &str) -> Option<i64> {
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (y, m, d) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let seconds = number(11..13)? * 3600 + number(14..16)? * 60 + number(17..19)?;
    // Days since 1970, by Howard Hinnant's well-known method.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let day_of_era = y.rem_euclid(400) * 365 + y.rem_euclid(400) / 4 - y.rem_euclid(400) / 100 + (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    Some(((era * 146_097 + day_of_era - 719_468) * 86_400 + seconds) * 1000)
}

/// A count a person can read at a glance, such as `1.2M` or `340k`.
pub fn short(tokens: u64) -> String {
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..1_000_000 => format!("{}k", tokens / 1_000),
        _ => format!("{:.1}M", tokens as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn times_are_read_without_a_calendar_library() {
        assert_eq!(time("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(time("2026-12-30T14:05:09.123Z"), Some(1_798_639_509_000));
        assert_eq!(time("2024-02-29T00:00:00Z"), Some(1_709_164_800_000));
        assert_eq!(time("soon"), None);
    }

    fn window(name: &str, share: f64, resets_at: i64) -> Window {
        Window { name: name.into(), share, resets_at }
    }

    #[test]
    fn new_work_waits_at_the_threshold_and_above_it() {
        let now = 1_000_000;
        let five = |share: f64| [window("five_hour", share, now + HOUR)];
        // Below, nothing is held.
        assert_eq!(hold(&five(0.84), 85, now), None);
        // At it and above it, new work waits until the window starts again.
        assert_eq!(hold(&five(0.85), 85, now), Some(Hold { window: "5-hour limit".into(), percent: 85, until: now + HOUR }));
        assert_eq!(hold(&five(0.97), 85, now).map(|h| h.percent), Some(97));
        // The threshold is a setting.
        assert_eq!(hold(&five(0.84), 80, now).map(|h| h.percent), Some(84));
        assert_eq!(hold(&five(0.9), 95, now), None);
        // Once the window has started again, what was known about it is old.
        assert_eq!(hold(&five(0.97), 85, now + HOUR), None);
    }

    #[test]
    fn an_unknown_limit_holds_nothing() {
        assert_eq!(hold(&[], 85, 0), None);
        // A line without a share, as older versions of Claude Code write it, tells nothing.
        assert_eq!(windows(&serde_json::json!({ "status": "allowed", "resetsAt": 1_798_790_400 })), vec![]);
        assert_eq!(windows(&serde_json::json!({ "status": "rejected" })), vec![]);
    }

    #[test]
    fn the_window_that_starts_again_last_decides() {
        let now = 1_000_000;
        let both = [window("five_hour", 0.9, now + HOUR), window("seven_day", 0.88, now + 30 * HOUR), window("seven_day_opus", 0.2, now + 90 * HOUR)];
        assert_eq!(hold(&both, 85, now), Some(Hold { window: "weekly limit".into(), percent: 88, until: now + 30 * HOUR }));
        assert_eq!(hold(&[window("seven_day_opus", 0.9, now + HOUR)], 85, now).map(|h| h.window), Some("weekly opus limit".into()));
    }

    #[test]
    fn the_weekly_limit_of_fable_holds_work_too() {
        let now = 1_000_000;
        let both = [window("seven_day", 0.72, now + 30 * HOUR), window("seven_day_overage_included", 0.86, now + 30 * HOUR)];
        assert_eq!(hold(&both, 85, now), Some(Hold { window: "weekly Fable limit".into(), percent: 86, until: now + 30 * HOUR }));
    }

    #[test]
    fn a_limit_of_one_model_is_forgotten_when_runs_use_another() {
        let now = 1_000_000;
        let (five, week, fable) = (window("five_hour", 0.3, now + HOUR), window("seven_day", 0.72, now + 30 * HOUR), window("seven_day_overage_included", 0.86, now + 30 * HOUR));
        let names = |windows: &[&Window]| Some(windows.iter().map(|w| w.name.clone()).collect());
        let mut known = vec![];
        learn(&mut known, Report { windows: vec![five.clone(), week.clone(), fable.clone()], named: names(&[&five, &week, &fable]) });
        assert!(hold(&known, 85, now).is_some());
        // A subagent on another model does not name Fable's limit, but its run did before.
        learn(&mut known, Report { windows: vec![week.clone()], named: names(&[&five, &week, &fable]) });
        assert!(hold(&known, 85, now).is_some());
        // A line with a single window says nothing about the others.
        learn(&mut known, Report { windows: vec![five.clone()], named: None });
        assert_eq!(known.len(), 3);
        // A run on Opus never names it. What counts for every model stays known.
        learn(&mut known, Report { windows: vec![week.clone()], named: names(&[&week]) });
        assert_eq!(known, vec![five, week]);
        assert_eq!(hold(&known, 85, now), None);
    }

    #[test]
    fn the_share_is_read_as_claude_code_reports_it() {
        // As Claude Code 2.1.358 writes it in every run.
        let info = serde_json::json!({ "status": "allowed", "resetsAt": 1_798_790_400, "rateLimitType": "seven_day", "overageStatus": "rejected", "isUsingOverage": false,
            "unifiedWindows": { "five_hour": { "utilization": 0.31, "resetsAt": 1_798_660_000, "status": "allowed" }, "seven_day": { "utilization": 0.57, "resetsAt": 1_798_790_400, "status": "allowed" }, "seven_day_overage_included": { "utilization": 0.64, "resetsAt": 1_798_790_400, "status": "allowed" } } });
        let all = vec![window("five_hour", 0.31, 1_798_660_000_000), window("seven_day", 0.57, 1_798_790_400_000), window("seven_day_overage_included", 0.64, 1_798_790_400_000)];
        assert_eq!(windows(&info), all);
        // Paid extra use is not a limit that stops work.
        let paid = serde_json::json!({ "unifiedWindows": { "overage": { "utilization": 0.9, "resetsAt": 1_798_790_400 }, "seven_day": { "utilization": 0.57, "resetsAt": 1_798_790_400 } } });
        assert_eq!(windows(&paid), vec![window("seven_day", 0.57, 1_798_790_400_000)]);
        // As the Agent SDK describes it: one window, named beside its share.
        let one = serde_json::json!({ "status": "allowed_warning", "resetsAt": 1_798_660_000, "rateLimitType": "five_hour", "utilization": 0.91 });
        assert_eq!(windows(&one), vec![window("five_hour", 0.91, 1_798_660_000_000)]);
    }

    #[test]
    fn tokens_are_counted_once_and_only_the_new_part_is_read() {
        let home = std::env::temp_dir().join(format!("captain-usage-{}", crate::uuid()));
        let folder = home.join("projects/-code-web");
        std::fs::create_dir_all(folder.join("deeper")).unwrap();
        let now = time("2026-12-30T14:00:00Z").unwrap();
        let line = |id: &str, at: &str, out: u64| format!(r#"{{"type":"assistant","requestId":"{id}","timestamp":"{at}","message":{{"usage":{{"input_tokens":10,"output_tokens":{out},"cache_read_input_tokens":5000,"cache_creation_input_tokens":100}}}}}}"#);
        let log = folder.join("a.jsonl");
        let mut file = File::create(&log).unwrap();
        // The same answer on two lines, one from yesterday, one from long ago, and a line that is no answer.
        writeln!(file, "{}", line("r1", "2026-12-30T13:00:00Z", 1000)).unwrap();
        writeln!(file, "{}", line("r1", "2026-12-30T13:00:01Z", 1000)).unwrap();
        writeln!(file, "{}", line("r2", "2026-12-29T10:00:00Z", 2000)).unwrap();
        writeln!(file, "{}", line("r3", "2026-11-01T10:00:00Z", 9000)).unwrap();
        writeln!(file, r#"{{"type":"user","message":{{"usage":{{"input_tokens":7}}}}}}"#).unwrap();
        std::fs::write(folder.join("deeper/sub.jsonl"), line("r9", "2026-12-30T13:30:00Z", 50_000) + "\n").unwrap();

        let mut reader = Reader::default();
        assert_eq!(reader.look(&home, now), Usage { five_hours: 1110, week: 1110 + 2110 });
        // Half a line is left alone until its end arrives.
        let next = line("r4", "2026-12-30T13:59:00Z", 390);
        write!(file, "{}", &next[..40]).unwrap();
        assert_eq!(reader.look(&home, now).five_hours, 1110);
        writeln!(file, "{}", &next[40..]).unwrap();
        assert_eq!(reader.look(&home, now).five_hours, 1610);
        // Six hours on, nothing is left in the short window.
        assert_eq!(reader.look(&home, now + 6 * HOUR), Usage { five_hours: 0, week: 1610 + 2110 });
        assert_eq!((short(999), short(340_500), short(1_250_000)), ("999".into(), "340k".into(), "1.2M".into()));
        std::fs::remove_dir_all(home).unwrap();
    }
}
