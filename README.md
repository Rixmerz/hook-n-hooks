# hook-n-hooks

Hooks that keep Claude Code's context small and its work checked. `hook-n-hooks`
is a Claude Code plugin backed by one small Rust binary, `hk`. It shortens what
Claude reads of test runs, build errors and package installs, and switches off
what a project loads but never calls. It formats the files Claude edits,
and it gives Claude a compact map of the repository at session start. It does
not block any tool call: blocking and safety are what Claude Code's own
permission modes are for. The one thing it holds back is a turn that would end
with failing tests, at most twice in a row, and you can turn that off.

Nothing is hidden without a trace. Whenever output is compacted, the first line
Claude sees is the path to the full log on your disk. A short output that needs
no summary is shown as it is, with nothing added. There is no telemetry, and
stats stay on your machine.

## What it saves

Expect a few percent of the whole bill, not half of it. In five weeks of one
person's heavy use (51,000 calls), `hk stats` gives +2.2%: +0.3% from shorter
outputs, -0.2% for hk's own messages and at most +2.1% from the compactions it
asked for. Shorter outputs save little because most of the bill is the context
being read again on every call: 64% there, 21% writing it to the cache and 15%
output. What the projects loaded and never called cost another 5%, which is what
[`hk prune`](#prune-what-a-project-never-calls) is for. Run `hk stats` for your
own figures.

| Hook | What it does |
| --- | --- |
| **PreToolUse (Bash)** | Rewrites a known command to `hk run -- <cmd>`. `hk run` runs it, saves the full log and prints a compact result. The exit code is kept exactly. |
| **PostToolUse (Edit/Write)** | Formats and autofixes **only the touched file** with rustfmt, gofmt, ruff, biome, prettier/eslint, google-java-format, ktlint or csharpier, if installed. It reports only the issues it could not fix. |
| **SessionStart** | Adds a repo map: a 2-level tree, the detected stack, and the resolved build/test/lint commands. |
| **Stop** | Runs the tests that cover the turn's changes and, if they fail, sends the failures back so the turn goes on. See [Verify before stopping](#verify-before-stopping). |

The Bash filters:

| Filter | Commands | On success | On failure |
| --- | --- | --- | --- |
| `cargo_test` | `cargo test` | `✓ 342 passed` | each failing test, its panic location and assertion |
| `pytest` | `pytest`, `python -m pytest`, `uv run pytest` | `✓ 2 passed` | each failing test, `>`/`E` lines, `file:line` |
| `js_test` | `vitest run`, `jest` | `✓ 1 passed` | test name, assertion, diff, first stack frame |
| `go_test` | `go test` | `✓ 3 package(s) ok` | `--- FAIL` names plus `t.Errorf` lines |
| `deno_bun_test` | `deno test`, `bun test` | `✓ 1 passed` | test name, error, diff, location |
| `rspec`, `phpunit`, `mix_test`, `playwright` | `rspec`, `phpunit`/`pest`, `mix test`, `playwright test --reporter=list` (also `line`, `dot`, `github`) | the count line | each failing test with its assertion and location |
| `jvm` | `mvn`, `mvnw`, `gradle`, `gradlew` | `✓ mvn: BUILD SUCCESS \| Tests run: …` | failing tests, compiler errors as `file:line: msg`, "What went wrong" |
| `dotnet` | `dotnet build/test`, `msbuild` | the count line | `File.cs:10: error CS…` (de-duplicated), failing tests with message and frame |
| `build` | `cargo build/check`, `tsc`, `go build/vet` | `✓ build ok` | one `file:line: msg` per diagnostic, de-duplicated, max 20 + `+N more` |
| `lint` | `cargo clippy`, `eslint`, `ruff check`, `biome check/lint/ci`, `mypy`, `pyright`, `golangci-lint run` | `✓ lint clean` | count line, then one `file:line: msg` per issue, de-duplicated, max 20 + `+N more` |
| `install` | `npm/pnpm/yarn/bun install`, `cargo fetch`, `pip`, `uv`, `poetry` | the result lines | errors kept; progress bars and deprecation noise dropped |
| `git` | `git diff`, `git show`, unbounded `git log` | unchanged up to `limits.diff_lines` (300) | long: stat summary + the start of every file's diff, or the first commits |
| `docker` | `docker build`, `docker buildx build`, `docker compose build`, `docker compose up -d` | the result (image, tags, containers) | the failing step, the tail of its output, the error lines |
| `logs` | `docker logs`, `docker compose logs`, `kubectl logs`, `journalctl`, `curl -v` | unchanged if short | repeated lines collapsed (`(x120 similar)`), then head/tail; curl's TLS noise dropped |
| `angular` | `ng build`, `ng test --watch=false` | `✓ ng build ok: N warning(s); Initial total …`, `✓ Executed N of N SUCCESS` (Karma) or `✓ N passed` (vitest) | `file:line:col: TS…/NG…` errors, budget warnings first, failing specs |
| `json` | `curl … https://…`, `gh api`, `kubectl get -o json`, `aws`/`gcloud`/`az` with JSON output | unchanged if short | the same JSON shape: every key, 3 items per array with the total, long strings cut |
| `table` | `psql -c`, `mysql -e`, `sqlite3 db query`, `kubectl get`, `docker ps`/`images` | unchanged if short | header, first rows, row count |
| `git_list` | `git status`, `git ls-files`, `git grep` | unchanged if short | status grouped by state and directory; files counted per top-level directory; grep matches counted per file, then the first matches |
| `listing` | `find`, `ls`, `tree`, `du` | unchanged if short | counts per directory, first entries, heavy-dir hint; flat `ls`: first and last entries; `du`: largest first |
| `script` | `npm/pnpm/yarn/bun run <s>`, `npm test`, `make`, `just`, `task` when the script could not be resolved | picked from the output signature | same |
| `generic` | fallback, or commands listed in `rewrite.generic_commands` or `[limits.commands]` | output unchanged if short | head 30 + tail 30 lines |

Test filters keep the coverage totals (the istanbul `All files` row, Jest's
`text-summary`, coverage.py's `TOTAL`) even when every test passes. Build
filters keep the warning count and the warnings. When the same test command
runs again in the same project, a `[hk] vs last run: 1 new, 2 fixed` line lists
the failures that appeared and the ones that went away. When the working tree
is the same as at the last run (same `HEAD`, same diff, same untracked files),
a test that changed result did so without a code change, and hk says so
(`[hk] same code as last run: 1 test(s) changed result without a code change
(flaky?)`); a failing test that did this twice before is named as known flaky,
so it is not chased as a regression. That check costs two `git` calls per test
run.

`hide exec NAME -- 'npm test'` is recognised by its inner command, and the
whole `hide` call is wrapped, so the log only ever holds hide's masked output.

ANSI colours are always stripped. If a filter does not recognise an output, the
generic filter is used instead. A "summary" that would be longer than the
original output is never used.

Scripted forms are never wrapped, because a script or the model may parse
them: `git --porcelain`, `-z`, `--format`, `--stat`, `git log -n N`, linters'
JSON/SARIF formats, `find -exec`/`-print0`, `tree -J`. Commands that never end
are never wrapped either: watch modes, `dev`/`start`/`serve` scripts, foreground
`docker compose up`, and `-f`/`--follow` logs.

### Script wrappers

`npm test`, `npm run lint`, `pnpm build`, `make test` or `just check` say nothing
about their output, so the hook looks at what they run: `scripts.<name>` in
`package.json`, a one-line Makefile rule, or a one-line justfile recipe. If that
is a simple command (`vitest run`, `eslint .`, `cargo test`), its filter is
used. Otherwise, for names that terminate (`test`, `build`, `lint`, `check`,
`ci`, `typecheck`...), the `script` filter recognises the output by its
signature. Anything else, including `npm run dev`, is left alone.

### Lists and pipes

A command line is split on `&&`, `||`, `;` and newlines, and each command in
the list is rewritten on its own; `cd DIR` parts are followed, so
`cd web && npm test && npm run build` wraps both npm commands with the filters
of `web/package.json`. Heredocs, background `&`, comments, subshells and
`$(...)` are never touched.

| Command | Becomes |
| --- | --- |
| `cargo test 2>&1` | `hk run -- cargo test 2>&1` |
| `cargo test 2>&1 \| tail -20` | `hk run --piped -- cargo test 2>&1 \| tail -20` (the log path is printed first and last, so the slice keeps it) |
| `cargo test \| tail -20` | `hk run --piped --stdout-only -- cargo test \| tail -20` (stderr goes straight to the terminal, as before; tail still sees stdout only) |
| `cargo test 2>&1 \| grep FAIL` | `cargo test 2>&1 \| hk run -- grep FAIL` (grep still sees the raw output; hk caps what grep prints) |
| `cargo build && cargo test; ls` | `hk run -- cargo build && hk run -- cargo test; ls` |

The pipe stays in the shell, so the exit status is exactly what Bash would have
reported. Every command and every stage is checked against your permission
rules.

To get the raw output of one command, prefix it with `HK_RAW=1` or end the
line with `# hk:raw`. `hk explain "<command line>"` tells you which filter
would wrap a command, or why it would not.

Every wrapped run ends with one parseable line:

```
[hk] filter=cargo_test exit=101 time=12.4s omitted=340
```

### Before and after

These numbers come from the snapshot tests over real captured outputs
(`crates/hk/tests/snapshots/`). Tokens are estimated as characters / 4.

`cargo test` with two failing tests: 909 chars (~227 tokens) become 250 chars
(~62 tokens), plus the log line.

```
running 4 tests
test tests::fails_one ... FAILED
test tests::adds_neg ... ok
...
---- tests::fails_one stdout ----

thread 'tests::fails_one' (12345) panicked at src/lib.rs:7:30:
assertion `left == right` failed: math is broken
  left: 4
 right: 5
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace
...
test result: FAILED. 2 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

becomes

```
[hk] log: ~/Library/Application Support/hk/logs/1795487589516338550-1540218-abc123-cargo_test.log
✗ 2 failed, 2 passed
FAIL tests::fails_one
  panicked at src/lib.rs:7:30:
  assertion `left == right` failed: math is broken
  left: 4
  right: 5
FAIL tests::panics
  panicked at src/lib.rs:8:62:
  index out of bounds: the len is 0 but the index is 3
[hk] filter=cargo_test exit=101 time=3.2s omitted=38
```

(The log path shown is macOS; see [Data and logs](#data-and-logs) for the
other systems. You rarely need it: `hk log last --grep panicked` prints the
matching lines of the newest log.)

More examples from the fixtures:

| Fixture | Raw chars | Compact chars |
| --- | ---: | ---: |
| `cargo test`, passing | 663 | 10 |
| `pytest`, passing | 369 | 10 |
| `pytest`, 1 failure | 810 | 163 |
| `cargo build`, 3 errors | 1249 | 168 |
| `vitest run`, 1 failure | 726 | 183 |
| `pnpm install` with progress bars | 1519 | 136 |

The log line adds about 80 characters to every wrapped command. Real projects
produce far longer outputs than these small fixtures, so the savings grow with
the size of the suite. Run `hk stats` to see your own numbers.

## Java, Kotlin and .NET: what works differently

These stacks get the same hooks as Python and TypeScript, but each step works
its own way:

| Step | Java / Kotlin (Maven, Gradle) | C# / F# (.NET) |
| --- | --- | --- |
| Stack detection | `pom.xml`, `build.gradle(.kts)`; `./mvnw`/`./gradlew` win over a global install | one `.sln`/`.slnx` or project file at the root |
| Format on edit | `google-java-format --replace` / `ktlint --format`, only if installed | `csharpier`, only if installed |
| Type check per edit | none: a per-file check would mean compiling the module | none, same reason |
| `hk affected` | test classes chosen **by name** (`FooTest`, `FooTests`, `FooIT`), per module, not by imports | `dotnet test --filter FullyQualifiedName~…` per test project |
| Nothing selected | proves it compiles: `mvn -q compile` / `gradle classes` | `dotnet build` of the changed projects |
| Coverage | JaCoCo injected by hk, no project setup; credits only each module's own tests | needs `coverlet.collector` in the test project; without it, no coverage report |

Not yet tried in a real project: Gradle, the three formatters and multi-module
Maven builds. Unit tests cover them.

## Install

In Claude Code:

```
/plugin marketplace add Rixmerz/hook-n-hooks
/plugin install hook-n-hooks@hook-n-hooks
```

On Claude Code 2.1.275 or later, this one line does both:

```
/plugin install hook-n-hooks --marketplace Rixmerz/hook-n-hooks
```

On its first run, the launcher (`bin/hk`) downloads the prebuilt `hk` binary for
your platform from GitHub Releases and verifies its SHA256. It caches the binary
under `${CLAUDE_PLUGIN_DATA}`. After that, each hook is a single `exec`.
Prebuilt targets: Linux (musl) and macOS for x86_64 and aarch64, and Windows
(MSVC) for x86_64 and aarch64.

To build from source instead, or if the download is not possible:

```
cargo install --git https://github.com/Rixmerz/hook-n-hooks hk
```

The launcher uses an `hk` on `PATH` when its version matches the plugin's. You
can also point it at a binary with `HK_BIN=/path/to/hk`.

**Windows:** Claude Code runs hook commands through Git Bash, which the launcher
needs. Without Git Bash, Claude Code has no Bash tool, so there are no Bash
commands to compact. Formatting and the repo map then need `HK_BIN` set or an
`hk.exe` on `PATH`. See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#windows).

## Permissions

Claude Code checks permission rules against the rewritten command, not the one
Claude wrote. Before it rewrites a command, `hk` checks the original command
against your own rules in `~/.claude/settings.json`, `.claude/settings.json`,
`.claude/settings.local.json`, the managed settings and, on Linux and macOS, the
`--disallowedTools` and `--settings` Claude Code was started with:

- **A `deny` or `ask` rule matches:** the command is not rewritten, so your rule
  keeps working.
- **An `allow` rule matches** (for example `Bash(cargo test:*)`): the command is
  rewritten, and `hk` passes your decision on as `allow`. `hk` never allows a
  command your rules did not allow. The project's own `allow` rules count only
  once you trusted the folder in Claude Code, as they do for Claude Code
  itself; its `deny` and `ask` rules always count.
- **No rule matches:** in `auto` and `bypassPermissions` mode the command is
  rewritten and Claude Code's normal checks still apply. In other modes it is
  left alone, so the approval prompt shows the command Claude wrote. To change
  this, set `rewrite.unapproved = "rewrite"`.

Rules given with `--allowedTools` are not read: such a command is only left
unwrapped. `--disallowedTools` and the `deny` and `ask` rules in `--settings` are
read from the process that started the hook, and such a command is never
rewritten.

## Very long lines

Most of what no filter owns is source the agent asked to read (`cat`, `sed -n`)
and is left alone: hiding lines of it only makes the agent read it again. A line
over `limits.bash_line_chars` (2,000) characters is minified code or one-line
JSON, whatever command printed it. A PostToolUse hook keeps its two ends and
saves the whole output to a log whose path is the last line. `# hk:raw` in the
command, or reading that log, shows it whole.

## MCP results

Large MCP tool results (over 8,000 characters of JSON by default) are
shortened in a PostToolUse hook with `updatedToolOutput`. The result keeps its
shape, as Claude Code requires: only long strings change. A string that holds
JSON becomes the same JSON with 3 items per array and the totals; other text
keeps its head and tail. The full result is saved to a log whose path is the
first line of the shortened text. Turn it off, or skip some tools, in
`[mcp]`.

## Limits the agent sets itself

hk has no filter for most programs, and cannot tell whether the agent needed
one's output whole. The agent can. When a program or MCP tool has printed 5
large outputs in a project, over 2 sessions and 4,000 tokens, and nothing
shortens them, a PostToolUse hook says so beside the next one. The agent then
decides, without asking you:

```
hk tune set NAME [--lines N | --chars N] [--project]   # its two ends are enough
hk tune keep NAME                                      # it is needed whole
hk tune undo NAME                                      # forget either
hk tune                                                # what was decided here, and what is open
```

- **Where a rule holds.** In the project it was seen in; in every project when
  3 of them show the same pattern. `--project` keeps it to this one, and what a
  project decided wins over what holds everywhere.
- **Nothing is lost.** The full output goes to a log, as with any filter. A rule
  whose log the agent opens too often (the lower bound of the re-read rate over
  15%, after 4 shortened runs) is dropped in that project.
- **Your files win.** A name in your `hk.toml` is never touched. Rules are kept
  in hk's data folder, not in the repository.
- **What is never offered.** Programs that print what they were asked to read
  (`cat`, `sed`, `grep`, `git`, `gh`) or run something else (`python3`,
  `timeout`, `ssh`). Shortening those only makes the agent read again.
- The agent hears of a name once per session, and after 3 sessions without an
  answer no more. In a permission mode that asks, `hk tune` asks like any other
  command.

Turn it off with `[tune] enabled = false`.

## Look-ups that could go together

Every turn reads the whole context again. When the agent sends three look-ups
(`Read`, `Grep`, `Glob`, or a Bash command that only reads) one per turn, and
none uses a word or number the one before found, a PostToolUse hook suggests
sending such calls in one message. It says so once per session, and again after
a compaction. Turn it off with `[batch] enabled = false`.

## Work without a commit

When 20 files or more of a session have gone 2 hours without a commit, a
PostToolUse hook tells the agent to commit the parts that are finished and
checked, if your rules let it, or to tell you. What was uncommitted before the
session does not count. It says so once per commit, and again after a
compaction. Turn it off with `[uncommitted] enabled = false`.

## Formatting

After `Edit`, `Write` and `MultiEdit` the touched file is formatted with the
formatter the project already has: `rustfmt`, `gofmt`, `ruff format`, `biome
format`, or `prettierd`/`prettier` (run from the project root, so
`.prettierignore` applies). In a Deno project (a `deno.json` or `deno.jsonc`
nearer than any `package.json`) it is `deno fmt` instead, and the fixer is
`deno lint --fix`. Java files go through `google-java-format --replace`,
Kotlin through `ktlint --format` (it reports what it could not fix) and C#
through `csharpier format`; the build tools' own formatters (Spotless,
`dotnet format`) work on a whole project and are too slow for one edit.

- **Only formatters by default.** Fixers (`eslint --fix`, `ruff check --fix`,
  `biome check --write`) can change behaviour; turn them on with
  `format.fix = true`.
- **Only clean files.** If formatting would change lines outside your edit (the
  file was not formatted before), the edit is kept as written and hk says so,
  so the pull request diff stays yours. `format.only_clean = false` formats the
  whole file and reports how many lines outside the edit changed.
- **Never touched:** lockfiles, `migrations/`, `fixtures/`, `__snapshots__/`,
  `vendor/`, generated and minified files, plus `format.exclude`.
- **Once at the end.** `format.when = "stop"` formats every touched file when
  Claude stops, instead of after each edit, so a file never changes between two
  edits.

## Type checking

Formatting fixes layout, not types, so the touched file is also checked right
after the edit, and only its errors reach Claude:

- **Deno projects:** `deno check`, plus `deno lint` (with `format.fix` on, the
  format step already ran `deno lint --fix` and reported what it could not fix).
- **Python:** `pyright`, errors only.
- **Rust:** `cargo clippy` on the file's crate, only the diagnostics in that
  file. Cargo builds the whole crate, so a crate slower than the timeout is
  skipped.

- **TypeScript outside Deno:** `tsc --noEmit` on the project of the nearest
  `tsconfig.json`, only the errors in that file. `tsc` on one file would ignore
  `tsconfig.json`, so the whole project is checked, incrementally: the build
  info is kept in hk's data folder (nothing is written into the repository),
  so only the first run pays for the whole project. A solution-style
  `tsconfig.json` (`"files": []` plus `references`) checks nothing.

It is on without any configuration. A checker that is not installed, or that
runs past `check.timeout_secs` (20 by default), is skipped without a word. If
a checker is too slow for a project, set `check.enabled = false` there.

## Files written through the shell

Claude Code loads a path-scoped rule (`paths:` in `.claude/rules/*.md`) when a
matching file goes through its own Read, Edit or Write. A file written with
`sed -i`, `cat > f` or a script triggers nothing: no rule, and until now no
check. After a Bash command that may write, hk asks git which files changed
and treats them like edited ones: they are checked, formatted when they are new
to git, and count as this session's work. It also hands Claude the rules that
match, once per session and rule, and again after a compaction. Rules Claude
Code loaded by itself are not repeated.

Claude Code cuts what a hook adds at 10,000 characters, so the rules that say
most about the file go first: those with the fewest `paths:`, then the longest.
A rule that applies only to some of the files it matches (a framework's) can
hold itself back with `priority: 80` in its frontmatter; the default is 50, and
Claude Code ignores the field. One that finds no room is named, and handed the
next time.

`hk rules FILE` lists the rules that apply to a file, and `hk rules` counts how
many reached Claude by each way. The files a single command wrote are limited
to 5 checks and 20 seconds; it needs a git repository.
`shell_edits.enabled = false` or `rules.enabled = false` turns it off.

## Verify before stopping

When Claude is about to end its turn, hk runs the
tests that cover the files changed in the working tree: the commands of
[`hk affected`](#run-only-the-tests-a-change-touches), or the ones you list in
`verify.commands`. Each runs through `hk run`, so the output is compacted and
the full log is saved.

- **They pass:** nothing is said.
- **No test covers a changed file:** hk runs the cheapest command that proves
  it compiles instead (`tsc --noEmit`, `node --check`, `deno check`, a Python
  parse) and, when that passes, tells you once which files no test covers. A
  silent pass always means tests ran.
- **Not a project of that language:** a changed `.go` file with no `go.mod`
  or `go.work` in the project root or above it, or a `.rs` file with no
  `Cargo.toml` above it, is not tested: `go test` or `cargo test` would fail
  on the missing manifest, and a failure sent back invites the agent to
  create a `go.mod` nobody asked for. You get one line instead
  (`hk verify: no go.mod: not a Go module, tests skipped`), once per tree.
  The other languages already need their manifest to run anything (a
  `package.json` with vitest or jest, a Deno config, a Maven, Gradle or .NET
  project); Python runs `pytest` on test files, which needs no manifest: the
  one in the `.venv` or `venv` closest to the tests, else `uv run` or `poetry
  run` with their lockfile, else the one on the `PATH`. When all that fails is
  the import of dependencies the project declares, the environment lacks them:
  hk says "not checked" and names them, and the stop goes through.
- **They fail:** the stop is sent back with the failing tests, and Claude
  goes on with the turn to fix them. The message ends with one line asking
  Claude to add the cause to the project's instructions as a requirement when
  no file in the repository states it; `verify.lesson = false` removes it.
- **Changed lines no test executes (opt-in; Python, vitest, jest, Java/Kotlin, .NET):** with
  `verify.coverage = true`, `verify.commands` empty and a pytest (with
  `pytest-cov` installed), vitest (with `@vitest/coverage-v8` or
  `@vitest/coverage-istanbul` in `node_modules`) or jest command in the plan,
  hk runs it with coverage (pytest `--cov`, never combined with `--testmon`:
  it runs the selected test files, or the whole suite when none was
  selected; vitest and jest write an Istanbul JSON report, and their
  `coverageThreshold` is set to zero so measuring cannot fail a passing run).
  If the tests pass but some changed lines of a non-test source file (`.py`,
  `.ts`, `.tsx`, `.js`, `.jsx`, `.mts`, `.cts`, `.mjs`, `.cjs`) were executed
  by no test, the stop is
  sent back once with those lines (`src/a.py:12-18, 40`), so the missing test
  gets written, under the same `max_blocks` bound as a failure. It makes the
  test run slower. Anything that goes wrong (no coverage tool, unreadable
  report, git failing) leaves the check as it is without it. The coverage
  data stays in hk's data folder and is deleted; nothing is written in the
  project. Java and Kotlin are measured with JaCoCo without any project
  setup: a Maven test command gets `jacoco-maven-plugin`'s `prepare-agent`
  and `report` goals, a Gradle one an `--init-script` that applies the
  `jacoco` plugin. Their XML reports are build output and stay in `target/`
  or `build/`; only those written by this run are read. JaCoCo credits each
  module's own tests only. .NET is measured when the test project references
  `coverlet.collector` (as `dotnet new xunit` does), with `--collect "XPlat
  Code Coverage"` into hk's data folder.
- **Extra checks (`verify.also`):** command lines that run after those
  commands pass, or alone when no test applies to the change, and without
  coverage. Exit 1 sends the stop back with the command and its output, under
  the same `max_blocks`; any other exit code, or a command that cannot start,
  means the check could not run: the stop goes through with one line saying
  so. They share `verify.timeout_secs`. hk knows nothing about the tools:

  ```toml
  [verify]
  also = [
    "layout-inspector check http://localhost:3000 --baseline .hk-layout.json",
    "flowtrace check --changed -- node scripts/smoke.js",
  ]
  ```
- **Bounded:** a stop is sent back at most `verify.max_blocks` times in a row
  (2 by default). If Claude stops again without having changed a file, the
  stop goes through. Either way you get a one-line notice that the tests still
  fail, and the next session start says the tree was left red.
- **Never stuck:** a command that cannot start, or that runs past
  `verify.timeout_secs` (240 by default, all commands together), does not hold
  the stop back; the notice says it was not checked. So does a run that
  executed no test at all, whatever its exit code: `cargo test`, `go test`,
  `deno test` and `node --test` exit 0 with none, and pytest exits 5.
- **This session's work, all of it:** hk remembers the commit and the
  uncommitted files a session starts from, so work the session commits and
  files it deletes or renames are checked, and changes that were there before
  are not blamed on it. A pull or a branch switch moves the starting point.
  Nothing runs when the session changed nothing, when its changes were already
  checked, or in plan mode.
- **Not covered is said:** changed files no test covers, or in a language hk
  cannot check, are named in one line even when other tests pass.
- **Only in folders you trust:** `verify.commands` and `verify.also` of a
  project's `.claude/hk.toml` are command lines someone else may have written.
  They run only once you accepted the folder in Claude Code; before that hk
  says so and ignores them, at a stop and in `hk verify`. Your own
  `~/.config/hk/hk.toml` always counts. On a CI machine nobody accepted the
  folder: there, name the file yourself with `HK_CONFIG=.claude/hk.toml`.
  An `hk.toml` in the project's root is not read, and hk says so.

It is on without any configuration, so no project needs an `hk.toml` to get
it. It is the one hook that changes what Claude does rather than what it
reads; `verify.enabled = false`, in a project's `.claude/hk.toml` or for every
project in `~/.config/hk/hk.toml`, turns it off. When it is the project's file,
hk says once a session that nothing tested what Claude changed, and also when
its `[verify]` changes during the session. A folder you did not trust cannot
turn it off.

`hk verify [DIR]` runs the same check by hand, on what changed since the branch
left the main one, else on what is uncommitted, else on the last commit;
`--base REV` names the starting point. Exit code 0 means tests ran and passed, 1
that something failed, and 2 that nothing tested the changes: there were none,
no test covers them, they were only compiled, or a command could not run. A
script that takes 0 for "checked" can rely on it. `hk verify --stats` counts what the Stop-time checks found; the
number to watch is `sent back`, the turns that would have ended on failing
tests (`uncovered` counts the passes that named lines no test executes). If it stays at zero for your projects, the check is not earning its
time.

Other programs ask with `hk verdict`, which prints one JSON object: `verdict`
(`passed`, `failed` or `not_checked`), `tests` (how many ran, `null` when the
output does not say), `commands`, `text` and `tree`. `--run CMD` judges that
command instead of the tests of what changed, and `--last --session ID` tells
how the last stop of a session was judged, without running anything.

## Compact at a good moment

Claude Code compacts when the context crosses its own threshold, often in the
middle of work, and the summary loses the thread. hk cannot run `/compact`
itself, but it can see the size of the context and say so at a good moment, and
the plugin ships a small module that lets the agent compact *itself*, saying
what must survive and what to go on with.

- **What triggers it.** At every Stop hk reads the usage of the last assistant
  entry in the *end* of the transcript (the last 2 MiB; a transcript of hundreds
  of MB costs the same) and adds `input + cache read + cache creation` tokens.
  The window is 200,000 tokens, or 1,000,000 when the model id says `[1m]` or
  the session already showed more than 200,000. Level `worth` starts at
  `compact.worth_tokens` (150,000) or 50% of the window, whichever is lower;
  level `pressing` at `compact.pressing_tokens` (300,000) or 80%. At `worth` hk
  acts only at a natural break (this Stop's verify passed, had nothing to check
  or had already judged the tree) and only when compacting pays off (below); at
  `pressing` it acts whatever the tree. It never acts in a Stop in which verify
  sent the stop back (verify goes first), nor in a stop that already follows a
  block. At most once per level and session, none within 30 minutes of the
  previous one or of a compaction hk saw, and the counters re-arm when the
  context drops back or a compaction happens.
- **What it costs, in numbers.** A summary re-reads the whole context: at the
  cache-read price while the prompt cache is warm, at the full input price once
  it went cold. The cache counts as warm when the last assistant entry is
  younger than 5 minutes (1 hour when the transcript shows 1-hour cache writes)
  minus a 30 s margin; computed from the transcript, never assumed. hk keeps no
  price list and never states a dollar figure: it works in input-token
  equivalents with the published ratios (cache read 0.1x, cache write 1.25x,
  output 5x). Cost of compacting now = context x (0.1 warm, 1.0 cold) + a
  summary assumed at 3,000 output tokens + the new context written to the
  cache (1.25x, or 2x when the transcript shows that it is kept for an hour).
  The new context is measured: after each compaction hk reads the first
  context size in the transcript (less the recent messages that only Claude
  Code's own compactions keep) and uses the median of the last 20 (stored in
  `compact-after.jsonl` in its data folder), and 20,000 tokens until it has
  seen 3. Each later turn then saves (context - new context) x 0.1. Turns to pay for itself = ceil(cost / saving). At `worth` hk advises only
  with a warm cache and a payback within `compact.max_payback_turns` (20); at
  `pressing` it advises either way and says when the cache is cold. These
  constants are named in `compact.rs` (`AFTER_TOKENS`, `SUMMARY_OUT`, `READ_W`,
  `WRITE_W`, `WRITE_LONG_W`, `OUT_W`, `TTL_S`, `TTL_LONG_S`, `WARM_MARGIN_S`); only the three
  config keys above are configurable.
- **What the agent is told.** The stop is sent back once, with one line of facts
  and the offer, for example: `context 120k tokens (60% of the 200k window),
  cache warm; compacting now costs about as much as 4.3 turns at this size and
  pays for itself after ~6 more turns`. It may call the plugin's `compact` tool,
  or just stop again: the call is yours. The tool takes `why`, `keep` (what
  must survive: decisions, what the person said word for word, dead ends, what
  is done and what is left; up to 4,000 characters) and `then` (its prompt to
  itself afterwards; up to 2,000). The tool is never refused on cost grounds:
  its answer repeats the numbers and the request stands. Optionally, `park`
  (up to 8,000 characters) and `park_title` set text aside instead of
  keeping it: see [Park context](#park-context).
- **What happens next.** The request is stored per session in hk's data folder
  with secrets masked. When the turn is over, the module (polling every 5
  seconds while something is due) first calls the engine's `$.session.compact`
  with instructions hk built: the agent's `keep` plus the person's last
  requests hk already stores. In Claude Code 2.1.339 that call is refused in a
  headless (`-p`, SDK) session, so there the module runs `/compact` with the
  same instructions instead (seen working); if that fails too, the person sees
  the `/compact` line in a toast. After the compaction SessionStart puts
  `keep` back, once, under
  `[hk] memory you asked to keep before this compaction (continue from here):`,
  and the module submits `then` as the next prompt, once, so the session
  continues by itself. Anything older than 6 hours is dropped.
- **What the person sees.** Nothing unless something happens. Without the
  module (or with `mode = "suggest"`) a stop is never blocked: the person gets
  `hk: context at 120k tokens (60%), cache warm. A good moment to run /compact.`
  The tool is served after the permission check, like any other tool: the
  person is asked, or a rule allows it (`permissions.allow` with
  `mcp__hook-n-hooks__compact`). In a headless run nobody can be asked, so the
  call is refused with `Claude requested permissions to use
  mcp__hook-n-hooks__compact, but you haven't granted it yet.` unless the run
  passes `--allowedTools mcp__hook-n-hooks__compact`. The tool's full name is
  `mcp__hook-n-hooks__compact`; Claude Code lists it among its deferred tools,
  so the model loads it with ToolSearch before its first call.
- **Turn it off.** `[compact] enabled = false` (or `mode = "off"`) stops all of
  it: no measuring, no advice, no tool, no put-back. `mode = "suggest"` keeps
  the advice for the person only and does not register the tool.
- **Limits, honestly.**
  - The tool, the idle-time compaction and the `then` prompt need Claude Code's
    module support (`"modules"` in `hooks/hooks.json`, `$.tool.register`,
    `$.prompt.submit`). hk checks that the module really registered the tool
    (it records `hk compact loaded` for the session, one small file under
    `<data>/session/`); on a build without module support the module never
    loads, nothing is registered and the person is told instead. hk cannot
    make the session continue after a compaction without the module.
  - Nothing can run after the process exits. A one-shot `claude -p "..."` ends
    about 50 ms after its turn, so a request made in it is stored but not
    carried out, and the tool's answer says so in a headless session. It is
    carried out, within 6 hours, at the end of the next turn of the same
    session if that one stays open (`claude -p --resume <id>` with streaming
    input, or the interactive UI). A headless run that keeps its input open
    (`--input-format stream-json`) does compact, a few seconds after the turn.
  - The module reaches hk through `sh bin/hk`, so on Windows it needs `sh` on
    the path; otherwise the tool is not offered.
  - Checked live against Claude Code 2.1.339 with `claude -p` in streaming
    mode and a throwaway data folder: the tool is registered and called, the
    request stored, the compaction runs with `/compact` after the turn
    (`compact_boundary` in the stream, `compacted` in `hk compact stats`),
    `keep` reaches the model in the SessionStart output after it, `then` is
    submitted by itself, the Stop advice reaches the model, and `mode =
    "suggest"`, `"off"` and `enabled = false` register nothing. Not exercised:
    the interactive UI (permission prompt, toasts, the idle-time call to
    `$.session.compact`, which headless refuses), a Claude Code build whose
    module flag is off, and Windows.
  - CI has no Claude Code, so CI does not run `claude plugin validate` or
    `claude plugin test`; run them locally.
  - The transcript may lag the conversation, so the size can be one message
    old, and a 1M-window session below 200,000 tokens whose model id does not
    say `[1m]` is read as a 200k one.
  - The idle check polls every 5 seconds while something is due, so the
    compaction starts a few seconds after the turn ends.

`hk compact stats` lists the outcomes and, for each advice, its numbers and
whether a compaction followed, so the thresholds can be judged by data. Its
`ignored` line counts the advice the agent let pass (no `compact` call before
the next advice or within 6 hours), derived from the same log at no cost.

### Park context

What is not in `keep` is lost to the summary. Some of it should leave the
conversation without being lost: notes on another topic, a long reference
the next task does not need yet. `park` sets such text aside per project:

- The `compact` tool's `park` argument (and a short `park_title`) stores it
  when the agent asks for the compaction, so it survives whether or not the
  compaction runs. Its answer names the id.
- `hk park add --title "release notes draft" --file notes.md` (or the text on
  stdin) does the same by hand.
- Every SessionStart lists what is parked in the project, newest first, one
  line each (id, title, age; 10 at most plus how many more), with how to
  bring one back: `hk park show <id>` prints the whole text.
- `hk park list` lists them, `hk park drop <id>` takes one off the list.

Secrets are masked, as in `keep`, before anything is written; text longer
than 8,000 characters is cut and the answer says so. Items live in an
append-only file per project root in the data directory,
`park/<project path>.jsonl`, laid out like the request ledger; ids never
change, and a dropped item stays readable with `hk park show`.

### Off-topic work

Sometimes a session in one project ends up on an unrelated topic (a question
asked in the wrong window, a detour into another folder), and every later
turn of that project's session pays for the detour. At Stop, hk reads the
end of the transcript and looks at the main conversation's tool calls. When
the last `drift.turns` (8) calls that name a path all point outside the
project root, and nothing inside the project was edited in that stretch of
transcript, it offers, once per session, to compact keeping only what
concerns this project, with the same `compact` tool (and `park` for the
other topic). It follows the guards of the compaction advice: never in a
stop that follows a block, never after verify sent the stop back, not while
a requested compaction is pending, not in the same Stop as a size advice,
and only with the module loaded and `compact.mode = "agent"`; otherwise (or
with `mode = "suggest"`) the person gets a one-line `systemMessage` and
nothing blocks. `compact.enabled = false` or `drift.enabled = false` turns it
off.

The test is deliberately narrow, so it misses more than it misfires:

- A call counts only when it names a path: `file_path`, `notebook_path` or
  `path` (relative paths are inside the project), or an absolute path
  (`/…`, `~/…`) in a Bash command. A command that names no absolute path
  (`git status`, `curl https://…`), a web search or an MCP call does not
  count either way, so a detour made only of those is never noticed.
- `Grep` and `Glob` without a path search the project, so they count as
  inside. Paths in temp folders, hk's data folder, `~/.claude`, and the
  folders above the project root are neutral.
- Working on a sibling repository on purpose (a library next to the app)
  looks the same as a detour: answer by stopping again; hk does not ask
  twice in a session.
- Only the last 2 MiB of the transcript are read, like the size advice.

## Configuration

`hk` works without configuration. Settings come from two optional files, the
project's winning key by key:

- user: `~/.config/hk/hk.toml` (or `$XDG_CONFIG_HOME/hk/hk.toml`, or `$HK_CONFIG`)
- project: `.claude/hk.toml` in the project or its closest ancestor that has one

Every key is optional. One hk does not know (a typo) is ignored, and the start
of the session and `hk doctor` name it:

```toml
[filters]          # turn individual filters off
pytest = true
install = false

[limits]
generic_max_lines = 80   # generic filter: truncate above this many lines
line_chars = 4000        # any filter: a longer line keeps its two ends
bash_line_chars = 2000   # the same for a Bash output no filter owns; 0 = off
diff_lines = 300         # git diff/show: whole up to this long, then shared among the files
head = 30
tail = 30
max_errors = 20          # diagnostics/failures listed before "+N more"
stack_lines = 5          # context lines kept per failing test

[limits.commands]        # per-program cap; these are also wrapped
openspec = 40

[rewrite]
enabled = true
generic_commands = ["bazel"]   # also wrap these with the generic filter
unapproved = "skip"            # or "rewrite"; see Permissions

[format]
enabled = true
fix = false              # also run fixers
only_clean = true        # never reformat lines outside the edit
when = "edit"            # or "stop"
exclude = ["docs/"]

[check]
enabled = true           # check touched files (deno check/lint, pyright, clippy, tsc)
timeout_secs = 20        # give up on a checker that runs longer

[verify]
enabled = true           # at Stop, run the tests of the changes; send failures back
commands = []            # instead of `hk affected`, e.g. ["npm run typecheck", "npm test"]
also = []                # run after the tests pass: exit 1 sends the stop back, other failures to run are only reported
timeout_secs = 240       # all commands together; past it the stop goes through
max_blocks = 2           # stops sent back in a row before giving up
coverage = false         # name changed lines no test executes (pytest-cov, vitest, jest, JaCoCo, coverlet; slower run)
lesson = true            # end a failure send-back with a line asking to record an unstated rule as a requirement

[compact]
enabled = true           # at a good moment, offer the agent a `compact` tool (see "Compact at a good moment")
mode = "agent"           # or "suggest" (only the person is told) or "off"
worth_tokens = 150000    # from this size (or 50% of the window), at a clean break
pressing_tokens = 300000 # from this size (or 80%), whatever the tree
max_payback_turns = 20   # at the first level, only when compacting pays for itself within this many turns

[shell_edits]
enabled = true           # files written by a shell command are checked like edited ones

[rules]
enabled = true           # ...and Claude gets the path-scoped rules they match

[drift]
enabled = true           # at Stop, offer to compact when the latest tool calls all work outside the project
turns = 8                # how many of the latest calls that name a path must all be outside

[commits]
intent = true            # SessionStart: ask for the request and its reason in commit bodies

[mcp]
enabled = true
max_chars = 8000
skip = ["mcp__myserver__*"]

[[mcp.tools]]            # per-tool rule; the first matching name wins
name = "mcp__browser__get_page_text"
max_chars = 30000        # budget instead of mcp.max_chars
head = 150               # lines kept from a long text (default limits.head)
tail = 20                # (default limits.tail)
# skip = true            # never shorten this tool

[misses]                 # record large outputs hk did not wrap
enabled = true
min_chars = 2000

[adapt]                  # limits that follow re-reads of saved logs (see Stats)
loosen = true            # show more lines of a filter whose logs the agent keeps re-reading
tighten = false          # show fewer lines of a filter whose logs are never re-read

[tune]                   # limits the agent sets itself (see "Limits the agent sets itself")
enabled = true

[batch]                  # say so when independent look-ups go one per turn
enabled = true

[uncommitted]            # say so when a lot of work has gone hours without a commit
enabled = true

[session_start]
enabled = true
```

## Repo map

At session start hk injects: the git branch, how far it is ahead of or behind
its upstream, uncommitted files and the last 3 commits, each with the start of
its message body when it has one, since that is where the reason for a change
is written (and, in a linked worktree, which checkout it belongs to); the stack and its build/test/lint
commands, plus `run=` when the manifest makes the command that starts the app
certain (`scripts.dev`, else `scripts.start`, with the project's package
manager; `cargo run` for a root package with a `src/main.rs` or a `[[bin]]`;
`python manage.py runserver` when `manage.py` exists; `deno task dev`), and
nothing when it does not; what CI really runs (`bitbucket-pipelines.yml`, `.gitlab-ci.yml`,
GitHub workflows); and a 2-level tree. Dot directories that the root
`.gitignore` lists (tool state) and SQLite or lock side files are left out,
and `src/`, `tests/` and friends list up to 40 entries. A folder that only
groups repositories gets one line per repository instead: branch, stack, test
and build commands. A resumed or forked session, which still holds the map it
started with, gets the short version (git, stack, CI). So does a compacted one,
followed by what hk saw the session do and the summary may have
lost: the files it edited, how its last test run ended, with its log, and what
the user asked (the last 8 prompts, each cut to 600 characters, secrets masked;
slash commands and prompts under 4 characters are skipped). They are kept
privately in hk's data folder for a week, only while `[session_start]` is on.

The map ends with one line asking for one commit per request, with what was
asked for and why in the body. That is what the `why:` lines and
[`hk why`](#why-a-line-is-the-way-it-is) show the next session. A project with
its own commit rules turns the line off with `[commits] intent = false`.

## Stats

```
$ hk stats
Of everything Claude Code spent (51126 calls, tokens weighted by price), hk saved:
  shorter outputs                  +0.3%
  hk's own messages                -0.2%
  compactions it asked for (155)   +2.1%  at most: as if without hk only Claude Code had compacted
  total                            +2.2%

Estimated tokens saved: 218 over 2 run(s) (1248 -> 376 chars, tokens = chars/4)
  69% shorter: a share of the output hk shortened or tried to, not of all your tokens

filter             runs tokens saved
cargo_test            1          145
pytest                1           72
```

The first block is the one that says what hk is worth. It reads the transcripts
of the period (subagents included) and weighs tokens by the published price
ratios (cache read 0.1x, cache write 1.25x or 2x when kept for an hour, output
5x). A cut output counts
once when it would have been written and again on every later call that would
have read it, until the next compaction; what hk itself puts in the context
costs the same way. Of an output over 30,000 characters only the 2,200 that
Claude Code shows by itself count as saved. The compactions are those the agent asked for through hk's
`compact` tool, compared with a context that grows until Claude Code compacts it
by itself, at the size where it did so in your transcripts (its window, if it
never did): a ceiling, since some of them would have been run by hand. Expect a few seconds
for a month of heavy use; `--quick` skips it.

The percentage in the second block is of the outputs hk handled only. It is
much larger, and says nothing about the bill.

`hk stats` then breaks the savings down per filter, project and session;
`--project NAME`, `--session ID` and `--json` narrow or reshape it, and
`--since` keeps only runs from a date (`2026-12-01`, midnight UTC) or a
duration back from now (`30m`, `12h`, `7d`, `2w`). MCP results count under
`mcp`.

`hk misses` shows the other side: large outputs hk did *not* shorten, grouped
by reason (`no-filter`, `shape`, `unparsable`, `permissions`, `watch`, `mcp`) and
program, so the next filter is chosen from data.

`hk rereads` shows what a summary cost. When the agent goes back to a saved
log after a summary (a Read of the log, `hk log`, or a command that names the
log's path), hk records a re-read against the filter that wrote it. Running a
compacted `git diff`, `git show` or `git log` again within 10 minutes with its
output sent to a file counts too, once per summary, when both name a revision
or path in common. Per
filter it prints the compacted runs, the re-reads, the re-read rate with a 90%
interval, and a verdict: `too tight` when the interval's lower bound is above
15%, `room to cut` after 40 runs with an upper bound under 3%.

```text
filter              runs  rereads  rate (90% interval)   saved tokens  verdict
generic               10        6    60% ( 35- 81%)           2760  too tight: limits loosen on their own
```

The limits follow the same numbers, per filter and project, from the last 30
days and at least 8 compacted runs: a filter that is too tight shows 1.5x
more lines (2x above 30%), on its own. Showing fewer lines when a filter is
never re-read is opt-in (`adapt.tighten = true`, 0.75x), since it hides more.
A run with scaled limits says so on its status line (`limits=x1.5`). hk
reads only the last 512 KiB of the stats file for this, and `[adapt] loosen =
false` turns it off. A re-read is only a sign: the agent may open a log for a
reason the summary did not cause.

The estimate is characters / 4. Raw output is capped at 30,000 characters, the
length at which Claude Code truncates Bash output itself. The printed log and
status lines count as output.

## Data and logs

Logs, stats and the error log live in the data directory: `~/.local/share/hk`
(or `$XDG_DATA_HOME/hk`) on Linux, `~/Library/Application Support/hk` on macOS,
`%LOCALAPPDATA%\hk` on Windows, or `$HK_DATA_DIR`.

- Directories are created `0700` and files `0600`.
- Logs, commands and requests are masked before they are written: known token
  shapes, `KEY=value` and `--password value` pairs, JWTs, and private keys
  whole. Masking goes by shape; a secret that looks like plain text stays.
- Known secret shapes are masked before a line is written: `Bearer`/`Basic`
  credentials, `user:password@` in URLs, provider tokens (`ghp_`, `glpat-`,
  `sk-`, `xox?-`, `AKIA`, `AIza`, `ovk_`...), `PASSWORD=`/`api_key:`-style
  values and private keys.
- Logs are deleted after 7 days. Above 1,000 logs the oldest go first, but
  never one from the running session or from the last hour.

```
hk log last [--session ID] [--grep TEXT] [--lines A:B]   # part of the newest log
hk log list                                               # the 20 newest logs
hk log path                                               # the newest log's path
hk log <file name or path> [--grep TEXT] [--lines A:B]
```

## Troubleshooting

Every hook fails open: a problem in hk never blocks a tool call. Problems are
recorded instead, and the next session start says so in one line.

```
hk doctor     # binary and version, config files, data directory permissions,
              # formatters found here, and the latest hook errors
```

When the plugin cache holds a newer hook-n-hooks than the binary running in a
session, the session start says to restart Claude Code.

## Other commands

```
hk run [--filter NAME] -- <cmd> [args...]   # use a filter by hand
hk explain "<command line>"                 # which filter, or why not
hk filters                                  # list filters
hk map [DIR]                                # print the SessionStart repo map
hk capture <log> <tool> <case>              # log -> anonymised test fixture
```

## Documentation

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): how it works, the verified hook
  schema, and the design decisions
- [CONTRIBUTING.md](CONTRIBUTING.md): how to add a filter and its fixtures
- [ROADMAP.md](ROADMAP.md) and [CHANGELOG.md](CHANGELOG.md)

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your
option.

## Find a skill or tool

`hk find <what you want to do>` searches every skill (bundled, synced,
plugin and user), plugin and MCP server on the machine, including those
`hk prune` took out of this project, and says how to use each match here:
the Skill tool, the SKILL.md path to read, or how to switch a server back on.
It is what lets prune keep the listing short. Descriptions are mostly English
and some are Spanish, so a query with words of both finds more.

With a local [Ollama](https://ollama.com) and an embedding model
(`ollama pull granite-embedding:278m`; another one with `HK_EMBED_MODEL`),
`hk find` ranks by meaning, so "gráfico de ventas" finds a skill described as
"charts". Without it, it ranks by shared words.

With that model, the UserPromptSubmit hook also names up to two skills,
plugins or servers that clearly fit each prompt of four words or more. "Clearly"
is measured against your own recent prompts that used no skill: a match must
stand out from how close that entry usually is to an ordinary prompt, which
about 3% of those prompts manage. On 59 prompts that needed a skill and 60
that did not, it named the right skill for 13, a wrong one for none, and
fired on 5 of the 60. Ranking by shared words fired on 39 of the 60, so
without the model the hook stays quiet. The index is cached in hk's data
folder and rebuilt daily or when a skill changes (about 4 seconds). Turn the
hook off with `[suggest] enabled = false`.

## Temp-space guard

Claude Code writes every Bash command's output under `/tmp/claude-<uid>` (or
`$CLAUDE_CODE_TMPDIR`). When that space hits a quota (`EDQUOT`, "Disk quota
exceeded") or fills up, command output is lost and background agents can
crash, even when `df` shows the file system far from full.

On SessionStart, hk checks the file system holding that directory (`df`) and
writes a small test file. If the file system is 80% full or more, or the
write fails, it adds a one-line warning naming the directory, its size and the
clean command, and first deletes, by itself, files older than 24 hours from
other, idle sessions and says how much it freed.

`hk tmp clean [--dry-run] [--hours N] [--session ID]` deletes files older than
N hours (default 3) under that directory only, skips the current session's
files (`--session` or `$CLAUDE_CODE_SESSION_ID`), skips every session folder
(`<project>/<session>` or `s/<id>`) with any file written in the last hour, so
running sessions keep their output even when their id is unknown, removes
directories left empty and prints the bytes freed. Symlinks are never
followed. Turn the SessionStart check off with `[tmp_guard] enabled = false`.

### Disk guard

On SessionStart, when the file system holding your home directory is 90% full
or more, hk adds a one-line notice with the free space. `hk disk` prints how
full it is and the caches under it that rebuild themselves, largest first:
folders tagged with a `CACHEDIR.TAG` (Cargo's `target`, uv's `.venv` and cache,
pip and others) plus well-known package caches that may not tag themselves
(npm, pnpm, Gradle, Cargo registry, Go, Playwright, pacman). Neither deletes
anything. Turn the notice off with `[disk_guard] enabled = false`.

### Clean the caches of idle projects

`hk disk clean [--days N]` lists the caches of the projects under your home
directory that nobody opened for N days (default 30): Cargo's `target`,
`node_modules` and `.next`. `--apply` deletes them. The next build or install
brings them back.

A project counts as opened when one of its files, its git `HEAD`, a Claude
Code session in it, or the first level of its caches changed. Its caches are
also kept, and the reason is printed, when:

- a program is running in it (seen on Linux only), a command on `PATH` links
  into the cache, or a user service, launcher, shell or Claude Code setting
  names the project;
- git tracks files in the cache, or does not answer;
- part of the project cannot be read.

Not looked at: a `node_modules` without a lockfile, Python environments (they
may hold packages no file lists), hidden folders of the home directory, and
the caches shared by all projects (uv, pnpm, pacman; see `hk disk`). A cron
job or system-wide service that uses a project is not seen: add its folder to
`exclude`. Sizes are upper bounds, since pnpm and Cargo share files by links.

To do it once a day, in the background when a session starts, turn it on in
your own `~/.config/hk/hk.toml`; a project's file cannot:

```toml
[disk_clean]
enabled = true           # default false
idle_days = 30
warn_gib = 10            # name a project in use over this size, at most weekly; 0 = never
exclude = ["~/work/kiosk"]
```

The next session says what was deleted. It never needs root.

## Run only the tests a change touches

`hk affected [DIR]` prints the narrowest test commands for the files changed
in the working tree (against `HEAD`, untracked included), using what each
stack offers: `cargo test -p` per changed crate, `go test` per changed
package, `vitest related` or `jest --findRelatedTests` (with
`--passWithNoTests`: jest exits 1 when nothing relates to the change),
`pytest --testmon` when installed (otherwise the changed test files and the
tests that import a changed module), and `deno test` the same way. In an
Angular project whose `angular.json` tests with `@angular/build:unit-test`, the
specs that import a changed file run with `ng test --no-watch --include <spec>`,
or all of the project's when none does: `vitest` alone lacks what the CLI
prepares. Java and
Kotlin use the same selection by class name (`FooTest`, `FooTests`, `FooIT`)
per module: `mvn test -Dtest=… -Dsurefire.failIfNoSpecifiedTests=false`
(`-pl <module> -am` below the root) or `gradle :module:test --tests …`, with
`./mvnw`/`./gradlew` when the project ships one; C# and F#, `dotnet test
<test project> --filter FullyQualifiedName~…`. When no test is selected, the
check is that it compiles: `mvn -q compile`, `gradle classes` or `dotnet
build` of the changed files' projects. `--run`
runs them and exits with the first failure's code.

A bare `pytest` imports a test's modules from the test's own folder, so it
cannot find a package under `src/` (or a module at the root, with the tests in
`tests/`) unless the project installed it or sets `pythonpath`; collection
then fails with `ModuleNotFoundError`, which says nothing about the tests. The
pytest command therefore starts with `PYTHONPATH=<dir>`, the folder each
changed module is imported from (the first one above it that is not a
package, so `src/` for `src/tally/rules/base.py`), ahead of any `PYTHONPATH`
you already have. A collection error that remains (a syntax error, a renamed
import) is a real failure and is sent back.

## Why a line is the way it is

`hk why FILE` prints the last commits that touched a file with their message
bodies; `hk why FILE:12-30` (or `FILE:12`) does the same for the commits that
last wrote those lines, most lines first. Trailers such as `Co-Authored-By`
are left out. It asks git and stores nothing: the commit message is the one
place where the reason for a change is kept next to the change, so a body that
says what was asked for and why is what the next session reads here.

## Audit the auto-memory

`hk memory` reads every `~/.claude/projects/*/memory` folder and reports index
lines that point to missing files, notes the index does not list (so they are
never recalled), notes not modified in over 90 days, and feedback notes that
state a standing rule ("always", "never", "siempre", "nunca"). A rule works
better in CLAUDE.md, which loads in every folder, than in a note that has to be
opened. The command only reports; it changes nothing.

To move such a note into the instructions file:

```sh
hk memory --promote ~/.claude/projects/<project>/memory/use-rg.md --to ./CLAUDE.md --dry-run
hk memory --promote ~/.claude/projects/<project>/memory/use-rg.md --to ./CLAUDE.md
```

The note's text (frontmatter stripped) is appended as one list item under a
`## Promoted from memory` heading, created at the end of the file the first
time. Then the note is deleted, and so is its line in that folder's
`MEMORY.md`. The target must be a `CLAUDE.md` or an `AGENTS.md`; anything else
is refused. `--dry-run` prints what would change and writes nothing. Reword
the item as a requirement afterwards if the note was written as a story.

## See where the context goes

`hk context [DIR] [--sessions N]` reads the project's newest session
transcripts and ranks what filled the context, per session: the skill
listing, MCP server instructions, deferred tool names, rule files, each hook's
output and each tool's output. Sizes are characters / 4, an estimate for
ranking sources, not for billing.

## Request ledger

Requests stacked while Claude is busy get forgotten, by Claude and by you.
hk keeps every request you make, per project, until it is closed:

- **UserPromptSubmit** records each prompt verbatim (secrets masked, cut at
  4,000 characters) with its time and session, as open. Prompts that carry no
  request are skipped: slash commands, bare acknowledgements ("ok", "si
  hazlo", "dale gracias", "2"), a reply of one or two words (or a question of up
  to four) when Claude's last message ends by asking something, and text the harness or an agent submits
  (task notifications, system reminders, command echoes).
- **SessionStart** (startup, resume, compact, clear) lists this session's open
  requests, oldest first, 15 at most plus how many more, with how to close
  them. Those of the project's other sessions are only counted, in one line
  that says how to see them, so that one session does not take up another's
  work. `others = "list"` lists the ones younger than `stale_days` too, each
  marked as another session's.
- **At the end of a turn** hk closes what the turn finished, and says so: a
  question that was answered; the request the turn began with, when the turn
  committed and the reply leaves nothing pending; and any request of the turn,
  when the reply neither asks nor leaves something pending. While the project's check fails only questions are
  closed. `hk requests reopen <id>` undoes it, and a go-ahead to what the reply
  offered opens it again. Over 45 days of one person's sessions, 4% of the
  turns that committed were followed by a complaint, which is recorded as a
  request of its own.
- **After a commit** or a merged pull request, the agent is told which
  other requests of the session are open, to close the ones it finished.
- **Stop** shows a one-line reminder of this session's open requests
  (`systemMessage`, never blocking), only when that list changed since the
  last reminder.

```sh
hk requests                          # the project's open requests, by session (list --all: closed too)
hk requests list --mine              # this session's only
hk requests list --session 1f2e      # one session's (the start of its id is enough)
hk requests list --global            # every project's
hk requests show 3                   # one request, whole
hk requests done 3 --evidence 1a2b3c # closing needs a commit, a URL or text
hk requests drop 4 --reason "not needed after #3"
hk requests reopen 3                 # closed too early
hk requests drop --older 7d --reason "stale"      # every open one older than 7 days
hk requests drop --session 1f2e --reason "other topic"  # every open one of a session
hk requests list --json
```

`--older` takes `12h`, `7d`, `2w` or a `YYYY-MM-DD` date, as `hk stats
--since` does; with both flags, a request must match both. A bulk drop appends
one `drop` per request, like a single one.

The ledger is an append-only file per project root (the folder with `.git`)
in the data directory, `requests/<project path>.jsonl`; ids never change.
A session keeps the ledger of the project it started in, for the hooks and
for `hk requests`, wherever its shell moves; `--here` uses the current
folder's project, as a terminal outside Claude Code does.

```toml
[requests]
enabled = true     # false: no ledger, no notes
others = "count"   # other sessions' requests at SessionStart: "count" or "list"
auto_close = true  # close at the end of a turn what it finished
stale_days = 7     # with "list", only those younger than this; 0 lists all
```

## Prune what a project never calls

Every MCP server, claude.ai connector, plugin and user skill costs context in
every session, called or not. `hk prune` counts the real calls of the
project's newest sessions (assistant `tool_use` blocks, skills, subagents and
slash commands, subagent transcripts included; tools that were merely
available do not count) and lists what was never called. `hk prune --apply`
switches those off for that project only, with the same settings Claude
Code's own toggles use:

| Kind | Switched off in |
|---|---|
| MCP server, claude.ai connector | `disabledMcpServers`, project entry of `~/.claude.json` |
| `.mcp.json` server | `disabledMcpjsonServers`, `.claude/settings.local.json` |
| Plugin with skills, agents, commands or MCP | `enabledPlugins`, `.claude/settings.local.json` |
| Plugin synced from claude.ai (`<name>@synced`) | `enabledPlugins`, `.claude/settings.local.json` |
| User skill (`~/.claude/skills`) | `skillOverrides`, `.claude/settings.local.json` |

Global settings are never edited and nothing is uninstalled. Hook-only and
LSP plugins cost no context and are left alone. `hk prune --restore` switches
back on what hk switched off. If you switch something back on yourself
(`/mcp enable`, `/plugin`, `/skills`), hk notices and leaves it on in that
project from then on. Changes take effect in the next session.

```toml
[prune]
enabled = true       # report at SessionStart (fresh starts only)
auto_apply = false   # also switch them off
sessions = 10        # newest sessions audited
min_sessions = 5     # fewer than this, and fewer calls than min_calls: only what no project uses goes off
min_calls = 300      # so many tool calls are enough in however few sessions; 0 = only sessions count
keep = []            # names never switched off (server, plugin or skill)
hint_tokens = 3000   # one SessionStart line when the never-called set costs this much; 0 = off

[prune.require]      # name -> file: on only where the file exists
po-agent = "product-context.md"
```

One session can hold weeks of work, so a project counts as known after
`min_sessions` sessions or `min_calls` tool calls. A folder with less says little
about what it needs, so there hk goes by the whole machine, as Claude Code counts it: a plugin
unused in the last 50 session starts goes off, and a skill unused for 30 days is
listed by name only. Skills you added in the last 30 days, and MCP servers, are
left alone.

With `auto_apply` the audit also runs when a session is resumed, for projects
that are never started afresh.

With `enabled = false` (the default), a fresh SessionStart still prints one
line when what the project never calls costs at least `hint_tokens` tokens
per session, naming the first few and suggesting `hk prune --apply`. The
estimate is the size of each never-called item's skill listing line, server
instructions and deferred tool names in the newest session's transcript
(characters / 4, as `hk context` counts). Auditing takes 0.2 to 0.7 s on a
project with a long history, too slow for SessionStart, so SessionStart only
reads a cached estimate; when it is missing or older than a day, a detached
`hk prune --hint` recomputes it, and the line shows from the next session.
Run `hk prune --hint` to refresh it by hand.
