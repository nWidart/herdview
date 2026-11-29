# Plan: get agent identity and transcript figures from ai-ledger, and stop reading T3's database

Status: all four steps built. ai-ledger ships `/api/agents` with `parent_session` (ai-ledger
PR #244), and agent-top no longer reads T3's database.
Written 2026-11-29.

## Goal

agent-top shows what each agent costs the machine: CPU, memory, processes. ai-ledger
(`~/Sites/projects/ai-ledger`) shows what each agent does and costs in tokens, from its
transcripts. One screen with both answers "this thread is at 400% CPU, has cost $3.20, is at 82%
of its context and waits for approval".

Second goal: remove `src/t3.rs` and every read of `~/.t3/userdata/statev2.sqlite`. That
database is T3's internal schema, and it can change without notice. Today agent-top depends on
four of its tables, its `payload_json` layout and its run statuses. ai-ledger is our own
project, so the contract between the two tools is one we control.

## The link between a process and a transcript

Claude Code writes `~/.claude/sessions/<pid>.json` for each interactive `claude` process. Seen
on this machine:

```json
{"pid":53010,"sessionId":"7d0e4aa5-…","cwd":"/Users/…/agent-top","startedAt":1795944645504,
 "procStart":"Sun Nov 29 09:30:45 2026","kind":"interactive","entrypoint":"t3-code",
 "name":"Atop Package Name Availability Check","status":"busy", …}
```

- `sessionId` is the transcript's session id, the same `session_id` that ai-ledger's
  `/api/live` returns. Checked: this file's id matched the session that was running.
- `name` is the thread title T3 gave the session. For the five live T3 sessions it equalled
  the T3 thread title.
- `status` is `busy` or `idle`, as Claude Code itself reports it.
- `entrypoint` tells T3 (`t3-code`), the desktop app (`claude-desktop`) and a plain terminal
  apart.
- Files outlive their process: a file for a dead PID was present. A file counts only when its
  PID is alive and `procStart` matches the process's start time. `procStart` is in UTC, not
  local time, and equals `startedAt` / 1000. This is the same PID-reuse
  rule that the kill path uses.
- The session id is stable across T3 turns, though T3 starts a new `claude` process for each
  turn. ai-ledger's `first_ts` for the "Cloud Roadmap" session was 10 hours old, matching the
  thread's age. So the session id is a better row key than either the PID or the T3 thread id.

Codex and Grok have no such file that we know of. See "Open questions".

## What agent-top shows

New columns when ai-ledger answers: **Cost**, **Ctx** (context used, as a percentage of
`window`), and a **State** taken from the transcript (`thinking`, `tool <name>`, `wait <tool>`,
`you`, `idle`, `ended`). ai-ledger has no `approval` state: a likely approval wait is `wait`. The detail pane adds requests, errors, cache-read ratio, and the current tool.

When ai-ledger is not running, those columns are hidden and nothing else changes. agent-top must
never need ai-ledger to start.

## Where each field comes from today, and after

| Field | Today (T3 DB) | After |
|---|---|---|
| Row key | `T3CODE_THREAD_ID` → `AgentKey::Thread` | `sessionId` from the session file. `T3CODE_THREAD_ID`, then the PID, as fallbacks. |
| Title | `orchestration_v2_projection_threads.title` | Session file `name`, else ai-ledger `title`, else `(outside T3) <folder>` as today |
| Project | `projection_projects.title` | ai-ledger `project`, else the folder name |
| Age | thread `created_at` | ai-ledger `first_ts`, else the session file's `startedAt`, else the process start |
| Status | `orchestration_v2_projection_runs` and `runtime_requests` | Session file `status` (busy or idle), refined by ai-ledger `state.kind` (thinking, tool, wait, you, idle, ended) |
| Nesting of delegates | `payload_json.$.lineage.parentThreadId` | ai-ledger, if it can link a `mcp__t3-code__delegate_task` call to the child session (see "Open questions"). Otherwise nesting is dropped. |
| Cost, context, requests, errors | — | ai-ledger |

Without ai-ledger, the session file alone keeps the title, age, busy/idle status and key for
Claude agents. Only cost, context, transcript state and nesting need ai-ledger.

## Changes in ai-ledger

`/api/live` lists only sessions with a line in the last 10 minutes (`live.ACTIVE`), and it
returns more than agent-top needs. An idle agent with a running process would drop out of it.
Add one small, read-only endpoint, made for this use:

`GET /api/agents?sessions=<id>,<id>,…` returns, per session id asked for, whatever its age:
`session_id, source, title, project, first_ts, last_ts, model, state, cost, requests, context,
window, errors, parent_session` (the session that delegated to this one, or null).

- It must be cheap enough to call every 2s: one query on the derived tables, with no transcript
  text and no prompt text. The Live page's privacy rule applies: no prompt, reply or tool output.
- It is local only, and the existing Host check covers it.
- `parent_session` needs ai-ledger to record, for each `mcp__t3-code__delegate_task` call, the
  child session it started. `store.py` already has `spawns` and `spawn(..., target=None)`.
  Check whether `target` already holds this.

## Changes in agent-top

1. New `src/sessions.rs`: reads `~/.claude/sessions/*.json` once per refresh. It keeps the files
   whose PID is alive and whose `procStart` matches, and returns `pid → SessionFile`. Add unit
   tests with fake files: a stale PID, a reused PID, a malformed file.
2. New `src/ledger.rs`: an HTTP GET to `127.0.0.1:8765/api/agents`, with a 300ms timeout, run
   off the UI thread so a slow ai-ledger never stalls drawing. The last good answer is kept and
   marked stale after 3 failed refreshes. The port comes from `--ledger URL`, default
   `http://127.0.0.1:8765`, and `--no-ledger` turns it off. Use `ureq` (blocking, small) on a
   worker thread, rather than pulling in an async runtime.
3. `agents::collect`: the lookup closure takes the root's PID, its `T3CODE_THREAD_ID` and its
   session id, and returns one `Identity` struct, replacing `ThreadInfo`. `AgentKey` gains
   `Session(String)`, and the history log key follows.
4. Delete `src/t3.rs`, its status logic and the `rusqlite` read-only path for T3. `rusqlite` stays
   for the history log.
5. UI: add the Cost, Ctx and State columns. Show a single grey `(ai-ledger not running)` note
   in the summary line, the same way the T3 warning appears today.
6. `--json` and the history log gain `session_id`, `cost` and `context`. That lets
   `--report` answer "what ate RAM overnight, and what did it cost".

## Open questions to settle before building

- **Codex and Grok:** find out whether Codex writes anything that maps a PID to its session
  (`~/.codex/sessions/…` rollout files carry the session id; check for the PID or cwd plus start
  time). If not, match by cwd plus the nearest `first_ts` after the process start, and mark the
  match as inferred.
- **Delegate nesting:** confirm ai-ledger can give `parent_session`. Without it, nesting is lost
  when `t3.rs` goes. Decide whether that is acceptable, or whether to keep one narrow T3 lineage
  read until ai-ledger has it.
- **Status:** T3's database also shows `input` (waiting for the user's answer) and
  `settled` or `archived`. Check that ai-ledger's state covers waiting for input. Settled and
  archived threads have no process, so they never show in agent-top anyway.
- **Process without a file:** settled. `claude -p` does write a session file, with no `status`
  and a derived folder-style `name` (`nameSource: "derived"`), and deletes it on exit. Derived
  names are skipped, so the ai-ledger or T3 title wins.

## Order of work

1. ai-ledger: the `/api/agents` endpoint, including `parent_session` or a stated reason it
   cannot be built. This goes as a separate PR in that repo.
2. agent-top: `sessions.rs` and the new key. It works without ai-ledger and already replaces most
   of `t3.rs`.
3. agent-top: `ledger.rs` and the new columns.
4. agent-top: delete `t3.rs`, once steps 2 and 3 show the same titles, ages and statuses as
   today for the live agents. Compare with a pyte screen capture before and after.
