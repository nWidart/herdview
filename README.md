# agent-top

A terminal UI that shows live CPU and memory per coding agent on macOS.

Every top-level `claude` or `codex` process counts as one agent. All of its
descendants (MCP servers, shells, `cargo`, `rustc`, nested agents) are added
to that agent's row. Agents started by T3 Code are labelled with their thread
and project titles, which agent-top reads from T3's local database.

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
  CPU and RAM, and any active filter or T3 error.
- **Gauges:** system CPU and memory.
- **Agents table:** one row per agent, with its thread, T3 status, project,
  agent and model, process count, CPU, memory and age. Age is the T3 thread's
  age, or the process's age outside T3.
  - Child threads, such as subagents and delegates, are nested under their
    parent thread while the parent has a running process.
  - `(orphaned) N processes` collects helpers whose agent has died. These
    are MCP servers and processes started from an agent folder, such as dev
    servers left in a `.claude/worktrees/` folder.
- **Detail pane:** the selected agent's process tree, with CPU and memory
  graphs for the last 300 samples (10 minutes).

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

## History log

Log usage to a SQLite file while the TUI runs:

```sh
agent-top --log                  # default path
agent-top --log ./history.sqlite # custom path
```

The default path is `$XDG_DATA_HOME/agent-top/history.sqlite`, or
`~/.local/share/agent-top/history.sqlite`. The log writes one row per agent
every 30 seconds, with the average CPU and the peak memory of that window. It
grows by about 1 MiB per agent per day.

To log without the TUI, for example overnight:

```sh
agent-top --log --headless
```

It stops on Ctrl-C, SIGTERM or SIGHUP and writes the last partial window
before it exits.

Then see what used the most memory and CPU:

```sh
agent-top --report               # last 8 hours
agent-top --report --since 12h   # s, m, h or d
agent-top --report --log ./history.sqlite --since 30m
```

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
