# Task Plan: [Brief Description]
<!-- 
  WHAT: This is your roadmap for the entire task. Think of it as your "working memory on disk."
  WHY: After 50+ tool calls, your original goals can get forgotten. This file keeps them fresh.
  WHEN: Create this FIRST, before starting any work. Update after each phase completes.
-->

## Goal
<!-- 
  WHAT: One clear sentence describing what you're trying to achieve.
  WHY: This is your north star. Re-reading this keeps you focused on the end state.
  EXAMPLE: "Create a Python CLI todo app with add, list, and delete functionality."
-->
[One sentence describing the end state]

## Design Spec
<!-- 
  WHAT: Path to the design spec this plan implements, or none.
  WHY: The Acceptance Gate reads the spec's acceptance criteria at verification time.
  EXAMPLE: "docs/plans/2026-11-27-acceptance-gate-design.md"
-->
[Path to docs/plans/…-design.md, or none]

## Current Phase
<!-- 
  WHAT: Which phase you're currently working on (e.g., "Phase 1", "Phase 3").
  WHY: Quick reference for where you are in the task. Update this as you progress.
-->
Phase 1

## Phases
<!-- 
  WHAT: Break your task into logical phases. Each phase should be completable.
  WHY: Breaking work into phases prevents overwhelm and makes progress visible.
  WHEN: Update status after completing each phase: pending → in_progress → complete
  EXPANSION: After Phase 2 completes, if the work decomposes into two or more
    independently testable slices (each completable and verifiable on its own
    before the next starts), replace Phase 3 with one implementation phase per
    slice, numbered consecutively in dependency order:
    `### Phase 3: Implementation — <slice>`, `### Phase 4: Implementation — <slice>`, …
    Renumber Testing & Verification, Acceptance, Review, and Delivery
    sequentially after the last implementation phase. Each implementation phase
    keeps the Phase 3 checkboxes below plus a slice-specific scope line naming
    the component or design-spec acceptance-criterion subset it covers.
    Record the decomposition rationale in `Decisions Made` / `findings.md`.
    A single slice — however large — stays one Phase 3; size alone is not a
    split trigger, only independent testability is. Totals above seven are
    expected when implementation is split.
  LATE INSERTION: A newly discovered independently testable slice may be
    inserted as a new implementation phase before Testing, with downstream
    phases renumbered and the insertion logged in progress.md. Merge slices
    back only before the first implementation phase starts; never remove a
    phase mid-flight.
  FIX PHASES: When a gate (Acceptance/Review) sends work back, append a Fix section
    directly after the owning phase, inside this `## Phases` list:
    `### Fix N: <gate> — <finding/AC ids>` (e.g. `### Fix 3: Review — H-1, M-2`).
    Number Fix sections sequentially across the whole plan (Fix 1, Fix 2, …; no reuse).
    Give it exactly one `- **Status:**` line at its end; set the `## Current Phase` field value (below the heading, after any comment block) to `Fix N` while it is `in_progress`. Fix sections count like
    phases: the plan is stoppable only when every Phase and Fix is `complete`
    (or a section is `blocked` with no section `in_progress`).
-->

### Phase 1: Requirements & Discovery
<!-- 
  WHAT: Understand what needs to be done and gather initial information.
  WHY: Starting without understanding leads to wasted effort. This phase prevents that.
-->
- [ ] Understand user intent
- [ ] Identify constraints and requirements
- [ ] If a design spec is linked: read its `## API Verification` section; record the verified APIs in findings.md, and flag any `unverified (accepted)` claims to re-verify first during implementation
- [ ] Document findings in findings.md
- **Status:** in_progress
<!-- 
  STATUS VALUES:
  - pending: Not started yet
  - in_progress: Currently working on this
  - complete: Finished this phase
  - blocked: Waiting on the user (question, approval, escalation); the Stop hook allows the stop
-->

### Phase 2: Planning & Structure
<!-- 
  WHAT: Decide how you'll approach the problem and what structure you'll use.
  WHY: Good planning prevents rework. Document decisions so you remember why you chose them.
-->
- [ ] Define technical approach
- [ ] Create project structure if needed
- [ ] Document decisions with rationale
- **Status:** pending

### Phase 3: Implementation
<!-- 
  WHAT: Actually build/create/write the solution.
  WHY: This is where the work happens. Break into smaller sub-tasks if needed.
  EXPANDED: When the EXPANSION rule above applies, this becomes one phase per
    independently testable slice (Phase 3, 4, …), each with its own scope line.
-->
- [ ] Execute the plan step by step
- [ ] Write code to files before executing
- [ ] Test incrementally
- **Status:** pending

### Phase 4: Testing & Verification
<!-- 
  WHAT: Verify everything works and meets requirements.
  WHY: Catching issues early saves time. Document test results in progress.md.
-->
- [ ] Run `cargo fmt --all`, then `cargo fmt --all --check` (must exit `0`)
- [ ] Re-run clippy, `cargo test --workspace`, and `cargo test --workspace --doc` after formatting; record in `progress.md` which files fmt changed
- [ ] Verify all requirements met
- [ ] Document test results in progress.md
- [ ] Fix any issues found
- **Status:** pending

### Phase 5: Acceptance
<!-- 
  WHAT: Verify every acceptance criterion in the linked design spec.
  WHY: The spec's contract is the definition of done; the gate proves it.
  No design spec: mark complete with a note in progress.md.
-->
- [ ] Read the design spec's Acceptance Criteria
- [ ] Run each AC's stated check; log a verdict row per AC in progress.md
- [ ] If any AC fails: append a Fix section (`### Fix N: Acceptance — <AC ids>`, after this phase, per the `## Phases` Fix-shape rule), re-verify
- [ ] Complete only when every AC id has a passing verdict
- **Status:** pending

### Phase 6: Review
<!-- 
  WHAT: Run the review skill on the staged changes; loop fix/re-review until clean.
  WHY: Catches C/H/M findings before they land in a commit.
  Applies to code tasks in a git repo. Non-git: mark complete with a note.
-->
- [ ] Stage only files tracked in `progress.md` as modified during implementation (selective staging — never `git add -A`)
- [ ] Run the review skill on the staged changes
- [ ] If C/H/M findings: append a Fix section (`### Fix N: Review — <finding ids>`, after this phase, per the `## Phases` Fix-shape rule), address them, re-review
- [ ] Complete only when the latest staged review shows 0 Critical/High/Medium
- **Status:** pending

### Phase 7: Delivery
<!-- 
  WHAT: Commit the reviewed, staged changes and hand off.
  WHY: The commit is the deliverable; the review gate guarantees its quality.
-->
- [ ] Commit staged changes (message via caveman-commit)
- [ ] Deliver to user
- [ ] Non-git repo: skip commit, note in progress.md
- **Status:** pending

## Key Questions
<!-- 
  WHAT: Important questions you need to answer during the task.
  WHY: These guide your research and decision-making. Answer them as you go.
  EXAMPLE: 
    1. Should tasks persist between sessions? (Yes - need file storage)
    2. What format for storing tasks? (JSON file)
-->
1. [Question to answer]
2. [Question to answer]

## Decisions Made
<!-- 
  WHAT: Technical and design decisions you've made, with the reasoning behind them.
  WHY: You'll forget why you made choices. This table helps you remember and justify decisions.
  WHEN: Update whenever you make a significant choice (technology, approach, structure).
  EXAMPLE:
    | Use JSON for storage | Simple, human-readable, built-in Python support |
-->
| Decision | Rationale |
|----------|-----------|
|          |           |

## Errors Encountered
<!-- 
  WHAT: Every error you encounter, what attempt number it was, and how you resolved it.
  WHY: Logging errors prevents repeating the same mistakes. This is critical for learning.
  WHEN: Add immediately when an error occurs, even if you fix it quickly.
  EXAMPLE:
    | FileNotFoundError | 1 | Check if file exists, create empty list if not |
    | JSONDecodeError | 2 | Handle empty file case explicitly |
-->
| Error | Attempt | Resolution |
|-------|---------|------------|
|       | 1       |            |

## Notes
<!-- 
  REMINDERS:
  - Update phase status as you progress: pending → in_progress → complete
  - Re-read this plan before major decisions (attention manipulation)
  - Log ALL errors - they help avoid repetition
  - Never repeat a failed action - mutate your approach instead
-->
- Update phase status as you progress: pending → in_progress → complete
- Re-read this plan before major decisions (attention manipulation)
- Log ALL errors - they help avoid repetition
