use super::{Limits, ReadOutcome, Source, UsageRecord};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

pub fn default_root() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".claude").join("projects"))
}

pub fn read(root: &Path, limits: &Limits, range: (DateTime<Utc>, DateTime<Utc>)) -> ReadOutcome {
    let mut outcome = ReadOutcome::default();
    if !root.exists() {
        return outcome;
    }
    let started = Instant::now();
    let mut files = Vec::new();
    if let Err(error) = collect_jsonl(root, &mut files, range.0, limits) {
        warn(
            &mut outcome,
            format!("Unable to scan Claude usage root: {error}"),
        );
        return outcome;
    }
    if started.elapsed() > limits.max_duration.to_std().unwrap_or_default() {
        outcome.truncated = true;
        warn(&mut outcome, "Claude usage read time limit reached");
    }
    if files.len() > limits.max_files {
        files.truncate(limits.max_files);
        outcome.truncated = true;
        warn(&mut outcome, "Claude usage file limit reached");
    }
    files.sort();
    let mut latest: HashMap<String, UsageRecord> = HashMap::new();
    let mut examined = 0usize;

    for path in files {
        if started.elapsed() > limits.max_duration.to_std().unwrap_or_default() {
            outcome.truncated = true;
            warn(&mut outcome, "Claude usage read time limit reached");
            break;
        }
        if outcome.files_scanned >= limits.max_files {
            outcome.truncated = true;
            warn(&mut outcome, "Claude usage file limit reached");
            break;
        }
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_file() => metadata,
            Ok(_) => continue,
            Err(error) => {
                warn(
                    &mut outcome,
                    format!("Unable to inspect Claude usage file: {error}"),
                );
                continue;
            }
        };
        if metadata.len() > limits.max_file_bytes {
            outcome.files_scanned += 1;
            outcome.skipped += 1;
            warn(
                &mut outcome,
                "Claude usage file exceeds the per-file size limit",
            );
            continue;
        }
        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) => {
                outcome.files_scanned += 1;
                warn(
                    &mut outcome,
                    format!("Unable to read Claude usage file: {error}"),
                );
                continue;
            }
        };
        outcome.files_scanned += 1;
        for line in contents.lines() {
            // Cheap byte check first: most lines (tool output, snapshots) carry no usage.
            if !line.contains("\"usage\"") {
                continue;
            }
            if started.elapsed() > limits.max_duration.to_std().unwrap_or_default() {
                outcome.truncated = true;
                warn(&mut outcome, "Claude usage read time limit reached");
                break;
            }
            examined += 1;
            if examined > limits.max_records {
                outcome.truncated = true;
                warn(&mut outcome, "Claude usage record limit reached");
                break;
            }
            let value: Value = match serde_json::from_str(line) {
                Ok(value) => value,
                Err(_) => {
                    outcome.skipped += 1;
                    warn(&mut outcome, "Malformed Claude usage line");
                    continue;
                }
            };
            let carries_usage = value.get("type").and_then(Value::as_str) == Some("assistant")
                && value.get("message").and_then(|m| m.get("usage")).is_some();
            if !carries_usage {
                continue;
            }
            let Some(ts) = value
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|v| v.with_timezone(&Utc))
            else {
                outcome.skipped += 1;
                warn(
                    &mut outcome,
                    "Claude usage line has a missing or invalid timestamp",
                );
                continue;
            };
            if ts < range.0 || ts > range.1 {
                continue;
            }
            let Some(message) = value.get("message") else {
                continue;
            };
            if value.get("type").and_then(Value::as_str) != Some("assistant")
                || message.get("usage").is_none()
            {
                continue;
            }
            let usage = &message["usage"];
            let message_id = message.get("id").and_then(Value::as_str).unwrap_or("");
            let request_id = value.get("requestId").and_then(Value::as_str).unwrap_or("");
            let call_id = format!("{message_id}{request_id}");
            let mut project = value
                .get("cwd")
                .and_then(Value::as_str)
                .and_then(|cwd| Path::new(cwd).file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_owned();
            if project.is_empty() {
                project = path
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|n| n.to_str())
                    .unwrap_or("unknown")
                    .to_owned();
            }
            let record = UsageRecord {
                ts,
                source: Source::Claude,
                model: message
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned(),
                project,
                call_id: call_id.clone(),
                input: number(&usage["input_tokens"])
                    .saturating_add(number(&usage["cache_creation_input_tokens"])),
                cached: number(&usage["cache_read_input_tokens"]),
                output: number(&usage["output_tokens"]),
            };
            latest.insert(call_id, record);
        }
        if examined > limits.max_records
            || started.elapsed() > limits.max_duration.to_std().unwrap_or_default()
        {
            break;
        }
    }
    outcome.records = latest.into_values().collect();
    outcome
}

fn number(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

fn warn(outcome: &mut ReadOutcome, warning: impl Into<String>) {
    if outcome.warnings.len() < 20 {
        outcome.warnings.push(warning.into());
    }
}

fn collect_jsonl(
    root: &Path,
    files: &mut Vec<PathBuf>,
    floor: DateTime<Utc>,
    limits: &Limits,
) -> std::io::Result<()> {
    for entry in fs::read_dir(root)? {
        if files.len() > limits.max_files {
            return Ok(());
        }
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            collect_jsonl(&path, files, floor, limits)?;
        } else if kind.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            // A file last written before the range start cannot hold in-range records.
            let modified: DateTime<Utc> = entry.metadata()?.modified()?.into();
            if modified >= floor {
                files.push(path);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn reads_fixture_deduplicates_and_filters_range() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/usage/claude");
        let from = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let until = Utc.with_ymd_and_hms(2026, 1, 2, 23, 59, 59).unwrap();
        let result = read(&root, &Limits::default(), (from, until));
        assert_eq!(result.records.len(), 1);
        // Only usage-bearing lines count as skipped; the plain `not-json` line is ignored by the prefilter.
        assert_eq!(result.skipped, 1);
        let record = &result.records[0];
        assert_eq!(
            (record.input, record.cached, record.output, record.total()),
            (8, 7, 6, 21)
        );
        assert_eq!(record.call_id, "msg-1req-1");
        assert_eq!(record.project, "demo");
    }
}
