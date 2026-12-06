# Changelog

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
