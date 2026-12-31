//! Tool registry and execution framework.
//!
//! Provides `ToolRegistry` for registering and executing tools, `CancelGuard`
//! for cooperative cancellation, and the `ToolHandler` trait for tool implementations.
//!
//! Rust guideline compliant 2026-02-21

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::image::ImageContent;

/// Lightweight cancellation guard for tool execution.
///
/// Clone is cheap (Arc clone). `is_cancelled()` is lock-free.
/// `cancel()` sets the flag — all clones see it immediately.
#[derive(Debug, Clone, Default)]
pub struct CancelGuard {
    inner: Arc<AtomicBool>,
}

impl CancelGuard {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Check if cancellation has been requested.
    /// Lock-free — safe to call from any context.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.inner.load(Ordering::Relaxed)
    }

    /// Request cancellation. All clones of this guard see the change.
    pub fn cancel(&self) {
        self.inner.store(true, Ordering::Relaxed);
    }
}

mod activate_skill;
mod bash;
mod edit;
pub(crate) mod edit_diff;
mod file_queue;
mod find;
mod grep;
mod ls;
mod plan_tools;
mod read;
pub mod rtk;
mod search_common;
mod write;

pub(crate) use bash::sanitize_binary;
pub(crate) use bash::strip_ansi;
pub(crate) use bash::truncate_to_bytes;

#[cfg(test)]
mod edit_diff_tests;

#[cfg(test)]
mod read_tests;

#[cfg(test)]
mod write_tests;

#[cfg(test)]
mod activate_skill_tests;
#[cfg(test)]
mod bash_tests;
#[cfg(test)]
mod file_queue_tests;
#[cfg(test)]
mod find_tests;
#[cfg(test)]
mod grep_tests;
#[cfg(test)]
mod ls_tests;
#[cfg(test)]
mod mod_tests;
#[cfg(test)]
mod rtk_tests;
#[cfg(test)]
mod search_common_tests;

/// The output of a tool execution.
///
/// `content` is the text result (model + TUI). `images` carries normalized
/// image payloads for vision support — only the `read` tool may populate this.
/// The field is additive and backward-compatible: existing tools return an
/// empty vec.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageContent>,
}

impl ToolOutput {
    /// Create a text-only output (no images).
    #[must_use]
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            images: Vec::new(),
        }
    }
}

/// Write `content` to `path` atomically (review L-12): write a sibling temp
/// file, fsync it, then rename over the target. A crash, OOM-kill, or
/// disk-full mid-write leaves the previous file intact instead of a
/// truncated/partial overwrite. The temp file lives in the same directory so
/// the rename stays on one filesystem.
///
/// Symlinks are written *through* (review M-1/pass-20): if `path` is a
/// symlink, the link target is resolved and written there, preserving the
/// link itself. The target's permission bits are preserved when it exists
/// (review H-1/pass-20), so editing a `+x` script or a `0600` file does not
/// change its mode.
pub(crate) async fn atomic_write(path: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::AtomicU64;
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    // Write through symlinks: rename over a symlink replaces the link with a
    // regular file, destroying it. Resolve to the link target instead.
    // Dangling links resolve via `read_link` + parent join (review
    // M-1/pass-22): `canonicalize` fails with NotFound on a dangling link,
    // but writing through it must still create the target.
    let resolved = match tokio::fs::symlink_metadata(path).await {
        Ok(md) if md.file_type().is_symlink() => match tokio::fs::canonicalize(path).await {
            Ok(target) => target,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let link_target = tokio::fs::read_link(path).await.map_err(|e| {
                    std::io::Error::other(format!("cannot read symlink {}: {e}", path.display()))
                })?;
                match path.parent() {
                    Some(p) if !p.as_os_str().is_empty() => p.join(link_target),
                    _ => link_target,
                }
            }
            Err(e) => {
                return Err(std::io::Error::other(format!(
                    "cannot resolve symlink {}: {e}",
                    path.display()
                )));
            }
        },
        _ => path.to_path_buf(),
    };
    let path = &resolved;

    // Preserve the target's permission bits (review H-1/pass-20): a fresh
    // temp file gets the process umask (~0644), which would strip +x from
    // scripts or widen 0600 files.
    let existing_mode = tokio::fs::metadata(&path)
        .await
        .ok()
        .map(|m| m.permissions());

    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let file_name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("path has no file name"))?;
    // PID + counter + random (review L-2/pass-19): the counter is
    // process-local, so two processes writing the same path could otherwise
    // produce identical temp names.
    let nonce = fastrand::u64(..) ^ COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp_name = format!(
        ".{}.tmp.{}.{}",
        file_name.to_string_lossy(),
        std::process::id(),
        nonce
    );
    let temp = parent.map_or_else(
        || std::path::PathBuf::from(&temp_name),
        |dir| dir.join(&temp_name),
    );

    let result = async {
        use tokio::fs::OpenOptions;
        use tokio::io::AsyncWriteExt;
        // create_new (O_EXCL) (review M-1/pass-21): never follow or truncate
        // a pre-existing/raced file at the temp path.
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .await?;
        // Propagate chmod failures (review M-3/pass-21): silently ignoring
        // them could widen a 0600 file to the umask default.
        if let Some(mode) = existing_mode {
            tokio::fs::set_permissions(&temp, mode).await?;
        }
        file.write_all(content).await?;
        file.sync_all().await?;
        drop(file);
        tokio::fs::rename(&temp, path).await?;
        // Best-effort parent-directory fsync (review L-1/pass-19): persists
        // the rename itself against power loss. Ignored where dir fsync is
        // unsupported (Windows).
        if let Some(dir) = parent
            && let Ok(dir_file) = tokio::fs::File::open(dir).await
        {
            let _ = dir_file.sync_all().await;
        }
        Ok(())
    }
    .await;

    if result.is_err() {
        let _ = tokio::fs::remove_file(&temp).await;
    }
    result
}

/// Definition of a tool.
#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub schema: serde_json::Value,
}

/// Trait for tool handlers.
#[async_trait]
pub trait ToolHandler: Send + Sync {
    /// Execute the tool with arguments.
    ///
    /// `output_tx` is an optional channel for streaming incremental output.
    /// Tools that support streaming (e.g. bash) send chunks via this channel.
    /// Tools that don't support streaming ignore it.
    /// `cancel` is a cancellation guard — check `cancel.is_cancelled()` after every
    /// `await` point and return early if cancelled.
    async fn execute(
        &self,
        args: serde_json::Value,
        cwd: &Path,
        output_tx: Option<&mpsc::Sender<String>>,
        cancel: &CancelGuard,
    ) -> anyhow::Result<ToolOutput>;
}

/// Registry of available tools.
///
/// `Arc` is used instead of `Box` so that `ToolRegistry` can be cloned cheaply.
/// Tool handlers are stateless singletons, so `Arc` is the right choice.
#[derive(Clone)]
pub struct ToolRegistry {
    pub tools: HashMap<String, Arc<dyn ToolHandler>>,
    pub definitions: Vec<ToolDef>,
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolRegistry")
            .field("tools", &self.tools.keys().collect::<Vec<_>>())
            .field("definitions", &self.definitions)
            .finish()
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRegistry {
    #[must_use]
    pub fn new() -> Self {
        let mut registry = Self {
            tools: HashMap::new(),
            definitions: Vec::new(),
        };
        registry.register(read::ReadTool);
        registry.register(write::WriteTool);
        registry.register(edit::EditTool);
        registry.register(bash::BashTool);
        registry.register(find::FindTool);
        registry.register(grep::GrepTool);
        registry.register(ls::LsTool);
        registry.register(activate_skill::ActivateSkillTool);
        registry.register(plan_tools::PlanInitTool);
        registry.register(plan_tools::PlanResolveTool);
        registry.register(plan_tools::PlanCheckTool);
        registry.register(plan_tools::PlanAttestTool);
        registry.register(plan_tools::PlanSetActiveTool);
        registry.register(crate::agent::subagents::AgentTool);
        registry
    }

    fn register<H: ToolHandler + ToolDefinition + 'static>(&mut self, handler: H) {
        let (name, description, schema) = handler.definition();
        self.tools.insert(name.clone(), Arc::new(handler));
        self.definitions.push(ToolDef {
            name,
            description,
            schema,
        });
    }

    /// Get tool info for building the LLM request.
    #[must_use]
    pub fn get_definitions(&self) -> &[ToolDef] {
        &self.definitions
    }

    /// Execute a tool by name.
    ///
    /// `output_tx` is an optional channel for streaming incremental output.
    /// `cancel` is a cancellation guard — passed to the tool handler.
    ///
    /// # Errors
    ///
    /// - Returns an error if no tool with the given name is registered.
    /// - Propagates errors from the tool handler (I/O, timeout, etc.).
    pub async fn execute(
        &self,
        name: &str,
        args: serde_json::Value,
        cwd: &Path,
        output_tx: Option<&mpsc::Sender<String>>,
        cancel: &CancelGuard,
    ) -> anyhow::Result<ToolOutput> {
        match self.tools.get(name) {
            Some(handler) => handler.execute(args, cwd, output_tx, cancel).await,
            None => Err(anyhow::anyhow!("Unknown tool: {name}")),
        }
    }
}

/// Trait for tools to provide their definition.
pub trait ToolDefinition {
    fn definition(&self) -> (String, String, serde_json::Value);
}
