# claude-sessions

Fuzzy finder for every Claude Code session on this machine, built with [ratatui](https://github.com/ratatui/ratatui).

Claude Code's background-session list only shows sessions that ran in the background, and `/resume` starts out showing only the current folder. This lists every session from `~/.claude/projects`, lets you search titles, folders, prompts and (optionally) the whole chat, and continues the one you pick.

![claude-sessions with demo data](docs/screenshot.png)

## Install

Requires Rust 1.88 or newer and the Claude Code CLI (`claude`) on your `PATH`.

```
git clone https://github.com/koenhendriks/claude-sessions.git
cd claude-sessions
cargo build --release
ln -s "$PWD/target/release/claude-sessions" ~/.local/bin/claude-sessions
```

Then run `claude-sessions`, type to filter, and press Enter or click a row to continue that session.

## What opening does

| Selected row | Command |
| --- | --- |
| A session you ran in a terminal | `claude --bg --resume <id>` from the session's original folder, then `claude attach <short id>` |
| A session that is (or was) a background session | `claude attach <short id>` (resuming it with `--bg` would start a duplicate) |
| A session open in another terminal (▶) | asks for a second press or click first |
| `+ Start new session` | `claude --bg ["<search text>"]` in the current folder, then attach |

Ctrl-F opens the selection in this terminal instead (`claude --resume <id>`, or plain `claude` for a new session).

## Search

Results are ranked in tiers, newest first within each:

1. every word appears in the title or folder
2. every word appears in one of your prompts, a PR/MR link or the session id
3. with deep search on: every word appears somewhere in the chat, including Claude's replies
4. fuzzy match on the title or folder, for typos

Deep search is off by default; toggle it with Ctrl-D or by clicking `[ ] deep search`. It covers Claude's text replies but not tool calls or their output. Like prompt search it matches whole words rather than scattered letters, because fuzzy matching megabytes of chat matches almost every session.

## Keys

Enter / click: open in the background and attach. Ctrl-F: open in this terminal. Up/Down, Ctrl-P/N, PgUp/PgDn, mouse wheel: move. Ctrl-U: clear search. Ctrl-D: deep search. Ctrl-W: delete word. Esc / Ctrl-C: quit.

Markers: ● running background session, ◆ background session (stopped or done), ▶ open in a terminal.

## Index

Transcripts in `~/.claude/projects/*/*.jsonl` are scanned in parallel and cached in `~/.cache/claude-sessions/index.json`, keyed on mtime and size, so only changed transcripts are rescanned. Only metadata lines, your prompts and Claude's text replies are read; tool calls and tool output are skipped. `CLAUDE_CONFIG_DIR` and `XDG_CACHE_HOME` are respected.
