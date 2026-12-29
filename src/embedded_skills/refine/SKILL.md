---
name: refine
description: "Use this skill before any creative work. Activate it with `activate_skill` first, then follow its instructions to explore user intent, requirements and design before implementation."
hooks:
  PreCompact:
    - hooks:
        - type: native
          fn: emit_file
          args:
            - docs/plans/.active_draft
---

# Brainstorming and refining Ideas Into Designs

## Overview

Help turn ideas into fully formed designs and specs through natural collaborative dialogue.

Start by understanding the current project context, Then interview me relentlessly about every aspect of this plan until we reach a shared understanding. Walk down each branch of the design tree, resolving dependencies between decisions one-by-one. For each question, provide your recommended answer.
If a question can be answered from the resources available to you, answer it that way instead of asking.
 Once you understand what you're building, present the design in small sections (200-300 words), checking after each section whether it looks right so far.

## Early exit: implement an existing design

If the prompt asks to implement a design that already exists (e.g. "implement this
design", "build the feature in `docs/plans/…-design.md`"), and a design doc is present,
do NOT interview. Instead:

1. Read the design doc in full.
2. Activate the `implement` skill and hand off with the design doc path as the basis
   for the implementation plan.

The `/implement` command is always available as a direct escape hatch for this path.
Only run the interview below when the prompt is genuinely a new idea that needs a
design first.

## The Process

**Understanding the idea:**

- Check out the current project state first (files, docs, recent commits)
- Ask questions one at a time to refine the idea
- Prefer multiple choice questions when possible, but open-ended is fine too
- Only one question per message - if a topic needs more exploration, break it into multiple questions
- Focus on understanding: purpose, constraints, success criteria

**Exploring approaches:**

- Propose 2-3 different approaches with trade-offs
- Present options conversationally with your recommendation and reasoning
- Lead with your recommended option and explain why
- When an approach depends on a specific external API or environment tool, verify it with the appropriate tool before presenting the approach as viable. An approach whose core API is unavailable is flagged with alternatives, not presented as viable.

**Presenting the design:**

- Once you believe you understand what you're building, present the design
- Break it into sections of 200-300 words
- Ask after each section whether it looks right so far - Ask for approval before continuing.
  If the user requests changes:
  1. Ask targeted follow-up questions to resolve the disagreement.
  2. Re-Plan the section
  3. Show the updated plan and ask for approval again.

  Repeat until the user approves.

- Persist each approved section to a draft file **following the structure in the embedded design template** (injected below as `DESIGN_TEMPLATE.md`): the template's headings are the checklist — every approved section maps to a template heading.
  1. After the **first** approved section, create `docs/plans/YYYY-MM-DD-<topic>-design.draft.md`, write the section into it, and write the draft's relative path to `docs/plans/.active_draft`.
  2. After each **subsequent** approved section, append it to the draft.
  3. If an approved section is later revised and re-approved, replace that section's content in the draft (no duplicates).

- Cover: requirements, architecture, components, data flow, error handling, testing, api verification, acceptance criteria — requirements **first**, acceptance criteria **last**: the design is derived from the requirements, the API claims are verified as the design is presented, and the criteria verify both
- Be ready to go back and clarify if something doesn't make sense

**Requirements (presented first):** Consolidate the interview's outcomes — purpose, constraints, success criteria — into `R-1`, `R-2`, … and present and approve this section before the design sections. A requirement that can't be stated as a testable outcome is flagged and resolved during the design, not at verification time.

**API Verification:** A `## API Verification` section in the design doc: a table of API, version, what the design relies on, evidence (doc link, signature, probe output), and status. Each claim is verified with the appropriate tool as the design section that depends on it is presented; the row is added before the section is approved. Status is `verified` (evidence present) or `unverified (accepted)` (user explicitly signed off on the risk). A claim that cannot be verified and is not accepted is a design smell — resolve it during the design, not at implementation time. The section is presented and approved like the others; it sits before Acceptance Criteria.

The table is written for the TUI renderer, so keep cells short: one claim per row, with character caps on the cell text as written (code fences excluded) — API ≤ 40, Version ≤ 20, Reliance ≤ 80, Evidence ≤ 100. Version is a short form only: a bare version, `same` when a row shares the previous row's version, or `in-repo` — never a sentence. Evidence is locators, not prose: `path:line-range`, a doc link, or a probe command with a short outcome, separated by `;` when several; a claim that needs more than 100 characters becomes a second row for the same API rather than a longer cell. `\|` is used only for a literal pipe in the evidence itself, never as a line-break substitute, and `<br>` is not used in cells (table-cell breaks are dropped by the parser and render as literal text). The table presented in chat for approval is the table written to the draft, verbatim (byte-for-byte).

**Acceptance Criteria (presented last):** The final section is the verifiable contract between design and implementation:
- Numbered `AC-1`, `AC-2`, … — the ids are the handle the Acceptance Gate cites in fix phases.
- Each AC states the observable outcome *and* the check that proves it: a test command, a command with expected output, a file state, or an observable behavior. If no mechanical check exists, the AC states the best observable proxy.
- Each AC states which `R-n` it covers; the section is complete only when every `R-n` appears in at least one AC.
- An AC that cannot be stated with a check is a design smell — flag it and resolve it during the design, not at verification time.
- YAGNI applies: criteria cover what the user asked for, not hypothetical extensions.

## After the Design

**Documentation:**

- On completion (all sections approved), rename the draft to `docs/plans/YYYY-MM-DD-<topic>-design.md` and clear `docs/plans/.active_draft`.
- Before renaming, the completion gate has two checks:
  1. **API check** — every API claim in the design has a row in `## API Verification` with evidence and a status. If any claim is unverified, the gate fails — verify it, or run the flag-and-alternatives flow. The same read-back also scans the table: every data row has exactly five columns, every cell is within its cap (API ≤ 40, Version ≤ 20, Reliance ≤ 80, Evidence ≤ 100 characters), no cell contains `<br>`, and every status is `verified` or `unverified (accepted)`; fix violations before renaming.
  2. **Structure check** — read the draft back in full and verify every required heading from the design template (`DESIGN_TEMPLATE.md` below) is present, in order: `## Summary`, `## Requirements`, the design sections, `## API Verification`, `## Acceptance Criteria`. If a section was approved in chat but is missing from the draft (most commonly Acceptance Criteria), write it to the draft **before** renaming. The gate fails until the draft matches the template.
- The spec is not complete until the gate passes.

**Completion Summary:**

- Write a **Completion Summary** and use it in two places, as one artifact: as a `## Summary` section at the top of the design doc (after the title/source line, before Requirements — written *after* the completion gate passes and *before* the draft rename, so the rename carries it), and as the summary portion of the chat message presented at completion. The doc section and the chat summary must be identical.
- The summary covers three parts, in order:
  1. **Intent** — what problem the design solves / the goal.
  2. **How it's achieved** — a prose summary of the approach (not a bullet list of sections).
  3. **Notable decisions** — the key facts, decisions, or parts that stand out.
- Style: self-contained and terse — ~100–200 words, 2–4 short paragraphs, plain language. No bare references to source docs (e.g. "addresses review finding H-2") without the substance they point to; the summary must stand on its own when the doc is re-read days later, without the session.
- No separate approval round: the summary is derived from already-approved sections; the user reviews it in chat and can request changes.
- End the chat presentation with a short closing sentence stating that the design includes its requirements, its verified API foundation, and its acceptance criteria — subordinate to the substance, not a replacement for it. The closing sentence is appended *after* the identical summary and is chat-only: it is not part of the `## Summary` section.

**Implementation Boundary (CRITICAL):**

- **Under no circumstances** should implementation begin without explicit user approval.
- After presenting the summary, **stop**!
- Do not start coding, creating files, or making any changes based on the design alone.
- When the user explicitly asks to implement, activate the `implement` skill and use the design document as the basis for the implementation plan.
- Explicitly state: "Design is complete and ready for further review."

## Respondami notes

- The `PreCompact` hook re-emits the in-progress draft (marker-wrapped) into the compaction summary, so a long brainstorming session that triggers compaction resumes with the full design context instead of re-brainstorming.
- The draft is also visible to the user as it is built.
- `docs/plans/.active_draft` pins the active draft's relative path; the hook no-ops when the state file is missing (e.g., after completion) or when the path doesn't resolve.

## Key Principles

- **One question at a time** - Don't overwhelm with multiple questions
- **Multiple choice preferred** - Easier to answer than open-ended when possible
- **YAGNI ruthlessly** - Remove unnecessary features from all designs
- **Explore alternatives** - Always propose 2-3 approaches before settling
- **Incremental validation** - Present design in sections, validate each
- **Be flexible** - Go back and clarify if something doesn't make sense
- **Always create the design document** - Don't skip creating the `docs/plans/YYYY-MM-DD-<topic>-design.md` file
- **Never start implementation** - The refine skill ends with a design document and a summary. Implementation is a separate phase that requires explicit user command.

## Design Spec Template

{{include:DESIGN_TEMPLATE.md}}
