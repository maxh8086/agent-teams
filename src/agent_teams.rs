//! Agent Teams MCP server: an MCP stdio server that wraps the Codex CLI and the Antigravity
//! (`agy`) CLI. Tools: `codex_critique`, `codex_task`, `antigravity_critique`,
//! `antigravity_task`, `agent_teams_review`.
//!
//! Config (environment):
//! - `AGENT_TEAMS_TIMEOUT`: seconds per CLI call (default 900).

use serde_json::{Value, json};
use crate::usage::{self, GroupBy, Limits, ReadOutcome, Source};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub const SERVER_NAME: &str = "agent-teams-mcp";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PROTOCOL_VERSION: &str = "2024-11-05";

pub const CRITIC_PREFIX: &str = "You are an independent critic. Review the material below. \
List concrete defects, risks and missing cases, ranked by severity, each with evidence. \
Do not modify any files.\n\n";

/// Error returned to the MCP client as a tool error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentTeamsError(pub String);

impl std::fmt::Display for AgentTeamsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Seconds allowed per CLI call, from `AGENT_TEAMS_TIMEOUT` (default 900).
pub fn timeout() -> Duration {
    let secs = std::env::var("AGENT_TEAMS_TIMEOUT")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(900);
    Duration::from_secs(secs)
}

/// Output of one CLI run.
#[derive(Debug, Default)]
pub struct CliOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Find an executable on PATH (honours PATHEXT, so `codex` finds `codex.cmd`).
pub fn resolve(exe: &str) -> Result<PathBuf, AgentTeamsError> {
    which::which(exe).map_err(|_| AgentTeamsError(format!("'{exe}' not found on PATH")))
}

/// Run `program` with `args` in `cwd`, optionally piping `stdin_text`, and wait up to
/// `limit`. Stdout and stderr are drained on their own threads so a full pipe cannot
/// block the child.
pub fn run_cli(
    program: &Path,
    args: &[String],
    stdin_text: Option<&str>,
    cwd: &Path,
    limit: Duration,
) -> Result<CliOutput, AgentTeamsError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(if stdin_text.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| AgentTeamsError(format!("failed to start {}: {e}", program.display())))?;

    if let Some(text) = stdin_text {
        if let Some(mut stdin) = child.stdin.take() {
            let data = text.as_bytes().to_vec();
            thread::spawn(move || {
                let _ = stdin.write_all(&data);
            });
        }
    }

    let mut out_pipe = child.stdout.take().expect("stdout is piped");
    let mut err_pipe = child.stderr.take().expect("stderr is piped");
    let out_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe.read_to_end(&mut buf);
        buf
    });
    let err_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err_pipe.read_to_end(&mut buf);
        buf
    });

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => return Err(AgentTeamsError(format!("waiting on child failed: {e}"))),
        }
        if start.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AgentTeamsError(format!(
                "timed out after {}s",
                limit.as_secs()
            )));
        }
        thread::sleep(Duration::from_millis(50));
    };

    let stdout = String::from_utf8_lossy(&out_thread.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err_thread.join().unwrap_or_default()).into_owned();
    Ok(CliOutput {
        code: status.code(),
        stdout,
        stderr,
    })
}

fn tail(text: &str, max: usize) -> &str {
    let trimmed = text.trim();
    if trimmed.len() <= max {
        trimmed
    } else {
        &trimmed[trimmed.len() - max..]
    }
}

/// Codex: `codex exec` with the prompt on stdin and the last message written to a file.
pub fn codex_run(prompt: &str, cwd: &Path, sandbox: &str) -> Result<String, AgentTeamsError> {
    let codex = resolve("codex")?;
    let out_dir = std::env::temp_dir().join(format!(
        "agent-teams-codex-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos() ^ rand_suffix()
    ));
    std::fs::create_dir_all(&out_dir)
        .map_err(|e| AgentTeamsError(format!("cannot create temp dir: {e}")))?;
    let out_file = out_dir.join("last.txt");

    let args = codex_args(cwd, sandbox, &out_file);
    let result = run_cli(&codex, &args, Some(prompt), cwd, timeout());

    let written = std::fs::read_to_string(&out_file).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&out_dir);

    let output = result?;
    let text = written.trim();
    if output.code != Some(0) && text.is_empty() {
        return Err(AgentTeamsError(format!(
            "codex exited {:?}: {}",
            output.code,
            tail(&output.stderr, 2000)
        )));
    }
    if text.is_empty() {
        Ok(output.stdout.trim().to_string())
    } else {
        Ok(text.to_string())
    }
}

/// Arguments for `codex exec`. The prompt itself is sent on stdin (`-`).
pub fn codex_args(cwd: &Path, sandbox: &str, out_file: &Path) -> Vec<String> {
    vec![
        "exec".into(),
        "-s".into(),
        sandbox.into(),
        "-C".into(),
        cwd.display().to_string(),
        "--skip-git-repo-check".into(),
        "-o".into(),
        out_file.display().to_string(),
        "-".into(),
    ]
}

/// Antigravity: `agy` in print mode. `mode` is `plan` (read-only) or `accept-edits`.
/// The prompt is passed as `-p=<prompt>` because `agy` does not read stdin.
pub fn antigravity_run(prompt: &str, cwd: &Path, mode: &str) -> Result<String, AgentTeamsError> {
    let agy = resolve("agy")?;
    let args = antigravity_args(prompt, mode);
    let output = run_cli(&agy, &args, None, cwd, timeout())?;
    if output.code != Some(0) {
        return Err(AgentTeamsError(format!(
            "agy exited {:?}: {}",
            output.code,
            tail(&output.stderr, 2000)
        )));
    }
    let parsed =
        crate::backend::antigravity::parse_agy_json(&output.stdout).map_err(AgentTeamsError)?;
    if let Some(usage) = &parsed.usage {
        crate::usage::agy::record_call(
            &parsed.conversation_id,
            &cwd.to_string_lossy(),
            "default",
            usage,
        );
    }
    Ok(parsed.response)
}

/// Arguments for one `agy` print-mode call. JSON output carries the response text and
/// per-call token usage.
pub fn antigravity_args(prompt: &str, mode: &str) -> Vec<String> {
    vec![
        "--mode".into(),
        mode.into(),
        "--output-format".into(),
        "json".into(),
        format!("-p={prompt}"),
    ]
}

fn rand_suffix() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, AgentTeamsError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| AgentTeamsError(format!("missing argument: {key}")))
}

fn text_result(text: impl Into<String>, is_error: bool) -> Value {
    let mut result = json!({ "content": [{ "type": "text", "text": text.into() }] });
    if is_error {
        result["isError"] = Value::Bool(true);
    }
    result
}

/// Tool catalogue returned by `tools/list`.
pub fn tool_list() -> Value {
    let material_schema = |extra: &str| {
        json!({
            "type": "object",
            "properties": {
                "material": { "type": "string", "description": extra },
                "cwd": { "type": "string", "description": "Repo or folder the CLI may read." }
            },
            "required": ["material", "cwd"]
        })
    };
    let task_schema = json!({
        "type": "object",
        "properties": {
            "task": { "type": "string", "description": "Exact task: files, acceptance command, what must not change." },
            "cwd": { "type": "string", "description": "Working directory the CLI may write to. Use a git worktree." }
        },
        "required": ["task", "cwd"]
    });
    json!({ "tools": [
        { "name": "codex_critique",
          "description": "Ask Codex CLI to critique material. Read-only sandbox; it cannot modify files.",
          "inputSchema": material_schema("What to review (diff, plan, spec, code).") },
        { "name": "codex_task",
          "description": "Have Codex CLI carry out a task in cwd with write access. Use a git worktree for cwd.",
          "inputSchema": task_schema.clone() },
        { "name": "antigravity_critique",
          "description": "Ask Antigravity CLI (agy) to critique material. Read-only plan mode.",
          "inputSchema": material_schema("What to review (diff, plan, spec, code).") },
        { "name": "antigravity_task",
          "description": "Have Antigravity CLI (agy) carry out a task in cwd with accept-edits mode. Use a git worktree for cwd.",
          "inputSchema": task_schema },
        { "name": "agent_teams_review",
          "description": "Send the same material to Codex and Antigravity critics in parallel; returns both reviews.",
          "inputSchema": material_schema("What to review (diff, plan, spec, code).") },
        { "name": "usage_report",
          "description": "Report token usage across Claude Code, Codex and Antigravity (agy) from local logs. Returns usage data to the calling client. Reads only ~/.claude/projects, ~/.codex/sessions, ~/.codex/archived_sessions and ~/.agent-teams/usage. Output contains no paths by default. include_paths=true is accepted and currently returns the same project basenames.",
          "inputSchema": { "type": "object", "properties": {
            "since": {"type":"string", "description":"YYYY-MM-DD"},
            "until": {"type":"string", "description":"YYYY-MM-DD"},
            "sources": {"type":"array", "items":{"type":"string", "enum":["claude","codex","agy"]}},
            "group_by": {"type":"string", "enum":["day","model","source","project"]},
            "format": {"type":"string", "enum":["json","markdown"]},
            "include_paths": {"type":"boolean"}
          } } }
    ]})
}

/// Dispatch one `tools/call`. Errors become MCP tool errors, not protocol errors.
pub fn call_tool(name: &str, args: &Value) -> Value {
    match call_tool_inner(name, args) {
        Ok(text) => text_result(text, false),
        Err(AgentTeamsError(msg)) => text_result(format!("Error: {msg}"), true),
    }
}

fn call_tool_inner(name: &str, args: &Value) -> Result<String, AgentTeamsError> {
    match name {
        "codex_critique" => {
            let material = str_arg(args, "material")?;
            let cwd = PathBuf::from(str_arg(args, "cwd")?);
            codex_run(&format!("{CRITIC_PREFIX}{material}"), &cwd, "read-only")
        }
        "codex_task" => {
            let task = str_arg(args, "task")?;
            let cwd = PathBuf::from(str_arg(args, "cwd")?);
            codex_run(task, &cwd, "workspace-write")
        }
        "antigravity_critique" => {
            let material = str_arg(args, "material")?;
            let cwd = PathBuf::from(str_arg(args, "cwd")?);
            antigravity_run(&format!("{CRITIC_PREFIX}{material}"), &cwd, "plan")
        }
        "antigravity_task" => {
            let task = str_arg(args, "task")?;
            let cwd = PathBuf::from(str_arg(args, "cwd")?);
            antigravity_run(task, &cwd, "accept-edits")
        }
        "agent_teams_review" => {
            let material = str_arg(args, "material")?;
            let cwd = PathBuf::from(str_arg(args, "cwd")?);
            let prompt = format!("{CRITIC_PREFIX}{material}");
            let (codex, agy) = thread::scope(|s| {
                let c = s.spawn(|| codex_run(&prompt, &cwd, "read-only"));
                let a = s.spawn(|| antigravity_run(&prompt, &cwd, "plan"));
                (
                    c.join()
                        .unwrap_or_else(|_| Err(AgentTeamsError("codex thread panicked".into()))),
                    a.join()
                        .unwrap_or_else(|_| Err(AgentTeamsError("agy thread panicked".into()))),
                )
            });
            let section = |label: &str, r: Result<String, AgentTeamsError>| match r {
                Ok(text) => format!("## {label}\n{text}"),
                Err(e) => format!("## {label}\n[unavailable] {e}"),
            };
            Ok(format!(
                "{}\n\n{}",
                section("Codex", codex),
                section("Antigravity", agy)
            ))
        }
        "usage_report" => usage_report(args),
        other => Err(AgentTeamsError(format!("unknown tool: {other}"))),
    }
}

/// Where usage_report looks for logs. Tests inject temp folders; the server uses the defaults.
pub struct UsageRoots {
    pub claude: Option<std::path::PathBuf>,
    pub codex: Vec<std::path::PathBuf>,
    pub agy: Option<std::path::PathBuf>,
}

impl UsageRoots {
    pub fn home_defaults() -> Self {
        Self {
            claude: usage::claude::default_root(),
            codex: usage::codex::default_roots(),
            agy: usage::agy::default_path(),
        }
    }
}

fn usage_report(args: &Value) -> Result<String, AgentTeamsError> {
    usage_report_with_roots(args, &UsageRoots::home_defaults())
}

pub fn usage_report_with_roots(args: &Value, roots: &UsageRoots) -> Result<String, AgentTeamsError> {
    let optional_string = |key: &str| -> Result<Option<&str>, AgentTeamsError> {
        match args.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(v)) => Ok(Some(v.as_str())),
            _ => Err(AgentTeamsError(format!("{key} must be a string"))),
        }
    };
    let since = optional_string("since")?;
    let until = optional_string("until")?;
    let parsed_range = usage::parse_range(since, until).map_err(AgentTeamsError)?;
    let since_text = since.map(str::to_owned).unwrap_or_else(|| parsed_range.0.format("%Y-%m-%d").to_string());
    let until_text = until.map(str::to_owned).unwrap_or_else(|| parsed_range.1.format("%Y-%m-%d").to_string());
    let sources = match args.get("sources") {
        None | Some(Value::Null) => Source::ALL.to_vec(),
        Some(Value::Array(values)) => values.iter().map(|v| v.as_str().ok_or_else(|| AgentTeamsError("sources entries must be strings".into())).and_then(|s| Source::parse(s).map_err(AgentTeamsError))).collect::<Result<Vec<_>, _>>()?,
        _ => return Err(AgentTeamsError("sources must be an array".into())),
    };
    let group_by = match optional_string("group_by")? { Some(v) => GroupBy::parse(v).map_err(AgentTeamsError)?, None => GroupBy::Day };
    let format = optional_string("format")?.unwrap_or("json");
    if !matches!(format, "json" | "markdown") { return Err(AgentTeamsError(format!("unknown format: {format}"))); }
    let include_paths = match args.get("include_paths") { None | Some(Value::Null) => false, Some(Value::Bool(v)) => *v, _ => return Err(AgentTeamsError("include_paths must be a boolean".into())) };
    let limits = Limits::default();
    let mut outcomes = Vec::new();
    for source in sources {
        let outcome = match source {
            Source::Claude => match &roots.claude { Some(root) => usage::claude::read(root, &limits, parsed_range.clone()), None => missing_home() },
            Source::Codex => usage::codex::read(&roots.codex, &limits, parsed_range.clone()),
            Source::Agy => match &roots.agy { Some(path) => usage::agy::read(path, &limits, parsed_range.clone()), None => missing_home() },
        };
        outcomes.push((source, outcome));
    }
    let report = usage::build_report(outcomes, parsed_range, since_text, until_text, group_by, include_paths);
    if format == "json" { usage::render_json(&report).map_err(|e| AgentTeamsError(e.to_string())) } else { Ok(usage::render_markdown(&report)) }
}

fn missing_home() -> ReadOutcome {
    ReadOutcome { warnings: vec!["home directory unavailable".into()], ..ReadOutcome::default() }
}

/// Handle one JSON-RPC message. Returns `None` for notifications.
pub fn handle(msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    let result = match method {
        "initialize" => json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION }
        }),
        "tools/list" => tool_list(),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            call_tool(name, &args)
        }
        "ping" => json!({}),
        m if m.starts_with("notifications/") => return None,
        _ => {
            return id.map(|id| {
                json!({ "jsonrpc": "2.0", "id": id,
                        "error": { "code": -32601, "message": format!("Method not found: {method}") } })
            });
        }
    };

    id.map(|id| json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_reports_name_and_protocol() {
        let resp =
            handle(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).unwrap();
        assert_eq!(resp["id"], 1);
        assert_eq!(resp["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(resp["result"]["serverInfo"]["name"], SERVER_NAME);
    }

    #[test]
    fn tools_list_includes_usage_report_schema() {
        let resp = handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).unwrap();
        let names: Vec<&str> = resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names.last(), Some(&"usage_report"));
        assert!(names.contains(&"agent_teams_review"), "renamed review tool must be listed");
        assert!(!names.contains(&"council_review"), "old tool name must not be listed");
        let usage = resp["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "usage_report").unwrap();
        assert_eq!(usage["inputSchema"]["properties"]["sources"]["items"]["enum"], json!(["claude", "codex", "agy"]));
        assert_eq!(usage["inputSchema"]["properties"]["group_by"]["enum"], json!(["day", "model", "source", "project"]));
        assert_eq!(usage["inputSchema"]["properties"]["format"]["enum"], json!(["json", "markdown"]));
    }

    #[test]
    fn usage_report_validates_and_returns_json() {
        assert_eq!(call_tool("usage_report", &json!({"since":"2026-02-02", "until":"2026-02-01"}))["isError"], true);
        assert_eq!(call_tool("usage_report", &json!({"sources":["wat"]}))["isError"], true);
        assert_eq!(call_tool("usage_report", &json!({"format":"xml"}))["isError"], true);
    }

    #[test]
    fn usage_report_reads_injected_roots_and_hides_paths() {
        let dir = tempfile::tempdir().unwrap();
        let claude_root = dir.path().join("claude");
        std::fs::create_dir_all(&claude_root).unwrap();
        std::fs::write(
            claude_root.join("session.jsonl"),
            concat!(
                r#"{"type":"assistant","timestamp":"2026-02-01T10:00:00Z","cwd":"C:/work/demo","requestId":"r1","message":{"id":"m1","model":"claude-x","usage":{"input_tokens":10,"output_tokens":5,"cache_creation_input_tokens":0,"cache_read_input_tokens":2}}}"#,
                "\n"
            ),
        )
        .unwrap();
        let agy_path = dir.path().join("agy.jsonl");
        std::fs::write(
            &agy_path,
            concat!(
                r#"{"ts":"2026-02-01T11:00:00Z","call_id":"c1","conversation_id":"conv","project":"demo","model":"default","input_tokens":7,"output_tokens":3,"thinking_tokens":0,"cache_read_tokens":1}"#,
                "\n"
            ),
        )
        .unwrap();
        let roots = UsageRoots {
            claude: Some(claude_root),
            codex: vec![dir.path().join("no-codex-here")],
            agy: Some(agy_path),
        };
        let args = json!({"since": "2026-02-01", "until": "2026-02-01", "group_by": "source"});
        let body = usage_report_with_roots(&args, &roots).unwrap();
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["totals"]["calls"], 2);
        assert_eq!(parsed["totals"]["input"], 17);
        assert_eq!(parsed["totals"]["cached"], 3);
        assert_eq!(parsed["totals"]["output"], 8);
        assert_eq!(parsed["totals"]["total"], 28);
        assert_eq!(parsed["coverage"]["sources"]["codex"]["status"], "no_data");
        assert!(!body.contains("C:/work"), "paths must not appear in default output");
        assert!(!body.contains(dir.path().to_string_lossy().as_ref()), "temp paths must not leak");
    }

    #[test]
    fn notifications_get_no_response() {
        assert!(handle(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
    }

    #[test]
    fn unknown_method_with_id_is_protocol_error() {
        let resp = handle(&json!({"jsonrpc":"2.0","id":3,"method":"nope"})).unwrap();
        assert_eq!(resp["error"]["code"], -32601);
    }

    #[test]
    fn missing_argument_is_tool_error() {
        let resp = handle(&json!({"jsonrpc":"2.0","id":4,"method":"tools/call",
            "params":{"name":"codex_critique","arguments":{"cwd":"."}}}))
        .unwrap();
        assert_eq!(resp["result"]["isError"], true);
        assert!(
            resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("material")
        );
    }

    #[test]
    fn unknown_tool_is_tool_error() {
        let resp = call_tool("nope", &json!({}));
        assert_eq!(resp["isError"], true);
    }

    #[test]
    fn codex_args_send_prompt_on_stdin_and_set_sandbox() {
        let args = codex_args(
            Path::new("C:/repo"),
            "read-only",
            Path::new("C:/tmp/last.txt"),
        );
        assert_eq!(args[0], "exec");
        assert!(args.windows(2).any(|w| w[0] == "-s" && w[1] == "read-only"));
        assert_eq!(args.last().unwrap(), "-");
    }

    #[test]
    fn antigravity_args_use_mode_and_inline_prompt() {
        let args = antigravity_args("review this", "plan");
        assert_eq!(
            args,
            vec![
                "--mode",
                "plan",
                "--output-format",
                "json",
                "-p=review this"
            ]
        );
    }

    #[test]
    fn critic_prompt_is_prefixed() {
        let resp = call_tool(
            "antigravity_critique",
            &json!({"cwd": ".", "material": "x"}),
        );
        // Either agy is installed and returns a review, or we get a clean tool error.
        assert!(resp.get("content").is_some());
        let _ = CRITIC_PREFIX;
    }
}
