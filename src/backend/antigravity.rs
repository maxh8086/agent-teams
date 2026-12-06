//! Antigravity CLI backend -- spawns agents via the `agy` CLI in one-shot print mode.
//!
//! `agy` (Google Antigravity CLI, `Google.AntigravityCLI` on winget) runs a single
//! prompt non-interactively with `-p` / `--print`. Unlike the Gemini backend, the
//! prompt must be passed as an argument: piping it on stdin does not work with `agy`.
//!
//! ## Process model
//!
//! Stateless, like the Gemini backend: each turn spawns a fresh `agy` process.
//!
//! ## Modes
//!
//! - `permission_mode = "plan"` -> `--mode plan` (read-only; for critics and reviews).
//! - anything else (including unset) -> `--mode accept-edits` (for tasks that edit files).
//!
//! Limitation: headless `agy` cannot approve shell commands. A turn that needs a shell
//! command is denied by `agy` and its stderr reports it.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use super::{send_agent_output, AgentBackend, AgentOutput, AgentSession, BackendType, SpawnConfig};
use crate::{Error, Result};

/// Channel buffer size for agent output events.
const OUTPUT_CHANNEL_SIZE: usize = 256;

/// Factory that creates Antigravity CLI agent sessions by spawning the `agy` binary.
#[derive(Debug, Clone)]
pub struct AntigravityBackend {
    /// Path to the `agy` CLI binary.
    agy_path: PathBuf,
}

impl AntigravityBackend {
    /// Locate the `agy` binary on `$PATH` via `which`.
    pub fn new() -> Result<Self> {
        let path = which::which("agy").map_err(|_| Error::CliNotFound {
            name: "agy".into(),
        })?;
        Ok(Self { agy_path: path })
    }

    /// Use an explicit path to the `agy` binary.
    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        Self {
            agy_path: path.into(),
        }
    }

    /// Build the CLI arguments for one turn. The prompt is the system prompt and the
    /// turn input joined together, because `agy` takes the prompt as an argument.
    fn build_args(config: &SpawnConfig, system_prompt: &str, input: &str) -> Vec<String> {
        let mut args = Vec::new();

        let mode = match config.permission_mode.as_deref() {
            Some("plan") => "plan",
            _ => "accept-edits",
        };
        args.push("--mode".into());
        args.push(mode.into());

        if let Some(model) = config.model.as_deref() {
            args.push("--model".into());
            args.push(model.into());
        }

        let prompt = if system_prompt.is_empty() {
            input.to_string()
        } else {
            format!("{system_prompt}\n\n{input}")
        };
        // `-p=<prompt>` keeps the prompt in one argv element, so a leading `-` in the
        // prompt cannot be read as a flag.
        args.push(format!("-p={prompt}"));

        args
    }
}

#[async_trait]
impl AgentBackend for AntigravityBackend {
    fn backend_type(&self) -> BackendType {
        BackendType::Antigravity
    }

    async fn spawn(&self, config: SpawnConfig) -> Result<Box<dyn AgentSession>> {
        let agent_name = config.name.clone();
        let system_prompt = config.prompt.clone();
        let initial_input = "Hello. Awaiting instructions.";

        info!(agent = %agent_name, "Spawning Antigravity CLI agent");

        let (output_tx, output_rx) = mpsc::channel(OUTPUT_CHANNEL_SIZE);
        let alive = Arc::new(AtomicBool::new(true));

        let (child, reader_handle) = spawn_agy_process(
            &self.agy_path,
            &config,
            initial_input,
            &system_prompt,
            output_tx.clone(),
            alive.clone(),
            &agent_name,
        )
        .await?;

        let session = AntigravitySession {
            name: agent_name,
            agy_path: self.agy_path.clone(),
            config,
            system_prompt,
            child: Some(child),
            reader_handle: Some(reader_handle),
            output_tx,
            output_rx: Some(output_rx),
            alive,
        };

        Ok(Box::new(session))
    }
}

/// A running Antigravity CLI agent session. Each turn spawns a fresh `agy` process.
struct AntigravitySession {
    name: String,
    agy_path: PathBuf,
    config: SpawnConfig,
    system_prompt: String,
    child: Option<Child>,
    reader_handle: Option<JoinHandle<()>>,
    output_tx: mpsc::Sender<AgentOutput>,
    output_rx: Option<mpsc::Receiver<AgentOutput>>,
    alive: Arc<AtomicBool>,
}

#[async_trait]
impl AgentSession for AntigravitySession {
    fn name(&self) -> &str {
        &self.name
    }

    async fn send_input(&mut self, input: &str) -> Result<()> {
        if !self.alive.load(Ordering::Relaxed) {
            return Err(Error::AgentNotAlive {
                name: self.name.clone(),
            });
        }

        self.kill_current().await;

        let (child, reader_handle) = spawn_agy_process(
            &self.agy_path,
            &self.config,
            input,
            &self.system_prompt,
            self.output_tx.clone(),
            self.alive.clone(),
            &self.name,
        )
        .await?;

        self.child = Some(child);
        self.reader_handle = Some(reader_handle);

        Ok(())
    }

    fn output_receiver(&mut self) -> Option<mpsc::Receiver<AgentOutput>> {
        self.output_rx.take()
    }

    async fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    async fn shutdown(&mut self) -> Result<()> {
        info!(agent = %self.name, "Shutting down Antigravity CLI session");
        self.alive.store(false, Ordering::Relaxed);
        self.kill_current().await;
        Ok(())
    }

    async fn force_kill(&mut self) -> Result<()> {
        info!(agent = %self.name, "Force-killing Antigravity CLI session");
        self.alive.store(false, Ordering::Relaxed);
        self.kill_current().await;
        Ok(())
    }
}

impl AntigravitySession {
    async fn kill_current(&mut self) {
        if let Some(handle) = self.reader_handle.take() {
            handle.abort();
            let _ = handle.await;
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

impl Drop for AntigravitySession {
    fn drop(&mut self) {
        if let Some(handle) = self.reader_handle.take() {
            handle.abort();
        }
        // Child process is killed by kill_on_drop(true) set during spawn.
    }
}

/// Spawn one `agy` process for a turn and start a background reader that forwards
/// stdout lines to `output_tx`. Returns the child handle and the reader handle.
async fn spawn_agy_process(
    agy_path: &std::path::Path,
    config: &SpawnConfig,
    input: &str,
    system_prompt: &str,
    output_tx: mpsc::Sender<AgentOutput>,
    alive: Arc<AtomicBool>,
    agent_name: &str,
) -> Result<(Child, JoinHandle<()>)> {
    let args = AntigravityBackend::build_args(config, system_prompt, input);

    let mut cmd = Command::new(agy_path);
    cmd.args(&args);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());

    if let Some(ref cwd) = config.cwd {
        cmd.current_dir(cwd);
    }
    for (k, v) in &config.env {
        cmd.env(k, v);
    }
    cmd.kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|e| Error::SpawnFailed {
        name: agent_name.to_string(),
        reason: format!("Failed to start agy process: {e}"),
    })?;

    let stdout = child.stdout.take().ok_or_else(|| Error::SpawnFailed {
        name: agent_name.to_string(),
        reason: "Failed to capture agy stdout".into(),
    })?;

    if let Some(stderr) = child.stderr.take() {
        let stderr_name = agent_name.to_string();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut line_buf = String::new();
            loop {
                line_buf.clear();
                match reader.read_line(&mut line_buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let trimmed = line_buf.trim();
                        if !trimmed.is_empty() {
                            warn!(agent = %stderr_name, stderr = %trimmed, "Antigravity CLI stderr");
                        }
                    }
                }
            }
        });
    }

    let reader_alive = alive.clone();
    let reader_name = agent_name.to_string();
    let reader_tx = output_tx;

    let reader_handle = tokio::spawn(async move {
        debug!(agent = %reader_name, "Antigravity reader task started");
        let mut reader = BufReader::new(stdout);
        let mut line_buf = String::new();

        loop {
            if !reader_alive.load(Ordering::Relaxed) {
                break;
            }
            line_buf.clear();
            match reader.read_line(&mut line_buf).await {
                Ok(0) => {
                    debug!(agent = %reader_name, "Antigravity stdout EOF");
                    let _ = send_agent_output(
                        &reader_tx,
                        AgentOutput::TurnComplete,
                        &reader_alive,
                        &reader_name,
                    )
                    .await;
                    break;
                }
                Ok(_) => {
                    let text = line_buf.trim_end_matches('\n').to_string();
                    if !text.is_empty()
                        && send_agent_output(
                            &reader_tx,
                            AgentOutput::Delta(text),
                            &reader_alive,
                            &reader_name,
                        )
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(e) => {
                    warn!(agent = %reader_name, error = %e, "Error reading agy stdout");
                    let _ = send_agent_output(
                        &reader_tx,
                        AgentOutput::Error(format!("Read error: {e}")),
                        &reader_alive,
                        &reader_name,
                    )
                    .await;
                    break;
                }
            }
        }
        debug!(agent = %reader_name, "Antigravity reader task stopped");
    });

    Ok((child, reader_handle))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_antigravity_backend_type() {
        let backend = AntigravityBackend::with_path("agy");
        assert_eq!(backend.backend_type(), BackendType::Antigravity);
    }

    #[test]
    fn test_build_args_plan_mode_for_critic() {
        let mut config = SpawnConfig::new("critic", "You are a critic");
        config.permission_mode = Some("plan".to_string());
        let args = AntigravityBackend::build_args(&config, "You are a critic", "review this");

        assert_eq!(args[0], "--mode");
        assert_eq!(args[1], "plan");
        let prompt = args.last().unwrap();
        assert!(prompt.starts_with("-p="));
        assert!(prompt.contains("You are a critic"));
        assert!(prompt.contains("review this"));
    }

    #[test]
    fn test_build_args_accept_edits_by_default() {
        let config = SpawnConfig::new("worker", "");
        let args = AntigravityBackend::build_args(&config, "", "do the task");

        assert_eq!(args[0], "--mode");
        assert_eq!(args[1], "accept-edits");
        assert_eq!(args.last().unwrap(), "-p=do the task");
    }

    #[test]
    fn test_build_args_custom_model() {
        let mut config = SpawnConfig::new("worker", "");
        config.model = Some("gemini-2.5-pro".to_string());
        let args = AntigravityBackend::build_args(&config, "", "hi");

        let pos = args.iter().position(|a| a == "--model").expect("--model present");
        assert_eq!(args[pos + 1], "gemini-2.5-pro");
    }

    #[test]
    fn test_build_args_no_model_flag_by_default() {
        let config = SpawnConfig::new("worker", "");
        let args = AntigravityBackend::build_args(&config, "", "hi");
        assert!(!args.iter().any(|a| a == "--model"));
    }

    #[test]
    fn test_backend_type_display() {
        assert_eq!(BackendType::Antigravity.to_string(), "antigravity");
    }
}
