# claude-sessions

[![AUR](https://img.shields.io/aur/version/claude-sessions?label=AUR%20claude-sessions)](https://aur.archlinux.org/packages/claude-sessions)
[![AUR bin](https://img.shields.io/aur/version/claude-sessions-bin?label=AUR%20claude-sessions-bin)](https://aur.archlinux.org/packages/claude-sessions-bin)

Fuzzy finder for every Claude Code session on this machine, built with [ratatui](https://github.com/ratatui/ratatui).

Claude Code's background-session list only shows sessions that ran in the background, and `/resume` starts out showing only the current folder. This lists every session from `~/.claude/projects`, lets you search titles, folders, prompts and (optionally) the whole chat, and continues the one you pick.

![claude-sessions with demo data](docs/screenshot.png)

## Install

Requires the Claude Code CLI (`claude`) on your `PATH`. Linux only for now; macOS should work when built from source but is untested.

**Arch Linux:** install one of the AUR packages with any AUR helper:

- [`claude-sessions-bin`](https://aur.archlinux.org/packages/claude-sessions-bin): the release's prebuilt static binary.
- [`claude-sessions`](https://aur.archlinux.org/packages/claude-sessions): builds the release from source with cargo.

```
yay -S claude-sessions-bin
```

`packaging/arch/PKGBUILD` builds a package from a local clone instead: `cd packaging/arch && makepkg -si`.

**Any x86_64 Linux:** download `claude-sessions-x86_64-linux` from the [latest release](https://github.com/koenhendriks/claude-sessions/releases/latest) (a static binary that runs on any x86_64 Linux), then:

```
chmod +x claude-sessions-x86_64-linux
mv claude-sessions-x86_64-linux ~/.local/bin/claude-sessions
```

Or build it with Rust 1.88 or newer:

```
cargo install --locked --git https://github.com/koenhendriks/claude-sessions
```

Or from a checkout:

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

Enter / click: open in the background and attach. Ctrl-F: open in this terminal. Up/Down, Ctrl-P/N, PgUp/PgDn, mouse wheel: move. Ctrl-U: clear search. Ctrl-D: deep search. Ctrl-G: group by model (newest first within each model, models ordered by their newest session). Ctrl-W: delete word. Esc / Ctrl-C: quit.

Markers: ● running background session, ◆ background session (stopped or done), ▶ open in a terminal.

## Index

Transcripts in `~/.claude/projects/*/*.jsonl` are scanned in parallel and cached in `~/.cache/claude-sessions/index.json`, keyed on mtime and size, so only changed transcripts are rescanned. Only metadata lines, your prompts and Claude's text replies are read; tool calls and tool output are skipped. `CLAUDE_CONFIG_DIR` and `XDG_CACHE_HOME` are respected.

## Development

```
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt
```

Development happens on a private GitLab instance; this GitHub repository is a read-only mirror of it. CI runs these checks plus a build on Rust 1.88, to keep the declared minimum version honest, in both places: `.gitlab-ci.yml` on GitLab and `.github/workflows/ci.yml` on GitHub. Keep the two in sync.

## Releasing

1. Bump `version` in `Cargo.toml` and run `cargo build` so `Cargo.lock` follows.
2. Commit, then tag and push: `git tag v0.2.0 && git push origin main v0.2.0`.

On both GitLab and GitHub the tag pipeline checks that the tag matches `Cargo.toml`, builds a static x86_64 Linux binary and publishes a release with the binary, its SHA-256 checksum and notes listing the commits since the previous tag (`tools/release-notes.sh`).

On GitHub, `release.yml` also builds both Arch packages from PKGBUILDs generated by `tools/aur-pkgbuild.sh` (`--bin` for `claude-sessions-bin`), checks that they install the same files, and pushes them to the AUR with the `AUR_SSH_PRIVATE_KEY` secret. Bump `pkgver` in `packaging/arch/PKGBUILD` along with `Cargo.toml`.

## License

[MIT](LICENSE)
