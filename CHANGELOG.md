# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.1](https://github.com/nWidart/herdview/compare/v0.1.0...v0.1.1) - 2026-12-19

### Fixed

- show each Codex thread an app-server hosts as its own row

### Other

- shorten the install script command

## [0.1.0](https://github.com/nWidart/herdview/releases/tag/v0.1.0) - 2026-11-29

### Added

- add mouse support
- *(ui)* restyle the TUI after btop
- name a worktree agent's project after its repository
- *(ui)* drop the Cost column from the agents table
- name agents from Claude session files and show ai-ledger cost, context and state
- follow the top row with f
- add --once/--json output and an optional SQLite history log
- add search and project filters, T3 thread status and nested threads
- measure memory by physical footprint and flag orphaned helpers
- agent-top TUI prototype

### Fixed

- *(ui)* let Esc clear the project filter
- *(ledger)* try /api/agents again every 60s after a 404
- address review findings on kill, T3 titles and the history log
- count filter matches in rows, since the orphan row is not an agent

### Other

- cut releases on demand, not on every push to main
- run checks on every pull request and automate releases
- apply cargo fmt
- release binaries and a Homebrew formula with dist
- add a README screenshot drawn from made-up agents
- rename to herdview and add MIT license
- *(ledger)* list ai-ledger's real state kinds
- stop reading T3's database
- correct the ai-ledger plan with what the build found
- plan the ai-ledger integration and the removal of T3 DB reads
- add a README on building, running and using agent-top
- Merge branch 'feat/add-once-json-history-log' into feat/agent-top-v2
- Merge branch 'feat/add-search-filter-threads' into feat/agent-top-v2
- split agent-top into modules and key rows by T3 thread
