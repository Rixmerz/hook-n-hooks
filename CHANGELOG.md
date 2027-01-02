# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.26.1] - 2027-01-02

### Fixed

- A commit no longer closes a request whose reply says that something is pending, or that an agent is still working on it. A commit can be one step of the request, and a request closed too early is forgotten.
- The advice to compact no longer expects a requested compaction to leave as much as one that Claude Code prepares ahead, which also keeps the recent messages (about 28,000 tokens more). In long sessions hk took that size for its own and never offered one.

## [1.26.0] - 2027-01-01

### Added

- `hk prune` also acts in a project worked on in a few long sessions: 300 tool calls (`[prune] min_calls`) are as much evidence as 5 sessions. Until now a project with one session of thousands of calls kept every server, plugin and skill it never called, and loaded them again after each compaction. With `auto_apply` the audit also runs when a session is resumed.

### Changed

- At the first level, a compaction is offered when it pays for itself within 20 turns, not 10 (`[compact] max_payback_turns`), and its cost counts cache writes at 2x when the transcript shows that they are kept for an hour.

### Fixed

- `hk stats` no longer overstates what hk saves. A compaction is compared with a context that grows to where Claude Code compacts by itself, read from your transcripts, and not with one that fills its window. A cache write for an hour counts at its price, and of an output over 30,000 characters only the part that Claude Code would have shown counts as saved. The README gives the figures of a real case.
- Angular projects tested by `@angular/build:unit-test` are checked with `ng test --no-watch --include <spec>`, for the specs that import a changed file, or with all of the project's when none does. hk ran `vitest related`, which cannot resolve what the Angular CLI prepares, so every stop was sent back with "0 failed, 0 passed". A `verify.commands` written only to avoid that can go.
- `ng test` with vitest shows the tests that failed. It was summed up as a build, `✗ ng build failed: 0 error(s)`, and a passing run did not say how many tests ran.

## [1.25.1] - 2027-01-01

### Fixed

- `hk run` no longer crashes, or drops text that is not secret, when the value of a secret holds another key and its value, as in `{"token": "api_key:abcd1234"}`. The crash lost the command's output and its exit status.

## [1.25.0] - 2026-12-29

### Added

- When 20 files or more of a session have gone 2 hours without a commit, a hook tells the agent to commit the parts that are finished and checked, if your rules let it, or to tell you. A task that lasts hours could keep everything uncommitted, where nobody can review it or undo one part. `[uncommitted] enabled = false` turns it off.

### Fixed

- The Stop check and `hk affected` no longer pick tests from folders git ignores. A project that saves the output of a tool in one had copies of its tests there, and hk ran them and sent their failures back to the agent.
- What Relay types to ask about a long leg is not recorded as a request of yours.
- A release goes out when GitHub gives no macOS machine, and the macOS binaries are added once they are built. 1.24.0 and 1.24.1 were never released because of that, while the plugin already asked for them. Their changes ship here.
- `hk tune` works in a project opened through a symbolic link. The hook kept its records under the link and the command its rules under the real folder, so a rule was never applied.
- hk's own tests pass inside a session that Relay opened.

## [1.24.1] - 2026-12-28 [not released]

### Fixed

- The tests build on Windows again. 1.24.0 was tagged but never released because of it.

## [1.24.0] - 2026-12-28 [not released]

### Added

- When a program or MCP tool that no filter knows keeps printing large outputs, a hook tells the agent, which decides by itself whether to shorten them (`hk tune set`) or leave them whole (`hk tune keep`). A rule holds in its project, or in every one when three show the pattern, and is dropped when its log is opened too often. `[tune] enabled = false` turns it off.
- `hk misses` counts MCP results that went through whole.
- When the agent sends three look-ups one per turn and none uses what the one before found, a hook tells it, once per session, to send such calls together: every turn reads the whole context again. `[batch] enabled = false` turns it off.
- In a folder with too few sessions to judge, `hk prune` switches off the plugins that no project has used in the last 50 session starts, and lists by name only the skills none has used in 30 days, by Claude Code's own counts. A skill you added less than 30 days ago is left alone. Most sessions run in such folders, where nothing was pruned.
- After a commit or a merged pull request, the agent is told which other requests of the session are open, to close the ones it finished. Until now only the person saw that list.
- `hk find` finds the skills of plugins that are off, and says which plugin to switch on.

### Changed

- hk closes a request by itself when the turn it began ends with it finished: a question that was answered, work that was committed, or a reply that neither asks nor leaves something pending. Never while the project's check fails. A line says which one and why, `hk requests reopen <id>` undoes it, and a go-ahead to what the reply offered opens it again. `[requests] auto_close = false` turns it off. Closing depended on the agent remembering to.
- Greetings and more forms of "go ahead" are not recorded as requests.

### Fixed

- `hk prune` sees the plugins synced from the claude.ai account. It switched their skills off one by one, which Claude Code ignores, so they stayed in every session. It now switches off the plugin (`<name>@synced`) and removes the old entries.
- A `limits.commands` cap under 60 lines is respected. The first 30 and last 30 lines were shown whatever the cap.

## [1.23.0] - 2026-12-28

### Added

- `hk stats` starts with what hk saved of everything that was spent, read from the transcripts: the shortened outputs, less what hk's own messages cost, plus the compactions the agent asked for. The percentage it showed was easy to take for a share of the whole bill. `--quick` skips it; `--json` has it under `whole`.
- `hk requests list` takes `--mine`, `--session ID` and `--global` (every project), and groups what it lists by session.
- A line over 2,000 characters in a Bash output that no filter owns (minified code, one-line JSON) keeps its two ends, and the whole output goes to a log. `limits.bash_line_chars` sets the length; 0 turns it off.

### Changed

- The start of a session lists only that session's open requests, and says in one line how many the project's other sessions have. One session took another's requests for its own. `[requests] others = "list"` brings them back.
- A resumed or forked session is not given the tree and the commit line it already has. After a compaction, open requests are listed once instead of twice, and a folder of repositories is one line.

### Fixed

- `hk stats` leaves out the browser results recorded before 1.23. Until 1.20 the data of a screenshot was counted as text saved, which was most of the total on a machine that uses the browser.
- `hk stats` no longer counts re-reads of a log as runs.

## [1.22.1] - 2026-12-28

### Added

- An `hk.toml` in the project's root, which hk does not read, is named at the start of a session, in `hk doctor`, in `hk verify` and when the Stop check fails. It was ignored without a word.

### Fixed

- The Stop check runs pytest from the project's `.venv`, or through `uv run` or `poetry run`, before the one on the `PATH`. With a pytest installed for the whole system, a project's tests failed on missing modules. Coverage and testmon are looked for in that same Python.
- `hk run` cuts the middle out of a line longer than `limits.line_chars` (4000). Limits counted lines only, so one line of minified code or JSON was printed whole, whatever its size.
- `hk log --lines` refuses a range it cannot read. It printed the log as if none had been given. A very long line is cut there too, unless its number is asked for.
- `hk log | head`, and any other command whose reader leaves early, ends quietly. It printed a Rust panic.
- A folder of a repository with its own `.venv` has its tests run with it.
- Tests that cannot start because the Python lacks dependencies the project declares are "not checked", with their names, instead of a failure of the change.

## [1.22.0] - 2026-12-28

### Added

- `hk disk clean`: lists the Cargo `target`, `node_modules` and `.next` folders of projects nobody opened for 30 days; `--apply` deletes them. A folder that a program, service or setting uses, that git tracks files in, or that nothing says how to rebuild, is kept. `[disk_clean] enabled = true` in the user's `hk.toml` does it once a day in the background, and names the projects in use with 10 GiB of caches or more. Off by default; a project's `hk.toml` cannot turn it on.

## [1.21.0] - 2026-12-27

### Added

- `hk verdict`: the check for other programs. One JSON object says passed, failed or not checked, and how many tests ran; `--run CMD` judges that command, and `--last --session ID` tells how a session's last stop was judged.
- `hk requests hold`: a program that keeps a prompt from Claude to ask for it later says so, and Claude is not reminded of it meanwhile.
- The start of a session leaves the path of the binary in `bin-path`, in the data directory, for programs that look for hk outside Claude Code.
- The start of a session and `hk doctor` name the settings of `hk.toml` that hk does not know. A typo turned nothing on and said nothing.

### Changed

- **A run that executed no test is not a pass.** `cargo test`, `go test`, `deno test`, `bun test`, `node --test`, mocha, and jest and vitest with `passWithNoTests`, exit 0 with nothing to run, and most runners with every test skipped: the Stop check now says "not checked", and `hk verify` exits 2. Nor is it a failure where the runner exits 1 because it found none.
- When a project's `hk.toml` turns the Stop check off, or its `[verify]` changes during a session, hk says so once. In a folder nobody trusted, the file cannot turn it off.

### Security

- `hk verify`, run by hand or by another program, leaves out the commands of a folder nobody trusted in Claude Code, like the Stop check. A cloned repository's `hk.toml` could run its commands through it.

### Fixed

- After a shell edit, the rules that say most about the file are handed over first (`hk rules FILE` lists them in that order), and one that was only named, for lack of room, is handed the next time. `priority:` in a rule's frontmatter holds back one that applies to some of its files only.
- `paths:` of a rule mean what they mean to Claude Code: `*.md` matches at any depth, `/*.md` only in the base folder, and `[...]` stands for characters.
- Edits that arrive at the same time, as from parallel agents, are all noted for the summary after a compaction.

## [1.20.0] - 2026-12-23

### Added

- Files written by a shell command (`sed -i`, a redirection, a script) are checked like edited ones, formatted when new, and Claude gets the path-scoped rules they match, which Claude Code loads only for its own tools (`[shell_edits]`, `[rules]`, `hk rules [FILE]`, a new `InstructionsLoaded` hook). NotebookEdit is handled like Edit.
- `hk verify --base REV`. Without it, `hk verify` checks what changed since the branch left the main one, then uncommitted files, then the last commit.
- `hk affected` and the Stop check: Rust crates that depend on the changed one and nested workspaces, Go packages that import the changed one and nested modules, nested JavaScript packages, Python tests that reach a module through others, `conftest.py`, PHP (phpunit, pest, `php -l`), Ruby (rspec, rails, `ruby -c`) and shell (`bash -n`).
- `HK_COMPACT_MODE` (`off` or `suggest`) for programs that compact Claude Code's sessions themselves.
- Release files carry a signed provenance: `gh attestation verify FILE --repo Rixmerz/hook-n-hooks` tells which workflow and commit built them.
- CI: cargo-deny, actions pinned by commit, and tests before a release is built.

### Changed

- **`hk verify` exits 2 when nothing tested the changes**: no change, no test for them, or only a compile check. It exited 0, which scripts took for a pass.
- The Stop check covers what the session changed, including what it committed, deleted or renamed, and no longer runs for changes that were there before. It does not run in plan mode.
- Changed files that no test covers are named even when other tests pass, and so are files in a language hk cannot check.

### Security

- `verify.commands` and `verify.also` of a project's `hk.toml`, and the `allow` rules of its settings, count only in a folder trusted in Claude Code. Before, opening a stranger's repository was enough for its commands to run at the first Stop.
- `deny` rules from managed settings, `--disallowedTools` and `--settings` keep a command from being rewritten, on Windows too.
- Private keys are masked whole, not only their first line; JWTs and `--password value` are masked too. Every file in the data directory is `0600`.
- `serde_json` updated past three published vulnerabilities, among them a stack overflow on deeply nested input.

### Fixed

- `hk run` returns when its command ends, though a process left in the background still holds the output.
- Formatters and checkers have a time limit that also ends the processes they started.
- A checker reports new errors in other files than the edited one once, instead of dropping them.
- Images and other base64 content of an MCP result are never cut.
- `hk prune` no longer overwrites what Claude Code wrote to `~/.claude.json` meanwhile.
- A failed download of the binary is not tried again by every hook for 10 minutes.
- Files with quotes, spaces or `$` in their names, and a transcript cut in the middle of a character.

## [1.19.0] - 2026-12-22

### Changed

- `git diff` and `git show`: a diff of up to `limits.diff_lines` (300 by default) is shown whole. A longer one shows the start of every file, short files whole, instead of the first 30 lines of the first file, and says how many lines of each file it hides.
- `hk rereads` also counts a compacted `git diff`, `git show` or `git log` run again into a file. It reported 0% while agents got past the summary that way.
- A one or two word reply to a question Claude just asked ("AGPL") is no longer recorded as a request.

### Fixed

- A session keeps the request ledger of the project it started in when its shell moves to another folder. Before, `hk requests done 24` run from another repository answered "no request #24", and later prompts went to that repository's ledger. `hk requests --here` uses the current project.

## [1.18.0] - 2026-12-21

### Added

- `[requests] stale_days` (7 by default): SessionStart lists only the open requests younger than that, plus this session's, and one line saying how many older ones are hidden, that `hk requests list` shows them and how to close them in bulk; `0` lists them all. `hk requests drop --older <12h|7d|2w|YYYY-MM-DD> [--session <id>] --reason "..."` drops every matching open request at once (one `drop` line per request; ids never change).
- Off-topic work at Stop (`[drift]`, on by default): when the last `drift.turns` (8) tool calls that name a path all point outside the project root and nothing inside it was edited in the transcript's tail, hk offers once per session to compact keeping only what concerns the project, through the `compact` tool and under the same guards as the compaction advice (never after a block or a verify send-back, not while a compaction is pending; only a `systemMessage` without the module or with `compact.mode = "suggest"`). Calls that name no path (most Bash commands, web and MCP calls) do not count either way.
- Parked context: the `compact` tool takes `park` (up to 8,000 characters) and `park_title`, and `hk park add --title T [--file F]` (or stdin), `list`, `show <id>`, `drop <id>` manage it by hand. Stored per project like the request ledger, secrets masked; every SessionStart lists what is parked (id, title, age; 10 at most) with `hk park show <id>` to bring one back.
- `hk memory --promote <note.md> --to <CLAUDE.md|AGENTS.md> [--dry-run]`: appends a note's text (frontmatter stripped) as a list item under `## Promoted from memory` (created when missing), then deletes the note and its `MEMORY.md` line. Any other target is refused.
- `[prune] hint_tokens` (3,000 by default; `0` turns it off): with `prune.enabled = false`, a fresh SessionStart prints one line suggesting `hk prune --apply` when what the project never calls costs at least that many tokens per session, estimated from the newest transcript. The audit takes 0.2 to 0.7 s on projects with a long history, so SessionStart only reads a cached estimate and a detached `hk prune --hint` refreshes it when it is missing or older than a day.

### Fixed

- Verify no longer pushes the agent to create a project it was not asked for: a changed `.go` file with no `go.mod`/`go.work` in the project root or above (or a `.rs` file with no `Cargo.toml` above it) is not tested, and the Stop says so in one line (`hk verify: no go.mod: not a Go module, tests skipped`) instead of sending back the failure of `go test`, after which an agent created an unrequested `go.mod`.

## [1.17.0] - 2026-12-15

### Added

- Request ledger (`[requests]`, `hk requests`): every prompt that carries a request is kept per project, verbatim with its time and session, until it is closed with evidence (`done <id> --evidence`) or dropped with a reason (`drop <id> --reason`). SessionStart lists the open ones, oldest first (15 shown, plus a count), and Stop reminds of this session's open ones when that list changed, without blocking. Slash commands, bare acknowledgements ("ok", "si hazlo") and harness-injected text are not recorded.

## [1.16.0] - 2026-12-14

### Added

- `hk rereads`: per filter, how often the agent went back to a saved log after a summary (a Read of the log, `hk log`, or a command naming its path), with a 90% interval and a verdict (`too tight`, `room to cut`, `ok`). Re-reads are recorded by the PostToolUse hook, which now also matches `Read`.
- Limits that follow re-reads (`[adapt]`): a filter whose logs are re-read too often in a project shows 1.5x (or 2x) more lines on its own, and says so on its status line (`limits=x1.5`). Showing fewer lines for a filter that is never re-read is opt-in (`adapt.tighten`).
- Flaky tests: when a test changes result while the working tree is the same as at the last run of that command, hk says so, and a failing test that did this twice before is named as known flaky.

### Changed

- Compaction advice uses the measured context size after a compaction (the median of the last 20 seen in transcripts) instead of the fixed 20,000 tokens, once 3 compactions were seen.

## [1.15.1] - 2026-12-14

### Fixed

- The prompt hook no longer rebuilds the semantic skill index itself. A stale or missing index (older than a day, or a changed catalog) was rebuilt inside `UserPromptSubmit`, which takes ~30 s and hit the hook's 10 s timeout ("UserPromptSubmit hook timed out"). The hook now reads the saved index and starts a detached `hk find reindex` (at most one per 180 s); suggestions resume from the next prompt.

## [1.15.0] - 2026-12-10

### Added

- Per-tool rules for MCP results (`[[mcp.tools]]` in `hk.toml`): a tool name (or `mcp__server__*`) gets its own `max_chars` budget, its own `head`/`tail` lines, or `skip = true`. Tools without a rule keep the generic compaction.
- `hk stats --since <YYYY-MM-DD|30m|12h|7d|2w>` counts only the runs from that date or within that duration, so savings after a change can be told apart from older history.
- A run printed unchanged (`passthrough`) now records which filter was tried, and `hk stats` lists passthroughs by that filter. Commands no filter knows were already left unwrapped; the passthroughs are commands a filter does know (mostly short `ls`, `git` and `find` outputs) whose output was too short to shorten, and this shows which wraps never pay before deciding to stop them.

## [1.14.0] - 2026-12-10

### Changed

- A short output is printed as it is even when there is a diff against the last run or the slow-command header was already printed. The `generic` filter used to wrap such outputs in a frame longer than the output itself: it lost tokens on every one of its 55 recorded runs.
- `hk doctor` counts hook errors from older hk versions apart and ignores them, so its ✗ only reports errors of the running version.
- `hk map` names a repository with only an `index.html` at its root as `static html` instead of `unknown`.

### Fixed

- The requests kept for after a compaction no longer include background-task notifications, system reminders or hk's own notes, and a request resent (or extended and resent) is kept once.

## [1.13.1] - 2026-12-09

### Fixed

- `hk affected` wrote Windows paths with backslashes (`App.Tests\App.Tests.csproj`, and Gradle/Maven module paths), so commands came out quoted and the module path did not match. Paths now use `/` on every OS.

## [1.13.0] - 2026-12-09

### Added

- Java, Kotlin and .NET support beyond output filters. Stack detection for Maven (`pom.xml`), Gradle (Groovy and Kotlin DSL) and .NET (one `.sln`/`.slnx` or project at the root), using `./mvnw`/`./gradlew` when present. Formatting of the touched file with `google-java-format`, `ktlint` or `csharpier` when installed. `hk affected` selects JUnit/xUnit test classes by name and runs them per module (`mvn test -Dtest=…`, `gradle :m:test --tests …`, `dotnet test --filter …`), or proves the change compiles when no test is selected. `verify.coverage` measures Java/Kotlin with JaCoCo (no project setup needed) and .NET with coverlet's Cobertura report.
- Each of these stacks is treated differently from Python and TypeScript, as the README's "Java, Kotlin and .NET" table states: no per-edit type check (it would compile the module), tests chosen by class name instead of imports, a compile check when no test is selected, JaCoCo injected without project setup (crediting each module's own tests only), and .NET coverage only when the test project references `coverlet.collector`.

## [1.12.0] - 2026-12-08

### Added

- `hk compact stats` shows `ignored`: advice the agent let pass, with no `compact` call before that session's next advice or within 6 hours. Derived from the existing log when the command runs; nothing new is written at Stop and no tokens are spent.

## [1.11.0] - 2026-12-08

### Added

- `[verify] lesson` (on by default): when a check fails at Stop and the stop is sent back, the reason ends with one line asking Claude to add the cause to the project's instructions as a requirement if no file in the repository states it. Not added to the coverage send-back, to notices, or to `hk verify` run by hand; `lesson = false` removes it.
- Compact at a good moment (`[compact]`, on by default): when the context passes a size (`compact.worth_tokens` 150,000 or 50% of the window at a clean break with a warm prompt cache and a payback within `compact.max_payback_turns`; `compact.pressing_tokens` 300,000 or 80% whatever the tree), the Stop hook sends the stop back once with the numbers (context, cache warm or cold, cost of compacting and turns to pay for itself, in input-token equivalents) and offers the agent a `compact` tool. The plugin ships a small module (`hooks/hk.tsx`) that registers the tool (`why`, `keep`, `then`), compacts the session once the turn is over with instructions hk builds, puts `keep` back after the compaction under a heading, once, and submits `then` as the next prompt. Without module support the person gets a `systemMessage` instead and nothing blocks. `hk compact stats` shows the numbers behind each advice; `mode = "suggest"` or `enabled = false` turn the agent's part or all of it off.

### Fixed

- Stop-time verify no longer sends a stop back for a Python test run that could not import the project. Bare `pytest` does not put `src/` (nor the root, with tests in `tests/`) on the import path, so in a `src/` layout whose own test command is `PYTHONPATH=src python3 -m pytest` it failed at collection with `ModuleNotFoundError` and cost a turn. The pytest commands of `hk affected` and `hk verify` now start with `PYTHONPATH=<import root of each changed module>`; `verify.commands` may also begin with `NAME=value` assignments. A real failing test, or a changed module that no longer imports, is still sent back.
- A pytest run that collected no tests (exit 5, e.g. a changed test file with only helpers) is reported as not checked instead of sent back as a failure.
- `hk affected` runs `jest --passWithNoTests --findRelatedTests`: jest exits 1 when no test relates to the changed file, which blocked the stop with no test failing.

## [1.10.0] - 2026-12-07

### Added

- `[verify] also`: extra command lines the Stop hook (and `hk verify`) runs after the tests pass, or alone when no test applies to the change, without coverage. Exit 1 sends the stop back like a failing test (under `max_blocks`); any other exit code, or a command that cannot start, is reported in one line and never blocks. Counted in `hk verify --stats` as sent back, gave up or not checked.

## [1.9.0] - 2026-12-07

### Added

- Verify before stopping (`[verify]`, on by default; `enabled = false` turns it off): the Stop hook runs the tests that cover the working tree's changes (`hk affected`, or `verify.commands`) through `hk run` and, when they fail, sends the failures back so the turn goes on. Bounded by `verify.max_blocks` (2) and `verify.timeout_secs` (240); a check that cannot run never holds a stop back. The next SessionStart says when the tree was left failing.
- Type check of touched TypeScript files outside Deno (`[check]`): `tsc --noEmit` on the project of the nearest `tsconfig.json`, incremental, with the build info in hk's data folder; only the errors in the touched file are reported.
- `hk why FILE[:LINE[-LINE]]`: the commits behind a file or a range of its lines, with their message bodies and without trailers.
- The repo map shows the start of the message body of each of the last 3 commits that has one.
- Verify: a changed source file that no test covers is at least compiled (`tsc --noEmit`, `node --check`, `deno check`, a Python parse), and a passing check then says once which files no test covers, so a silent pass always means tests ran.
- `hk verify [DIR]` runs the Stop-time check by hand; `hk verify --stats` counts how the Stop-time checks ended (passed, sent back, gave up, not checked).
- After a compaction, SessionStart adds the files the session edited and how its last test run ended, with its log.
- The repo map asks for one commit per request, with what was asked for and why in the body (`[commits] intent = false` turns it off).
- `[verify] coverage = true` (off by default; it makes the test run slower): after Python, vitest or jest tests pass, the Stop hook says which changed lines no test executes (pytest-cov, or an Istanbul JSON report for vitest, which needs `@vitest/coverage-v8` or `-istanbul`, and jest, with the reports in hk's data folder, none in the project) and sends the stop back once, under `max_blocks`, so the missing test gets written. Counted as `uncovered` in `hk verify --stats`. Anything that fails leaves the check as it was.
- The repo map shows `run=` next to build/test/lint when the command that starts the app is certain: `scripts.dev` (else `scripts.start`) with the project's package manager, `cargo run` for a root package with a binary, `python manage.py runserver` for Django, `deno task dev`. Nothing is printed when unsure.
- After a compaction, SessionStart also hands back what the user asked in the session: the last 8 prompts, oldest first, each cut to 600 characters and with secrets masked. Slash commands and prompts under 4 characters are not kept. Recorded at UserPromptSubmit whether or not `[suggest]` is on, under `[session_start]`.

### Fixed

- The edit-time type check read a checker's output only after it exited, so one that printed more than a pipe holds blocked until the time limit and was dropped; the output is now read while waiting.

### Changed

- The edit-time type check (`[check]`) is on by default, so a project needs no `hk.toml` to get it; `enabled = false` turns it off.
- The Stop hook's timeout is 300 s (was 60 s), to leave room for the verify step.

## [1.8.0] - 2026-12-06

### Added

- `hk disk`: how full the home file system is and the caches under it that rebuild themselves (`CACHEDIR.TAG` folders plus well-known package caches), largest first; deletes nothing. SessionStart adds a one-line notice when that file system is 90% full or more. Toggle with `[disk_guard] enabled`.

### Changed

- The temp-space guard now also cleans files older than 24 h from other, idle sessions when the temp dir's file system is 80% full or more, not only after a failed write.

### Fixed

- `hk tmp clean` read the current session from `$CLAUDE_SESSION_ID`, which Claude Code does not set, so it could delete the running session's files; it now reads `$CLAUDE_CODE_SESSION_ID` and also skips every session folder written in the last hour.

## [1.7.0] - 2026-12-06

### Added

- Temp-space guard: SessionStart warns when Claude Code's temp dir (`/tmp/claude-<uid>` or `$CLAUDE_CODE_TMPDIR`) is on a file system 80% full or more, or a test write fails (for example `EDQUOT`); on a failed write it deletes files older than 24 h from other sessions. Toggle with `[tmp_guard] enabled`.
- `hk tmp clean [--dry-run] [--hours N] [--session ID]`: delete files older than N hours (default 3) from other sessions under that dir and print the bytes freed.

## [1.6.0] - 2026-12-05

### Added

- `git_list` filter for long `git status`, `git ls-files` and `git grep` output: status grouped by state and directory, files per top-level directory, grep matches per file. On real outputs from this machine: status 14,204 -> 1,211 characters, grep 27,575 -> 3,885, ls-files 6,638 -> 1,200.
- `hk memory`: audit the auto-memory folders for index lines to missing files, unlisted notes, notes older than 90 days, and feedback notes that state a standing rule.

### Changed

- The `listing` filter now covers a plain `ls` as well as `ls -R`; a long flat listing keeps its first and last entries (4,654 -> 648 characters on a real 120-line `ls`).

## [1.5.0] - 2026-12-04

### Added

- `hk find` ranks by meaning through a local Ollama embedding model (`granite-embedding:278m` by default, `HK_EMBED_MODEL` to change it), falling back to shared words without one.
- UserPromptSubmit hook: with that model, names up to two skills, plugins or MCP servers that stand out for the prompt against the user's own prompts that used no skill; `[suggest] enabled = false` turns it off.

## [1.4.0] - 2026-12-04

### Added

- `hk find`: search every skill, plugin and MCP server on the machine, pruned ones included, and say how to use each match in the current project.
- `hk affected`: print, or with `--run` run, the narrowest test commands covering the files changed in the working tree.
- `hk context`: rank what filled a project's context in its newest sessions, by source.
- `hk prune` covers every skill the sessions listed (bundled, synced, anthropic and user), listing it by name only (`name-only`): the model can still call it and the user keeps the slash command, while the description leaves the listing.

- `[check]` runs `cargo clippy` on the touched file's crate after editing a Rust file and reports only that file's diagnostics.

### Changed

- After formatting a file, hk names the lines that changed instead of asking for a full re-read.

## [1.3.0] - 2026-12-04

### Added

- `hk prune`: audit what a project loads but never calls (MCP servers, claude.ai connectors, `.mcp.json` servers, plugins and user skills) and, with `--apply`, switch it off for that project only through the settings Claude Code's own toggles use. `--restore` undoes it; items the user switches back on are left alone from then on. Opt-in `[prune]` section (`enabled`, `auto_apply`, `sessions`, `min_sessions`, `keep`, `require`) reports or applies it at SessionStart; changes take effect in the next session. Usage counts only real calls, subagent transcripts included.

- Deno projects are formatted with `deno fmt` (and fixed with `deno lint --fix` when `format.fix` is on) instead of being skipped or run through prettier. A project is Deno when a `deno.json` or `deno.jsonc` is nearer to the file than any `package.json`.
- Opt-in type check of the touched file after each edit, `[check] enabled = true`: `deno check` and `deno lint` in Deno projects, `pyright` for Python. Only errors are reported, capped by `limits.max_errors`; a missing checker or one past `check.timeout_secs` (default 20) is skipped. `hk doctor` now lists `deno` and `pyright` when found.

### Fixed

- `hk stats` showed 0 for a run whose wrapped output was longer than the raw one, hiding a token loss. The loss is now subtracted: the totals and the per-filter, project and session columns are net and can be negative, the summary says how many tokens were lost when any were, and `hk stats --json` adds `tokens_lost`.
- The repo map cut the closing quote off a CI command such as `echo "hi"`, because it stripped quotes from each end separately. Only a pair of quotes wrapping the whole command is dropped now.
- A short output that needed no summary cost more tokens than it saved: `hk run` added the `[hk] log:` header and the footer (~130 characters with the path) to it, so `ruff check .` printing `All checks passed!` (18 characters) reached Claude as 133. Now an output that hides nothing, or is no longer than its summary plus that frame, is printed as it is, with no header, footer or log, and counted as `passthrough` in `hk stats`. A command still running after 2 seconds prints the log path first, as before, so a timeout kill still leaves it.

## [1.2.1] - 2026-11-29

### Fixed

- The launcher (`bin/hk`) pinned 1.1.1, so the v1.2.0 tag was refused by the release check and never published. 1.2.1 ships the 1.2.0 change with every version string aligned.

## [1.2.0] - 2026-11-29 (not published)

### Changed

- The repo map no longer says `stack: unknown` for a repository whose projects live one folder down (a backend and a frontend side by side, no manifest at the root). It prints `stack by folder:` with each folder's stack instead.

## [1.1.1] - 2026-11-26

### Fixed

- Launcher: before the binary was cached, `bin/hk` probed the `hk` on PATH,
  which inside Claude Code is the launcher itself (the plugin's `bin/` is on
  PATH), so it recursed forever and left `hk version` processes hanging. A
  probe now runs with `HK_LAUNCHER_PROBE=1` and a launcher in that mode exits
  at once instead of probing or downloading.

## [1.1.0] - 2026-11-26

### Added

- Command lists: `a && b`, `a; b`, `a || b` and newlines are rewritten command
  by command; `cd DIR` parts are followed for script resolution. Heredocs,
  background `&`, comments and subshells are still left alone.
- Pipes without `2>&1`: `cmd | tail -N`, `cmd | head -N` and `cmd | grep`.
  `hk run --stdout-only` captures stdout only and lets stderr through, so the
  next stage sees exactly what it saw before.
- `hide exec NAME -- 'cmd'` is recognised by its inner command.
- Raw escape: `HK_RAW=1 cmd` or `# hk:raw` skips the rewrite.
- MCP compaction: a PostToolUse hook shortens large MCP results with
  `updatedToolOutput`, keeping their shape; the full result goes to a log.
  Configured in `[mcp]`.
- `hk misses`: a PostToolUse(Bash) hook records large outputs hk did not wrap,
  with the reason, so filters can be chosen from data. Configured in `[misses]`.
- `hk explain "<cmd>"`: which filter would wrap a command, or why not.
- `hk log last|list|path [--session] [--grep] [--lines A:B]`: read part of a
  log without opening the file or quoting the macOS path.
- `hk doctor` and an error log: hooks still fail open, but record what went
  wrong (including panics); the next session start mentions new errors.
- Version check: the session start says when the plugin cache holds a newer
  version than the running binary.
- `hk capture <log> <tool> <case>`: turn a log into an anonymised fixture.
- Every wrapped run ends with `[hk] filter=… exit=… time=…s omitted=…`.
- Test re-runs show `[hk] vs last run: N new, M fixed` with the failure names.
- Coverage totals (istanbul `All files`, Jest `text-summary`, coverage.py
  `TOTAL`) are kept in passing and failing test summaries.
- Filters: `angular` (`ng build`, `ng test --watch=false`), `json` (API
  responses, `gh api`, `kubectl get -o json`) and `table` (`psql -c`,
  `mysql -e`, `sqlite3`, `kubectl get`, `docker ps`/`images`).
- `[limits.commands]`: a generic-filter cap per program.
- User config `~/.config/hk/hk.toml`, merged under the project's.
- `hk stats --project`, `--json`, and a per-project breakdown; MCP savings
  count under `mcp`.
- Repo map: git branch, ahead/behind, uncommitted count, last 3 commits and
  worktree origin; the commands CI runs (Bitbucket, GitLab, GitHub); one line
  per repository in a folder of repositories; a short map after compaction.
- Formatting: `format.when = "stop"` formats touched files once when Claude
  stops; `prettierd` and `eslint_d` are used when present.

### Changed

- Formatting runs formatters only by default; fixers (`eslint --fix`,
  `ruff check --fix`, `biome check --write`) need `format.fix = true`.
- `format.only_clean` (default on): when formatting would change lines outside
  the edit, the edit is kept as written and hk says so.
- Lockfiles, migrations, fixtures, snapshots, vendored, generated and minified
  files are never formatted; `format.exclude` adds more. JS tools run from the
  project root so `.prettierignore` applies.
- Logs and stats are written `0600` in `0700` directories, with known secret
  shapes masked. Log names carry the session.
- Log pruning: by age (7 days); above 1,000 logs the oldest go first, never
  the running session's or the last hour's.
- The repo map hides git-ignored dot directories and SQLite/lock side files,
  and lists up to 40 entries in `src/`, `tests/` and similar directories.
- README: the data directory is documented per OS.

## [1.0.0] - 2026-11-25

### Added

- Script wrappers: `npm|pnpm|yarn|bun run <script>`, `npm test`, `pnpm <script>`,
  `make <target>`, `just <recipe>` and `task <name>`. The hook resolves what the
  script runs (`package.json`, one-line Makefile rules and justfile recipes)
  and uses that command's filter. Unresolved wrappers with a terminating name
  (`test`, `build`, `lint`, `check`, `ci`...) get the new `script` filter, which
  picks a filter from the output signature (`Filter::sniff`). Server and watch
  scripts (`dev`, `start`, `serve`, `watch`...) are never wrapped.
- Pipelines: `cmd 2>&1`, `cmd 2>&1 | tail -N`, `cmd 2>&1 | head -N` and
  `cmd 2>&1 | grep ...`. The pipe stays in the shell, so the exit status is
  unchanged; `hk run --piped` prints the log path first and last; for grep the
  grep stage is wrapped so it still sees the raw output. Each stage is checked
  against the user's permission rules.
- `lint` filter: `cargo clippy`, `eslint`, `ruff check`, `biome check|lint|ci`,
  `mypy`, `pyright`, `golangci-lint run`. Machine formats are never wrapped.
- `git` filter: long `git diff`, `git show` and unbounded `git log`. Scripted
  forms (`--porcelain`, `-z`, `--format`, `--stat`, `-n N`...) are never wrapped.
- `docker` filter: `docker build`, `docker buildx build`, `docker compose build`,
  and `docker compose up` when detached or self-terminating.
- `logs` filter: `docker logs`, `docker compose logs`, `kubectl logs`,
  `journalctl`, `curl -v`. Follow modes are never wrapped.
- `listing` filter: `find`, `ls -R`, `tree`, `du`, with a heavy-directory hint.
- `jvm` (Maven, Gradle), `dotnet` (build, test), `rspec`, `phpunit`, `mix_test`
  and `playwright` filters.
- `bundle exec` is unwrapped like `npx` and `uv run`.

### Changed

- `cargo clippy` moved from the `build` filter to the new `lint` filter.
- `js_test` no longer claims `npm test` / `pnpm test` / `yarn test` /
  `bun run test` by name; those go through script resolution instead, so a
  `test` script that runs pytest or cargo gets the right filter. A script that
  runs bare `vitest` is wrapped (without a TTY it runs once); `vitest --watch`
  is not.
- `make`, `just` and `task` listed in `rewrite.generic_commands` are no longer
  wrapped for server-like targets (`dev`, `run`, `serve`, `start`, `watch`...).
- (new in this release) `mvn` and `gradle` goals that start a server (`spring-boot:run`,
  `quarkus:dev`, `exec:java`, `bootRun`, `run`) are never wrapped.
- `playwright test` is only wrapped with an explicit terminal reporter
  (`--reporter=list|line|dot|github`): the default `html` reporter serves the
  report after a failure and never exits.

## [0.1.0] - 2026-11-23

### Added

- `hk` binary with `run`, `hook`, `stats`, `filters`, `map` and `version`
  subcommands.
- PreToolUse(Bash) rewrite of simple commands to `hk run -- <cmd>`. The full log
  is saved locally, its path is printed first, and the exit code is kept exactly.
- Filters: `cargo_test`, `pytest`, `js_test` (vitest, jest), `go_test`,
  `deno_bun_test`, `build` (cargo build/check/clippy, tsc, go build/vet),
  `install` (npm, pnpm, yarn, bun, cargo fetch, pip, uv, poetry) and a
  `generic` head/tail fallback.
- The user's own Bash `allow`/`deny`/`ask` rules are checked against the original
  command before rewriting.
- PostToolUse(Edit|Write|MultiEdit): format and autofix only the touched file
  with rustfmt, gofmt, ruff, biome, prettier or eslint, when installed.
- SessionStart repo map: 2-level tree, detected stack, and resolved
  build/test/lint commands.
- Local-only `hk stats`: estimated tokens saved per filter and per session.
- Optional `.claude/hk.toml` configuration.
- Plugin manifest, marketplace, and a launcher that downloads the release binary
  and verifies its SHA256.
- CI on Linux, macOS and Windows, and a release workflow for six targets.

[Unreleased]: https://github.com/Rixmerz/hook-n-hooks/compare/v1.2.1...HEAD
[1.2.1]: https://github.com/Rixmerz/hook-n-hooks/compare/v1.2.0...v1.2.1
[1.2.0]: https://github.com/Rixmerz/hook-n-hooks/compare/v1.1.1...v1.2.0
[1.1.1]: https://github.com/Rixmerz/hook-n-hooks/compare/v1.1.0...v1.1.1
[1.1.0]: https://github.com/Rixmerz/hook-n-hooks/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/Rixmerz/hook-n-hooks/compare/v0.1.0...v1.0.0
[0.1.0]: https://github.com/Rixmerz/hook-n-hooks/releases/tag/v0.1.0
