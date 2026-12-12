//! End-to-end tests for the VCC compaction strategy.

use super::CompactionStrategy;
use super::vcc::{VccCompaction, wrap_long_lines};
use crate::provider::{
    ChatChunk, ChatRequest, CompletionResponse, Provider, ProviderError, ProviderTrait,
};
use crate::session::{AgentMessage, SessionEntry};
use async_trait::async_trait;

/// A provider that never streams (VCC is LLM-free, so it is never called).
struct NoopProvider;

#[async_trait]
impl ProviderTrait for NoopProvider {
    fn clone_box(&self) -> Box<dyn ProviderTrait> {
        Box::new(NoopProvider)
    }
    async fn stream_chat(
        &self,
        _req: &ChatRequest,
        _tx: tokio::sync::mpsc::Sender<ChatChunk>,
        _cancel_rx: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), ProviderError> {
        unimplemented!("NoopProvider does not stream")
    }
    async fn complete(&self, _req: &ChatRequest) -> Result<CompletionResponse, ProviderError> {
        unimplemented!("NoopProvider does not complete")
    }
    async fn ping(&self, _model: &str) -> Result<(), ProviderError> {
        Ok(())
    }
    async fn list_models(&self) -> Result<Vec<crate::provider::DiscoveredModel>, ProviderError> {
        Ok(Vec::new())
    }
}

fn provider() -> Provider {
    Provider::from_trait(Box::new(NoopProvider))
}

fn session_with_turns(n: usize) -> Vec<SessionEntry> {
    let mut entries = vec![SessionEntry::new_session(
        "s".into(),
        "t".into(),
        "/".into(),
        "m".into(),
        4096,
    )];
    for i in 0..n {
        entries.push(SessionEntry::new_message(
            None,
            AgentMessage::user(format!("user turn {i}")),
        ));
        entries.push(SessionEntry::new_message(
            None,
            AgentMessage::assistant(format!("reply {i}"), String::new(), vec![], None),
        ));
    }
    entries
}

#[tokio::test]
async fn vcc_compute_produces_summary_and_cut() {
    let entries = session_with_turns(5);
    let config = crate::config::Config::default();
    let plan = VccCompaction
        .compute(
            provider(),
            config,
            entries,
            std::env::current_dir().unwrap(),
            vec![],
            None,
        )
        .await
        .unwrap();
    assert_ne!(plan.summary, String::new());
    assert!(plan.cut_index > 0);
    assert!(plan.tokens_before > 0);
}

#[tokio::test]
async fn vcc_compute_keep_zero_compact_all() {
    let entries = session_with_turns(5);
    let config = crate::config::Config::default();
    let plan = VccCompaction
        .compute(
            provider(),
            config,
            entries,
            std::env::current_dir().unwrap(),
            vec![],
            Some(0),
        )
        .await
        .unwrap();
    // Compact-all: cut at the end (sentinel handled by apply_compaction).
    assert!(plan.cut_index >= 10);
}

#[tokio::test]
async fn vcc_compute_too_few_is_noop() {
    let entries = session_with_turns(1);
    let config = crate::config::Config::default();
    let result = VccCompaction
        .compute(
            provider(),
            config,
            entries,
            std::env::current_dir().unwrap(),
            vec![],
            None,
        )
        .await;
    let _ = result.unwrap_err();
}

#[tokio::test]
async fn vcc_compute_empty_session_is_clean_error() {
    // Empty entries used to underflow `entries.len() - live_start` (M-5).
    let config = crate::config::Config::default();
    let result = VccCompaction
        .compute(
            provider(),
            config,
            vec![],
            std::env::current_dir().unwrap(),
            vec![],
            None,
        )
        .await;
    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("No messages"),
        "expected 'No messages to compact', got: {err}"
    );
}

#[tokio::test]
async fn vcc_compute_merges_previous_compaction() {
    let mut entries = session_with_turns(3);
    let kept_id = entries[1].id();
    let prev = "[Session Goal]\n- old goal\n\n---\n\n[user] old line";
    entries.push(SessionEntry::new_compaction(
        None,
        prev.to_string(),
        kept_id,
        100,
    ));
    entries.push(SessionEntry::new_message(
        None,
        AgentMessage::user("new turn".to_string()),
    ));
    entries.push(SessionEntry::new_message(
        None,
        AgentMessage::assistant("new reply".to_string(), String::new(), vec![], None),
    ));

    let config = crate::config::Config::default();
    let plan = VccCompaction
        .compute(
            provider(),
            config,
            entries,
            std::env::current_dir().unwrap(),
            vec![],
            None,
        )
        .await
        .unwrap();
    assert!(plan.summary.contains("old goal") || plan.summary.contains("new turn"));
}

/// Build the H-1 scenario: main turns → subagent block → subagent
/// compaction (newest Compaction entry) → more main turns.
fn session_with_subagent_compaction() -> Vec<SessionEntry> {
    let mut entries = session_with_turns(3);
    entries.push(SessionEntry::new_subagent_message(
        "sub_1".to_string(),
        None,
        AgentMessage::user("subagent task".to_string()),
    ));
    entries.push(SessionEntry::new_subagent_message(
        "sub_1".to_string(),
        None,
        AgentMessage::assistant("subagent reply".to_string(), String::new(), vec![], None),
    ));
    entries.push(SessionEntry::new_subagent_compaction(
        "sub_1".to_string(),
        None,
        "SUBAGENT-SUMMARY".to_string(),
        String::new(),
        100,
    ));
    entries.push(SessionEntry::new_message(
        None,
        AgentMessage::user("user turn after subagent".to_string()),
    ));
    entries.push(SessionEntry::new_message(
        None,
        AgentMessage::assistant(
            "reply after subagent".to_string(),
            String::new(),
            vec![],
            None,
        ),
    ));
    entries
}

#[tokio::test]
async fn vcc_compute_with_subagent_compaction_keeps_main_history() {
    // H-1 end-to-end: the subagent compaction must not hijack the live
    // window. The plan's cut must leave the pre-subagent main entries in
    // the compacted prefix (covered by the summary), and the kept tail
    // must contain the post-subagent main entries — never a rewrite that
    // drops main history the summary never covered.
    let entries = session_with_subagent_compaction();
    let config = crate::config::Config::default();
    let plan = VccCompaction
        .compute(
            provider(),
            config,
            entries.clone(),
            std::env::current_dir().unwrap(),
            vec![],
            None,
        )
        .await
        .unwrap();

    // Simulate `apply_compaction`'s rewrite: [header, compaction, entries[cut..]].
    let kept_tail = &entries[plan.cut_index..];
    // The post-subagent main turn survives in the kept tail.
    assert!(
        kept_tail.iter().any(|e| matches!(
            e,
            SessionEntry::Message { message: AgentMessage::User { content, .. }, subagent_id: None, .. }
                if content == "user turn after subagent"
        )),
        "post-subagent main turn must survive in the kept tail"
    );
    // The pre-subagent main history is inside the compacted prefix, so it
    // is summarized rather than silently dropped.
    let prefix = &entries[..plan.cut_index];
    assert!(
        prefix.iter().any(|e| matches!(
            e,
            SessionEntry::Message { message: AgentMessage::User { content, .. }, subagent_id: None, .. }
                if content == "user turn 0"
        )),
        "pre-subagent main history must be in the compacted prefix"
    );
    assert!(plan.cut_index >= 1);
}

#[tokio::test]
async fn vcc_compute_ignores_subagent_previous_summary() {
    // M-13 regression: a newer subagent compaction must not be treated as
    // the main session's previous summary.
    let mut entries = session_with_turns(3);
    let kept_id = entries[1].id();
    entries.push(SessionEntry::new_compaction(
        None,
        "MAIN-SUMMARY old goal".to_string(),
        kept_id,
        100,
    ));
    entries.push(SessionEntry::new_subagent_compaction(
        "sub_1".to_string(),
        None,
        "SUBAGENT-SUMMARY unrelated subagent content".to_string(),
        String::new(),
        100,
    ));
    entries.push(SessionEntry::new_message(
        None,
        AgentMessage::user("new turn".to_string()),
    ));
    entries.push(SessionEntry::new_message(
        None,
        AgentMessage::assistant("new reply".to_string(), String::new(), vec![], None),
    ));

    let config = crate::config::Config::default();
    let plan = VccCompaction
        .compute(
            provider(),
            config,
            entries,
            std::env::current_dir().unwrap(),
            vec![],
            None,
        )
        .await
        .unwrap();
    assert!(
        !plan.summary.contains("SUBAGENT-SUMMARY"),
        "subagent summary must not bleed into the main summary"
    );
}

#[test]
fn vcc_config_defaults() {
    let config = crate::config::Config::default();
    assert_eq!(config.compaction.mode, crate::config::CompactionMode::Vcc);
    assert!(config.compaction.vcc.smart_keep_tail);
    assert_eq!(config.compaction.vcc.brief_budget_tokens, 1100);
}

#[test]
fn wrap_long_lines_boundary_mid_cjk_char() {
    // 118 ASCII bytes + one 3-byte CJK char: the 120-byte cut lands
    // mid-character. Panics before the floor_char_boundary fix.
    let line = format!("{} 你好", "a".repeat(118));
    let out = wrap_long_lines(&line, 120);
    for wrapped in out.lines() {
        assert!(wrapped.len() <= 120);
    }
    assert!(out.contains('好'));
}
