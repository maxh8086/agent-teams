//! Token usage reading and reporting shared types.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use serde::Serialize;
use std::collections::BTreeMap;

pub mod agy;
pub mod claude;
pub mod codex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Claude,
    Codex,
    Agy,
}

impl Source {
    pub const ALL: [Source; 3] = [Source::Claude, Source::Codex, Source::Agy];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "agy" => Ok(Self::Agy),
            _ => Err(format!("unknown source: {value}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    Day,
    Model,
    Source,
    Project,
}
impl GroupBy {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "day" => Ok(Self::Day),
            "model" => Ok(Self::Model),
            "source" => Ok(Self::Source),
            "project" => Ok(Self::Project),
            _ => Err(format!("unknown group_by: {value}")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct UsageRecord {
    pub ts: DateTime<Utc>,
    pub source: Source,
    pub model: String,
    pub project: String,
    pub call_id: String,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
}
impl UsageRecord {
    pub fn total(&self) -> u64 {
        self.input
            .saturating_add(self.cached)
            .saturating_add(self.output)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub max_records: usize,
    pub max_duration: Duration,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_files: 10_000,
            max_file_bytes: 256 * 1024 * 1024,
            max_records: 5_000_000,
            max_duration: Duration::seconds(30),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReadOutcome {
    pub records: Vec<UsageRecord>,
    pub files_scanned: usize,
    pub skipped: usize,
    pub warnings: Vec<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct Query {
    pub since: NaiveDate,
    pub until: NaiveDate,
    pub sources: Vec<Source>,
    pub group_by: GroupBy,
    pub include_paths: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageTotals {
    pub calls: u64,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub total: u64,
}
impl UsageTotals {
    fn add_record(&mut self, record: &UsageRecord) {
        self.calls += 1;
        self.input += record.input;
        self.cached += record.cached;
        self.output += record.output;
        self.total += record.total();
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Group {
    pub key: String,
    pub calls: u64,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub total: u64,
}
#[derive(Debug, Clone, Serialize)]
pub struct SourceCoverage {
    pub status: String,
    pub files_scanned: usize,
    pub records: usize,
    pub skipped: usize,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct Coverage {
    pub sources: BTreeMap<String, SourceCoverage>,
    pub truncated: bool,
}
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub coverage: Coverage,
    pub range: Range,
    pub totals: UsageTotals,
    pub groups: Vec<Group>,
    pub warnings: Vec<String>,
}
#[derive(Debug, Clone, Serialize)]
pub struct Range {
    pub since: String,
    pub until: String,
}

/// Parse optional YYYY-MM-DD boundaries and return inclusive UTC instants.
pub fn parse_range(
    since: Option<&str>,
    until: Option<&str>,
) -> Result<(DateTime<Utc>, DateTime<Utc>), String> {
    let today = Utc::now().date_naive();
    let default_since = today - Duration::days(29);
    let start_date = parse_date(since.unwrap_or(""), default_since)?;
    let end_date = parse_date(until.unwrap_or(""), today)?;
    if start_date > end_date {
        return Err("since must be on or before until".into());
    }
    let start = Utc.from_utc_datetime(&start_date.and_hms_opt(0, 0, 0).expect("valid midnight"));
    let end = Utc.from_utc_datetime(
        &end_date
            .and_hms_milli_opt(23, 59, 59, 999)
            .expect("valid end of day"),
    );
    Ok((start, end))
}
fn parse_date(value: &str, default: NaiveDate) -> Result<NaiveDate, String> {
    if value.is_empty() {
        return Ok(default);
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| format!("invalid date: {value}"))
}

pub fn aggregate(records: &[UsageRecord], group_by: GroupBy) -> (UsageTotals, Vec<Group>) {
    let mut totals = UsageTotals {
        calls: 0,
        input: 0,
        cached: 0,
        output: 0,
        total: 0,
    };
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    for record in records {
        totals.add_record(record);
        let key = match group_by {
            GroupBy::Day => record.ts.format("%Y-%m-%d").to_string(),
            GroupBy::Model => record.model.clone(),
            GroupBy::Source => record.source.as_str().into(),
            GroupBy::Project => record.project.clone(),
        };
        let group = groups.entry(key.clone()).or_insert(Group {
            key,
            calls: 0,
            input: 0,
            cached: 0,
            output: 0,
            total: 0,
        });
        group.calls += 1;
        group.input += record.input;
        group.cached += record.cached;
        group.output += record.output;
        group.total += record.total();
    }
    (totals, groups.into_values().collect())
}

pub fn build_report(
    outcomes: Vec<(Source, ReadOutcome)>,
    range: (DateTime<Utc>, DateTime<Utc>),
    since_str: String,
    until_str: String,
    group_by: GroupBy,
    _include_paths: bool,
) -> Report {
    let mut coverage = Coverage::default();
    let mut records = Vec::new();
    let mut all_warnings = Vec::new();
    for (source, outcome) in outcomes {
        let status = if outcome.truncated {
            "truncated"
        } else if outcome.files_scanned == 0 && outcome.records.is_empty() {
            "no_data"
        } else {
            "ok"
        };
        coverage.truncated |= outcome.truncated;
        coverage.sources.insert(source.as_str().to_string(), SourceCoverage {
            status: status.into(),
            files_scanned: outcome.files_scanned,
            records: outcome.records.len(),
            skipped: outcome.skipped,
        });
        all_warnings.extend(outcome.warnings.into_iter().map(|w| format!("{}: {w}", source.as_str())));
        records.extend(outcome.records);
    }
    for source in Source::ALL {
        coverage.sources.entry(source.as_str().to_string()).or_insert(SourceCoverage {
            status: "no_data".into(), files_scanned: 0, records: 0, skipped: 0,
        });
    }
    let warnings = if all_warnings.len() > 20 {
        let suppressed = all_warnings.len() - 20;
        all_warnings.truncate(20);
        all_warnings.push(format!("{suppressed} more warnings suppressed"));
        all_warnings
    } else { all_warnings };
    let (totals, groups) = aggregate(&records, group_by);
    let _ = range;
    Report { coverage, range: Range { since: since_str, until: until_str }, totals, groups, warnings }
}

pub fn render_json(report: &Report) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(report)
}
pub fn render_markdown(report: &Report) -> String {
    let mut out = format!(
        "**{} calls · {} input · {} cached · {} output · {} total**\n\n",
        report.totals.calls,
        report.totals.input,
        report.totals.cached,
        report.totals.output,
        report.totals.total
    );
    out.push_str(
        "| Source | Status | Files scanned | Records | Skipped |\n|---|---:|---:|---:|---:|\n",
    );
    for (source, coverage) in &report.coverage.sources {
        out.push_str(&format!(
            "| {source} | {} | {} | {} | {} |\n",
            coverage.status, coverage.files_scanned, coverage.records, coverage.skipped
        ));
    }
    out.push_str(
        "\n| Key | Calls | Input | Cached | Output | Total |\n|---|---:|---:|---:|---:|---:|\n",
    );
    for group in &report.groups {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |\n",
            group.key, group.calls, group.input, group.cached, group.output, group.total
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn record(
        day: &str,
        source: Source,
        model: &str,
        project: &str,
        input: u64,
        cached: u64,
        output: u64,
    ) -> UsageRecord {
        UsageRecord {
            ts: DateTime::parse_from_rfc3339(&format!("{day}T12:00:00Z"))
                .unwrap()
                .with_timezone(&Utc),
            source,
            model: model.into(),
            project: project.into(),
            call_id: "c".into(),
            input,
            cached,
            output,
        }
    }
    #[test]
    fn parse_range_inclusive_bounds() {
        let (s, e) = parse_range(Some("2026-01-02"), Some("2026-01-03")).unwrap();
        assert_eq!(s.to_rfc3339(), "2026-01-02T00:00:00+00:00");
        assert_eq!(e.to_rfc3339(), "2026-01-03T23:59:59.999+00:00");
    }
    #[test]
    fn parse_range_default_and_order() {
        let (s, e) = parse_range(None, None).unwrap();
        assert_eq!((e - s).num_days(), 29);
        assert!(parse_range(Some("2026-02-02"), Some("2026-02-01")).is_err());
    }
    #[test]
    fn total_formula() {
        assert_eq!(
            record("2026-01-01", Source::Agy, "m", "p", 2, 3, 4).total(),
            9
        );
    }
    #[test]
    fn aggregate_totals_and_all_groupings() {
        let rows = vec![
            record("2026-01-02", Source::Claude, "m1", "p1", 1, 2, 3),
            record("2026-01-01", Source::Codex, "m2", "p2", 4, 5, 6),
            record("2026-01-02", Source::Claude, "m1", "p1", 7, 8, 9),
        ];
        let (t, _) = aggregate(&rows, GroupBy::Day);
        assert_eq!(
            (t.calls, t.input, t.cached, t.output, t.total),
            (3, 12, 15, 18, 45)
        );
        for by in [
            GroupBy::Day,
            GroupBy::Model,
            GroupBy::Source,
            GroupBy::Project,
        ] {
            let (_, g) = aggregate(&rows, by);
            assert!(g.windows(2).all(|w| w[0].key <= w[1].key));
            assert_eq!(g.iter().map(|x| x.calls).sum::<u64>(), 3);
        }
    }
    #[test]
    fn renderers_include_contract_sections() {
        let report = Report {
            coverage: Coverage::default(),
            range: Range {
                since: "2026-01-01".into(),
                until: "2026-01-02".into(),
            },
            totals: UsageTotals {
                calls: 0,
                input: 0,
                cached: 0,
                output: 0,
                total: 0,
            },
            groups: vec![],
            warnings: vec![],
        };
        let json = render_json(&report).unwrap();
        for key in ["coverage", "range", "totals", "groups", "warnings"] {
            assert!(json.contains(&format!("\"{key}\"")));
        }
        assert!(
            render_markdown(&report).contains("| Key | Calls | Input | Cached | Output | Total |")
        );
    }

    #[test]
    fn build_report_fills_no_data_for_all_sources() {
        let (start, end) = parse_range(Some("2026-01-01"), Some("2026-01-02")).unwrap();
        let report = build_report(vec![], (start, end), "2026-01-01".into(), "2026-01-02".into(), GroupBy::Day, false);
        assert!(Source::ALL.iter().all(|s| report.coverage.sources[s.as_str()].status == "no_data"));
    }

    #[test]
    fn build_report_aggregates_records_and_prefixes_warnings() {
        let (start, end) = parse_range(Some("2026-01-01"), Some("2026-01-02")).unwrap();
        let outcome = ReadOutcome {
            records: vec![record("2026-01-01", Source::Claude, "m", "p", 2, 3, 4)],
            files_scanned: 1, warnings: vec!["bad row".into()], ..ReadOutcome::default()
        };
        let report = build_report(vec![(Source::Claude, outcome)], (start, end), "2026-01-01".into(), "2026-01-02".into(), GroupBy::Source, false);
        assert_eq!((report.totals.calls, report.totals.total), (1, 9));
        assert_eq!(report.warnings, vec!["claude: bad row"]);
    }
}
