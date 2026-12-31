//! A ajuda da CLI: o `tyba --help` curto e o `tyba <comando> --help` com o
//! detalhe. Em inglês (a CLI é em inglês; só a interface do app é pt-BR).
//! Toda linha cabe em 80 colunas.

/// Os comandos que a CLI conhece, na ordem do `--help`.
pub const COMMANDS: &[&str] = &[
    "ls", "session", "tab", "pane", "hosts", "whoami", "capture", "events", "run", "wait", "send",
    "split", "new-tab", "rename", "focus", "resize", "swap", "move", "close", "zoom", "skill",
    "help",
];

/// Os comandos que são grupo (`tyba session ls`) e os subcomandos de cada.
const GROUPS: &[(&str, &[&str])] = &[("session", &["ls"]), ("tab", &["ls"]), ("pane", &["ls"])];

/// Os subcomandos de `command`, se ele for um grupo.
pub fn subcommands(command: &str) -> Option<&'static [&'static str]> {
    GROUPS
        .iter()
        .find(|(group, _)| *group == command)
        .map(|(_, subs)| *subs)
}

pub const GENERAL: &str = "\
tyba — control the open TYBA app from its terminals

Usage: tyba <command> [options]

Sessions
  ls                    Show sessions, tabs and panes as a tree
  session ls            List sessions: label and short id
  tab ls [-s S]         List tabs, of every session or of S
  pane ls [-s S] [-t T]
                        List panes, numbered inside S or T
  hosts                 List paired devices on the tailnet

Inspect
  whoami                Show the pane you are calling from
  capture <pane>        Print a pane's screen, secrets redacted
  events                Stream changes as they happen

Run
  run -- <command>      Open a tab and run a shell command in it
  wait <pane>           Wait for the pane's command to finish
  send <pane> <text>    Message an idle agent (Claude Code, Codex)

Layout
  split [<pane>]        Split a pane (yours by default) and open a shell
  new-tab               Open a tab with a shell
  rename <pane> <name>  Rename a pane; -t T or -s S rename a tab or session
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
  -s, --session <S>     Look for <pane> in session S (`run`, `new-tab`:
                        open there)
  -t, --tab <T>         Look for <pane> in tab T (`run`: split it;
                        `rename` without <pane>: rename T)
  -S, --server <D>      Read paired device D over the tailnet (`ls`
                        commands, `capture`, `wait`, `events`)
  --json                Machine-readable output (every command)
  -h, --help            Show help

<pane> is an id, a label, a position from `tyba ls`, or the end of an id.
Sessions and tabs are named the same way (`tyba session ls`, `tyba tab ls`).
With -s or -t, a position counts inside that session or tab.

In a remote session (SSH or tailnet), tyba talks to the TYBA showing it and
only reaches that machine's panes: ls, whoami, capture, wait, send, split
and new-tab work; run, rename, focus, resize, swap, move, close, zoom,
hosts, events, `skill install` and -S are refused.

Exit codes: 0 ok · 1 failed · 2 usage · 3 not found or ambiguous
            4 TYBA not running · 124 timed out · 130 interrupted

Run `tyba <command> --help` for details.";

const LS: &str = "\
tyba ls — show sessions, tabs and panes as a tree

Usage: tyba ls [--json]

Prints each session of the open TYBA (the sidebar), its tabs and the panes
of each tab in screen order. A pane's number is its position across all
sessions. A pane running an agent shows the agent and its state: running,
waiting for you, idle, exited or failed.

Options
  --json    Stable JSON: {\"sessions\": [{\"id\", \"short_id\", \"label\",
            \"active\", \"tabs\": [{\"id\", \"short_id\", \"position\",
            \"label\", \"active\", \"panes\"}], \"panes\": [{\"id\",
            \"position\", \"tab\", \"label\", \"kind\", \"agent\"}]}]}
            Deprecated, kept for old scripts: \"workspaces\" (the same
            list as \"sessions\") and \"name\" (the same as \"label\").

Examples
  tyba ls
  tyba ls --json | jq '.sessions[].panes[] | select(.agent)'";

const SESSION: &str = "\
tyba session ls — list sessions: label and short id

Usage: tyba session ls [--json]

One line per session, in sidebar order: its label, its short id (the end
of its id, 6 characters or more when two would clash), and how many tabs
and panes it has. * marks the active session. Pass a label, a short id or
a row number to -s.

With TYBA closed, it lists what the session daemon keeps (macOS, Linux);
--json then adds \"source\": \"daemon\".

With -S D, it lists the sessions of paired device D over the tailnet (see
`tyba hosts`; needs TYBA open here and on D). Read-only; --json adds
\"source\": \"host\" and \"host\": {\"id\", \"name\"}.

Options
  -S, --server D    The sessions of paired device D
  --json    {\"sessions\": [{\"id\", \"short_id\", \"label\", \"active\",
            \"tabs\", \"panes\"}]}

Examples
  tyba session ls
  tyba session ls -S tyba-a1b2c3";

const TAB: &str = "\
tyba tab ls — list tabs

Usage: tyba tab ls [-s S] [--json]

One line per tab, in tab-bar order: its session, its position inside the
session (#), label, short id and how many panes it has. * marks the
focused tab of each session.

With TYBA closed, it lists what the session daemon keeps (macOS, Linux);
an untitled terminal tab has no label, and --json adds
\"source\": \"daemon\".

With -S D, it lists them on paired device D over the tailnet (see
`tyba hosts`; needs TYBA open here and on D). Read-only, from D's session
list: panes have no label or agent and kind `unknown`. --json adds
\"source\": \"host\" and \"host\": {\"id\", \"name\"}.

Options
  -s, --session S    Only the tabs of session S
  -S, --server D     The tabs of paired device D
  --json             {\"tabs\": [{\"session\", \"session_label\", \"id\",
                     \"short_id\", \"position\", \"label\", \"active\",
                     \"panes\"}]}

Example
  tyba tab ls -s api";

const PANE: &str = "\
tyba pane ls — list panes

Usage: tyba pane ls [-s S] [-t T] [--json]

One line per pane, in screen order. # is the number <pane> takes with the
same -s and -t: inside tab T, else inside session S, else across all
sessions (as in `tyba ls`).

With TYBA closed, it lists what the session daemon keeps (macOS, Linux):
panes have no label or agent and kind `unknown`, and --json adds
\"source\": \"daemon\".

With -S D, it lists them on paired device D over the tailnet (see
`tyba hosts`; needs TYBA open here and on D). Read-only, from D's session
list: panes have no label or agent and kind `unknown`. --json adds
\"source\": \"host\" and \"host\": {\"id\", \"name\"}.

Options
  -s, --session S    Only the panes of session S
  -t, --tab T        Only the panes of tab T
  -S, --server D     The panes of paired device D
  --json             {\"panes\": [{\"id\", \"position\", \"session\",
                     \"session_label\", \"tab\", \"tab_position\",
                     \"label\", \"kind\", \"agent\"}]}

Example
  tyba pane ls -s api -t 2";

const HOSTS: &str = "\
tyba hosts — list paired devices on the tailnet

Usage: tyba hosts [--json]

One line per device paired with this TYBA over the tailnet: its name on
the tailnet, its id, and whether it is connected here now or must be
paired again. Pass the name or the id to -S (`tyba session ls -S D`).
Needs TYBA open, with the tailnet on.

Options
  --json    [{\"id\", \"name\", \"needs_repair\", \"connected_here\",
            \"last_used_at\"}]

Example
  tyba hosts";

const WHOAMI: &str = "\
tyba whoami — show the pane you are calling from

Usage: tyba whoami [--json]

Reads TYBA_PANE from the environment and prints that pane's session, tab,
label and folder. Exits 3 if the pane no longer exists in the open TYBA,
and 2 outside a TYBA pane.

Options
  --json    {\"pane\", \"exists\", \"session_id\", \"session_short_id\",
            \"session_label\", \"tab_id\", \"tab_position\", \"tab_label\",
            \"label\", \"cwd\"}. Deprecated: \"workspace\" (the same as
            \"session_label\") and \"session\" (TYBA_SESSION, the pane id)

Example
  tyba whoami --json";

const CAPTURE: &str = "\
tyba capture — print a pane's screen, secrets redacted

Usage: tyba capture [-S D] [-s S] [-t T] <pane> [--lines N] [--trim]
                    [--unwrap] [--json]

Prints the pane's scrollback line by line, as on screen. Secrets (keys,
tokens, passwords) are redacted inside the app: raw text never leaves it.

Options
  -S, --server D     A pane of paired device D, over the tailnet. Its
                     recent output is redacted here, by this TYBA; JSON
                     adds \"host\"
  -s, --session S    Look for <pane> in session S; a number is then the
                     pane's position inside S
  -t, --tab T        Look for <pane> in tab T; a number counts inside T
  --lines N          Only the last N lines
  --trim             Drop the blank lines at the end (below the cursor)
  --unwrap           Join the lines the terminal wrapped at its width
  --json             {\"pane\": …, \"lines\": [ … ]}

Examples
  tyba capture build --lines 80 --trim --unwrap
  tyba capture -s api 2 --trim";

const EVENTS: &str = "\
tyba events — stream changes as they happen

Usage: tyba events [-S D] [--json]

Prints one line per change in the open TYBA (pane opened, closed or moved,
agent state) as it happens, until the app closes. It never exits on its
own: read it with a limit (`| head -n 1`) or in the background.

Options
  -S, --server D
            The changes of paired device D, over the tailnet, checked
            every 2 s (no agent state). Exits 1 if D stops answering
  --json    One JSON line per change, with `seq` (no gaps within the
            connection) and `revision` (grows with every change in the
            app). If the CLI falls behind, it rereads the state and goes
            on; lines from the reread have no `seq`.

Example
  tyba events --json | head -n 1";

const RUN: &str = "\
tyba run — open a tab and run a shell command in it

Usage: tyba run [--wait] [--split | -s S] [-t T] [--cwd DIR]
                [--idempotency-key K] [--json] -- <command>

Opens a new tab with a shell and types <command> into it, where the person
can watch it. <command> is one shell line: quote pipes and redirects.

Options
  --wait                 Wait for the command, print its output (redacted)
                         and exit with its exit code
  --split                Split your pane side by side instead of opening a
                         tab; the focus stays with you (needs TYBA_PANE)
  -s, --session S        Open the tab in session S instead of the active one
  -t, --tab T            Split the focused pane of tab T instead of opening
                         a tab (with -s, T counts inside S)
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

Usage: tyba wait [-S D] [-s S] [-t T] <pane> [--for DURATION] [--json]

Waits for the command running in <pane> to finish and exits with its code.
If the shell is already at the prompt, exits at once with the last
command's code (0 if none ran). Needs a bash or zsh pane.

Options
  -S, --server D     A pane of paired device D, over the tailnet (its
                     TYBA shell marks must be in its recent output)
  -s, --session S    Look for <pane> in session S (a number counts in S)
  -t, --tab T        Look for <pane> in tab T (a number counts in T)
  --for DURATION     Give up after DURATION: 500ms, 30s, 5m, 1h (a bare
                     number is seconds). Exits 124; the command keeps
                     running
  --json             {\"pane\": …, \"exit_code\": …, \"waited\": true|false}

Example
  tyba wait build --for 10m";

const SEND: &str = "\
tyba send — message an idle agent (Claude Code, Codex)

Usage: tyba send [-s S] [-t T] <pane> [--idempotency-key K] [--json]
                 [--] <text>

Types <text> into the agent in <pane> and presses Enter, only while the
agent is idle waiting for you. Exits 0 once the agent starts the turn, 1
otherwise.

Options
  -s, --session S        Look for <pane> in session S (a number counts in S)
  -t, --tab T            Look for <pane> in tab T (a number counts in T)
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

const SPLIT: &str = "\
tyba split — split a pane and open a shell in the new one

Usage: tyba split [-s S] [-t T] [<pane>] [--right|--down]
                  [--idempotency-key K] [--json] [-- <command>]

Splits <pane> (yours, from TYBA_PANE, when left out) and opens a shell in
the new pane, in the folder of the pane it split. With -- <command>, types
the command into it like `tyba run`. Prints the new pane's id. The focus
stays where it was.

Options
  --right                The new pane goes to the right (default)
  --down                 The new pane goes below
  -s, --session S        Look for <pane> in session S (a number counts in S)
  -t, --tab T            Look for <pane> in tab T (a number counts in T)
  --idempotency-key K    Same key and request: returns the first answer
                         instead of opening again (for 10 min)
  --json                 {\"pane\": …}

Limits
  <command> goes through the same guardrail as `tyba run` (see `tyba run
  --help`): one line, nothing the guardrail refuses. The shell starts with
  TYBA's pre-push hook. Outside a TYBA pane, name the pane.

Examples
  tyba split --down
  tyba split api -- bun dev";

const NEW_TAB: &str = "\
tyba new-tab — open a tab with a shell

Usage: tyba new-tab [-s S] [--idempotency-key K] [--json] [-- <command>]

Opens a new tab with a shell, in the active session or in S. With
-- <command>, types the command into it like `tyba run`. Prints the new
pane's id.

Options
  -s, --session S        Open the tab in session S
  --idempotency-key K    Same key and request: returns the first answer
                         instead of opening again (for 10 min)
  --json                 {\"pane\": …}

Limits
  <command> goes through the same guardrail as `tyba run` (see `tyba run
  --help`). The shell starts with TYBA's pre-push hook.

Examples
  tyba new-tab
  tyba new-tab -s web -- bun dev";

const RENAME: &str = "\
tyba rename — rename a pane, a tab or a session

Usage: tyba rename [-s S] [-t T] <pane> [--] <name> [--json]
       tyba rename [-s S] -t T [--] <name> [--json]
       tyba rename -s S [--] <name> [--json]

With <pane>, renames the pane (its label in `tyba ls`), and -s/-t only say
where to look for it. Without <pane>, renames tab T, or else session S.
Quote a name with spaces; put -- before a name that starts with -. An
empty name (\"\") clears a tab's name: it shows its folder again. Prints
nothing on success.

Limits
  One line, no invisible or text-direction characters. A name of digits
  only, or one that reads as an id (or the end of an id) of a session, tab
  or pane, is refused: other commands would find it instead.

Options
  -s, --session S    The session (or where to look for <pane> or T)
  -t, --tab T        The tab (or where to look for <pane>)
  --json             {\"kind\": \"pane\"|\"tab\"|\"session\", \"id\": …,
                     \"name\": …}

Examples
  tyba rename 2 build
  tyba rename -t 1 'api server'
  tyba rename -t 1 ''
  tyba rename -s web frontend";

const FOCUS: &str = "\
tyba focus — bring a pane to the front

Usage: tyba focus [-s S] [-t T] <pane> [--json]
       tyba focus --left|--right|--up|--down|--back [--json]

Moves the focus (session, tab and pane) to <pane>. With a direction,
focuses the neighbour of the focused pane on that side; --back returns to
the pane that had the focus before.

Options
  -s, --session S    Look for <pane> in session S (a number counts in S)
  -t, --tab T        Look for <pane> in tab T (a number counts in T)

Examples
  tyba focus api
  tyba focus --left";

const RESIZE: &str = "\
tyba resize — make a pane take N% of its split

Usage: tyba resize [-s S] [-t T] <pane> <N> [--json]

<N> goes from 10 to 90 (a trailing % is fine). Fails if the pane is alone
in its tab.

Options
  -s, --session S    Look for <pane> in session S (a number counts in S)
  -t, --tab T        Look for <pane> in tab T (a number counts in T)

Example
  tyba resize 2 30";

const SWAP: &str = "\
tyba swap — swap two panes

Usage: tyba swap [-s S] [-t T] <pane> <pane> [--json]

Swaps the places of the two panes; the focus stays on the same tab.

Options
  -s, --session S    Look for both panes in session S
  -t, --tab T        Look for both panes in tab T

Example
  tyba swap 1 3";

const MOVE: &str = "\
tyba move — move a pane next to another

Usage: tyba move [-s S] [-t T] <pane> <left|right|up|down> <other> [N]
                 [--json]

Moves <pane> to that side of <other>, even into another tab, keeping its
process. N (10–90) is the share it takes there. The spot it left closes
like the × in the app (a tab left empty closes). Refuses to take the last
pane out of a session.

Options
  -s, --session S    Look for both panes in session S
  -t, --tab T        Look for both panes in tab T

Example
  tyba move 2 right api 40";

const CLOSE: &str = "\
tyba close — close a pane

Usage: tyba close [-s S] [-t T] <pane> [--json]

Closes the pane like the × in the app. Refuses a pane whose agent is
running or waiting for you: close that one from the app.

Options
  -s, --session S    Look for <pane> in session S (a number counts in S)
  -t, --tab T        Look for <pane> in tab T (a number counts in T)

Example
  tyba close build";

const ZOOM: &str = "\
tyba zoom — toggle a pane's zoom

Usage: tyba zoom [-s S] [-t T] <pane> [--json]

Marks the pane as maximized in its tab and focuses it; run it again to
undo. For now only in the app's state: the screen does not draw the zoom
yet.

Options
  -s, --session S    Look for <pane> in session S (a number counts in S)
  -t, --tab T        Look for <pane> in tab T (a number counts in T)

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
        "session" => SESSION,
        "tab" => TAB,
        "pane" => PANE,
        "hosts" => HOSTS,
        "whoami" => WHOAMI,
        "capture" => CAPTURE,
        "events" => EVENTS,
        "run" => RUN,
        "wait" => WAIT,
        "send" => SEND,
        "split" => SPLIT,
        "new-tab" => NEW_TAB,
        "rename" => RENAME,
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
    "Sessions", "Inspect", "Run", "Layout", "Agents", "Options", "Limits", "Example", "Examples",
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

/// A segunda linha do "unknown command": um grupo quase igual ao digitado
/// (`tyba sessions` e o antigo `tyba workspace` → `tyba session ls`), senão
/// um argumento seguinte que já é comando (`tyba x ls` → `tyba ls`), senão o
/// comando mais perto por distância de edição (até 2), senão o `--help`.
pub fn suggestion(args: &[String]) -> String {
    let rest = args.get(1..).unwrap_or_default();
    let typed = match args.first().map(String::as_str).unwrap_or("") {
        "workspace" | "workspaces" => "session",
        typed => typed,
    };
    if let Some((group, subs)) = GROUPS.iter().find(|(g, _)| distance(typed, g) <= 1) {
        let sub = rest
            .first()
            .map(String::as_str)
            .filter(|s| subs.contains(s))
            .unwrap_or(subs[0]);
        return format!("Did you mean 'tyba {group} {sub}'?");
    }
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
