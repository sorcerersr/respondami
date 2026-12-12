//! Tests for the width-aware header/target truncation helpers (R-2).
//!
//! `FilledHeaderBar` drops overflowing characters silently, so every cut has
//! to happen before the string is built. These cover the budget arithmetic at
//! its edges: zero width, exact fit, a suffix that cannot fit, the `/`-boundary
//! path cut, and the grapheme clusters where a per-character width sum disagrees
//! with the string's own measure.
//!
//! Rust guideline compliant 2026-12-06

use super::{TruncCut, compose_header, head_truncate, tail_truncate};
use unicode_width::UnicodeWidthStr;

#[test]
fn head_truncate_fits_returns_unchanged() {
    assert_eq!(head_truncate("src/main.rs", 20), "src/main.rs");
    assert_eq!(head_truncate("src/main.rs", 11), "src/main.rs");
}

#[test]
fn head_truncate_zero_budget_is_empty() {
    assert_eq!(head_truncate("src/main.rs", 0), "");
}

#[test]
fn head_truncate_cuts_on_slash_boundary() {
    // The raw tail would be "call/mod.rs"; the leading partial segment is
    // dropped so no path name is split mid-word.
    assert_eq!(
        head_truncate("src/tui/messages/tool_call/mod.rs", 12),
        "…mod.rs"
    );
}

#[test]
fn head_truncate_falls_back_without_slash() {
    assert_eq!(head_truncate("abcdefghijklmnop", 5), "…mnop");
}

#[test]
fn head_truncate_respects_display_width() {
    // 6 CJK chars = 12 columns; budget 5 leaves room for 4, i.e. the last two
    // chars, plus the ellipsis: 1 + 4 = 5.
    assert_eq!(head_truncate("日本語テスト", 5), "…スト");
    assert_eq!(head_truncate("日本語テスト", 5).width(), 5);
}

#[test]
fn tail_truncate_fits_returns_unchanged() {
    assert_eq!(tail_truncate("git status", 20), "git status");
}

#[test]
fn tail_truncate_zero_budget_is_empty() {
    assert_eq!(tail_truncate("git status", 0), "");
}

#[test]
fn tail_truncate_keeps_head() {
    assert_eq!(
        tail_truncate("git status --short && ls -la", 10),
        "git statu…"
    );
    assert_eq!(
        tail_truncate("git status --short && ls -la", 10).width(),
        10
    );
}

#[test]
fn compose_header_fits_verbatim() {
    assert_eq!(
        compose_header("read: ", "src/main.rs", " :1-50", 40, TruncCut::Head),
        "read: src/main.rs :1-50"
    );
}

#[test]
fn compose_header_zero_width_is_empty() {
    assert_eq!(compose_header("read: ", "a.rs", "", 0, TruncCut::Head), "");
    assert_eq!(compose_header("read: ", "a.rs", "", 1, TruncCut::Head), "");
}

#[test]
fn compose_header_truncates_path_and_keeps_range() {
    let long = "src/tui/messages/tool_call/subagent.rs";
    let got = compose_header("read: ", long, " :100-149", 30, TruncCut::Head);
    assert!(got.starts_with("read: …"), "unexpected: {got:?}");
    assert!(got.ends_with(" :100-149"), "range lost: {got:?}");
    assert!(
        got.width() <= 29,
        "overflowed: {got:?} ({} cols)",
        got.width()
    );
}

#[test]
fn compose_header_keeps_command_head() {
    let long = "cargo clippy --all-targets --all-features -- -D warnings";
    let got = compose_header("bash: ", long, "", 20, TruncCut::Tail);
    assert!(got.starts_with("bash: cargo"), "unexpected: {got:?}");
    assert!(got.ends_with('…'), "missing marker: {got:?}");
    assert!(got.width() <= 19, "overflowed: {got:?}");
}

#[test]
fn compose_header_drops_range_before_truncating_path() {
    // The range cannot fit on its own, so it is dropped rather than the path.
    let got = compose_header("read: ", "a.rs", &" :0".repeat(20), 10, TruncCut::Head);
    assert!(!got.contains("0000"), "range survived: {got:?}");
    assert!(got.width() <= 9, "overflowed: {got:?}");
}

#[test]
fn compose_header_never_overflows_once_the_prefix_fits() {
    for width in 8..24 {
        let got = compose_header(
            "read: ",
            "src/tui/messages/tool_call/mod.rs",
            " :100-149",
            width,
            TruncCut::Head,
        );
        assert!(
            got.width() <= width.saturating_sub(1),
            "width {width}: {got:?}"
        );
    }
}

#[test]
fn compose_header_tiny_widths_do_not_panic() {
    // Below the prefix width nothing useful can be shown; the widget drops the
    // overflow, so the prefix is emitted verbatim rather than mangled.
    for width in 0..8 {
        let _ = compose_header("read: ", "src/main.rs", " :1-50", width, TruncCut::Head);
    }
}

// ---------------------------------------------------------------------------
// Grapheme-cluster widths (review pass 3, M-1)
// ---------------------------------------------------------------------------

// `UnicodeWidthStr::width` is a context-carrying right-fold (`width_in_str(c,
// next_info)`), so it disagrees with a sum of per-character widths on emoji +
// variation-selector, keycap, and ZWJ sequences. The cut has to be measured with
// the same function the budget is stated in, or the helpers hand back a string
// wider than `budget` — which `FilledHeaderBar` then drops character by
// character, silently.

/// `❤️` (U+2764 + U+FE0F) measures *wider* as a string (3) than as a sum of its
/// chars (2), so a per-char accumulation keeps one char too many and the result
/// overflows the budget. Verified red against the pre-fix algorithm.
#[test]
fn head_truncate_never_exceeds_budget_with_variation_selectors() {
    for budget in 1..=12 {
        let got = head_truncate("a\u{2764}\u{FE0F}", budget);
        assert!(
            got.width() <= budget,
            "budget {budget}: {got:?} is {} cols",
            got.width()
        );
    }
}

/// The same divergence in the tail direction, where it overflows across a whole
/// run of budgets (verified red: 6 violations at budgets 8–13 before the fix).
#[test]
fn tail_truncate_never_exceeds_budget_with_variation_selectors() {
    let cmd = "cargo \u{23F1}\u{FE0F} --long-flag-name";
    for budget in 1..=14 {
        let got = tail_truncate(cmd, budget);
        assert!(
            got.width() <= budget,
            "budget {budget}: {got:?} is {} cols",
            got.width()
        );
    }
}

/// Grapheme clusters that *over*-count per char: a ZWJ family emoji is **2
/// columns but 6 per char**, a skin-tone modifier is 2 columns but 4. The
/// per-char first pass therefore stops early and leaves columns unused — it
/// returns 3 columns for a budget of 5. That is a pre-existing limitation (the
/// first-pass loop predates the fix and only the correction direction changed),
/// so this test pins the contract that actually holds — never *over* — and notes
/// where it falls short. Keycap sequences measure the same either way
/// (`1` + U+20E3 = 1 + 0), so they ride along as breadth.
#[test]
fn truncate_helpers_stay_in_budget_on_grapheme_clusters() {
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
    assert_eq!(
        family.width(),
        2,
        "precondition: the family measures 2 cols"
    );
    let wave = "\u{1F44B}\u{1F3FD}";
    assert_eq!(wave.width(), 2, "precondition: skin-tone wave is 2 cols");

    for budget in 1..=12 {
        let t = tail_truncate(&format!("{family}abcdef"), budget);
        assert!(t.width() <= budget, "tail budget {budget}: {t:?}");
        let h = head_truncate(&format!("{wave}abcdef"), budget);
        assert!(h.width() <= budget, "head budget {budget}: {h:?}");
        let h2 = head_truncate(&format!("src/{family}.rs"), budget);
        assert!(h2.width() <= budget, "head path budget {budget}: {h2:?}");
        let k = tail_truncate("1\u{20E3}2\u{20E3}3\u{20E3}4\u{20E3}", budget);
        assert!(k.width() <= budget, "keycap budget {budget}: {k:?}");
    }

    // Documented shortfall, asserted so a future change that closes it has to
    // come here: a budget of 4 keeps the 2-column family plus `…` = 3 columns.
    // The correction loop only backs off, never advances, so the column the
    // ZWJ cluster would have saved is left on the table.
    let under = tail_truncate(&format!("{family}abcdef"), 4);
    assert_eq!(under.width(), 3, "known under-use: {under:?}");
}

/// `compose_header` promises the finished header fits `width - 1`, but only when
/// the prefix itself fits — the smallest width that satisfies `prefix.width() <=
/// width - 1`. Below that `budget` saturates to 0 and the prefix goes out
/// verbatim for the widget to drop (see `compose_header_tiny_widths_do_not_panic`).
/// An emoji target must not break the promise at any width where it applies.
#[test]
fn compose_header_fits_with_emoji_target() {
    const PREFIX: &str = "bash: ";
    let min_width = PREFIX.width() + 1;
    for width in min_width..=40 {
        let got = compose_header(
            PREFIX,
            "cargo test \u{2764}\u{FE0F} --release --all-features --very-long-flag",
            "",
            width,
            TruncCut::Tail,
        );
        assert!(
            got.width() <= width.saturating_sub(1),
            "width {width}: {got:?} is {} cols",
            got.width()
        );
    }
}
