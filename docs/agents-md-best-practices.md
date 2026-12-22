# AGENTS.md Best Practices

A general guide to writing `AGENTS.md` files for AI coding agents. This
document is not specific to any tool: it applies to any agent that reads a
plain-markdown instruction file from the repository. Respondami implements
these principles via its embedded `agents-md` skill; the guide stands on its
own without it.

Sources: [agents.md](https://agents.md/),
[BetterClaw — AGENTS.md Best Practices](https://www.betterclaw.io/blog/agents-md-best-practices),
[AAIF — Writing an Effective AGENTS.md](https://aaif.io/blog/writing-an-effective-agents-md),
[ro14nd.de — What Goes in AGENTS.md (and What Doesn't)](https://ro14nd.de/what-goes-in-agents-md/),
[Phil Schmid — Writing a Good AGENTS.md](https://www.philschmid.de/writing-good-agents)
(building on the ETH Zurich "Evaluating AGENTS.md" study).

## 1. What AGENTS.md is

`AGENTS.md` is a simple, open format for guiding coding agents — a README
for agents. It is plain Markdown with no required fields, no YAML
frontmatter, and no special syntax: headings and bullet points that the
agent reads and acts on. It is stewarded by the Agentic AI Foundation under
the Linux Foundation and is read by dozens of agents (Codex, Copilot,
Cursor, Gemini CLI, Jules, Zed, Devin, and others).

Discovery is by directory tree: agents look for the file in the directory
of the file being edited and walk up toward the repository root. The
**closest** `AGENTS.md` wins on conflict, and explicit instructions in the
chat override every file. A root file applies everywhere; a nested file
applies to its subtree.

`AGENTS.md` complements, rather than replaces, human documentation:

| File | Audience | Contents |
|---|---|---|
| `README.md` | Humans | Project description, quick start, contribution guidelines |
| `AGENTS.md` | Coding agents | Commands, non-obvious constraints, boundaries |
| `CONTRIBUTING.md` | Humans (and agents, by pointer) | Contribution process, PR conventions in detail |
| Agent-specific files (`CLAUDE.md`, `.cursorrules`, …) | One agent | Agent-specific features only; import or defer to `AGENTS.md` for shared rules |

## 2. The evidence

The assumption that more context always helps does not hold up. The most
useful files record repository knowledge an agent *cannot safely assume* —
the obvious build command that produces an incomplete binary, generated
code that must never be edited, a package boundary that looks traversable
but is forbidden. Everything else the agent can discover itself.

- **ETH Zurich, "Evaluating AGENTS.md" (2025, arXiv:2602.11988).** Across
  four agents and 138 real-world tasks, LLM-generated context files reduced
  task success by ~3% on average and increased inference cost by over 20%.
  Human-written files improved success only marginally (~4%) and still
  raised cost. Codebase overviews did not help agents find relevant files
  faster. When all other documentation was removed, LLM-generated files
  helped (+2.7%) — they only hurt when duplicating what was already
  discoverable.
- **Lulla et al. (2026).** 124 pull-request tasks across 10 repositories:
  curated `AGENTS.md` files reduced median runtime by 28.64% and median
  output tokens by 16.58%. The gain is operational efficiency, not
  guaranteed patch quality.
- **AAIF five-run experiment.** On a complex task, two of five runs without
  an `AGENTS.md` reoriented themselves or ran an unrequested production
  build; none with a short file did either. One repository, one agent —
  suggestive, not a benchmark.
- **MSR '26 survey of 10,000 repositories.** Only 5% had adopted any
  context-file format; the mean `AGENTS.md` was 142 lines, and half of all
  files had zero commits after creation — write-once-and-forget is the norm.

The synthesis: a carefully maintained file helps modestly; a long,
auto-generated one actively hurts. Write only what agents cannot discover
on their own, and treat the file as living documentation.

## 3. The template

Commands first, then the minimum context needed to use them correctly.
Delete any section that has no non-discoverable content — an empty section
is worse than a missing one. Target **40–100 lines**; ~150 lines is a
ceiling, not a goal (see §5).

```markdown
# AGENTS.md

## Commands
- Install: `pnpm install`
- Dev: `pnpm dev`
- Build: `pnpm build`
- Test, all: `pnpm test`
- Test, one file: `pnpm vitest run path/to/file.test.ts`
- Lint: `pnpm lint --fix`
- Typecheck: `pnpm tsc --noEmit`

Run lint, typecheck, and the tests for files you touched before calling a task done.

## Stack
Next.js 16 App Router, React 19, TypeScript 5 (strict), Tailwind 4.
Package manager is pnpm. Never use npm or yarn.

## Code style (only what the linter does not enforce)
- Named exports only; default exports only in `page.tsx` and `layout.tsx`.

## Architecture constraints
- `lib/` must never import from `app/`.
- Schema changes need a migration: `pnpm drizzle-kit generate`. Never edit a merged migration.

## Boundaries
- Never edit `app/generated/` or `db/migrations/*` by hand.
- Never commit `.env*` or any file containing a key.
- Ask before adding a dependency, changing CI, or touching `infra/`.

## Git
- Conventional commits (`feat:`, `fix:`, `chore:`). Branch: `type/short-description`.
- One PR per change; state what changed and how it was tested.

## Pointers
- Contribution details: `CONTRIBUTING.md`. Security policy: `SECURITY.md`.
```

Line budgets: Commands 5–10, Stack 2–3, Code style 5–15, Architecture
constraints 5–10, Boundaries 5–10, Git 3–5, Pointers 2–4. A "Known
pitfalls" section belongs here only when it records user-supplied,
hard-won invariants — never agent-invented ones.

## 4. What goes in, what stays out

The test for every line: *would the agent get this wrong without it?*

**In — the agent cannot discover this on its own:**

- Non-obvious commands, with flags and working directory: `make build`
  (linker flags) instead of `go build`; `pytest tests/<affected>.py` while
  iterating, full `pytest tests/` before completing an API change.
- Tool-specific choices: "use `rg` not `grep`", "use `podman` not `docker`",
  "package manager is pnpm".
- Hard invariants and boundaries: generated paths and how to regenerate
  them, import direction (`packages/core` must not import from
  `packages/ui`), compatibility requirements, migration rules.
- Validation scaling: which checks run for which kind of change, so effort
  grows with risk instead of always running the largest suite.
- Security boundaries: what never to commit; actions requiring human
  approval (releases, license changes, CI edits).

**Out — the agent figures this out, or another system enforces it:**

| Leave out | Why |
|---|---|
| Codebase overviews, directory trees | Empirically useless; agents read the tree themselves |
| File-by-file descriptions, "File Map" / "Test Files" tables | Agents explore as needed |
| Dependency lists | `Cargo.toml`, `package.json`, lockfiles exist for this |
| Project description, history, rationale | README covers it; agents do not need the why of past choices |
| Standard framework conventions | In the model's training data; linters and existing code show it |
| Code style a linter/formatter/hook enforces | Deterministic enforcement beats prose guidance |
| Generic advice ("write clean code", "follow best practices") | Removes no decision |
| Multi-step procedures (release checklists, runbooks) | Belong in on-demand docs/skills, referenced by pointer |
| Duplicated `README.md` / `CONTRIBUTING.md` sections | Two sources of truth that quietly disagree; point instead |
| Secrets or private operational details | Never in a committed instruction file |

Prefer pointers over copies, and `file:line` references over embedded code
snippets that go stale. Vague instructions are the worst of both worlds:
"run the tests" leaves the agent to guess which, where, and when — write
the decision, not the slogan.

## 5. Length and lifecycle

Every line loads into every session and costs tokens on every run, and
agents follow instructions they are given — including unnecessary ones,
which consume reasoning budget. Start with 30–50 lines: commands, stack,
one style example, boundaries. Then maintain it:

- **Add on the second mistake.** One wrong action may be the task; two is
  a gap in the file. Write the rule as a constraint with an example:
  "Money is `Decimal`, never `float`".
- **Delete when learned.** After a model upgrade, re-test without a rule;
  if the agent gets it right, the rule was dead weight.
- **Review quarterly, and in the same PR whenever a convention changes.**
- **If you approach 150 lines, split instead of trimming.** Move detail
  into nested files (§6) or on-demand docs (§4).

## 6. Nested files

A small repository needs one root file. Larger ones place additional
`AGENTS.md` files next to the code they describe — one per package,
service, or language boundary. The nearest file to the edited file wins,
so a root file stays the shared index (commands, global boundaries,
pointers) while each subtree carries only its local rules. This is how
large repositories stay short at the root: PostHog ships 65+ nested
files, airflow 14, next.js 10. Nested files are most valuable where the
repository itself has meaningful boundaries: different languages, build
systems, validation processes, architectures, or ownership rules.

## 7. Audit checklist

Use this to review an existing file, by hand or with an agent:

- [ ] Under ~150 lines? (40–100 ideal.) If over, split or cut first.
- [ ] Commands first, with flags, working directory, and a single-test command?
- [ ] Every line something the agent would get wrong without it?
- [ ] No directory trees, dependency lists, file maps, or overviews?
- [ ] No style rules a linter, formatter, or hook already enforces?
- [ ] No duplicated README/CONTRIBUTING content — pointers instead?
- [ ] Boundaries named by path, with what to do instead (regenerate, migrate)?
- [ ] Validation scaled to the change, not always the full suite?
- [ ] No secrets, no generic advice, no multi-step procedures?
- [ ] Nested files where the repository has real subproject boundaries?

A file that passes the checklist needs no rewrite. Do not regenerate a
good file for its own sake.
