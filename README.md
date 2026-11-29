# agent-top

A terminal UI that shows live CPU and memory per coding agent on macOS.

Every top-level `claude` or `codex` process counts as one agent. All of its
descendants (MCP servers, shells, `cargo`, `rustc`, nested agents) are added
to that agent's row. Claude agents are named from Claude Code's session files.
When [ai-ledger](#ai-ledger) runs, each row also shows the session's
title, project, context use and transcript state, and delegated sessions nest
under the session that started them.

## Requirements

- macOS. The tool also builds on other platforms, but there memory is plain
  RSS.
- Rust with edition 2024 support (Rust 1.88 or later, for let chains).

## Build and run

```sh
cargo build --release
./target/release/agent-top
```

To install it on your `PATH`:

```sh
cargo install --path .
agent-top
```

The screen refreshes every 2 seconds.

## The screen

- **Summary line:** the number of agents and processes, the agents' share of
  CPU and RAM, any active filter, and a grey
  `(ai-ledger not running)` when ai-ledger does not answer.
- **Gauges:** system CPU and memory.
- **Agents table:** one row per agent, with its title, state, project, agent
  and model, process count, CPU, memory, context and age.
  - **Thread:** the session file's name, else ai-ledger's title, else a
    label from the folder: `(T3) <folder>` for an agent T3 Code started (its
    process has `T3CODE_THREAD_ID`), `(ChatGPT app) <folder>` for the ChatGPT
    app's Codex, and `(outside T3) <folder>` for anything else.
  - **State:** ai-ledger's transcript state (`thinking`, `tool <name>`,
    `wait <tool>` for a likely approval wait, `you` for the user's turn,
    `idle`, `ended`), else the session file's `busy` or `idle`. Without
    either, for example a Codex agent, it is empty.
  - **Project:** ai-ledger's project, else the folder. In a worktree the
    folder is the repository: `~/.t3/worktrees/<repo>/<id>` and
    `<repo>/.claude/worktrees/<name>` both show `<repo>`, here and in the
    `(T3) <folder>` label.
  - **Ctx:** the session's context as a percentage of the model's window,
    from ai-ledger. The column is hidden when ai-ledger knows none of the
    agents, and grey when its last three polls failed.
  - **Age:** from ai-ledger's first transcript line, else the session start,
    else the process start.
  - Delegated sessions are nested under the session that delegated to them,
    while that session has a running process. The link is ai-ledger's
    `parent_session`, so nesting needs ai-ledger. A child whose parent has no
    row of its own stays top-level.
  - `(orphaned) N processes` collects helpers whose agent has died. These
    are MCP servers and processes started from an agent folder, such as dev
    servers left in a `.claude/worktrees/` folder.
- **Detail pane:** the selected agent's process tree, with CPU and memory
  graphs for the last 300 samples (10 minutes). With ai-ledger, the tree's
  bottom border shows the session's requests, errors, cache-read ratio and
  current tool.

Memory is the physical footprint, the same measure as the "Memory" column in
Activity Monitor.

## Keys

| Key           | Action                                                                       |
| ------------- | ---------------------------------------------------------------------------- |
| `↑` `↓` / `k` `j` | Move the selection                                                       |
| `f`           | Follow the top row, so the top consumer stays selected                       |
| `s`           | Change the sort: CPU, memory, processes, title                               |
| `/`           | Search process names, command lines, titles and projects                     |
| `Esc`         | Clear the search, then the project filter, then quit                         |
| `m`           | Show only matching processes in the detail pane                              |
| `p`           | Show one project only; press again for the next, past the last for all       |
| `Enter` / `Space` | Collapse or expand a parent session's delegated sessions                 |
| `x`           | Terminate the selected agent's processes with SIGTERM, after a `y` confirmation |
| `q`           | Quit                                                                         |

To find who is running cargo right now, type `/cargo` and press Enter. Only
matching agents stay in the table, and the `Matches` column names the
matching processes.

## Scripting

Print one table and exit:

```sh
agent-top --once
```

Print JSON and exit:

```sh
agent-top --json
agent-top --json | jq -r '.[] | select(any(.members[]; .name == "cargo")) | .title'
```

Each JSON row has `key`, `kind`, `session_id`, `title`, `project`, `model`,
`state`, `cost`, `context`, `window`, `parent_session`, `since`, `cpu`, `mem`
and `members`. Fields agent-top does not know are `null`. The key is
`session:<id>` for a Claude agent with a session file, else
`thread:<T3 thread id>` from the process's `T3CODE_THREAD_ID`, else
`pid:<pid>@<start time>`.

The T3 `status` field and the `parent_threads` list are gone, since agent-top
no longer reads T3's database. Use `state` instead of `status`. With
ai-ledger, `state` covers most of what `status` gave: T3's `working` shows as
`thinking` or `tool <name>`, `approval` as `wait <tool>` (inferred from a tool
call that has no result yet), and `input` and `idle` as `you`. T3's
`starting`, `waiting` and `failed` have no exact counterpart. Without
ai-ledger, `state` is the session file's `busy` or `idle`, and `null` for
agents without a session file, such as Codex. Use `parent_session` instead of
`parent_threads`.

Both forms ask ai-ledger once, with the same 300ms timeout as the TUI.

## History log

Log usage to a SQLite file while the TUI runs:

```sh
agent-top --log                  # default path
agent-top --log ./history.sqlite # custom path
```

The default path is `$XDG_DATA_HOME/agent-top/history.sqlite`, or
`~/.local/share/agent-top/history.sqlite`. The log writes one row per agent
every 30 seconds, with the average CPU and the peak memory of that window, and
ai-ledger's latest cost and context tokens (`NULL` without ai-ledger). It
grows by about 1 MiB per agent per day. A log written by an older agent-top
gains the `cost` and `ctx` columns when it is next opened for writing.

To log without the TUI, for example overnight:

```sh
agent-top --log --headless
```

It stops on Ctrl-C, SIGTERM or SIGHUP and writes the last partial window
before it exits.

Then see what used the most memory and CPU, and what each session cost:

```sh
agent-top --report               # last 8 hours
agent-top --report --since 12h   # s, m, h or d
agent-top --report --log ./history.sqlite --since 30m
```

## Claude Code session files

Claude Code writes `~/.claude/sessions/<pid>.json`, or
`$CLAUDE_CONFIG_DIR/sessions/<pid>.json`, for each `claude` process. It holds
the session id, the session's name and its busy or idle status. agent-top
reads these files at each refresh. A file counts only while its PID runs and
its `procStart` matches the process's start time, so a stale file or a
reused PID is ignored. Names Claude derives from the folder name are skipped,
so a better title can win.

## ai-ledger

ai-ledger reads agent transcripts.
agent-top asks it for the live sessions' cost, context and state:

```sh
agent-top                                  # asks http://127.0.0.1:8765
agent-top --ledger http://127.0.0.1:9000   # another address
agent-top --no-ledger                      # never ask
```

The TUI asks from a worker thread, once per refresh, with a 300ms timeout, so
a slow ai-ledger never stalls the screen. agent-top keeps the last good
answer, and greys it out after three failed polls. It starts and works
normally without ai-ledger. An ai-ledger without `/api/agents` is asked for
`/api/live` instead, and the status line says so once.

## T3 Code

agent-top does not read T3 Code's database. For an agent T3 started, it reads
only `T3CODE_THREAD_ID` from the agent process's environment. That id keys
the row when the process has no Claude session file, and marks the folder
label as `(T3) <folder>` when neither the session file nor ai-ledger gives a
title.

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```
