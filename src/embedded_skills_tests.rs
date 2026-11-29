//! Tests for the embedded workflow skills and the R-12 collision-suffix rule.
//!
//! Covers: the four embedded skills parse (name/description/hooks), templates
//! are non-empty, and the collision rule (embedded keeps the canonical name,
//! project→`-project`, user→`-user`, recursive suffix, no silent drops,
//! user-vs-project keeps the user as `-user`).

use std::fs;

use tempfile::TempDir;

use crate::skills::{
    embedded_skills, load_skills, DiagnosticLevel, SkillSource,
};

// ---- embedded skills parse ----

#[test]
fn embedded_skills_are_four() {
    let skills = embedded_skills();
    assert_eq!(skills.len(), 4);
    let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"refine"));
    assert!(names.contains(&"implement"));
    assert!(names.contains(&"review"));
    assert!(names.contains(&"commit"));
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
        assert!(!body.trim().is_empty(), "skill {} has empty body", skill.name);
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
    make_skill(config_dir.path().join("skills").as_path(), "refine", "user refine");

    let (skills, diagnostics) = load_skills(config_dir.path(), cwd.path());

    // The embedded `refine` keeps the canonical name.
    let refine: Vec<&crate::skills::Skill> = skills
        .iter()
        .filter(|s| s.name == "refine")
        .collect();
    assert_eq!(refine.len(), 1);
    assert_eq!(refine[0].source, SkillSource::Embedded);

    // The user skill is renamed to `refine-user`.
    let renamed: Vec<&crate::skills::Skill> = skills
        .iter()
        .filter(|s| s.name == "refine-user")
        .collect();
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

    let review: Vec<&crate::skills::Skill> = skills
        .iter()
        .filter(|s| s.name == "review")
        .collect();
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
    make_skill(config_dir.path().join("skills").as_path(), "pdf", "user pdf");
    make_skill(
        cwd.path().join(".respondami").join("skills").as_path(),
        "pdf",
        "project pdf",
    );

    let (skills, _diagnostics) = load_skills(config_dir.path(), cwd.path());

    // Project has higher priority than user, so project keeps `pdf` and the
    // user is renamed to `pdf-user`.
    let pdf: Vec<&crate::skills::Skill> = skills
        .iter()
        .filter(|s| s.name == "pdf")
        .collect();
    assert_eq!(pdf.len(), 1);
    assert_eq!(pdf[0].source, SkillSource::Project);

    let renamed: Vec<&crate::skills::Skill> = skills
        .iter()
        .filter(|s| s.name == "pdf-user")
        .collect();
    assert_eq!(renamed.len(), 1);
    assert_eq!(renamed[0].source, SkillSource::Global);
}

#[test]
fn collision_no_silent_drops() {
    let config_dir = TempDir::new().unwrap();
    let cwd = TempDir::new().unwrap();
    // User + project both named `refine` (collides with embedded).
    make_skill(config_dir.path().join("skills").as_path(), "refine", "user refine");
    make_skill(
        cwd.path().join(".respondami").join("skills").as_path(),
        "refine",
        "project refine",
    );

    let (skills, _diagnostics) = load_skills(config_dir.path(), cwd.path());

    // 4 embedded + 2 renamed = 6 total. No skill is dropped.
    assert_eq!(skills.len(), 6);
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
    assert!(gate.contains("`agent` tool"), "gate must use the agent tool");
    assert!(gate.contains("`agent: review`"), "gate must name the review subagent");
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
