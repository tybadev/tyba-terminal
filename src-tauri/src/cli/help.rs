//! A ajuda da CLI: o `tyba --help` curto e o `tyba <comando> --help` com o
//! detalhe. Em inglês (a CLI é em inglês; só a interface do app é pt-BR).
//! Toda linha cabe em 80 colunas.

/// Os comandos que a CLI conhece, na ordem do `--help`.
pub const COMMANDS: &[&str] = &[
    "ls", "whoami", "capture", "events", "run", "wait", "send", "focus", "resize", "swap", "move",
    "close", "zoom", "skill", "help",
];

pub const GENERAL: &str = "\
tyba — control the open TYBA app from its terminals

Usage: tyba <command> [options]

Inspect
  ls                    List workspaces, panes and agent state
  whoami                Show the pane you are calling from
  capture <pane>        Print a pane's screen, secrets redacted
  events                Stream changes as they happen

Run
  run -- <command>      Open a tab and run a shell command in it
  wait <pane>           Wait for the pane's command to finish
  send <pane> <text>    Message an idle agent (Claude Code, Codex)

Layout
  focus <pane>          Bring a pane to the front
  resize <pane> <N>     Make a pane take N% of its split
  swap <pane> <pane>    Swap two panes
  move <pane> <dir> <other> [N]
                        Move a pane next to another
  close <pane>          Close a pane
  zoom <pane>           Toggle a pane's zoom

Agents
  skill [install]       Print or install the skill for Claude Code and Codex

Options
  --json                Machine-readable output (every command)
  -h, --help            Show help

<pane> is an id, a label, a position from `tyba ls`, or the end of an id.
Exit codes: 0 ok · 1 failed · 2 usage · 3 pane not found or ambiguous
            4 TYBA not running · 124 timed out · 130 interrupted

Run `tyba <command> --help` for details.";

const LS: &str = "\
tyba ls — list workspaces, panes and agent state

Usage: tyba ls [--json]

Prints each workspace of the open TYBA with its panes in screen order. A
pane running an agent shows the agent and its state: running, waiting for
you, idle, exited or failed.

Options
  --json    Stable JSON: {\"workspaces\": [{\"id\", \"name\", \"active\",
            \"panes\": [{\"id\", \"position\", \"label\", \"kind\", \"agent\"}]}]}

Examples
  tyba ls
  tyba ls --json | jq '.workspaces[].panes[] | select(.agent)'";

const WHOAMI: &str = "\
tyba whoami — show the pane you are calling from

Usage: tyba whoami [--json]

Reads TYBA_PANE from the environment and prints that pane's session,
workspace, label and folder. Exits 3 if the pane no longer exists in the
open TYBA, and 2 outside a TYBA pane.

Options
  --json    Machine-readable output

Example
  tyba whoami --json";

const CAPTURE: &str = "\
tyba capture — print a pane's screen, secrets redacted

Usage: tyba capture <pane> [--lines N] [--trim] [--unwrap] [--json]

Prints the pane's scrollback line by line, as on screen. Secrets (keys,
tokens, passwords) are redacted inside the app: raw text never leaves it.

Options
  --lines N    Only the last N lines
  --trim       Drop the blank lines at the end (the screen below the cursor)
  --unwrap     Join the lines the terminal wrapped at its width
  --json       {\"pane\": …, \"lines\": [ … ]}

Example
  tyba capture build --lines 80 --trim --unwrap";

const EVENTS: &str = "\
tyba events — stream changes as they happen

Usage: tyba events [--json]

Prints one line per change in the open TYBA (pane opened, closed or moved,
agent state) as it happens, until the app closes. It never exits on its
own: read it with a limit (`| head -n 1`) or in the background.

Options
  --json    One JSON line per change, with `seq` (no gaps within the
            connection) and `revision` (grows with every change in the
            app). If the CLI falls behind, it rereads the state and goes
            on; lines from the reread have no `seq`.

Example
  tyba events --json | head -n 1";

const RUN: &str = "\
tyba run — open a tab and run a shell command in it

Usage: tyba run [--wait] [--split] [--cwd DIR] [--idempotency-key K]
                [--json] -- <command>

Opens a new tab with a shell and types <command> into it, where the person
can watch it. <command> is one shell line: quote pipes and redirects.

Options
  --wait                 Wait for the command, print its output (redacted)
                         and exit with its exit code
  --split                Split your pane side by side instead of opening a
                         tab; the focus stays with you (needs TYBA_PANE)
  --cwd DIR              The new shell's folder (relative to yours)
  --idempotency-key K    Repeating the same request with the same key
                         returns the first answer instead of running again
                         (for 10 min; 1–128 chars of A-Z a-z 0-9 . _ : -)
  --json                 {\"pane\": …, \"exit_code\": …, \"lines\": [ … ]}

Limits
  The command goes through TYBA's guardrail: merging or approving a PR,
  --no-verify and touching core.hooksPath or GIT_CONFIG_* are refused. The
  shell starts with TYBA's pre-push hook, which blocks pushes to main. One
  line only: no newline, TAB or control characters. Needs bash or zsh.

Examples
  tyba run --wait -- 'cargo test 2>&1 | tail -40'
  tyba run --split --cwd web -- bun dev";

const WAIT: &str = "\
tyba wait — wait for the pane's command to finish

Usage: tyba wait <pane> [--for DURATION] [--json]

Waits for the command running in <pane> to finish and exits with its code.
If the shell is already at the prompt, exits at once with the last
command's code (0 if none ran). Needs a bash or zsh pane.

Options
  --for DURATION    Give up after DURATION: 500ms, 30s, 5m, 1h (a bare
                    number is seconds). Exits 124; the command keeps running
  --json            {\"pane\": …, \"exit_code\": …, \"waited\": true|false}

Example
  tyba wait build --for 10m";

const SEND: &str = "\
tyba send — message an idle agent (Claude Code, Codex)

Usage: tyba send <pane> [--idempotency-key K] [--json] [--] <text>

Types <text> into the agent in <pane> and presses Enter, only while the
agent is idle waiting for you. Exits 0 once the agent starts the turn, 1
otherwise.

Options
  --idempotency-key K    Same key and request: returns the first answer
                         instead of sending again (for 10 min)
  --json                 {\"pane\": …, \"delivered\": true|false}

Limits
  Refused: a shell pane; an agent that is working or asking for
  permission; text starting with `!` (the agent's shell mode) or `/`
  (slash commands); a bare `exit` or `quit`; more than one line or control
  characters; anything the guardrail refuses (see `tyba run --help`). It
  never answers a permission prompt.

Example
  tyba send 2 'run the tests and tell me if they pass'";

const FOCUS: &str = "\
tyba focus — bring a pane to the front

Usage: tyba focus <pane> [--json]
       tyba focus --left|--right|--up|--down|--back [--json]

Moves the focus (workspace, tab and pane) to <pane>. With a direction,
focuses the neighbour of the focused pane on that side; --back returns to
the pane that had the focus before.

Examples
  tyba focus api
  tyba focus --left";

const RESIZE: &str = "\
tyba resize — make a pane take N% of its split

Usage: tyba resize <pane> <N> [--json]

<N> goes from 10 to 90 (a trailing % is fine). Fails if the pane is alone
in its tab.

Example
  tyba resize 2 30";

const SWAP: &str = "\
tyba swap — swap two panes

Usage: tyba swap <pane> <pane> [--json]

Swaps the places of the two panes; the focus stays on the same tab.

Example
  tyba swap 1 3";

const MOVE: &str = "\
tyba move — move a pane next to another

Usage: tyba move <pane> <left|right|up|down> <other> [N] [--json]

Moves <pane> to that side of <other>, even into another tab, keeping its
process. N (10–90) is the share it takes there. The spot it left closes
like the × in the app (a tab left empty closes). Refuses to take the last
pane out of a workspace.

Example
  tyba move 2 right api 40";

const CLOSE: &str = "\
tyba close — close a pane

Usage: tyba close <pane> [--json]

Closes the pane like the × in the app. Refuses a pane whose agent is
running or waiting for you: close that one from the app.

Example
  tyba close build";

const ZOOM: &str = "\
tyba zoom — toggle a pane's zoom

Usage: tyba zoom <pane> [--json]

Marks the pane as maximized in its tab and focuses it; run it again to
undo. For now only in the app's state: the screen does not draw the zoom
yet.

Example
  tyba zoom api";

const SKILL: &str = "\
tyba skill — print or install the tyba skill for Claude Code and Codex

Usage: tyba skill
       tyba skill install

`tyba skill` prints the skill (SKILL.md) that teaches agents this CLI.
`tyba skill install` writes it to <home>/skills/tyba/SKILL.md for each
agent that is installed (CLAUDE_CONFIG_DIR or ~/.claude, CODEX_HOME or
~/.codex). It never overwrites a SKILL.md that tyba did not write. Run it
again after updating TYBA.";

/// A ajuda detalhada de `command`; `None` para comando desconhecido.
pub fn command(command: &str) -> Option<&'static str> {
    Some(match command {
        "ls" => LS,
        "whoami" => WHOAMI,
        "capture" => CAPTURE,
        "events" => EVENTS,
        "run" => RUN,
        "wait" => WAIT,
        "send" => SEND,
        "focus" => FOCUS,
        "resize" => RESIZE,
        "swap" => SWAP,
        "move" => MOVE,
        "close" => CLOSE,
        "zoom" => ZOOM,
        "skill" => SKILL,
        "help" => GENERAL,
        _ => return None,
    })
}

/// Os cabeçalhos de seção que ficam em negrito no TTY.
const SECTIONS: &[&str] = &[
    "Inspect", "Run", "Layout", "Agents", "Options", "Limits", "Example", "Examples",
];

/// O texto da ajuda, com os cabeçalhos em negrito quando `bold` (stdout é
/// TTY e `NO_COLOR` não está definido).
pub fn styled(text: &str, bold: bool) -> String {
    if !bold {
        return text.to_string();
    }
    const ON: &str = "\x1b[1m";
    const OFF: &str = "\x1b[0m";
    text.lines()
        .map(|line| {
            if SECTIONS.contains(&line) {
                format!("{ON}{line}{OFF}")
            } else if let Some(rest) = line.strip_prefix("Usage:") {
                format!("{ON}Usage:{OFF}{rest}")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Distância de edição (Levenshtein), para o "Did you mean".
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            cur.push((prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// A segunda linha do "unknown command": um argumento seguinte que já é
/// comando (`tyba session ls` → `tyba ls`), senão o comando mais perto por
/// distância de edição (até 2), senão o `--help`.
pub fn suggestion(args: &[String]) -> String {
    let rest = args.get(1..).unwrap_or_default();
    if let Some(i) = rest.iter().position(|a| COMMANDS.contains(&a.as_str())) {
        return format!("Did you mean 'tyba {}'?", rest[i..].join(" "));
    }
    let typed = args.first().map(String::as_str).unwrap_or("");
    COMMANDS
        .iter()
        .filter(|c| **c != "help")
        .map(|c| (distance(typed, c), *c))
        .filter(|(d, _)| *d <= 2)
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| format!("Did you mean 'tyba {c}'?"))
        .unwrap_or_else(|| "Run 'tyba --help' to see all commands.".into())
}
