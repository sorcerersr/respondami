//! Tests for the embedded workflow skills and the R-12 collision-suffix rule.
//!
//! Covers: the five embedded skills parse (name/description/hooks), templates
//! are non-empty, and the collision rule (embedded keeps the canonical name,
//! project→`-project`, user→`-user`, recursive suffix, no silent drops,
//! user-vs-project keeps the user as `-user`).

use std::fs;

use tempfile::TempDir;

use crate::skills::{DiagnosticLevel, SkillSource, embedded_skills, load_skills};

// ---- embedded skills parse ----

#[test]
fn embedded_skills_are_five() {
    let skills = embedded_skills();
    assert_eq!(skills.len(), 5);
    let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"refine"));
    assert!(names.contains(&"implement"));
    assert!(names.contains(&"review"));
    assert!(names.contains(&"commit"));
    assert!(names.contains(&"agents-md"));
}

#[test]
fn embedded_skills_have_source_and_body() {
    for skill in embedded_skills() {
        assert_eq!(skill.source, SkillSource::Embedded);
        assert!(
            !skill.description.is_empty(),
            "skill {} has empty description",
            skill.name
        );
        let body = skill.body().expect("embedded skill must have a body");
        assert!(
            !body.trim().is_empty(),
            "skill {} has empty body",
            skill.name
        );
    }
}

#[test]
fn embedded_implement_has_native_hooks() {
    let implement = embedded_skills()
        .into_iter()
        .find(|s| s.name == "implement")
        .expect("implement skill");
    // The implement skill declares three native hooks (PreToolUse, Stop,
    // PreCompact).
    assert_eq!(implement.hooks.len(), 3, "hooks: {:?}", implement.hooks);
    for hook in &implement.hooks {
        assert_eq!(hook.kind, crate::hooks::HookKind::Native);
        assert!(hook.native_fn.is_some(), "hook missing native_fn");
    }
    let pre_tool = implement
        .hooks
        .iter()
        .find(|h| h.event == crate::hooks::HookEvent::PreToolUse)
        .expect("implement PreToolUse hook");
    assert_eq!(
        pre_tool.native_fn,
        Some(crate::hooks::NativeHookFn::EnforcePlanningUpdate)
    );
}

#[test]
fn embedded_templates_are_non_empty() {
    // The three planning templates are embedded and non-empty.
    let task = include_str!("planning/templates/task_plan.md");
    let findings = include_str!("planning/templates/findings.md");
    let progress = include_str!("planning/templates/progress.md");
    assert!(!task.trim().is_empty(), "task template empty");
    assert!(!findings.trim().is_empty(), "findings template empty");
    assert!(!progress.trim().is_empty(), "progress template empty");
    // The task plan template has the phase structure.
    assert!(task.contains("### Phase"));
    assert!(task.contains("## Current Phase"));
}

// ---- R-12 collision-suffix rule ----

fn make_skill(dir: &std::path::Path, name: &str, desc: &str) {
    let skill_dir = dir.join(name);
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {desc}\n---\nBody."),
    )
    .unwrap();
}

#[test]
fn collision_embedded_keeps_name_user_gets_suffix() {
    let config_dir = TempDir::new().unwrap();
    let cwd = TempDir::new().unwrap();
    // A user skill named `refine` (collides with the embedded `refine`).
    make_skill(
        config_dir.path().join("skills").as_path(),
        "refine",
        "user refine",
    );

    let (skills, diagnostics) = load_skills(config_dir.path(), cwd.path());

    // The embedded `refine` keeps the canonical name.
    let refine: Vec<&crate::skills::Skill> = skills.iter().filter(|s| s.name == "refine").collect();
    assert_eq!(refine.len(), 1);
    assert_eq!(refine[0].source, SkillSource::Embedded);

    // The user skill is renamed to `refine-user`.
    let renamed: Vec<&crate::skills::Skill> =
        skills.iter().filter(|s| s.name == "refine-user").collect();
    assert_eq!(renamed.len(), 1);
    assert_eq!(renamed[0].source, SkillSource::Global);
    assert_eq!(renamed[0].description, "user refine");

    // A collision diagnostic is emitted.
    let collisions: Vec<&crate::skills::SkillDiagnostic> = diagnostics
        .iter()
        .filter(|d| d.level == DiagnosticLevel::Collision)
        .collect();
    assert_eq!(collisions.len(), 1);
}

#[test]
fn collision_project_gets_project_suffix() {
    let config_dir = TempDir::new().unwrap();
    let cwd = TempDir::new().unwrap();
    // A project skill named `review` (collides with the embedded `review`).
    make_skill(
        cwd.path().join(".respondami").join("skills").as_path(),
        "review",
        "project review",
    );

    let (skills, _diagnostics) = load_skills(config_dir.path(), cwd.path());

    let review: Vec<&crate::skills::Skill> = skills.iter().filter(|s| s.name == "review").collect();
    assert_eq!(review.len(), 1);
    assert_eq!(review[0].source, SkillSource::Embedded);

    let renamed: Vec<&crate::skills::Skill> = skills
        .iter()
        .filter(|s| s.name == "review-project")
        .collect();
    assert_eq!(renamed.len(), 1);
    assert_eq!(renamed[0].source, SkillSource::Project);
}

#[test]
fn collision_user_vs_project_keeps_user_as_user() {
    let config_dir = TempDir::new().unwrap();
    let cwd = TempDir::new().unwrap();
    // A user and a project skill both named `pdf` (no embedded collision).
    make_skill(
        config_dir.path().join("skills").as_path(),
        "pdf",
        "user pdf",
    );
    make_skill(
        cwd.path().join(".respondami").join("skills").as_path(),
        "pdf",
        "project pdf",
    );

    let (skills, _diagnostics) = load_skills(config_dir.path(), cwd.path());

    // Project has higher priority than user, so project keeps `pdf` and the
    // user is renamed to `pdf-user`.
    let pdf: Vec<&crate::skills::Skill> = skills.iter().filter(|s| s.name == "pdf").collect();
    assert_eq!(pdf.len(), 1);
    assert_eq!(pdf[0].source, SkillSource::Project);

    let renamed: Vec<&crate::skills::Skill> =
        skills.iter().filter(|s| s.name == "pdf-user").collect();
    assert_eq!(renamed.len(), 1);
    assert_eq!(renamed[0].source, SkillSource::Global);
}

#[test]
fn collision_no_silent_drops() {
    let config_dir = TempDir::new().unwrap();
    let cwd = TempDir::new().unwrap();
    // User + project both named `refine` (collides with embedded).
    make_skill(
        config_dir.path().join("skills").as_path(),
        "refine",
        "user refine",
    );
    make_skill(
        cwd.path().join(".respondami").join("skills").as_path(),
        "refine",
        "project refine",
    );

    let (skills, _diagnostics) = load_skills(config_dir.path(), cwd.path());

    // 5 embedded + 2 renamed = 7 total. No skill is dropped.
    assert_eq!(skills.len(), 7);
    let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"refine")); // embedded
    assert!(names.contains(&"refine-project")); // project
    assert!(names.contains(&"refine-user")); // user
}

// AC-8: no planning-with-files or caveman-commit; implement and commit do
#[test]
fn embedded_skill_names() {
    let skills = embedded_skills();
    let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
    assert!(!names.contains(&"planning-with-files"));
    assert!(!names.contains(&"caveman-commit"));
    assert!(names.contains(&"implement"));
    assert!(names.contains(&"commit"));
}

// R-7: the implement skill's Review Gate delegates to the `agent` tool with
// the no-previous-findings rule, and the decision matrix routes research to
// the `agent` tool's `research` subagent.
#[test]
fn implement_review_gate_delegates_to_agent_tool() {
    let implement = embedded_skills()
        .into_iter()
        .find(|s| s.name == "implement")
        .expect("implement skill");
    let body = implement.body().expect("implement must have a body");

    // Review Gate step 2: the `agent` tool with the `review` subagent.
    let gate = body
        .split("## Review Gate")
        .nth(1)
        .and_then(|rest| rest.split("## The 3-Strike Error Protocol").next())
        .expect("Review Gate section");
    assert!(
        gate.contains("`agent` tool"),
        "gate must use the agent tool"
    );
    assert!(
        gate.contains("`agent: review`"),
        "gate must name the review subagent"
    );
    assert!(
        gate.contains("previous pass's findings"),
        "gate must carry the no-previous-findings rule"
    );

    // Read vs Write Decision Matrix: the research row routes to `research`.
    let matrix = body
        .split("## Read vs Write Decision Matrix")
        .nth(1)
        .and_then(|rest| rest.split("## The 5-Question Reboot Test").next())
        .expect("decision matrix section");
    assert!(
        matrix.contains("`research` subagent"),
        "matrix must route research to the research subagent"
    );
    assert!(
        matrix.contains("findings.md"),
        "matrix research row must persist the answer to findings.md"
    );
}

// R-1/R-3/R-4: the Review Gate names a plan-dir report path in the task, derives
// the pass number from progress.md, and logs the path the subagent returned.
#[test]
fn implement_review_gate_names_plan_dir_report() {
    let implement = embedded_skills()
        .into_iter()
        .find(|s| s.name == "implement")
        .expect("implement skill");
    let body = implement.body().expect("implement must have a body");

    let gate = body
        .split("## Review Gate")
        .nth(1)
        .and_then(|rest| rest.split("## The 3-Strike Error Protocol").next())
        .expect("Review Gate section");

    // Step 2: the task carries the report path inside the active plan directory.
    assert!(
        gate.contains("<active plan dir>/review-N.md"),
        "gate must name the per-pass report path in the task"
    );
    assert!(
        gate.contains("plan_resolve"),
        "gate must resolve the plan directory via plan_resolve"
    );
    // The pass number is derived from progress.md, not hardcoded to 1.
    assert!(
        gate.contains("highest pass recorded in `progress.md`"),
        "gate must derive N from the highest pass in progress.md"
    );
    // Step 3: the *returned* path is logged, so a fallback is visible.
    assert!(
        gate.contains("the subagent returned"),
        "gate must log the path the subagent returned"
    );
    assert!(
        gate.contains("docs/reviews/"),
        "gate must state the fallback location when the path is omitted"
    );
}

// R-2/R-6: a task-named report path is used verbatim; the docs/reviews/ default,
// its collision counter, and the .active_report pointer all survive.
#[test]
fn review_skill_honors_task_named_report_path() {
    let review = embedded_skills()
        .into_iter()
        .find(|s| s.name == "review")
        .expect("review skill");
    let body = review.body().expect("review must have a body");

    let section = body
        .split("## Report Location")
        .nth(1)
        .and_then(|rest| rest.split("\n## Report\n").next())
        .expect("Report Location section");

    // (a) a task-named path wins, verbatim, with no collision counter.
    assert!(
        section.contains("verbatim"),
        "task-named path must be used verbatim"
    );
    assert!(
        section.contains("collision counter"),
        "section must waive the collision counter for task-named paths"
    );
    // (b) the default location is unchanged.
    assert!(
        section.contains("docs/reviews/YYYY-MM-DD-<suffix>-review.md"),
        "default location must still be docs/reviews/"
    );
    // (c) the pointer is written in every mode.
    assert!(
        section.contains(".active_report"),
        "section must still write the .active_report pointer"
    );

    // The counter is scoped to the default location only.
    let report = body
        .split("\n## Report\n")
        .nth(1)
        .and_then(|rest| rest.split("\n## Scope\n").next())
        .expect("Report section");
    assert!(
        report.contains("Under the default location only"),
        "the -2/-3 counter must apply to the default location only"
    );
}

// R-5/R-6: the PreCompact hook arg is unchanged — the pointer stays at its fixed
// path in both modes, so no frontmatter or hook plumbing moved.
#[test]
fn review_skill_precompact_pointer_unchanged() {
    let review = embedded_skills()
        .into_iter()
        .find(|s| s.name == "review")
        .expect("review skill");

    assert_eq!(review.hooks.len(), 1, "hooks: {:?}", review.hooks);
    let hook = &review.hooks[0];
    assert_eq!(hook.event, crate::hooks::HookEvent::PreCompact);
    assert_eq!(hook.kind, crate::hooks::HookKind::Native);
    assert_eq!(hook.native_fn, Some(crate::hooks::NativeHookFn::EmitFile));
    assert_eq!(
        hook.native_args,
        vec!["docs/reviews/.active_report".to_string()]
    );
}

// ---- design template include expansion ----

#[test]
fn refine_body_contains_design_template() {
    let refine = embedded_skills()
        .into_iter()
        .find(|s| s.name == "refine")
        .expect("refine skill");
    let body = refine.body().expect("embedded skill must have a body");
    // The marker is expanded away and the template's required headings are
    // present in the injected body.
    assert!(
        !body.contains("{{include:"),
        "the include marker must be expanded, not injected verbatim"
    );
    for heading in [
        "## Summary",
        "## Requirements",
        "## Design",
        "## API Verification",
        "## Acceptance Criteria",
    ] {
        assert!(
            body.contains(heading),
            "refine body must contain template heading {heading:?}"
        );
    }
}

#[test]
fn refine_body_contains_api_verification_cell_rules() {
    // The API Verification cell rules (caps, one claim per row, pipe/<br>
    // ban) must survive edits to the skill and the design template: the
    // expanded refine body carries both.
    let refine = embedded_skills()
        .into_iter()
        .find(|s| s.name == "refine")
        .expect("refine skill");
    let body = refine.body().expect("embedded skill must have a body");
    for rule in [
        "one claim per row",
        "API ≤ 40",
        "Version ≤ 20",
        "Reliance ≤ 80",
        "Evidence ≤ 100",
        "never as a line-break substitute",
        "`<br>` is not used in cells",
        "exactly five columns",
    ] {
        assert!(
            body.contains(rule),
            "refine body must contain API Verification rule {rule:?}"
        );
    }
}

#[test]
fn refine_api_verification_rules_present_in_skill_and_template_separately() {
    // The merged-body test cannot tell whether a rule was deleted from
    // `SKILL.md` alone or from `DESIGN_TEMPLATE.md` alone; check each file.
    let skill = include_str!("embedded_skills/refine/SKILL.md");
    let template = include_str!("embedded_skills/refine/DESIGN_TEMPLATE.md");
    for rule in [
        "API ≤ 40",
        "Version ≤ 20",
        "Reliance ≤ 80",
        "Evidence ≤ 100",
    ] {
        assert!(skill.contains(rule), "SKILL.md must contain {rule:?}");
        assert!(
            template.contains(rule),
            "DESIGN_TEMPLATE.md must contain {rule:?}"
        );
    }
    assert!(
        skill.contains("one claim per row"),
        "SKILL.md must require one claim per row"
    );
    assert!(
        template.contains("One claim per row"),
        "DESIGN_TEMPLATE.md must require one claim per row"
    );
    assert!(
        skill.contains("exactly five columns"),
        "SKILL.md gate must require five columns"
    );
    assert!(
        skill.contains("verbatim (byte-for-byte)"),
        "SKILL.md must require chat/draft identity"
    );
    assert!(
        template.contains("literal pipe"),
        "template must restrict `\\|` to literal pipes"
    );
    assert!(
        template.contains("<br>"),
        "template must ban `<br>` in cells"
    );
}

#[test]
fn non_refine_skills_are_not_expanded() {
    // Skills without the marker must not gain template content (no bloat).
    for skill in embedded_skills() {
        if skill.name == "refine" {
            continue;
        }
        let body = skill.body().expect("embedded skill must have a body");
        assert!(
            !body.contains("Fill out this template when writing a design spec draft"),
            "skill {} must not contain the design template",
            skill.name
        );
        assert!(
            !body.contains("{{include:"),
            "skill {} must not contain an unexpanded marker",
            skill.name
        );
    }
}

#[test]
fn expand_includes_replaces_known_marker() {
    let out = crate::skills::expand_includes("a\n{{include:T.md}}\nb", &[("T.md", "X\nY")]);
    assert_eq!(out, "a\nX\nY\nb\n");
}

#[test]
fn expand_includes_leaves_unknown_marker_and_plain_content() {
    let unknown = "a\n{{include:MISSING.md}}\nb";
    assert_eq!(
        crate::skills::expand_includes(unknown, &[("T.md", "X")]),
        "a\n{{include:MISSING.md}}\nb\n"
    );
    let plain = "no markers here\nsecond line";
    assert_eq!(
        crate::skills::expand_includes(plain, &[("T.md", "X")]),
        plain
    );
}

#[test]
fn embedded_template_fix_shape() {
    let task = include_str!("planning/templates/task_plan.md");
    assert!(
        task.contains("### Fix N: <gate>"),
        "template must prescribe the Fix heading shape"
    );
    assert!(
        task.contains("directly after the owning phase"),
        "template must state Fix placement"
    );
    assert!(
        task.contains("sequentially") && task.contains("no reuse"),
        "template must state sequential numbering"
    );
    assert!(
        task.contains("exactly one") && task.contains("Status:**"),
        "template must state one Status line"
    );
    assert!(
        task.contains("`## Current Phase` field value"),
        "template must name the Current Phase field"
    );
    let implement = embedded_skills()
        .into_iter()
        .find(|s| s.name == "implement")
        .expect("implement skill");
    let body = implement.body().expect("implement must have a body");
    assert!(
        body.contains("### Fix N: Acceptance"),
        "Acceptance gate must reference Fix shape"
    );
    assert!(
        body.contains("### Fix N: Review"),
        "Review gate must reference Fix shape"
    );
}
