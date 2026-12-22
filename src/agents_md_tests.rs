use std::fs;
use std::io;
use tempfile::TempDir;

use crate::agents_md::{agents_md_target, load_agents_md};

#[test]
fn load_agents_md_not_found() {
    let dir = TempDir::new().unwrap();
    let result = load_agents_md(dir.path());
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), None);
}

#[test]
fn load_agents_md_root() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("AGENTS.md"), "# Project Rules\nBe nice.").unwrap();
    let (content, path) = load_agents_md(dir.path()).unwrap().unwrap();
    assert!(content.contains("Project Rules"));
    assert!(content.contains("Be nice."));
    assert!(path.to_string_lossy().contains("AGENTS.md"));
}

#[test]
fn load_agents_md_hidden_fallback() {
    let dir = TempDir::new().unwrap();
    let hidden = dir.path().join(".respondami");
    fs::create_dir_all(&hidden).unwrap();
    fs::write(hidden.join("AGENTS.md"), "# Hidden Rules").unwrap();
    let (content, path) = load_agents_md(dir.path()).unwrap().unwrap();
    assert!(content.contains("Hidden Rules"));
    assert!(path.to_string_lossy().contains(".respondami"));
}

#[test]
fn load_agents_md_root_priority() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("AGENTS.md"), "# Root Rules").unwrap();
    let hidden = dir.path().join(".respondami");
    fs::create_dir_all(&hidden).unwrap();
    fs::write(hidden.join("AGENTS.md"), "# Hidden Rules").unwrap();
    let (content, path) = load_agents_md(dir.path()).unwrap().unwrap();
    assert!(content.contains("Root Rules"));
    assert!(!content.contains("Hidden Rules"));
    assert!(!path.to_string_lossy().contains(".respondami"));
}

#[test]
fn load_agents_md_empty_file() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("AGENTS.md"), "").unwrap();
    let result = load_agents_md(dir.path());
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), None);
}

#[test]
fn load_agents_md_whitespace_only() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("AGENTS.md"), "   \n\n  ").unwrap();
    let result = load_agents_md(dir.path());
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), None);
}

/// L-8 regression: an empty (or whitespace-only) root AGENTS.md must fall
/// through to the `.respondami/AGENTS.md` fallback rather than short-circuiting
/// to `None`.
#[test]
fn load_agents_md_empty_root_falls_to_hidden() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("AGENTS.md"), "").unwrap();
    let hidden = dir.path().join(".respondami");
    fs::create_dir_all(&hidden).unwrap();
    fs::write(hidden.join("AGENTS.md"), "# Hidden Rules").unwrap();
    let (content, path) = load_agents_md(dir.path()).unwrap().unwrap();
    assert!(content.contains("Hidden Rules"));
    assert!(path.to_string_lossy().contains(".respondami"));
}

#[test]
fn load_agents_md_read_error() {
    // On Unix, create a file with no read permissions.
    // On Windows, this test is skipped (permission model differs).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("AGENTS.md");
        fs::write(&path, "secret").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let result = load_agents_md(dir.path());
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[cfg(not(unix))]
    {
        // Placeholder — test runs but doesn't assert on non-Unix
        let dir = TempDir::new().unwrap();
        let _ = load_agents_md(dir.path());
    }
}

// ---------------------------------------------------------------------------
// agents_md_target: create/update decision for the unified interview entry
// ---------------------------------------------------------------------------

#[test]
fn agents_md_target_none_when_absent() {
    let dir = TempDir::new().unwrap();
    assert_eq!(agents_md_target(dir.path()).unwrap(), None);
}

#[test]
fn agents_md_target_root_file() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("AGENTS.md"), "# Rules").unwrap();
    assert_eq!(
        agents_md_target(dir.path()).unwrap(),
        Some(dir.path().join("AGENTS.md"))
    );
}

#[test]
fn agents_md_target_hidden_only() {
    let dir = TempDir::new().unwrap();
    let hidden = dir.path().join(".respondami");
    fs::create_dir_all(&hidden).unwrap();
    fs::write(hidden.join("AGENTS.md"), "# Hidden").unwrap();
    assert_eq!(
        agents_md_target(dir.path()).unwrap(),
        Some(hidden.join("AGENTS.md"))
    );
}

#[test]
fn agents_md_target_root_wins_over_hidden() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("AGENTS.md"), "# Root").unwrap();
    let hidden = dir.path().join(".respondami");
    fs::create_dir_all(&hidden).unwrap();
    fs::write(hidden.join("AGENTS.md"), "# Hidden").unwrap();
    assert_eq!(
        agents_md_target(dir.path()).unwrap(),
        Some(dir.path().join("AGENTS.md"))
    );
}

#[test]
fn agents_md_target_empty_root_is_none() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("AGENTS.md"), "   \n").unwrap();
    assert_eq!(agents_md_target(dir.path()).unwrap(), None);
}

#[test]
#[cfg(unix)]
fn agents_md_target_unreadable_is_err() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("AGENTS.md");
    fs::write(&path, "secret").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    // Root bypasses file permissions, so the read would succeed; skip
    // rather than fail spuriously in root-run environments.
    if fs::read(&path).is_ok() {
        return;
    }
    assert_eq!(
        agents_md_target(dir.path()).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
}

// ---------------------------------------------------------------------------
// agents-md skill content invariants + docs drift guard
// ---------------------------------------------------------------------------

fn agents_md_skill_body() -> String {
    crate::skills::embedded_skills()
        .into_iter()
        .find(|s| s.name == "agents-md")
        .expect("agents-md embedded skill")
        .body()
        .expect("agents-md skill body")
}

#[test]
fn agents_md_skill_has_template_headings() {
    let body = agents_md_skill_body();
    for heading in [
        "## Commands",
        "## Stack",
        "## Code style",
        "## Architecture constraints",
        "## Boundaries",
        "## Git",
        "## Pointers",
    ] {
        assert!(body.contains(heading), "missing heading {heading}");
    }
}

#[test]
fn agents_md_skill_has_length_target() {
    let body = agents_md_skill_body();
    assert!(body.contains("40–100"), "missing 40-100 target");
    assert!(body.contains("150"), "missing 150 ceiling");
}

#[test]
fn agents_md_skill_has_interview_contract() {
    let body = agents_md_skill_body();
    // One question at a time, probe before ask, approval gate, audit verdicts.
    assert!(body.contains("One question at a time"));
    assert!(body.contains("only after explicit user approval"));
    assert!(body.contains("**Probe."));
    assert!(body.contains("**keep**"));
    assert!(body.contains("**drop**"));
    assert!(body.contains("**rewrite**"));
    assert!(body.contains("no changes needed"));
    assert!(body.contains("Never invent"));
}

#[test]
fn agents_md_skill_has_drop_list() {
    let body = agents_md_skill_body();
    // Terms must sit in the forbidden Drop-list, not just anywhere in the
    // body (a term migrating into the template would still pass a bare
    // contains check). Slice from the marker and search only that section.
    let drop_section = body
        .split_once("**Drop-list.**")
        .map(|(_, rest)| rest)
        .expect("skill must have a Drop-list");
    for term in ["directory trees", "File Map", "dependency lists"] {
        assert!(drop_section.contains(term), "missing drop-list term {term}");
    }
}

#[test]
fn agents_md_skill_description_mentions_activation() {
    let skill = crate::skills::embedded_skills()
        .into_iter()
        .find(|s| s.name == "agents-md")
        .expect("agents-md embedded skill");
    assert!(skill.description.contains("activate_skill"));
}

#[test]
fn docs_best_practices_matches_skill_invariants() {
    const DOC: &str = include_str!("../docs/agents-md-best-practices.md");
    let body = agents_md_skill_body();
    for heading in [
        "## Commands",
        "## Stack",
        "## Code style",
        "## Architecture constraints",
        "## Boundaries",
        "## Git",
        "## Pointers",
    ] {
        assert!(DOC.contains(heading), "doc missing heading {heading}");
        assert!(body.contains(heading), "skill missing heading {heading}");
    }
    assert!(DOC.contains("40–100"), "doc missing length target");
    assert!(DOC.contains("150"), "doc missing ceiling");
    for term in ["directory trees", "File Map", "dependency lists"] {
        assert!(DOC.contains(term), "doc missing drop-list term {term}");
    }
    for url in [
        "https://agents.md/",
        "https://www.betterclaw.io/blog/agents-md-best-practices",
        "https://aaif.io/blog/writing-an-effective-agents-md",
        "https://ro14nd.de/what-goes-in-agents-md/",
        "https://www.philschmid.de/writing-good-agents",
    ] {
        assert!(DOC.contains(url), "doc missing source {url}");
    }
}
