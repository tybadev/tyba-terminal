<div align="center">

<img src="docs/assets/tyba-logo.png" alt="TYBA" width="128" height="128">

# TYBA

**Your environment. Everything connected.**

An open-source terminal built around AI agents: Claude Code and Codex run free, like in any terminal, and TYBA is the best observer they have.

[![CI](https://img.shields.io/github/actions/workflow/status/tybadev/tyba-terminal/ci.yml?branch=main&label=ci&style=flat-square)](https://github.com/tybadev/tyba-terminal/actions/workflows/ci.yml)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey?style=flat-square)](#install)
[![Built with Tauri](https://img.shields.io/badge/built%20with-Tauri%202%20%2B%20Rust-24C8DB?style=flat-square)](https://v2.tauri.app)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue?style=flat-square)](LICENSE)

[Install](#install) · [How it works](#how-it-works) · [Security](#security-model) · [Development](#development) · [Docs](#documentation)

</div>

---

TYBA is a terminal. You run Claude Code, Codex or anything else in it, the way you would in any terminal: the agent is **free**, with your env and its own permission prompt. What TYBA adds is what a regular terminal can't see: what the agent is doing, when it needs you, what it changed, and several of them at once.

The one fixed exception is what can't be undone: an agent pushing to `main`/`master`, merging or approving a PR is refused. Always, without asking.

![TYBA](docs/assets/tyba-home.png)

## Why TYBA

- **Observes, without blocking.** Status, conversation history, subagents and each session's diff. Observing never blocks the agent.
- **Tells you when it needs you.** A permission request, a question or a finished turn becomes a system notification and an Inbox item. You answer in the agent's own prompt.
- **Many in parallel.** Tabs, panes and git worktrees, or Orbit: a canvas of connected agents, terminals and notes.
- **Review from local git.** The diff view is built from `.git` alone, with no GitHub round-trip: commit timeline, per-file summary and hunks loaded on demand.
- **A guardrail for the irreversible.** Hard-coded, not configurable, the same on every system.

## How it works

**1. Open a session.** A session is a shell in the folder you chose, like a regular terminal. To isolate the work in a separate copy of the repository, open it in a git worktree instead.

**2. Run the agent.** Type `claude` or `codex`, or let TYBA open it for you. The agent starts with your env and its own configuration, and the agent itself asks for permission: Claude Code's native prompt, Codex's sandbox and approval. TYBA doesn't ask again and approves nothing for you.

**3. Follow along.** TYBA reads what the agent does and shows it in the session: running, needs permission, waiting for you, finished. When the agent needs you, the pane gets a notice, the Inbox gets an item and the system shows a notification.

**4. See what changed.** The review is assembled from local git only. In a worktree session the diff is always against the base SHA pinned when the worktree was created, so what landed on `main` in the meantime doesn't get mixed in.

**5. Deliver.** Commit, push, local merge or pull request, from the review or from your own shell.

All state lives in the Rust core; the webview only renders it. On macOS and Linux, quitting the app kills nothing: the build and the agent keep running and come back when you open TYBA.

## Security model

The agent has the same power as any command you run in your shell. TYBA does not stack a jail or a second approval on top of the agent's own. What it keeps is a fixed guardrail, refused without asking, with no setting to unlock it:

| Action by an agent | How it is refused |
| --- | --- |
| Pushing to `main` or `master` | A TYBA `pre-push` hook every agent session gets through `core.hooksPath` in its env; it chains your own hooks |
| Merging or approving a PR/MR (`gh pr merge`, `glab mr merge`, `gh pr review --approve`, the same through the API or an MCP tool) | By the command's text or the tool's name |
| Turning the hook off (`--no-verify`, `-c core.hooksPath=…`, touching `GIT_CONFIG_*`) | By the command's text |

Also always on:

- Keys, tokens and JWTs are redacted before any history or notification reaches the local SQLite database.
- Closing a session kills its whole process group (`killpg`), not just the parent.

The guardrail protects against **mistakes**: the agent that, in the middle of a task, decides to publish to main or merge its own PR. It is **not** a boundary against an agent determined to get through, and it does not apply to you: a push you type yourself follows the normal path. Prompt injection that leads to a command you approve without reading is the same risk as running the agent in any other terminal.

Full threat model: [docs/SECURITY.md](docs/SECURITY.md). What is refused, in detail: [the guardrail](https://docs.tyba.dev/en/security/risk-classification).

## Install

**macOS 11+** — the `.dmg` ships as soon as the Apple Developer ID certificate lands: the pipeline verifies signature + notarization and refuses to publish an unsigned build (Gatekeeper would show it as "damaged"). Until then, build from source (see [Development](#development)).

**Linux** — download the `.deb`, `.rpm` or `.AppImage` from the [download page](https://www.tyba.dev/en/download):

```bash
sudo apt install ./Tyba_2.2.0_amd64.deb     # Debian / Ubuntu
sudo dnf install ./Tyba-2.2.0-1.x86_64.rpm  # Fedora
```

Arch and derivatives: use the `.AppImage` — there is no AUR package.

`bubblewrap` is required. TYBA runs inside it the `git` it uses itself (status, diff, review) and the file panel's language servers. Without it, the language servers don't start, and git is refused on any repository whose config makes git execute commands. Agents don't depend on it: they run free, like in your terminal. The `.deb`/`.rpm` packages pull it in for you; with the AppImage, install it yourself (`apt install bubblewrap`, or `pacman -S bubblewrap` on Arch). If your distro ships unprivileged user namespaces disabled (some hardened kernels, Debian with `kernel.unprivileged_userns_clone=0`), the same happens, and the refusal comes with a message explaining why. On other repositories, git then runs outside the jail.

**Windows** — download the `.exe` (installer) or `.msi` (managed install) from the [download page](https://www.tyba.dev/en/download). The binary is not signed yet: SmartScreen will warn — *More info → Run anyway*. Some features exist only on macOS and Linux; [the platform docs](https://docs.tyba.dev/en/security/platforms) list them.

Agents themselves are not bundled: install [Claude Code](https://claude.com/claude-code) or [Codex](https://developers.openai.com/codex/cli) separately and TYBA picks them up from your `PATH`.

## Stack

Tauri 2 (Rust) · React + TypeScript · Tailwind v4 · xterm.js · **Bun**

All state lives in the Rust core; the webview renders events and emits intents. PTY output is batched (~8-16ms) rather than emitted per chunk — `cargo build` output would otherwise make IPC serialization the bottleneck.

## Development

Prerequisites: [Bun](https://bun.sh), [Rust](https://rustup.rs), and the [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/) for your OS. On Linux, also `bubblewrap`.

```bash
bun install
bun tauri dev
```

Gates before opening a PR (CI runs the same):

```bash
cd src-tauri && cargo fmt --check && cargo clippy -- -D warnings && cargo test
bun run typecheck && bun test
./scripts/sandbox-linux-docker.sh   # exec tests for the Linux sandbox, in a container
```

See [CONTRIBUTING.md](CONTRIBUTING.md) before your first PR.

## Screenshots

Chip bar layout editor (Settings → Preferences):

![Settings — chip bar editor](docs/assets/tyba-settings-chips.png)

## Documentation

- **[Product docs](https://docs.tyba.dev)** — install, first session, every feature; pt-BR, English and Spanish
- [Architecture](docs/ARCHITECTURE.md) — data model, IPC, session lifecycle
- [Security](docs/SECURITY.md) — threat model and non-negotiable rules
- [Roadmap](docs/ROADMAP.md) — phases and exit criteria
- [TODO](docs/TODO.md) — what was deliberately left out of the launch, and why
- [CLAUDE.md](CLAUDE.md) — context for development with Claude Code

## License

[Apache-2.0](LICENSE)
</content>
