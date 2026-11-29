# Agent and contributor workflow

This is the shared procedure for any coding agent or person working on Print Partner. It needs a shell, Git, Python 3, and the toolchains in [AGENTS.md](../../AGENTS.md). The repo skills in `.claude/skills/` link to the sections below.

The rules in AGENTS.md apply everywhere in this page.

## Start from a task brief

Notion holds goals and decisions and stays authoritative. Linear tracks execution. [Contributing](contributing.md#sources-of-truth) names both. You don't need Notion or Linear credentials when the task owner gives you an exported brief: a reviewed copy of the ticket and its linked plan, pasted into the prompt, the PR description, or a file outside the checkout.

A brief needs these fields:

| Field | Contents |
| --- | --- |
| Source | Notion page URL, Linear ID if any, and the export date |
| Base | The commit SHA the brief was written against |
| Goal | What the change must achieve, in one or two sentences |
| Acceptance criteria | Checkable conditions for done |
| Invariants | Operation owner, flag modes, and the SQLite, ID, and recovery rules that apply |
| Tests and evidence | Commands to run and screenshots or recordings to attach |
| Status | What is done and the next action |
| Open decisions | Unresolved questions and who decides each one |

### Ticket spec

A Linear ticket to start from has these sections, in this order. A ticket missing one goes back to the owner before work starts.

| Section | Contents |
| --- | --- |
| Context | One or two sentences: which step of [the daily loop](../product/daily-loop.md) or which bug this serves, and what exists in the code today, with paths |
| What | The change, as a short list of behaviours |
| Acceptance | Conditions a person or a test can observe at the operation's interface: a route, an MCP tool, a screen, a command. Name the state before and after |
| Not in this ticket | Nearby work that is left out, and where it lives |
| Interfaces | The routes, MCP tools, tables or files the change adds or alters, and the crate that owns each ([Architecture](../architecture.md#operation-families-and-write-ownership)) |
| Data-loss | Whether the change touches import, schema, backup and restore, Checkoff, send, or Accept and publication ([who merges](definition-of-done.md#who-merges)) |
| Prerequisites | Tickets that must merge first |

Acceptance describes what the owner or a caller can observe. It does not name test functions or require matching Node's output; [Parity scope](definition-of-done.md#parity-scope) says when Node's behaviour counts.

The owner copies only what the task needs. Tokens, cookies, pairing secrets, customer files, personal data, and unrelated private pages stay out of the brief. Exports are made by hand and reviewed; nothing syncs Notion into the repository.

A brief is a snapshot. Stop and ask the owner before you continue when:

- a field is missing or says "TBD";
- files the task touches changed on `main` after the base SHA;
- the brief disagrees with the code, [Architecture](../architecture.md), an ADR, or AGENTS.md;
- you can read the Notion page and it differs from the export.

Report the conflict and the facts on each side. The owner decides which wins and updates the source.

When you stop with work in flight, push the branch and say what is true at that head, the next step, and any decision a later session must not undo. Put that in the PR description. Session notes, chat history, and `/tmp` files are gone for the next reader.

## Set up and run checks

AGENTS.md lists the setup and check commands. `just` is a convenience; `python3 scripts/local-ci.py` takes the same arguments as `just ci`. On Linux, the [development container](devcontainer.md) provides the pinned toolchains and native libraries. Don't install system packages on your own machine just to run a check.

Python checks need the pinned packages in `requirements-dev.txt`: Ruff, and PyYAML for the tests that read workflow and fleet YAML. Install them in a disposable virtual environment outside the checkout, never with `sudo` or into the system Python:

```sh
python3 -m venv "${TMPDIR:-/tmp}/pp-dev-venv"
"${TMPDIR:-/tmp}/pp-dev-venv/bin/pip" install -r requirements-dev.txt
PATH="${TMPDIR:-/tmp}/pp-dev-venv/bin:$PATH" python3 scripts/local-ci.py --only local-ci-self-test,python-lint --fail-on-skip
```

Local checks depend on the push (owner decision, 2026-11-12):

| Push | Run locally before it |
| --- | --- |
| First push of a PR | A normal PR runs `just ci --fast`. A data-loss change, as [who merges](definition-of-done.md#who-merges) defines it, runs the full `just ci`. |
| Merge of `main` that was clean, or resolved by keeping both sides without editing logic | Format check, and clippy for the crates the PR changes. For a web or UI PR, the lint and typecheck of the packages it changes. |
| Review fix, or a merge of `main` where you edited logic to resolve a conflict | The row above, plus the tests of the crates or packages the fix touched. |

The Rust commands for the last two rows, from the repository root, once per changed crate:

```sh
cargo fmt --manifest-path rust/Cargo.toml --all --check
cargo clippy --manifest-path rust/Cargo.toml -p <crate> --all-targets -- -D warnings
cargo nextest run --manifest-path rust/Cargo.toml -p <crate>   # review fix only
```

- Image crates compile `desktop_rebuild` by default, so leave the flag off for them. For `pp-desktop` and `pp-drivers`, pass `--features desktop_rebuild`. `--no-default-features` builds the old path of an image crate.
- These commands do not build or check the desktop web assets, which `pp-compat` embeds and the runtime tests read. If the merge or the fix changed anything under `web/`, run `just ci --only web-assets` first.

For the last two rows, hosted CI at the pushed head is the full check: do not rerun `just ci --fast` or `just ci`. Local runs share each machine's cargo queue and took 80 to 90 minutes when this was decided, and every landing on `main` made open PRs pay that again. If hosted CI fails, fix it and push again; that push is not a review round. In the PR description, list the commands you ran, their summaries, and for the last two rows that hosted CI is the full check. [Run the required checks with one command](ci.md#run-the-required-checks-with-one-command) says what `--fast` leaves out.

### Rust sandbox environment

When running Rust builds, Clippy, or unit tests in a clean worktree or sandbox, match the directory permissions and manifest setup documented in [Rust core](../../rust/AGENTS.md#sandbox-test-environment):

```sh
umask 0022
mkdir -p "$HOME/.cache/pp-tmp" && chmod 700 "$HOME/.cache/pp-tmp"
export TMPDIR="$HOME/.cache/pp-tmp"
printf '{}' > "$TMPDIR/pp-manifest.json"
export PP_DESKTOP_RELEASE_MANIFEST="$TMPDIR/pp-manifest.json"
```

Remove the temporary manifest file after the run. Runtime tests that launch Node or verify release bytes need the real `rust/bundle-manifest.json` and `PP_TEST_NODE` from [Run a job locally](ci.md#run-a-job-locally) instead of `{}`.

Every Rust PR also checks workspace edges and the ast-grep ratchet ([Ast-grep ratchet](../../rust/AGENTS.md#ast-grep-ratchet)):

```sh
python3 rust/scripts/check-boundaries.py
python3 -B rust/scripts/check-ast-grep.py
```

A full local CI run exits 0 even when steps print SKIP, because a tool or platform is missing. A SKIP is not a pass. List each one in the PR description. For steps that must run on your machine, add `--fail-on-skip`:

```sh
python3 scripts/local-ci.py --list
python3 scripts/local-ci.py --only <step-ids> --fail-on-skip
```

`just guidance` checks local links and heading anchors in every tracked Markdown page; checks titles, skill metadata and Git trackability in AGENTS.md, this page and the repo skills; and runs the safety guard tests. The [CI guide](ci.md) maps each hosted check to a local command.

## Safety guard

`scripts/agent-guard.py` checks one shell command, file edit, or patch before it runs. It refuses actions reserved for the maintainer. Exit 0 allows the operation. Exit 2 refuses it, or rejects input it does not understand, with the reason on stderr.

Claude Code runs it through `.claude/hooks/guard.py` after you add the hook settings in [Claude Code](#claude-code). Grok and the Cursor CLI read the same Claude settings and run the adapter for their shell tools. OpenCode and Pi don't read Claude hook settings. For them and any other runner, configure the runner's pre-tool hook to call the guard, or run it yourself before any `git` or `gh` command that pushes, merges, publishes, or changes settings, and before editing environment, Git, or generated files.

```sh
python3 -B scripts/agent-guard.py command --cwd "$PWD" 'git push -u origin HEAD:chore/topic'
python3 -B scripts/agent-guard.py command - < command.sh
python3 -B scripts/agent-guard.py file web/.env.local docs/guide.md
python3 -B scripts/agent-guard.py patch change.patch
```

A hook adapter can send one JSON object on stdin to `python3 -B scripts/agent-guard.py json`. Each operation needs exactly these fields, all strings:

```json
{"operation": "command", "command": "git push origin HEAD:topic", "cwd": "/abs/checkout"}
{"operation": "file", "path": "/abs/checkout/docs/guide.md"}
{"operation": "patch", "patch": "*** Update File: /abs/checkout/a.py\n..."}
```

The guard rejects other operations, missing or extra fields, a relative or missing `cwd`, an empty path, and a patch with no `*** Add File:`, `*** Update File:`, `*** Delete File:`, or `*** Move to:` line. A unified diff has none of those lines, so the guard rejects it rather than leave its paths unchecked. A `cwd` that contains `..` is resolved through symlinks first, as the kernel does when it enters the directory; any other `cwd` is used as given, like the shell's logical `$PWD`. Map your runner's shell tool to `command`, its file writes to `file`, and its patch tool to `patch`; never pass a tool through unchecked.

The guard refuses pull-request merges, force pushes, pushes to `main`, release publishing or editing, tag pushes, and hook bypasses. It also refuses edits to real `.env` files, Git metadata, generated manifests, and the Claude Code settings and hooks that run the guard: `.claude/settings.json`, `.claude/settings.local.json`, and `.claude/hooks/`.

The guard still recognizes the [historical scoring workflow](score-records.md). Follow [Who merges](definition-of-done.md#who-merges) for the current GitHub review process.

One checkout is exempt, and no guard rule was removed. `PP_COORDINATOR_WORKTREE` must be an absolute path, it must be the git top level of the checkout, and that top level must sit outside `/persist/worktrees/t3`. From that checkout, and only from there, the guard allows `gh pr merge <number> --squash --match-head-commit <40-character sha>` and a command that names `pp-review-gate` or `pp-score`. A path in the guard's sensitive class still needs the two scores `scripts/merge-classes.json` requires. This process does not use that checkout. Chad merges.

A scorer worktree is the one other exception, and it is narrower. It is a checkout whose Git top level has a branch named `t3/score-<pr>-<seat>-<yyyymmdd>` checked out, the branch the score tail gives each scorer thread, with `GIT_DIR` and `GIT_WORK_TREE` unset. From there a command may name `pp-score`, so the scorer posts its own record as a new comment (`gh pr comment`, `gh issue comment`, or a `gh api` POST to `issues/<n>/comments`). Everything else stays refused there: naming `pp-review-gate`, editing or deleting a comment, and merging. Any other branch, including `t3/score-x`, is a lane. Under GRE-1280's threat model the branch name is enough; it does not stop an agent that renames its branch to get past the guard.

- `git push` needs an explicit branch refspec and common options spelled in full. Write push destinations literally. The guard refuses a destination built from a shell expansion, the `:` matching refspec, and `HEAD` when the same command also switches branches.
- When `push.followTags` is on, or a `remote.<name>.push` mapping exists, add `--no-follow-tags` or write `source:destination` refspecs. The guard treats both settings as unknown after a `git config` write or a `git remote` change in the same command.
- It refuses commits and pushes that run with `GIT_CONFIG_*` environment variables. Git and gh subcommands and option names must be literal.
- Run a `gh api` write that reads a request file (`-F key=@file` or `--input`) as its own command, after writing the file. `cd -P`, directory changes inside conditionals or groups, and a `cd` in a subshell, a pipeline, or under `env -C` leave the directory unknown, so relative `gh api` input files are refused.
- Through `gh api`, agents may read, write PR or issue comments, submit comment-only or pending PR reviews, and reply to or resolve review threads. Other API writes need the maintainer, including writes to Actions variables.
- `gh variable` may only `list`, `get`, or show help. Setting or deleting a variable needs the maintainer.
- Outside that checkout (and, for `pp-score` only, a scorer worktree), any command line that names a review marker, in any case, raw or behind JSON, GraphQL, URL, or HTML escapes, is refused wherever the word appears, including a `grep` for it or an `echo` into a file. So is a `gh pr comment`, `gh issue comment`, or `gh api` comment body the guard cannot read literally, including a REST `--input` body that is not JSON: a variable (`$VAR`, `${...}`), a command substitution (`$(...)` or backticks), an ANSI-C `$'...'` string, stdin (`-F -`, `--input -`, a pipe, or a heredoc), a missing file, or a body file in a line with other commands. Write the body as a literal argument, or to a file passed with `--body-file` in a command of its own.
- The `-c` scripts of `sh`, `bash`, `zsh`, and `dash` are classified like top-level commands, and they inherit the outer line's context: a `GIT_CONFIG_*` or `GIT_DIR` assignment, a config write, or a branch change before the shell applies to every `git` command in the script, and a wrapped merge is still a merge. The guard knows the options that take a value (`--rcfile`, `--init-file`, `-o`, `-O`); any other unrecognised option before the script makes it unclassifiable, and such a command that mentions `git` or `gh` is refused. `eval` or `source` of anything that runs `git` or `gh`, or of text the guard cannot read, is refused.
- Put `gh` options after the subcommand. Before it, and between `pr`, `release`, `variable`, `alias`, or `extension` and their subcommand, the guard accepts only `-R`/`--repo`, `--help`/`-h`, and `--version`, with or without `=value`, and refuses any other option there. It still classifies the command, so `gh --help=false variable set` is refused as a variable write. It also refuses a shell expansion there, including in an option's value, as in `gh --help=$opts` or `gh -R "$repo" pr view`, because an unquoted expansion can split into the subcommand itself. Write `gh pr view -R "$repo"` instead.
- Outside that checkout, a pull-request merge is refused in the command positions, shells, runners, and interpreters the guard recognizes. The guard matches each command's words after shell unquoting: `gh`, then `pr` and `merge` with only `gh` options between them. So `me''rge`, `m\erge`, `"mer"ge`, and `$'m\x65rge'` still count, and so do the same words in `xargs` and `find -exec` arguments, `sh -c` scripts (also inside an alias value, a git alias value, or a runner), a runner's command string, a shell `alias` value, a `git -c alias.*` or `git config alias.*` value, and `python3 -c` or `node -e` code, which is split into words at quotes and call punctuation so `gh pr --repo=o/r merge` inside a string literal still counts. Inside an alias value or a runner, a `gh api` merge endpoint, `mergePullRequest`, or `enablePullRequestAutoMerge` counts too. An expansion or command substitution in program position followed by `pr merge`, as in `$(echo gh) pr merge`, counts too. A quoted argument that only mentions the command is data and stays allowed: a comment body, a commit message, a `grep` pattern, or `echo` text. The guard looks only where a program runs: program position after the wrappers it unwraps (`command`, `env`, `nice`, `timeout`), the program a runner such as `xargs` or `find -exec` runs, `-c` or `-e` code, alias values, and the command string of a runner that hands one to a shell (`script -c`, `su -c`, `flock -c`, `entr -s`, `ssh host`, `watch`, `tmux`, `parallel`). The arguments of the program a runner runs are data, so `find docs -exec grep -l 'gh pr merge' {} +` stays allowed. The arguments of an ordinary program are data, so `echo gh pr merge 12` and a top-level `grep -e gh -e pr -e merge` stay allowed (the same `grep` under `setsid` or another runner is refused; see the known limits below). Help is decided for each simple command: `gh pr merge` followed only by `--help` or `-h` stays allowed, with any `gh` options in its path and inside a compound line, as in `gh pr --repo=o/r merge --help | less`.
- A `gh` command run through a program the guard does not unwrap (`xargs`, `find`, `setsid`, `flock`, `watch`, `script`, `parallel`, `tmux`, `ssh`, `su`, and the others in `UNWRAPPED_RUNNERS`) is also refused when it is a `gh api` call naming a merge endpoint or `mergePullRequest`, or when its arguments hold a shell expansion or command substitution. A literal `$` inside single quotes, such as a GraphQL `$id`, is data.
- A line that sets a variable to `gh` (or a path ending in `gh`) and runs a program named by an expansion, or passes an expansion to a runner such as `flock FILE`, `watch -n 1`, `xargs -n 1`, or `ssh host`, is refused, as in `G=gh; P=pr; M=merge; $G $P $M` or `G=gh; watch -n 1 $G pr view`. An expansion used as data, as in `G=gh; echo $HOME`, is not.
- A `gh` subcommand that is not one of gh's built-in commands, help topics, or gh's own command aliases is refused. gh's aliases are mapped to their commands before any check: `at` to `attestation`, `rs` to `ruleset`, `cs` to `codespace`, `agent`, `agents`, and `agent-tasks` to `agent-task`, `ext` and `extensions` to `extension`, and `skills` to `skill`; within a group, `ls` to `list` (except `gh variable ls` and `gh release ls`, which remain refused as on main) and, for `skill`, `show` to `preview`. Any other subcommand is refused because only an alias or an extension can answer to it; `gh co` counts, since it is a default alias (use `gh pr checkout`). `gh help`, with or without arguments, is refused too, because a gh alias named `help` could answer to it; use `gh <command> --help`.
- Setting or clearing `GH_CONFIG_DIR`, `XDG_CONFIG_HOME`, `HOME`, `GH_TOKEN`, or `GITHUB_TOKEN` taints gh commands on the line, across groups, pipelines, background jobs, and recognized shell strings. The guard does not try to reproduce bash scope: it refuses even when an export would not reach a later gh command in bash. The exception is a plain leading assignment limited to another command, such as `HOME=/tmp npm test; gh pr view 12`. A leading assignment on gh itself or a shell that runs gh remains refused. Data arguments that only mention an assignment are not setters.
- A real background `&` together with `cd`, `pushd`, `env -C`, `git -C`, or another recognized directory-changing wrapper makes cwd unknown for every git and gh command on that line. The guard refuses git and gh on such lines rather than trying to recover cwd. `&&`, `>&`, `&>`, and `|&` are not background separators.
- Every option of a wrapper the guard unwraps (`env`, `timeout`, `nice`, `time`, `sudo`, `exec`, `command`, `nohup`) must be one it knows. A bundle is read letter by letter, as the wrapper reads it (`timeout -k1s`, `env -vu HOME`), and a long option must match in full; an unknown option or an abbreviation such as `env --un` or `timeout --kill-a` makes the line unclassifiable, so it is refused.
- A `gh` command found below the top level, as the program a runner runs, inside a `sh -c` script, or in an alias value, gets the same checks as a top-level one, so `xargs gh m` or `find -exec gh ext exec x` is refused like `gh m`. Interpreter code that names `gh` followed by words those checks refuse is refused too; like the rest of the interpreter rule this matches text, so `python3 -c 'print("gh is great")'` is refused.
- Built-in `gh` commands that run or change code the guard cannot see are refused too: every `gh extension` (or `ext`, `extensions`) subcommand except `list` and `search`, so `exec`, `browse`, `create`, `remove`, `install`, and `upgrade`; `gh skill install`, `update`, and `publish`; `gh agent-task` except `list` and `view`, since `create` starts a remote agent that acts on the repo with the user's GitHub identity; every `gh codespace` subcommand; and `gh copilot`. Help forms stay allowed. `gh alias list` and `delete` and `gh attestation` stay allowed.
- `gh alias set`, `gh alias import`, `gh extension install`, and `gh extension upgrade` are refused, and so are file edits under the `gh` config directory (`$GH_CONFIG_DIR`, `$XDG_CONFIG_HOME/gh`, `~/.config/gh/`), because an alias or extension runs commands the guard never sees. Relative paths, and a relative `GH_CONFIG_DIR`, resolve against the hook payload's `cwd` (the Claude Code adapter passes it for every file tool); a folder elsewhere that only looks like `.config/gh` is not the config. The CLI’s `file` and `patch` operations resolve relative paths against the guard process’s cwd; use absolute paths for these operations.
- It refuses a git or gh command it cannot classify.

The guard catches mistakes. Its threat model is an agent that runs a wrong or careless command, not one that hand-crafts gh config or shell tricks to get past it (design call on GRE-1280). It is not a shell sandbox or a security boundary, and an agent can run commands without it. Repository rules and required GitHub checks stay authoritative. Changes to the guard need the same review as any other security control, and the owner merges them.

Known limits of the merge refusals, accepted rather than fixed:

- Interpreter code (`python3 -c`, `node -e`) is matched as text, not run. The matcher removes quote characters and backslashes first, so `m\erge` and `me''rge` inside the code are caught. String concatenation, such as `"me" + "rge"`, is not detected; main allows it too.
- `find -exec` and `xargs` have a known place for the program they run, so their arguments after it are data. `xargs` options are read as getopt reads them, including attached values (`-I{}`, `-rI {}`) and `--replace`; an option the guard does not know means the program's place is unknown, so every word is tried. Under any other runner, such as `setsid` or `flock`, each word after the runner's own options is tried as the program, because the guard has no table of those runners' option values. So `setsid grep -e gh -e pr -e merge docs/x.md` is refused, while the same `grep` run directly, or under `find -exec`, is allowed.
- The same matcher refuses interpreter code whose text only contains `gh pr merge`, such as `python3 -c 'print("gh pr merge 12")'`. That conservative side of it is accepted.
- The guard follows nested shells, runners, and alias values six levels deep. Past that it fails closed: any leftover text that names `gh`, even `gh pr view`, is refused with the merge reason.
- A command line longer than 64 KiB is refused as too long, before any parsing. Shell quoting roughly triples with each nested `sh -c` level, so about nine levels already reach the cap.
- Checking one command line may take at most 5,000 steps (one per command it considers, repeats included) and 2 seconds, counted once for the whole line, nested `sh -c` scripts, shell parsing, and the guard's own `git` lookups included. Each distinct `git` lookup runs once per line, and its timeout is the time left on the line. Past either limit the line is refused as too complex to check, so the hook finishes well inside its 10-second limit. A runner reads its words in one pass, so ordinary long lines stay fast, but a runner with thousands of arguments, such as `xargs echo` followed by about 5,000 file names, can be refused as too complex. That is accepted; split the line.
- A config redirect set inside a runner or alias boundary is not seen: `xargs sh -c 'HOME=/tmp gh pr view 12'`, `xargs env -i gh pr view 12`, `alias read='env -i gh pr view 12'`.
- Scope isolation is deliberately conservative. `export GH_CONFIG_DIR=/tmp/x && true & gh pr view 12` and exports confined to groups or pipeline stages are refused even when bash would isolate the export. A config redirect hidden in an unrecognized runner or pre-existing alias remains outside the guard's parser.
- A hand-edited gh config whose alias shadows a built-in command, and config set by sourcing a file, as in `. ./env.sh; gh pr view`, are not seen. gh's documentation says an extension cannot override a core command.
- gh aliases and extensions are refused where they run, as an unknown `gh` subcommand, whatever config defines them and wherever it lives. A new gh release's built-in commands need adding to `GH_COMMANDS` in `scripts/agent-guard.py` before agents can use them.
- The added runners are `xvfb-run`, `pp-netns`, and `direnv exec`: the shared program resolver unwraps their options and operands, so gh config-redirect checks and git rules see the child program. `direnv exec X REST` checks both X as a program and REST as a command, without statting X. Either refused reading refuses the line. Literal `.` keeps cwd; other targets and expansions leave it unknown. Nested direnv wrappers fail closed. Python executable names match `python3(?:\.\d+)*[a-z]*(?:-\w+)*`, case-insensitively, including `python3-dbg`, `python3.14T`, and `python3.12-dbg-x86_64`.
- `npx`, `npm exec`, `npm x`, `sg -c`, `ksh -c`, and `fish -c` can run command strings the guard does not parse. These forms and other unlisted runners and interpreters, including `awk 'BEGIN{system("gh pr merge 12")}'`, can hide a merge. Under GRE-1280's threat model the guard targets accidental and routine forms, not deliberate obfuscation. Chad merges.
- A parsed `coproc` command with `git` or `gh` anywhere in the parsed words is refused as unclassifiable. Quotes and backslash-newline continuations are removed first; comments are ignored. Function definitions on a line with git or gh are also refused. The guard does not model their execution scope.
- [GRE-1413: Guard known limits from #1620 review](https://linear.app/greetz/issue/GRE-1413/guard-known-limits-from-1620-review), a child of GRE-1280, records the remaining findings already present on main. The recorded findings are quoted verbatim: “the redirect-variable forms (`for HOME in`, `read`, `printf -v`, `+=`, `declare -n`, indirect export, `getopts`, `mapfile`), `GH_ENTERPRISE_TOKEN`, `GH_HOST` and `XDG_DATA_HOME`.” These are known limits under the threat model excluding deliberate obfuscation; they are not coverage claims or blockers for this PR.
- Python code supplied through stdin or a heredoc, such as `python3 - <<'PY'`, is not parsed as interpreter code. The interpreter matcher also refuses a literal merge string passed as data to `python3 scripts/agent-guard.py command '<merge string>'`; to check a command saved in a file, use `python3 scripts/agent-guard.py command - < file`.
- The guard cannot see a merge run from a script file or `make`, a command an interpreter builds at run time, an alias, `gh` config, or extension that already exists, a git alias such as `git -c alias.p='push origin HEAD:main' p`, or a shell redirect into a hook or config file. Chad merges.

### Claude Code

`.claude/hooks/guard.py` maps Claude Code's PreToolUse payload onto the guard. `Bash` becomes `check_command(command, cwd)`. `Write`, `Edit`, and `MultiEdit` check `file_path`, and `NotebookEdit` checks `notebook_path`. The adapter exits 2, which blocks the call, on a refusal and on any payload it cannot read: a non-object, a missing or empty field, a relative or missing `cwd`, an unknown tool, or an internal error.

Grok and the Cursor CLI load hooks from Claude settings and match `Bash` to their own shell tools, so the matcher keeps Claude's names. The adapter treats Grok's `run_terminal_command` and Cursor's `Shell` like `Bash`: it checks `tool_input.command` with `check_command`. Both CLIs can keep one shell across calls, so the payload's `cwd`, the session's directory, may not be where the command runs. The adapter uses `tool_input.cwd` only when it is an absolute path. Otherwise the directory is unknown, and the guard applies its rules for that case: it refuses a pull-request merge and any push whose branch or settings it can't read. The adapter refuses Grok input marked `toolInputTruncated`. Their file tools, such as Grok's `search_replace` and Cursor's `Write` with `path`, are still refused, because the adapter reads only Claude's file payloads.

The repository doesn't commit Claude Code settings. Add this to `.claude/settings.local.json` in your checkout (Git ignores that file). The guard then refuses later edits to it:

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash|Write|Edit|MultiEdit|NotebookEdit",
        "hooks": [
          {"type": "command", "command": "python3 -B \"$CLAUDE_PROJECT_DIR\"/.claude/hooks/guard.py", "timeout": 10}
        ]
      }
    ]
  }
}
```

Claude Code reads hook settings when a session starts, so restart the session after changing them. Run `/hooks` to confirm the entry.

## Writing and plans

Write docs, comments, and PR text plainly. State what the code or command does, with the number, path, or command where there is one. Use active voice. Cut filler, puffery, and abstractions the change doesn't need.

Before large or risky work, write the plan down and challenge it. Risky work includes moving operation ownership, persistence formats, printer sends, CI or security controls, and changes over about 1,500 lines. List how the plan could fail, check each risk against the code, and get open decisions answered by the owner before you build.

## Review and merge

Required checks must be green, an independent maintainer must approve in GitHub, and every review thread must be resolved. Review data-loss changes for failure and recovery paths. Chad merges in GitHub. See [Who merges](definition-of-done.md#who-merges).

Every PR says `Fixes GRE-xxx`. Put unmet acceptance items in a child ticket that quotes them verbatim; see [Fixes only](definition-of-done.md#fixes-only). `linear-pr-sync.yml` sets the ticket states that follow a PR, so don't move them yourself.

Decisions that stay inside the approved plan, the AGENTS.md rules, and the data invariants (history, immutable IDs, autosave, restart recovery, operation ownership) can be made and named in the PR. Scope, cutover, defaults, data formats, and security posture go to the owner. Work that depends on an open decision waits.

## Verify in a running app

Run the real app at the PR head and look at the change. Mocked tests passing does not show that a screen works.

### Choose the runtime

- `web/apps/server` owns Node compatibility behavior.
- `rust/crates/pp-server` owns only the operations already migrated to Rust.
- `web/apps/web` is shared. Pick the server that owns the operation under test.
- `rust/crates/pp-desktop` needs native execution for window, tray, protocol, and OS behavior. Browser evidence is not native acceptance.
- `slicer-sidecar` uses a synthetic slicer in tests. Never send a real print.

Before launching, write down the exact HEAD, operation owner, fixture, expected result, feature modes, time budget, and cleanup. Use fresh data and free loopback ports. Leave `PP_DESKTOP_REBUILD` unset unless the task tests the Rust-only runtime. The image crates already compile `desktop_rebuild`.

### Web UI

The helper drives the Node server and the shared React UI. Give each run its own state, evidence, and data folders and two free loopback ports:

```sh
(
  set -eu
  : "${API_PORT:?pick a free loopback port}" "${UI_PORT:?pick a different free port}"
  ROOT="$(mktemp -d)"
  export PP_VERIFY_STATE_DIR="$ROOT/state" PP_VERIFY_EVIDENCE_DIR="$ROOT/evidence"
  trap 'node scripts/verify-print-partner/control-print-partner.mjs cleanup' 0
  node scripts/verify-print-partner/control-print-partner.mjs launch \
    --mode npm --data-dir "$ROOT/data" --api-port "$API_PORT" --ui-port "$UI_PORT"
  node scripts/verify-print-partner/control-print-partner.mjs doctor
  node scripts/verify-print-partner/control-print-partner.mjs screenshot \
    --path /builds --out "$ROOT/evidence/builds.png" --wait 1500
)
```

Screenshot each screen the change affects, in both themes (`--theme dark`) if styling changed. The launcher waits for readiness. Its state is `$PP_VERIFY_STATE_DIR/state.json`, and the service log is `$PP_VERIFY_STATE_DIR/<project>/npm-dev.log`, where `project` comes from that state. Keep those variables unchanged through cleanup, and read only the log lines you need.

### Dialogs and other client-only state

The helper opens a fresh browser for each command, so chaining its `click` and `screenshot` commands loses an open dialog, menu, or dropdown. Interact and capture in one Playwright program instead. Save it outside the checkout, then run it inside the launch block above, after the `doctor` line, as `ROOT="$ROOT" UI_PORT="$UI_PORT" node /path/to/capture.mjs`. It loads Playwright from `web/node_modules`, so run it from the repository root after `npm --prefix web ci`:

```js
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const { chromium } = createRequire(resolve("web/package.json"))("playwright-core");
const resolver = pathToFileURL(resolve("web/apps/web/test/browser/browserExecutable.mjs")).href;
const { browserExecutable } = await import(resolver);
const browser = await chromium.launch({ headless: true, executablePath: browserExecutable() });
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  await page.goto(`http://127.0.0.1:${process.env.UI_PORT}/library`);
  // Replace these two steps with the interaction your change needs.
  // An empty Library has a second "Add source" button, so target the menu trigger.
  await page.locator('button[aria-haspopup="menu"]').filter({ hasText: "Add source" }).click();
  await page.getByRole("menu").waitFor();
  await page.screenshot({ path: `${process.env.ROOT}/evidence/add-source-menu.png` });
} finally {
  await browser.close();
}
```

`playwright-core` does not download a browser. Both programs call `browserExecutable()` from `web/apps/web/test/browser/browserExecutable.mjs`, the resolver the browser tests use. It tries `PLAYWRIGHT_CHROMIUM_EXECUTABLE`, then a Chromium that Playwright downloaded, then the usual Chrome and Chromium install paths, and throws if it finds none. The development container sets the variable. On other machines, set it to your Chrome or Chromium binary, for example on Windows, or run `npx --prefix web playwright install chromium` first. Don't reload between the interaction and the capture.

### Rust gateway

The Rust gateway requires a desktop session. A bare request returns `401 Desktop session required`. Use the existing launcher and its one-use bootstrap credential. The credential lives in one private directory, which is always removed. The launcher log lives in another, which stays for diagnosis after the block ends:

```sh
(
  set -eu
  : "${CAPTURE:?path to capture-rust.mjs, saved outside the checkout}"
  PRIVATE_DIR="$(mktemp -d)"
  LOG_DIR="$(mktemp -d)"
  EVIDENCE_DIR="$(mktemp -d)"
  LOG="$LOG_DIR/launcher.log"
  LAUNCHER=""
  trap '[ -z "$LAUNCHER" ] || { kill -TERM "$LAUNCHER" 2>/dev/null || true; wait "$LAUNCHER" || echo "launcher status $?; see $LOG" >&2; }; rm -rf "$PRIVATE_DIR"' 0
  echo "launcher log: $LOG"
  echo "evidence: $EVIDENCE_DIR"
  python3 scripts/verify-rust-gateway/verify.py launch \
    --credential-file "$PRIVATE_DIR/credential.json" >"$LOG" 2>&1 &
  LAUNCHER=$!
  until grep -q '^PP_SERVER_URL=' "$LOG"; do
    kill -0 "$LAUNCHER" 2>/dev/null || { echo "launcher exited before readiness" >&2; exit 1; }
    sleep 2
  done
  CREDENTIAL_FILE="$PRIVATE_DIR/credential.json" EVIDENCE_DIR="$EVIDENCE_DIR" node "$CAPTURE"
  kill -TERM "$LAUNCHER"
  STATUS=0
  wait "$LAUNCHER" || STATUS=$?
  LAUNCHER=""
  [ "$STATUS" -eq 0 ] && grep -q '^STOP: exit=0' "$LOG" || { echo "launcher status $STATUS; shutdown checks failed or missing; see $LOG" >&2; exit 1; }
  echo "launcher stopped cleanly"
)
```

`mktemp -d` creates a directory only you can read. The credential path must not exist before launch. The first run builds `pp-server`, so readiness can take minutes. The block stops the launcher itself and fails unless the launcher exits 0 and the log shows `STOP: exit=0`, which means `pp-server` shut down and its cleanup checks passed. On any earlier failure, the trap stops the launcher, prints a nonzero launcher status, and removes the credential directory. The log is not in that directory, so the shutdown result stays readable. The log holds server stderr but not the bootstrap URL. Read only the lines you need, never paste it whole, and remove `LOG_DIR` and `EVIDENCE_DIR` when you are done.

The capture program, `capture-rust.mjs`, reads the bootstrap URL from the file and removes the file. It opens the URL so the redirect sets the session cookie, then works in that same browser context. It waits for the Builds heading before it interacts, because the page first shows "Loading...":

```js
import { readFileSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const { chromium } = createRequire(resolve("web/package.json"))("playwright-core");
const resolver = pathToFileURL(resolve("web/apps/web/test/browser/browserExecutable.mjs")).href;
const { browserExecutable } = await import(resolver);
const { bootstrap_url: bootstrapUrl } = JSON.parse(readFileSync(process.env.CREDENTIAL_FILE, "utf8"));
rmSync(process.env.CREDENTIAL_FILE);
const origin = new URL(bootstrapUrl).origin;
const browser = await chromium.launch({ headless: true, executablePath: browserExecutable() });
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  await page.goto(bootstrapUrl);
  if (new URL(page.url()).pathname === "/__desktop/bootstrap") throw new Error("bootstrap did not redirect");
  await page.goto(`${origin}/builds`);
  await page.getByRole("heading", { name: "Builds", exact: true }).waitFor();
  // Replace these steps with the interaction your change needs. Opening the dialog saves nothing.
  await page.getByRole("button", { name: "New Build" }).first().click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Create" }).waitFor();
  await page.screenshot({ path: `${process.env.EVIDENCE_DIR}/rust-new-build-dialog.png` });
  console.log(`captured ${new URL(page.url()).pathname}`);
} finally {
  await browser.close();
}
```

Open the screenshot and confirm it shows the Builds page and the dialog, not a loading screen. Keep the credential and its URL out of command lines, logs, traces, screenshots, and PR text; the program prints only the path it captured. Capture only after the redirect has left the bootstrap page. The gateway rejects a request whose `Origin` header differs from its own origin and requires `Origin` on writes. The browser sets it for you; a script that calls the gateway with another HTTP client must send `Origin` equal to `PP_SERVER_URL` and the session cookie. A bare `401` does not prove an operation works.

[The launch test](../../scripts/verify-rust-gateway/test_launch.py) holds the bootstrap and shutdown contract.

#### Replacement UI on a Rust-only core

`scripts/evidence/run.sh` runs every step below in one command and cleans up after itself; see [the harness README](../../scripts/evidence/README.md). The manual steps follow.

`verify.py` builds `pp-server` with its default features, which include `desktop_rebuild` (GRE-1646). That binary stays on the Node-backed runtime unless `PP_DESKTOP_REBUILD` is `1` or `true`. For the replacement UI (`web/apps/ui`), start it Rust-only on a copy of a synthetic dataset:

```sh
cargo build --locked --manifest-path rust/Cargo.toml -p pp-server
(cd web && npm run fixture:synthetic -- --seed 1138 "$SEED_DIR")
PP_DESKTOP_REBUILD=1 python3 scripts/verify-rust-gateway/verify.py launch \
  --binary rust/target/debug/pp-server --seed "$SEED_DIR" \
  --credential-file "$PRIVATE_DIR/credential.json" >"$LOG" 2>&1 &
```

`--binary` needs the `rust/bundle-manifest.json` and web build that the binary was built against; see `build()` in `verify.py`. `--seed` refuses a directory without `SYNTHETIC-DATASET.json`, copies it into the launcher's private temporary data directory, and, when `PP_DESKTOP_REBUILD` is `1` or `true`, writes the Rust [ownership marker](../storage.md#ownership-marker-format) into that copy in the compact form. Rust-only startup refuses a non-empty directory without one. The helper's own build includes `desktop_rebuild`, so `--seed` with `PP_DESKTOP_REBUILD` set can use that build. Pass `--binary` only to start a binary you already built. A binary from `--no-default-features` lacks the feature and refuses the marked copy. The seed is never changed, and the copy is removed at shutdown.

The gateway serves the old `apps/web` build, not `apps/ui`. Serve the built replacement UI with Vite's preview server, which forwards `/api`, `/ws` and `/health` to the core:

```sh
npm --prefix web run build --workspace @print-partner/ui
(cd web/apps/ui && PP_UI_CORE_URL="$PP_SERVER_URL" npx vite preview)   # http://127.0.0.1:4174
```

The Rust routes need a Rust session as well as the desktop cookie. After the bootstrap redirect, the capture program registers the single account on the disposable data with a `POST /auth/register` from `page.request`, sending `Origin` equal to `PP_SERVER_URL` and a JSON body with an email and a random password it never prints. Cookies are scoped to the host, not the port, so the same browser context then reads `http://127.0.0.1:4174/builds` with both cookies.

### Desktop app

Desktop evidence comes from the native app built at the PR head, on a real display. Follow [Desktop and tray capture](../contributing/gate-evidence.md#desktop-and-tray-capture) for the lifecycle checks: close to tray, restore the same window, and quit with cleanup. Any native recorder works, such as macOS Screenshot (Shift-Command-5) or `screencapture`, Windows Snipping Tool, OBS, or the Homelab `evidence` CLI on Linux. The recorder changes nothing else: on Linux, disclose D-Bus tray activations as that section says.

A browser screenshot is never native evidence. With no native display, report desktop acceptance as BLOCKED; a missing display is not an exemption.

### Check and attach evidence

1. Open every file. Confirm it shows the change itself, not just a page loading, and only the app: no terminals, other windows, tokens, or customer data. The repository is public.
2. Drag the files into the PR description on GitHub, or publish them with `python3 scripts/evidence/publisher.py <pr-number> <files...>`, which runs the installed `evidence publish` with isolated git and a checked cache.
3. In the PR description, give the head SHA and one line per file saying what it shows. When a UI path changed with no visible effect, such as a type-only refactor, give the reason. [Gate evidence](../contributing/gate-evidence.md) has the lint rules.

### Report and clean up

Record the journeys you ran and what you asserted, the runtime owner, flag mode, exact HEAD, duration, log location, evidence files, and cleanup outcome. For persistence changes, include restart, recovery, and stable IDs. For ownership changes, show that the non-owner refused and that no second mutation happened. Report a missing browser, display, or native tool as BLOCKED, never as a pass.

Stop only the processes you started, and remove the temporary folders you created. Keep non-secret logs and evidence outside the disposable data.
