use super::{Limits, ReadOutcome, Source, UsageRecord};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Instant,
};

pub fn default_roots() -> Vec<PathBuf> {
    dirs::home_dir()
        .map(|home| {
            vec![
                home.join(".codex/sessions"),
                home.join(".codex/archived_sessions"),
            ]
        })
        .unwrap_or_default()
}

pub fn read(
    roots: &[PathBuf],
    limits: &Limits,
    range: (DateTime<Utc>, DateTime<Utc>),
) -> ReadOutcome {
    let start = Instant::now();
    let mut out = ReadOutcome::default();
    let mut files = Vec::new();
    for root in roots {
        collect_files(root, &mut files, range.0, limits, &mut out);
        if out.truncated {
            break;
        }
    }
    files.sort();
    for path in files {
        if out.files_scanned >= limits.max_files
            || start.elapsed() > limits.max_duration.to_std().unwrap_or_default()
            || out.records.len() >= limits.max_records
        {
            out.truncated = true;
            warn(
                &mut out,
                "Codex scan limit reached; results may be incomplete",
            );
            break;
        }
        let compressed = path.extension().is_some_and(|e| e == "zst");
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.len() > limits.max_file_bytes {
            out.skipped += 1;
            warn(
                &mut out,
                format!(
                    "Skipped oversized Codex file {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ),
            );
            continue;
        }
        out.files_scanned += 1;
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(_) => {
                out.skipped += 1;
                warn(
                    &mut out,
                    format!(
                        "Could not read Codex file {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    ),
                );
                continue;
            }
        };
        let data = if compressed {
            let mut decoder = match zstd::stream::read::Decoder::new(bytes.as_slice()) {
                Ok(d) => d,
                Err(_) => {
                    out.skipped += 1;
                    warn(
                        &mut out,
                        format!(
                            "Could not decompress Codex file {}",
                            path.file_name().unwrap_or_default().to_string_lossy()
                        ),
                    );
                    continue;
                }
            };
            let mut decoded = Vec::new();
            let mut take = (&mut decoder).take(limits.max_file_bytes.saturating_add(1));
            if take.read_to_end(&mut decoded).is_err()
                || decoded.len() as u64 > limits.max_file_bytes
            {
                out.skipped += 1;
                warn(
                    &mut out,
                    format!(
                        "Codex file exceeded decompressed size limit or was invalid: {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    ),
                );
                continue;
            }
            decoded
        } else {
            bytes
        };
        parse_file(&data, &path, limits, &range, &start, &mut out);
    }
    out
}

fn collect_files(root: &Path, files: &mut Vec<PathBuf>, floor: DateTime<Utc>, limits: &Limits, out: &mut ReadOutcome) {
    let Ok(meta) = fs::symlink_metadata(root) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    if meta.is_file() {
        if is_log(root) {
            files.push(root.to_path_buf());
        }
        return;
    }
    if !meta.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(m) = fs::symlink_metadata(&path) else {
            continue;
        };
        if m.file_type().is_symlink() {
            continue;
        }
        if m.is_dir() {
            collect_files(&path, files, floor, limits, out);
        } else if m.is_file() && is_log(&path) && m.modified().map(|t| DateTime::<Utc>::from(t) >= floor).unwrap_or(true) {
            files.push(path);
        }
        if files.len() >= limits.max_files {
            out.truncated = true;
            warn(
                out,
                "Codex file limit reached; results may be incomplete",
            );
            return;
        }
    }
}
fn is_log(path: &Path) -> bool {
    let n = path.file_name().unwrap_or_default().to_string_lossy();
    n.ends_with(".jsonl") || n.ends_with(".jsonl.zst")
}

fn parse_file(
    data: &[u8],
    path: &Path,
    limits: &Limits,
    range: &(DateTime<Utc>, DateTime<Utc>),
    start: &Instant,
    out: &mut ReadOutcome,
) {
    let text = String::from_utf8_lossy(data);
    let mut previous: Option<(u64, u64, u64)> = None;
    let mut model: Option<String> = None;
    let mut cwd: Option<String> = None;
    for (idx, line) in text.lines().enumerate() {
        // Cheap byte check first: keep only usage snapshots and the model/cwd context lines.
        if !(line.contains("total_token_usage") || line.contains("\"model\"") || line.contains("\"cwd\"")) {
            continue;
        }
        if start.elapsed() > limits.max_duration.to_std().unwrap_or_default() || out.records.len() >= limits.max_records {
            out.truncated = true;
            warn(
                out,
                "Codex record or time limit reached; results may be incomplete",
            );
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            out.skipped += 1;
            warn(
                out,
                format!(
                    "Malformed Codex record in {} at line {}",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    idx + 1
                ),
            );
            continue;
        };
        let payload = &v["payload"];
        let typ = v["type"].as_str().unwrap_or("");
        if typ == "session_meta" || payload["type"].as_str() == Some("session_meta") {
            if let Some(s) = payload["cwd"].as_str() {
                cwd = Some(s.into());
            }
            if let Some(s) = payload["model"].as_str() {
                model = Some(s.into());
            }
        }
        if let Some(s) = payload["model"].as_str() {
            model = Some(s.into());
        }
        if typ != "event_msg" && payload["type"].as_str() != Some("event_msg") {
            continue;
        }
        let info = &payload["info"];
        let snapshot = info
            .get("total_token_usage")
            .or_else(|| payload.get("total_token_usage"));
        let Some(snapshot) = snapshot else { continue };
        let get = |k: &str| snapshot[k].as_u64().unwrap_or(0);
        let now = (
            get("input_tokens"),
            get("cached_input_tokens"),
            get("output_tokens"),
        );
        let ts = v["timestamp"]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc));
        let Some(ts) = ts else {
            out.skipped += 1;
            warn(
                out,
                format!(
                    "Missing or invalid Codex timestamp in {} at line {}",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    idx + 1
                ),
            );
            previous = Some(now);
            continue;
        };
        let delta = match previous {
            None => now,
            Some(old) if now.0 < old.0 || now.1 < old.1 || now.2 < old.2 => now,
            Some(old) => (now.0 - old.0, now.1 - old.1, now.2 - old.2),
        };
        previous = Some(now);
        if ts < range.0 || ts > range.1 {
            continue;
        }
        let input = delta.0.saturating_sub(delta.1);
        if input == 0 && delta.1 == 0 && delta.2 == 0 {
            continue;
        }
        out.records.push(UsageRecord {
            ts,
            source: Source::Codex,
            model: model.clone().unwrap_or_else(|| "unknown".into()),
            project: cwd
                .as_deref()
                .and_then(|p| Path::new(p).file_name())
                .map(|p| p.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".into()),
            call_id: format!(
                "{}:{}",
                path.file_name().unwrap_or_default().to_string_lossy(),
                idx + 1
            ),
            input,
            cached: delta.1,
            output: delta.2,
        });
    }
}
fn warn(out: &mut ReadOutcome, warning: impl Into<String>) {
    if out.warnings.len() < 19 {
        out.warnings.push(warning.into());
    } else if out.warnings.len() == 19 {
        out.warnings.push("1 more warning suppressed".into());
    } else if let Some(last) = out.warnings.last_mut() {
        let count = last
            .split_whitespace()
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0)
            + 1;
        *last = format!("{count} more warnings suppressed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::io::Write;
    fn limits() -> Limits {
        Limits {
            max_files: 100,
            max_file_bytes: 1024 * 1024,
            max_records: 100,
            max_duration: chrono::Duration::seconds(5),
        }
    }
    fn range() -> (DateTime<Utc>, DateTime<Utc>) {
        (
            Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0).unwrap(),
        )
    }
    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/usage/codex")
    }
    #[test]
    fn reads_deltas_reset_and_skips_malformed() {
        let out = read(&[fixture()], &limits(), range());
        assert_eq!(out.records.len(), 3);
        assert_eq!(
            (
                out.records[0].input,
                out.records[0].cached,
                out.records[0].output
            ),
            (80, 20, 10)
        );
        assert_eq!(
            (
                out.records[1].input,
                out.records[1].cached,
                out.records[1].output
            ),
            (20, 5, 5)
        );
        assert_eq!(
            (
                out.records[2].input,
                out.records[2].cached,
                out.records[2].output
            ),
            (1, 2, 1)
        );
        // The plain `not json` line carries no usage or context key, so the prefilter ignores it.
        assert_eq!(out.skipped, 0);
    }
    #[test]
    fn reads_zstd_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("compressed.jsonl.zst");
        let raw=b"{\"timestamp\":\"2026-01-01T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"info\":{\"total_token_usage\":{\"input_tokens\":8,\"cached_input_tokens\":3,\"output_tokens\":2}}}}\n";
        let file = fs::File::create(&path).unwrap();
        let mut enc = zstd::Encoder::new(file, 1).unwrap();
        enc.write_all(raw).unwrap();
        enc.finish().unwrap();
        let out = read(&[dir.path().to_path_buf()], &limits(), range());
        assert_eq!(out.records.len(), 1);
        assert_eq!(out.records[0].input, 5);
    }
}
