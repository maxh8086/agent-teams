# Changelog

## 0.10.0

- Rename the MCP server module `agent_teams::council` to `agent_teams::agent_teams`
  (file `src/council.rs` is now `src/agent_teams.rs`) so file names match the project
  name. The MCP binary stays `agent_teams_mcp` (`src/bin/agent_teams_mcp.rs`).
- Internal names follow the project name: `AgentTeamsError` replaces `CouncilError`, and
  the temp directory prefix is `agent-teams-codex-`.
- Breaking: the MCP tool `council_review` is now `agent_teams_review`, and the environment
  variable `COUNCIL_TIMEOUT` is now `AGENT_TEAMS_TIMEOUT`. Update any client config that
  uses the old names.

## 0.9.0

- `usage_report` log locations are injectable (`UsageRoots`). The default server behaviour
  is unchanged (Claude Code, Codex and agy logs under the home directory).
- New test reads temp fixtures through the injected roots and checks totals and that no
  paths appear in default output. The test that read the real home directory is removed,
  so usage tests no longer depend on local logs.

## 0.8.0

- New MCP tool `usage_report` reports token usage across Claude Code, Codex and
  Antigravity (agy) from local logs. Output is JSON (default) or a markdown table, with
  per-source coverage, totals, and groups by day, model, source, or project.
- Readers: Claude Code JSONL (`~/.claude/projects`), Codex rollouts (`~/.codex/sessions`
  and `archived_sessions`, including `.jsonl.zst`), and the agy usage log.
- Antigravity calls now append one line per call to `~/.agent-teams/usage/agy.jsonl`.
  Usage from before this release cannot be recovered.
- Token fields: `input` is uncached input, `cached` is cache reads, `output` includes
  thinking/reasoning, and `total` is computed as input + cached + output.
- Reads are bounded: 10,000 files, 256 MiB per file, 5M records, and a 30 s budget per
  call. Hitting a limit marks that source as `truncated`.
- Output has no paths by default; `project` is the folder basename.
- Adds the `zstd` dependency.

## 0.7.0

- Antigravity backend and council critics now call `agy --output-format json`. The
  response text comes from the JSON; the backend emits it as one message per turn.
- Per-call usage (input, output, thinking, cache-read, total tokens, duration) is parsed
  by `parse_agy_json` and logged on each turn. Usage is not persisted yet.
- Bump the crate and plugin versions to 0.7.0.

## 0.6.0

- Fix the Gemini CLI install command in the plugin README: npm package `@google/gemini-cli`.
- Bump the crate and plugin versions to 0.6.0.

## 0.5.0

- Validate `team` and `agent` names in `MemoryManager::save`, `load` and `delete`,
  so path separators and `..` cannot escape the memory directory (audit finding, HIGH).
- Bump the crate and plugin versions to 0.5.0.

## 0.4.0

- Codex delegation hint now uses the current `codex exec` flags (`-s danger-full-access`).
  Approval stays non-interactive (exec never prompts); the sandbox is off, as before.
- Bump the crate and plugin versions to 0.4.0.

## 0.3.0

- Port the council MCP server into the crate (`agent_teams::council`) with the
  `agent_teams_mcp` binary. Tools: `codex_critique`, `codex_task`,
  `antigravity_critique`, `antigravity_task`, `council_review`.
  Codex runs `codex exec` with the prompt on stdin; Antigravity runs `agy` in print mode.
- Bump the crate and plugin versions to 0.3.0.

## 0.2.0

- Add an Antigravity backend (`BackendType::Antigravity`) that runs the `agy` CLI in
  one-shot print mode. Critics use `--mode plan`; tasks use `--mode accept-edits`.
  The prompt is passed as an argument because `agy` does not read it from stdin.
- Register the backend in the capability router (one-shot, cost tier 1).
- Add a root `.claude-plugin/plugin.json` so the repository installs as a plugin.
- Bump the crate and plugin versions to 0.2.0.
- Tests: 196 unit tests and the integration suites pass; 2 tests are ignored.

## 0.1.0

- Imported from the crates.io release of `agent-teams` 0.1.0 by ZhangHanDong (MIT).
