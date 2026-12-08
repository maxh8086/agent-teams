use super::{Limits, ReadOutcome, Source, UsageRecord};
use chrono::{DateTime, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

static CALL_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgyLogRecord {
    pub ts: DateTime<Utc>,
    pub call_id: String,
    pub conversation_id: String,
    pub project: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    pub cache_read_tokens: u64,
}

pub fn default_path() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".agent-teams").join("usage").join("agy.jsonl"))
}

pub fn append_record(path: &Path, record: &AgyLogRecord) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).read(true).append(true).open(path)?;
    file.lock_exclusive()?;
    let result = (|| {
        let mut line = serde_json::to_vec(record).map_err(std::io::Error::other)?;
        line.push(b'\n');
        file.write_all(&line)
    })();
    let unlock = FileExt::unlock(&file);
    result?;
    unlock
}

pub fn record_call(
    conversation_id: &str,
    cwd: &str,
    model: &str,
    usage: &crate::backend::antigravity::AgyUsage,
) {
    let Some(path) = default_path() else {
        tracing::warn!("could not locate home directory for agy usage log");
        return;
    };
    let project = Path::new(cwd)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_owned();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let record = AgyLogRecord {
        ts: Utc::now(),
        call_id: format!(
            "{nanos}-{}-{}",
            std::process::id(),
            CALL_COUNTER.fetch_add(1, Ordering::Relaxed)
        ),
        conversation_id: conversation_id.to_owned(),
        project,
        model: if model.is_empty() {
            "default".into()
        } else {
            model.into()
        },
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        thinking_tokens: usage.thinking_tokens,
        cache_read_tokens: usage.cache_read_tokens,
    };
    if let Err(error) = append_record(&path, &record) {
        tracing::warn!(%error, "failed to append agy usage record");
    }
}

pub fn read(path: &Path, limits: &Limits, range: (DateTime<Utc>, DateTime<Utc>)) -> ReadOutcome {
    let mut out = ReadOutcome::default();
    let metadata = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return out,
        Err(e) => {
            out.skipped += 1;
            out.warnings
                .push(format!("agy: unable to read usage log: {e}"));
            return out;
        }
    };
    if metadata.len() > limits.max_file_bytes {
        out.truncated = true;
        out.warnings
            .push("agy: usage log exceeds per-file size limit".into());
        return out;
    }
    out.files_scanned = 1;
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            out.skipped += 1;
            out.warnings
                .push(format!("agy: unable to open usage log: {e}"));
            return out;
        }
    };
    let started = Instant::now();
    for line in BufReader::new(file).lines() {
        if started.elapsed() > limits.max_duration.to_std().unwrap_or_default() || out.records.len() >= limits.max_records {
            out.truncated = true;
            break;
        }
        let line = match line {
            Ok(l) => l,
            Err(e) => {
                out.skipped += 1;
                out.warnings
                    .push(format!("agy: malformed or partial line: {e}"));
                continue;
            }
        };
        let record: AgyLogRecord = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                out.skipped += 1;
                if out.warnings.len() < 20 {
                    out.warnings
                        .push(format!("agy: malformed or partial line skipped: {e}"));
                }
                continue;
            }
        };
        if record.ts < range.0 || record.ts > range.1 {
            continue;
        }
        out.records.push(UsageRecord {
            ts: record.ts,
            source: Source::Agy,
            model: if record.model.is_empty() {
                "default".into()
            } else {
                record.model
            },
            project: record.project,
            call_id: record.call_id,
            input: record.input_tokens,
            cached: record.cache_read_tokens,
            output: record.output_tokens.saturating_add(record.thinking_tokens),
        });
    }
    if out.truncated {
        out.warnings
            .push("agy: usage log read limit reached".into());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn sample() -> AgyLogRecord {
        AgyLogRecord {
            ts: Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap(),
            call_id: "id".into(),
            conversation_id: "conv".into(),
            project: "proj".into(),
            model: "m".into(),
            input_tokens: 10,
            output_tokens: 20,
            thinking_tokens: 3,
            cache_read_tokens: 4,
        }
    }
    fn range() -> (DateTime<Utc>, DateTime<Utc>) {
        (
            Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 1, 3, 0, 0, 0).unwrap(),
        )
    }

    #[test]
    fn append_read_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("usage/agy.jsonl");
        append_record(&p, &sample()).unwrap();
        let r = read(&p, &Limits::default(), range());
        assert_eq!(r.records.len(), 1);
        assert_eq!(r.records[0].output, 23);
        assert_eq!(r.records[0].cached, 4);
    }
    #[test]
    fn malformed_partial_and_range_are_handled() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("agy.jsonl");
        let mut old = sample();
        old.ts = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let mut data = serde_json::to_vec(&old).unwrap();
        data.extend_from_slice(b"\n{bad\n{\"ts\":");
        fs::write(&p, data).unwrap();
        let r = read(&p, &Limits::default(), range());
        assert_eq!(r.records.len(), 0);
        assert_eq!(r.skipped, 2);
    }
    #[test]
    fn concurrent_appends_are_complete_lines() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("agy.jsonl");
        let mut threads = vec![];
        for _ in 0..4 {
            let p = p.clone();
            threads.push(std::thread::spawn(move || {
                for _ in 0..50 {
                    append_record(&p, &sample()).unwrap();
                }
            }));
        }
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(read(&p, &Limits::default(), range()).records.len(), 200);
    }
}
