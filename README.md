# herdview

Live CPU and memory per coding agent, in your terminal.

![herdview with made-up agents](docs/screenshot.svg)

- Each top-level `claude` or `codex` process is one agent.
- Its child processes count toward its row: MCP servers, shells, builds, nested agents.
- Memory is the physical footprint, as in Activity Monitor.
- With [ai-ledger](#ai-ledger), rows also show title, state, context use and cost.

Built for macOS. On other platforms, memory is plain RSS.

## Install

Homebrew, on macOS or Linux:

```sh
brew install nwidart/tap/herdview
```

Or the install script, which puts `herdview` in `~/.cargo/bin`:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/nWidart/herdview/releases/latest/download/herdview-installer.sh | sh
```

Prebuilt binaries for Apple Silicon, Intel Macs and Linux (x86_64, arm64) are on the [releases page](https://github.com/nWidart/herdview/releases).

From source, with Rust 1.88 or later:

```sh
cargo install --git https://github.com/nWidart/herdview
```

## The screen

- **Summary:** agent and process counts, the agents' share of CPU and RAM.
- **Gauges:** system CPU and memory.
- **Agents table:** title, state, project, model, processes, CPU, memory, context, age.
- **Detail pane:** the selected agent's process tree, with 10 minutes of CPU and memory graphs.

Notes:

- Delegated sessions nest under their parent. This needs ai-ledger.
- Worktrees show the repository as the project.
- `(orphaned)` collects helpers whose agent has died.

## Keys

| Key | Action |
| --- | --- |
| `↑` `↓` / `k` `j` | Move the selection |
| `f` | Follow the top row |
| `s` | Change the sort: CPU, memory, processes, title |
| `/` | Search processes, command lines, titles, projects |
| `m` | Show only matching processes in the detail pane |
| `p` | Cycle through projects |
| `Enter` / `Space` | Collapse or expand delegated sessions |
| `x` | Send SIGTERM to the selected agent, after a `y` confirmation |
| `Esc` | Clear the search, then the filter, then quit |
| `q` | Quit |

## Mouse

| Action | Effect |
| --- | --- |
| Click an agent row | Select it |
| Click `▸` / `▾` | Collapse or expand delegated sessions |
| Wheel over the agent list | Move the selection |
| Wheel over the process list | Scroll the processes |

herdview captures the mouse, so select text with Option-drag on macOS or Shift-drag in most other terminals.

## Scripting

```sh
herdview --once   # print one table and exit
herdview --json   # print JSON and exit
```

Find who runs `cargo`:

```sh
herdview --json | jq -r '.[] | select(any(.members[]; .name == "cargo")) | .title'
```

Unknown fields are `null`.

## History log

Log usage to SQLite:

```sh
herdview --log                  # ~/.local/share/herdview/history.sqlite
herdview --log ./history.sqlite # custom path
herdview --log --headless       # no TUI, for example under launchd
```

- One row per agent every 30 seconds: average CPU, peak memory, cost, context.
- About 1 MiB per agent per day.

Report on it:

```sh
herdview --report               # last 8 hours
herdview --report --since 12h   # s, m, h or d
```

## ai-ledger

ai-ledger reads agent transcripts. herdview asks it for each session's cost, context and state.

```sh
herdview                                  # asks http://127.0.0.1:8765
herdview --ledger http://127.0.0.1:9000   # another address
herdview --no-ledger                      # never ask
```

- Optional. herdview works without it.
- A slow ai-ledger never stalls the screen.

## Where names come from

- Claude Code session files: `~/.claude/sessions/<pid>.json`.
- ai-ledger's session title.
- Else the folder name.
  - `(T3)` marks an agent T3 Code started.
  - `(ChatGPT app)` marks the ChatGPT app's Codex.

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo test screenshot -- --ignored   # redraw docs/screenshot.svg
```

The screenshot uses made-up agents.

### Releasing

[dist](https://github.com/axodotdev/cargo-dist) builds the release. Bump `version` in `Cargo.toml`, then push a matching tag:

```sh
git tag v0.1.0
git push origin v0.1.0
```

The release workflow builds the binaries, creates the GitHub release and updates the formula in [nWidart/homebrew-tap](https://github.com/nWidart/homebrew-tap). It needs a `HOMEBREW_TAP_TOKEN` secret with write access to that repository.

## License

MIT
