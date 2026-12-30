//! How much the Claude subscription was used lately, counted from Claude Code's own logs.
//! Claude Code writes every conversation to `~/.claude/projects/<folder>/<conversation>.jsonl`, with the
//! tokens of each answer. This counts tokens used. It cannot know the plan's limit: only Claude says when that is reached.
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
