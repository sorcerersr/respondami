//! Tests for `current_phase`.
//!
//! Covers the `(current, total)` pair, the resolution priority
//! (`in_progress` > Current Phase field > first blocked > first pending > 1),
//! and the no-plan `None` case.

use tempfile::TempDir;

use crate::planning::phase::{current_phase, PhasePair};
use crate::planning::state::{planning_root, ResolvedPlan, PLAN_FILE};

fn plan_with(dir: &std::path::Path, id: &str, content: &str) -> ResolvedPlan {
    let plan_dir = planning_root(dir).join(id);
    std::fs::create_dir_all(&plan_dir).unwrap();
    std::fs::write(plan_dir.join(PLAN_FILE), content).unwrap();
    ResolvedPlan {
        dir: plan_dir,
        scoped: true,
    }
}

#[test]
fn current_phase_no_plan_is_none() {
    let dir = TempDir::new().unwrap();
    let plan = ResolvedPlan {
        dir: planning_root(dir.path()).join("2026-11-29-x"),
        scoped: true,
    };
    assert!(current_phase(&plan).is_none());
}

#[test]
fn current_phase_no_phases_is_none() {
    let dir = TempDir::new().unwrap();
    let plan = plan_with(dir.path(), "2026-11-29-x", "no phases");
    assert!(current_phase(&plan).is_none());
}

#[test]
fn current_phase_in_progress_wins() {
    let dir = TempDir::new().unwrap();
    let content = "\
## Current Phase
Phase 1

### Phase 1: A
- **Status:** complete

### Phase 2: B
- **Status:** in_progress

### Phase 3: C
- **Status:** pending
";
    let plan = plan_with(dir.path(), "2026-11-29-x", content);
    assert_eq!(
        current_phase(&plan),
        Some(PhasePair {
            current: 2,
            total: 3
        })
    );
}

#[test]
fn current_phase_field_when_no_in_progress() {
    let dir = TempDir::new().unwrap();
    let content = "\
## Current Phase
Phase 3

### Phase 1: A
- **Status:** complete

### Phase 2: B
- **Status:** complete

### Phase 3: C
- **Status:** pending
";
    let plan = plan_with(dir.path(), "2026-11-29-x", content);
    assert_eq!(
        current_phase(&plan),
        Some(PhasePair {
            current: 3,
            total: 3
        })
    );
}

#[test]
fn current_phase_first_blocked_when_no_field_or_in_progress() {
    let dir = TempDir::new().unwrap();
    let content = "\
### Phase 1: A
- **Status:** complete

### Phase 2: B
- **Status:** blocked

### Phase 3: C
- **Status:** pending
";
    let plan = plan_with(dir.path(), "2026-11-29-x", content);
    assert_eq!(
        current_phase(&plan),
        Some(PhasePair {
            current: 2,
            total: 3
        })
    );
}

#[test]
fn current_phase_defaults_to_one() {
    // All complete, no field, no blocked/pending → default 1.
    let dir = TempDir::new().unwrap();
    let content = "\
### Phase 1: A
- **Status:** complete

### Phase 2: B
- **Status:** complete
";
    let plan = plan_with(dir.path(), "2026-11-29-x", content);
    assert_eq!(
        current_phase(&plan),
        Some(PhasePair {
            current: 1,
            total: 2
        })
    );
}
