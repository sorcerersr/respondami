---
name: agents-md
description: "Use when creating or updating an AGENTS.md file for a project. Activate it with `activate_skill` first, then follow its instructions to interview the user and produce a short, human-verified AGENTS.md."
---

# AGENTS.md: Guided Interview

Create or update an `AGENTS.md` by interviewing the user, not by
generating one. Auto-generated files hurt more than they help; the value
of an `AGENTS.md` is the non-obvious knowledge only the project owner
holds. The entry that activated this skill has already decided the mode
(create vs. update) and named the target file. Follow the mode below.

## Hard rules (both modes)

- **One question at a time.** Never batch questions. Each question carries
  a recommended answer and the consequence of the alternative.
- **Never invent.** Do not assert a command, path, invariant, or
  convention you have not probed or heard from the user. Unverified
  commands are marked `unverified` in the draft, never presented as fact.
- **Approval gate.** Show the complete proposed file (create) or the
  complete proposed file plus a diff (update) in chat, and write with
  `write` / `edit` only after explicit user approval. One write, exact
  bytes pre-approved. If the user rejects the draft, revise and
  re-present without writing. If the interview is abandoned, write
  nothing — never persist partial answers.
- **Template discipline.** Target 40–100 lines; ~150 lines is a hard
  ceiling. Drop any section with no non-discoverable content instead of
  padding it. The sections, in order: Commands, Stack, Code style,
  Architecture constraints, Boundaries, Git, Pointers — plus, only when
  user-supplied, Known pitfalls, and for monorepos a Nested files
  pointer section.
- **Drop-list.** Never include: directory trees, dependency lists,
  file-by-file descriptions or File Map / Test Files tables, codebase
  overviews, project description/history, standard framework
  conventions, code style a linter/formatter/hook already enforces,
  generic advice ("write clean code"), multi-step procedures, duplicated
  README/CONTRIBUTING content, or secrets. Prefer pointers over copies
  and `file:line` references over embedded code.
- **Verify cheaply, consent for expensive.** Probe with manifests and
  safe commands (`--help`, a single test file) where conclusive. Run
  full install/build/test suites only with the user's consent.
- **Completion.** Once the file is written and approved, the interview
  is over: later prompts are normal work. The skill stays active until
  `/new` or session end; do not keep interviewing.

## Create mode

1. **Probe.** Read manifests (`Cargo.toml`, `package.json`,
   `pyproject.toml`, …), CI workflows, `Makefile`/task scripts, and
   README pointers. Present a short "what I found" list; the user
   confirms or corrects each fact before it enters the draft. Probe
   failures degrade to asking the user, not blocking.
2. **Ask.** Only what probing cannot settle: non-obvious command choices
   (e.g. `make build` vs `go build`), boundaries and invariants,
   "ask first" actions, git conventions, and the monorepo question
   (root-only in this mode: if yes, record a Nested files pointer
   section naming subpackages that should get their own file later).
3. **Verify** per the hard rules, then **draft** the complete file in
   chat from the template. Commands carry flags, working directory, and
   a single-test variant. Known pitfalls only if the user supplied them.
4. **Write** with `write` to the target file (the repo root) after
   approval, then confirm completion.

## Update mode

1. **Audit first, read-only.** Read the existing file and run a static
   audit against the rules in this skill: length over ~150 lines;
   discoverable-fact sections (trees, dependency lists, file maps,
   overviews); vague instructions ("run the tests", "follow existing
   patterns") that remove no decision; linter/formatter/hook-enforced
   rules; duplicated README/CONTRIBUTING content; commands without
   flags, single-test variant, or working directory. Present one audit
   table with a per-section verdict — **keep**, **drop**, or
   **rewrite** — and the rule cited for each. Make no `write`/`edit`
   call before approval.
2. **Ask** only about ambiguous verdicts (e.g. a pitfalls entry that
   looks like boilerplate but may be a hard-won invariant), one
   question at a time with a recommendation. Use probing to fill gaps
   the old file misses (e.g. a missing single-test command).
3. **Draft** the complete proposed file plus a diff against the current
   one. If every verdict is keep, say "no changes needed" and write
   nothing.
4. **Write** with `edit` to the loaded path after approval — not a
   re-creation at the repo root.

## Template

```markdown
# AGENTS.md

## Commands
- Install: `<cmd>`
- Dev: `<cmd>`
- Build: `<cmd>`
- Test, all: `<cmd>`
- Test, one file: `<cmd> <path>`
- Lint: `<cmd>`
- Typecheck: `<cmd>`

Run lint, typecheck, and the tests for files you touched before calling a task done.

## Stack
<language/framework/major deps with versions>. Package manager is `<pm>`. Never use <other>.

## Code style (only what the linter does not enforce)
- <one example>

## Architecture constraints
- <boundary / import direction / data-flow rule>

## Boundaries
- Never edit <generated path> by hand.
- Never commit <secret class>.
- Ask before <dependency / CI / infra change>.

## Git
- <commit format>. Branch: `<pattern>`.
- <PR expectations>

## Pointers
- <CONTRIBUTING.md / docs / SECURITY.md>
```
