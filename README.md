# agent-top

A terminal UI that shows live CPU and memory per coding agent on macOS.

Every top-level `claude` or `codex` process counts as one agent. All of its
descendants (MCP servers, shells, `cargo`, `rustc`, nested agents) are added
to that agent's row. Claude agents are named from Claude Code's session files.
When [ai-ledger](#ai-ledger) runs, each row also shows the session's cost,
context use and transcript state. Agents started by T3 Code are also labelled
from T3's local database.

## Requirements

- macOS. The tool also builds on other platforms, but there memory is plain
  RSS and T3 titles are only found when T3 runs there.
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
  CPU and RAM, any active filter or T3 error, and a grey
  `(ai-ledger not running)` when ai-ledger does not answer.
- **Gauges:** system CPU and memory.
- **Agents table:** one row per agent, with its title, state, project, agent
  and model, process count, CPU, memory, cost, context and age.
  - **Thread:** the session file's name, else ai-ledger's title, else the T3
    thread title, else `(outside T3) <folder>` or `(ChatGPT app) <folder>`.
  - **State:** ai-ledger's transcript state (`thinking`, `tool <name>`,
    `wait <tool>` for a likely approval wait, `you` for the user's turn,
    `idle`), else the session file's `busy` or `idle`, else the T3 status.
  - **Project:** ai-ledger's project, else the T3 project, else the folder.
  - **Cost** and **Ctx:** the session's cost so far and its context as a
    percentage of the model's window, from ai-ledger. Both columns are
    hidden when ai-ledger knows none of the agents, and grey when its last
    three polls failed.
  - **Age:** from ai-ledger's first transcript line, else the T3 thread's
    creation, else the session start, else the process start.
  - Child sessions and threads, such as subagents and delegates, are nested
    under their parent while the parent has a running process. ai-ledger's
    `parent_session` is used first, then T3's thread lineage.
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
| `Esc`         | Clear the search, or quit when there is none                                 |
| `m`           | Show only matching processes in the detail pane                              |
| `p`           | Cycle through projects                                                       |
| `Enter` / `Space` | Collapse or expand a parent thread's child threads                       |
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

Each JSON row has `key`, `session_id`, `title`, `project`, `status` (T3),
`state`, `cost`, `context`, `window`, `since`, `cpu`, `mem` and `members`.
Fields agent-top does not know are `null`. The key is `session:<id>` for a
Claude agent with a session file, else `thread:<T3 thread id>`, else
`pid:<pid>@<start time>`.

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

agent-top opens `~/.t3/userdata/statev2.sqlite` read-only, or
`$T3CODE_HOME/userdata/statev2.sqlite` when `T3CODE_HOME` is set. It matches
an agent to a thread through the `T3CODE_THREAD_ID` environment variable of
the agent's process. Agents without it show as `(outside T3) <folder>` or
`(ChatGPT app)`.

The lookups depend on T3's internal schema. If a query fails, the summary
line shows `T3 query failed: …`.

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```
