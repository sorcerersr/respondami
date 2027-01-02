# Design Spec Template

<!--
Fill out this template when writing a design spec draft
(docs/plans/YYYY-MM-DD-<topic>-design.draft.md). Every heading below is
required, in this order. The completion gate verifies the draft against
this structure before renaming it to the final design doc.
-->

## Summary

<!--
Written LAST, at completion (after the completion gate passes).
Three parts, in order, ~100-200 words, 2-4 short paragraphs:
1. Intent — what problem the design solves / the goal.
2. How it's achieved — prose summary of the approach (not a bullet list).
3. Notable decisions — key facts, decisions, or parts that stand out.
Must stand on its own when re-read without the session.
-->

## Requirements

<!--
Presented FIRST, before any design sections.
Numbered R-1, R-2, ... Each is a testable outcome: purpose, constraints,
success criteria. A requirement that can't be stated as a testable outcome
is flagged and resolved during the design, not at verification time.
-->

## Design

<!--
Free-form design sections, 200-300 words each, presented and approved one
at a time: architecture, components, data flow, error handling, testing —
as many sections as the design needs. The design is derived from the
requirements; API claims are verified as the section that depends on them
is presented (rows added to API Verification before section approval).
-->

## API Verification

<!--
Table with columns: API | Version | What the design relies on | Evidence
(doc link, signature, probe output) | Status. One claim per row. Keep cells
short for the TUI renderer — character caps on the cell text as written
(code fences excluded): API ≤ 40, Version ≤ 20, Reliance ≤ 80,
Evidence ≤ 100. Version is a short form only: a bare version, `same`, or
`in-repo`. Evidence is locators, not prose; a claim needing more than 100
characters becomes a second row for the same API. `\|` is only for a
literal pipe, never a line-break substitute; `<br>` is not used in cells.
Status is `verified` (evidence present) or `unverified (accepted)` (user
explicitly signed off on the risk). Sits before Acceptance Criteria.
-->

## Acceptance Criteria

<!--
Presented LAST. The verifiable contract between design and implementation.
Numbered AC-1, AC-2, ... Each states the observable outcome AND the check
that proves it (test command, command with expected output, file state, or
observable behavior), plus which R-n it covers. Every R-n must appear in at
least one AC. YAGNI: cover what the user asked for, not hypothetical
extensions.
-->
