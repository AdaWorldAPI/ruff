# Ruff Repository

This repository contains both Ruff (a Python linter and formatter) and ty (a Python type checker). The crates follow a naming convention: `ruff_*` for Ruff-specific code and `ty_*` for ty-specific code. ty reuses several Ruff crates, including the Python parser (`ruff_python_parser`) and AST definitions (`ruff_python_ast`).

The `ruff_*_spo` crates (`ruff_ruby_spo`, `ruff_python_spo`, `ruff_csharp_spo`, `ruff_cpp_spo`, `ruff_spo_triplet`, …) are the AdaWorldAPI **SPO/transcode** side — AST → `(subject, predicate, object)` fact harvest feeding the OGAR transpiler. Methods for that side are curated in `.claude/knowledge/` (each with a `READ BY:` header) and applied by agents in `.claude/agents/`. **Before harvesting method-body facts or lowering a behaviour arm, read `.claude/knowledge/fuzzy-recipe-codebook.md`** — it teaches how to cook a `(verb, criteria)` recipe codebook and correlate fuzzy imperative bodies to declarative recipes, rather than transcribing bodies. The `fuzzy-proposer` agent carries that method. **Before starting (or resuming) any whole legacy-app→Rust transcode — odoo→odoo-rs, redmine/OpenProject→openproject-nexgen-rs, WoA→woa-rs (worked reference: MedCare→MedCare-rs) — read `.claude/knowledge/consumer-transcode-furnace-playbook.md`** — it frames the loop *around* the codebook: the ore/slag furnace, the two parity oracles (value + Klickwege structure), the three-axis mint gate, the no-hand-roll rule, and a per-consumer portability map.

## Delegation: grindwork goes to Haiku and Sonnet agents

Fan mechanical work out to Sonnet subagents rather than running it on the main
thread. The split is by SHAPE of the work, not by how hard it looks:

**Sonnet agents** — find every call site of X; quote a definition; trace a
constant's readers; check whether a symbol exists anywhere; run a scoped command
and report the tail; census a corpus.

**Main thread** — whether a review finding is actually correct; what a
measurement means; designing a falsifier; deciding a divergence is defensible
rather than a defect.

The rule bites on SWEEPS — "every site that reads this", "does this exist",
"which of these five shapes are real". For a single lookup where the file and
symbol are already known, going direct is cheaper than briefing an agent.

Haiku is now allowed for grindwork (operator, 2026-10-14: "Use Haiku 5.5 for
grindwork"). This replaces the earlier "never Haiku" line. Use it for the
mechanical end of the list above: running a pre-written, scoped command and
reporting the tail; listing candidate call sites; counting; quoting text with
line numbers. Haiku never edits source, never concludes, and never judges
whether a result means what it appears to. The main thread checks every Haiku
result it relies on: it reads the cited lines itself, re-runs at least one
reported count, and never takes "no hits" as proof of absence. Sweeps that
need several sources held together still go to Sonnet. This follows the Haiku
tier already used in the sibling `lance-graph` and `tesseract-rs` workspaces.

## Session traps (each one cost real time in this repo)

**Commit BEFORE you disable, not after.** The disable-verification cycle is
`break the guard → watch the test fail → restore`, and the restore is
`git checkout <file>`. That reverts to the last COMMIT, not to the state you
started from — so if the work under test is uncommitted, the restore deletes
it. Measured: a fix plus its new test were both eaten this way, and the loss
was only noticed because a later grep showed the old code back in place.
Order is: commit, then disable, then checkout.

**A disable that does not apply is indistinguishable from a guard that is not
load-bearing.** Both look like "the test still passes". Twice here a patch
script anchored on text that `cargo fmt` had since reformatted, the edit
silently no-opped, and the green run nearly went into the record as evidence
that a guard was inert. Always assert the replacement actually happened:

```python
assert s.count(old) == 1, "anchor moved"
```

Related: turning a knob is only a disable if the knob BINDS. Zeroing a
constant proves nothing when the guarded quantity can reach the same outcome
by another route, or when a different `min()` term is the binding one.

**`git status` reports CLEAN, not CURRENT.** A stale branch does not merely
give stale answers — it manufactures findings that do not exist on `main`.
Before the first measurement in a fresh container, and after any rebase:

```sh
git fetch origin main && git log --oneline -1 origin/main
git merge-base --is-ancestor origin/main HEAD || echo "STALE — re-measure after rebase"
```

Re-run the measurement after a rebase; a conclusion drawn before it does not
survive it, and has previously outlived the rebase in a PR body.

**`prek` cannot run in this sandbox, so Markdown edits ship unchecked.** The
local `uv run --locked prek` fails on a `uv` version that cannot parse this
repo's `exclude-newer`, so the hook set never runs here — and CI's `prek` job
then fails on formatting the edit introduced. It has already happened once, on
the commit that added *this* section. Avoid Markdown constructs `mdformat`
rewrites (pipe tables are padded to the widest cell); prefer prose and bullets,
which it leaves alone. A `prek` green on commit N says nothing about commit N+1.

**A green fixture proves the shape it contains, nothing else.** Several fixes
in this crate were correct for the case in the fixture and wrong for the case
that was not — a bare `lines.each` fixture passing while `self.lines.each`
was silently broken. When a fix distinguishes two shapes, the test carries
both, and asserts they differ.

## Before contributing

Before starting work on an issue and again before opening a pull request, follow the
[guidance on avoiding duplicate work](CONTRIBUTING.md#avoiding-duplicate-work). If an open pull
request already addresses the issue, do not submit a competing one without maintainer agreement.

## PR conventions

Before opening a PR, inspect the repository's available GitHub labels and their descriptions,
excluding archived labels. Also inspect the current Rooster configuration, including required and
ignored labels, in the `[tool.rooster]` and
`[tool.rooster.section-labels]` sections of [Ruff's `pyproject.toml`](pyproject.toml) and
[ty's `pyproject.toml`](https://github.com/astral-sh/ty/blob/main/pyproject.toml). Labels such as
`internal`, `testing`, and `ci` can exclude a PR from a changelog. Decide whether and how the change
should appear in each changelog, then select appropriate labels for the PR's content.

For changes that primarily affect ty, prefix the PR title with `[ty]` and add the `ty` label,
even if the change has incidental effects on Ruff. When a change affects both tools comparably,
omit both the prefix and the `ty` label.

If you have permission, apply the selected labels when creating the PR or afterward, then verify
that the PR's actual labels include them and have the intended effect on each changelog. If the
available labels or a Rooster configuration could not be inspected, say so when reporting the PR.

In PR descriptions, don't list checks that CI already runs.

## Code Review Rules

For security reviews of Ruff and ty runtime changes, use the
[threat models](.agents/references/threat-models.md) to assess trust boundaries and
calibrate severity.

When reviewing a branch or pull request, be deliberately nitpicky. Report not
only bugs and regressions, but also architectural and maintenance risks, weak
test coverage, unclear code, unnecessary complexity, and meaningful style or
consistency issues. Order findings by severity, cite files and lines, and
distinguish blockers from non-blocking improvements. Number each review point
for easy reference in subsequent review discussion.

During code review, check the proposed changes against all applicable code, test,
documentation, and architectural conventions in this `AGENTS.md`. Report
meaningful violations introduced by the changes; do not apply agent-only workflow
instructions to PR authors or flag unrelated pre-existing issues.

For security reviews of repository, CI, and release changes, use the
[repository threat model](.agents/references/repository-threat-model.md) to assess
trust boundaries and calibrate severity.

## Writing for human readers

Write every mdtest paragraph, code comment, piece of documentation, PR description, and GitHub issue for its eventual reader, not for the current Codex conversation. Determine the reader's knowledge, purpose, and likely questions privately; do not add an audience-analysis section to the artifact.

Base public-facing text on the final code, complete final diff, relevant issue, and verified evidence. Explain the observable behavior or problem before implementation details. Use established technical terminology and the actual names of types, functions, files, and invariants.

Start a struct's doc comment by saying what the struct represents. Start a method's doc comment by saying what the method does. Explain the contract and key invariants so a new caller can use the struct or method without reading existing call sites.

Use an inline comment at the call site to explain why a particular caller needs that behavior. Include that motivation in the doc comment only if it matters to every user. For example, a method's doc comment might guarantee that it returns definitions in source order. The reason a diagnostic highlights the first definition belongs with the code that builds the diagnostic.

Do not mention discarded alternatives, intermediate edits, private instructions, tool usage, branch or draft status, local test commands, or session history unless the reader needs that information to understand the final result. Do not describe reverted changes as part of the final change.

Preserve useful human-written comments unless the code change makes them inaccurate. Before finishing, reread each changed artifact as someone with no access to the Codex session and remove or explain anything that would surprise or confuse that reader.

## Running Tests

File-watcher tests rely on operating-system events that some execution environments do not deliver. Do not run tests that depend on these events in a Codex sandbox or another sandbox where these events may not be delivered; for example, the `ty` crate's `file_watching` integration tests can time out waiting for them. The commands below exclude that test binary. It is usually unnecessary to run file-watcher tests locally before filing a change unless you are certain that the change affects file-watching behavior. To run the `file_watching` binary, use an environment that delivers file-watcher events and run `cargo nextest run -p ty --test file_watching` or `cargo test -p ty --test file_watching`, using the snapshot environment variables shown below.

Run the workspace tests except `file_watching` (using `nextest` for faster execution and setting `INSTA_FORCE_PASS=1 INSTA_UPDATE=always MDTEST_UPDATE_SNAPSHOTS=1` to ensure all snapshots are updated):

```sh
INSTA_FORCE_PASS=1 INSTA_UPDATE=always MDTEST_UPDATE_SNAPSHOTS=1 cargo nextest run --workspace -E 'not binary(=file_watching)'
```

Run tests for a specific crate. Keep the filter when substituting another crate, including `ty`:

```sh
INSTA_FORCE_PASS=1 INSTA_UPDATE=always MDTEST_UPDATE_SNAPSHOTS=1 cargo nextest run -p ty_python_semantic -E 'not binary(=file_watching)'
```

Run a single mdtest file. The path to the mdtest file should be relative to the `crates/ty_python_semantic/resources/mdtest` folder. Include `--test mdtest` to avoid building unrelated test binaries:

```sh
INSTA_FORCE_PASS=1 INSTA_UPDATE=always MDTEST_UPDATE_SNAPSHOTS=1 cargo nextest run -p ty_python_semantic --test mdtest -- mdtest::<path/to/mdtest_file.md>
```

To run a specific mdtest within a file, use a substring of the Markdown header text as `MDTEST_TEST_FILTER`. Only use this if it's necessary to isolate a single test case:

```sh
MDTEST_TEST_FILTER="<filter>" INSTA_FORCE_PASS=1 INSTA_UPDATE=always MDTEST_UPDATE_SNAPSHOTS=1 cargo nextest run -p ty_python_semantic --test mdtest -- mdtest::<path/to/mdtest_file.md>
```

### Fallback without nextest

If `cargo nextest` is not available, use `cargo test` with the same environment variables. For the workspace, exclude `ty` and then run its other test targets explicitly. If new non-watcher test targets are added to `ty`, add them to the `ty` command below; `cargo metadata --no-deps --format-version 1` lists each crate's targets:

```sh
# Run workspace tests outside the ty crate.
INSTA_FORCE_PASS=1 INSTA_UPDATE=always MDTEST_UPDATE_SNAPSHOTS=1 cargo test --workspace --exclude ty

# Run ty tests except file_watching.
INSTA_FORCE_PASS=1 INSTA_UPDATE=always MDTEST_UPDATE_SNAPSHOTS=1 cargo test -p ty --lib --bins --test cli --test self_environment
```

To run tests for one crate, use the `ty` command above for `ty`; for other crates, use:

```sh
# Run tests for a specific crate.
INSTA_FORCE_PASS=1 INSTA_UPDATE=always MDTEST_UPDATE_SNAPSHOTS=1 cargo test -p ty_python_semantic

# Run a single mdtest file.
INSTA_FORCE_PASS=1 INSTA_UPDATE=always MDTEST_UPDATE_SNAPSHOTS=1 cargo test -p ty_python_semantic --test mdtest -- <path/to/mdtest_file.md>

# Run a specific mdtest within a file.
MDTEST_TEST_FILTER="<filter>" INSTA_FORCE_PASS=1 INSTA_UPDATE=always MDTEST_UPDATE_SNAPSHOTS=1 cargo test -p ty_python_semantic --test mdtest -- <path/to/mdtest_file.md>
```

### Snapshot updates

After running the tests, always review the contents of any snapshots that have been added or updated.

When running tests with `INSTA_FORCE_PASS=1`, check for `.pending-snap` files if any affected tests use inline snapshots.

Never edit snapshot files or inline snapshot bodies manually. Regenerate them by running the relevant tests with the snapshot-update environment variables documented above, then review the generated diff.

## Writing mdtests

- To check an inferred type, use `reveal_type` without an import, as in `reveal_type(1)  # revealed: Literal[1]`. The mdtest harness checks that ty displays exactly the type written after `# revealed:`. Reserve `assert_type` for tests of the directive itself or of type equivalence that the displayed type alone cannot establish.

- Write mdtests as readable, literate specifications, and minimize the context a reader must hold in mind. Prefer short, focused code blocks, and define types, fixtures, and helpers close to the assertions that use them. Sections and subsections can be long when they develop a coherent topic through many short examples interspersed with prose. Do not split a subsection, or flag it in review, solely because of its length. Give independent scenarios separate sibling Markdown test headings at the same level; only introduce child headings if any existing code beneath their parent is first moved into child sections. When scenarios need shared setup, interleave short prose-and-code blocks under the same heading.

- Code blocks for the same file within a section are concatenated into one file. For inline snapshots, keep each example's code block close to its `# snapshot` block. Ideally, any given code block only has one snapshot in it, but one codeblock containing several snapshots is also acceptable. Repeating a short, independent function definition, including one with the same name, is fine if it keeps the code triggering a snapshot close to the snapshot demonstrating the expected diagnostic on that code. Reuse shared setup when clearer, and check that repeated names do not affect other examples.

- When a Python statement in an mdtest is included only or primarily to check that ty does not emit a diagnostic for it, it is often useful to add a `# ok` comment on or above the statement to clarify why the statement is there. These can be especially useful if the statement expected to produce 0 diagnostics follows, or is immediately followed by, one or more other statements that are all accompanied by `# error` assertions.

    Statements used as setup for later assertions do not need `# ok` comments. It is also not necessary to add such comments in cases where it would anyway be extremely obvious why the statement is included.

- Prioritize document structure and readability over avoiding duplicated setup. Add a test to an existing section when its heading accurately describes the new scenario, adding or improving introductory prose as needed; otherwise, create a separate sibling section, even if that requires repeating a small fixture.

- Order mdtests from basic, common behavior to more specialized cases. Place narrow regression tests alongside closely related examples when they fit naturally; otherwise, put them near the end of the relevant section or file. Do not put an obscure special case at the beginning simply because it is the newest regression.

- Aim for readable documents that serve as both documentation and tests. Use prose to explain the key type checker behavior and its rationale where helpful. A sentence or fragment may suffice; avoid repeating what the heading, surrounding explanation, or assertions already make clear. Use clear, precise terminology. Avoid using jargon where it's unnecessary, and avoid inventing new jargon if there's an existing term of art used in that file. Avoid long paragraphs covering multiple scenarios followed by a single long code block.

- Prefer examples whose purpose is understandable without following issue links. For narrow regressions, a brief issue reference can be enough when additional explanation would merely restate the code or obscure the relevant behavior.

- Prefer direct, present-tense descriptions of behavior over abstract requirements: write "We reject this assignment" rather than "We must reject this assignment."

- Keep each code example as simple as possible while still demonstrating the key behavior. When adapting real-world code or an issue reproducer, remove incidental types, methods, type parameters, imports, and domain-specific details. Preserve complexity only when necessary to reproduce the regression or distinguish the intended behavior, and reuse nearby fixtures or simple built-in types when doing so keeps the test easy to understand.

- Prefer a minimal, purpose-built custom type over a standard-library type when a regression depends on particular attributes, methods, bounds, or constraints. Define the relevant behavior in the test so readers do not need to look up the standard-library type to understand the scenario. For commonly used standard-library types, consider adding a separate regression using the real type to protect against changes in typeshed.

- Place each mdtest in a file for the behavior it actually tests, and assert that behavior directly. Prefer an existing file when one already covers that behavior; create a new file when no existing file is a good fit. Do not choose a file solely because its directive or helper can express the assertion.

- When testing generic behavior supported by both legacy and PEP 695 syntax, add equivalent cases under `generics/legacy/` and `generics/pep695/`.

## Running Clippy

```sh
CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets --all-features
```

## Running Debug Builds

Use debug builds (not `--release`) when developing, as release builds lack debug assertions and have slower compile times.

Run Ruff:

```sh
cargo run --bin ruff -- check path/to/file.py
```

Run ty:

```sh
cargo run --bin ty -- check path/to/file.py
```

## Working on ty

The guidance in this section applies to edits to `ty*` crates, reviews of ty PRs, or other work when the ty type checker has been specifically mentioned by the user.

### Related skills

When the task matches a more specific ty workflow, also read and follow that skill from the repository root:

- Adding new ty rules, changing diagnostics or diagnostic messages, or reviewing diagnostics: `.agents/skills/adding-ty-diagnostics/SKILL.md`.
- Ecosystem report summaries: `.agents/skills/summarise-ecosystem-results/SKILL.md`.
- Reproducing, investigating, or minimizing ecosystem or primer differences: `.agents/skills/minimizing-ty-ecosystem-changes/SKILL.md`.

### Completion ranking

When changing ty autocomplete ranking, add or update evaluation fixtures under `crates/ty_completion_eval/truth/`. Extend an existing project when it is a good fit for the behavior being tested; otherwise, add a new one. Use `<CURSOR:expected_name>` directives to assert ranking, and include the expected module for auto-import completions. Add `completion.rs` unit tests only when the evaluation fixtures cannot adequately cover the behavior.

Regenerate and review the committed evaluation results after changing ranking behavior or fixtures:

```sh
CARGO_PROFILE_DEV_OPT_LEVEL=1 CARGO_PROFILE_DEV_LTO=off CARGO_PROFILE_DEV_DEBUG="line-tables-only" cargo run --package ty_completion_eval -- all --threshold 0.4 --tasks crates/ty_completion_eval/completion-evaluation-tasks.csv
```

To inspect one evaluation task, run `cargo run --package ty_completion_eval -- show-one <fixture-name> --file-name <file-name> --index <cursor-index>`.

### Ad hoc reproductions

When running ty against a temporary Python reproduction file, create it outside the Ruff checkout (for example, under `/tmp`). A file inside the checkout discovers Ruff's root `pyproject.toml`, whose `requires-python = ">=3.7"` causes ty to infer Python 3.7 as the default Python version.

### The `db` parameter

For free functions and associated functions without a `self` parameter, `db` should be the first parameter. For methods with a `self` parameter, `db` should come immediately after `self`.

### Salsa tips

#### Tracked functions and methods

Adding `#[salsa::tracked]` to a function or method means that the Salsa framework will cache the function/method.
This can sometimes be done for performance reasons, and can also be done to ensure incremental computation in an
IDE context.

Methods that access `.node()` should usually be `#[salsa::tracked]`, or ty's incrementality will suffer:
we don't want to accidentally introduce a dependency on module `a`'s AST in a Salsa query that would be
called when type-checking module `b`. Prefer higher-level semantic APIs over raw AST access where possible,
but ask for guidance from the user if this would require significant refactoring.

#### Reduce memory usage where possible

For Salsa-cached values, avoid retaining excess collection capacity. Prefer boxed slices; otherwise shrink collections that may have spare capacity before returning them. In particular, inspect `HashMap` and `HashSet` values constructed via `extend`, `collect`, explicit reservation, or removal, since those operations can leave capacity that insert-only construction does not.

Salsa caching can occur due to a function/method having `#[salsa::tracked]` on it, or due to a struct with `#[salsa::interned]` being constructed.

## Development Guidelines

- Prefer microbenchmarks over tests for regression coverage of hangs or pathological performance issues.
- Look to see if your tests could go in an existing file before adding a new file for your tests.
- Follow existing code style. Check neighboring files for patterns.
- Prefer narrow visibility by default because this workspace is generally its own consumer. However, do not add workarounds solely to avoid `pub`: make an item public when another workspace crate needs it and that produces the cleaner implementation.
- Rust imports should always go at the top of the file, never locally in functions.
- Run `uv run --only-dev --locked prek` at the end of a task if you changed files in the repo. This includes changes such as rebases or addressing review comments. Use `uv run --only-dev --locked prek run --files <path1> <path2>` and pass every file you changed. This keeps the hook run independent of staged state and avoids sweeping unrelated changes. Use `uv run --only-dev --locked prek run --all-files` when a full-repository hook sweep is specifically needed.
- Before writing significant amounts of new code, look for existing utilities or mechanisms that could solve the problem. Avoid expanding the task to unrelated issues, but do not confuse keeping the task focused with minimizing the size of the implementation. Prefer addressing the underlying architectural problem over adding a localized workaround, even when doing so requires a substantial refactor or rearchitecture. Ask the user for guidance if in doubt about whether to attempt a larger refactor or not.
- Try hard to avoid patterns that require `panic!`, `unreachable!`, `.unwrap()` or `.expect()`. Instead, try to encode those constraints in the type system. Don't be afraid to write code that's more verbose or requires largeish refactors if it enables you to avoid these unsafe calls.
- Prefer let chains (`if let` combined with `&&`) and let guards (`PAT if let ... =>`) over nested `if let` statements to reduce indentation and improve readability. At the end of a task, always check your work to see if you missed opportunities to use `let` chains or `let` guards.
- If you *have* to suppress a Clippy lint, prefer to use `#[expect()]` over `[allow()]`, where possible. But if a lint is complaining about unused/dead code, it's usually best to just delete the unused code.
- Use comments to explain invariants and why something unusual was done a particular way. Make sure that a comment will make sense to somebody who's reading the code for the first time. Prefer plain language, avoid jargon, and don't be afraid to be more verbose if it's necessary to explain something well. Giving examples of the kind of Python code we're trying to model at this particular point in Ruff or ty can often be very helpful for future readers of the code.
- Run `cargo dev generate-all` after changing configuration options, CLI arguments, lint rules, or environment variable definitions, as these changes require regeneration of schemas, docs, and CLI references.
- Don't prefix tests with `test_`.
- Don't separate struct definitions from their `impl` blocks unless the `impl` is deliberately placed in a separate file, as for large structs.
- Write all self-contained Python scripts as PEP 723 scripts, with inline metadata.
- When running a PEP 723 script, run it with `uv run <script>`. If a script doesn't have PEP 723 metadata, run it with `--no-project`, `--script`, or similar to avoid building Ruff from source, which is very slow and usually unnecessary.
