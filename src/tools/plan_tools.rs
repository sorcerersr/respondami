//! Planning tools.
//!
//! These tools are intercepted by the agent loop (native planning module) and
//! never reach these handlers. They exist in the registry only so the model
//! knows they are available.

use super::{ToolDefinition, ToolHandler, ToolOutput};
use async_trait::async_trait;
use std::path::Path;
use tokio::sync::mpsc;

/// `plan_init`: create a new plan.
#[derive(Debug)]
pub struct PlanInitTool;

#[async_trait]
impl ToolHandler for PlanInitTool {
    async fn execute(
        &self,
        _args: serde_json::Value,
        _cwd: &Path,
        _output_tx: Option<&mpsc::Sender<String>>,
        _cancel: &super::CancelGuard,
    ) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput::text("plan_init intercepted"))
    }
}

impl ToolDefinition for PlanInitTool {
    fn definition(&self) -> (String, String, serde_json::Value) {
        (
            "plan_init".to_string(),
            "Create a new planning session. Creates .respondami/planning/<date>-<slug>/ with \
            task_plan.md, findings.md, and progress.md, and pins it as the active plan. \
            Use before any multi-step task."
                .to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "The project/task name (used for the plan slug)"
                    }
                },
                "required": ["name"],
                "additionalProperties": false
            }),
        )
    }
}

/// `plan_resolve`: resolve the active plan directory.
#[derive(Debug)]
pub struct PlanResolveTool;

#[async_trait]
impl ToolHandler for PlanResolveTool {
    async fn execute(
        &self,
        _args: serde_json::Value,
        _cwd: &Path,
        _output_tx: Option<&mpsc::Sender<String>>,
        _cancel: &super::CancelGuard,
    ) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput::text("plan_resolve intercepted"))
    }
}

impl ToolDefinition for PlanResolveTool {
    fn definition(&self) -> (String, String, serde_json::Value) {
        (
            "plan_resolve".to_string(),
            "Resolve the active plan directory. Returns the plan id and path, or 'No active \
            plan.' if none."
                .to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        )
    }
}

/// `plan_check`: check plan completion.
#[derive(Debug)]
pub struct PlanCheckTool;

#[async_trait]
impl ToolHandler for PlanCheckTool {
    async fn execute(
        &self,
        _args: serde_json::Value,
        _cwd: &Path,
        _output_tx: Option<&mpsc::Sender<String>>,
        _cancel: &super::CancelGuard,
    ) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput::text("plan_check intercepted"))
    }
}

impl ToolDefinition for PlanCheckTool {
    fn definition(&self) -> (String, String, serde_json::Value) {
        (
            "plan_check".to_string(),
            "Check the active plan's completion status. Returns the status rollup and, with \
            strict=true, whether the plan is stoppable."
                .to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "strict": {
                        "type": "boolean",
                        "description": "Include the stoppability verdict"
                    }
                },
                "additionalProperties": false
            }),
        )
    }
}

/// `plan_attest`: attest / show / clear the plan attestation.
#[derive(Debug)]
pub struct PlanAttestTool;

#[async_trait]
impl ToolHandler for PlanAttestTool {
    async fn execute(
        &self,
        _args: serde_json::Value,
        _cwd: &Path,
        _output_tx: Option<&mpsc::Sender<String>>,
        _cancel: &super::CancelGuard,
    ) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput::text("plan_attest intercepted"))
    }
}

impl ToolDefinition for PlanAttestTool {
    fn definition(&self) -> (String, String, serde_json::Value) {
        (
            "plan_attest".to_string(),
            "Lock the current task_plan.md with a SHA-256 attestation (or show/clear it). \
            Hooks block plan injection if the file diverges from the attested hash."
                .to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["attest", "show", "clear"],
                        "description": "Default 'attest'"
                    }
                },
                "additionalProperties": false
            }),
        )
    }
}

/// `plan_set_active`: show or set the active plan.
#[derive(Debug)]
pub struct PlanSetActiveTool;

#[async_trait]
impl ToolHandler for PlanSetActiveTool {
    async fn execute(
        &self,
        _args: serde_json::Value,
        _cwd: &Path,
        _output_tx: Option<&mpsc::Sender<String>>,
        _cancel: &super::CancelGuard,
    ) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput::text("plan_set_active intercepted"))
    }
}

impl ToolDefinition for PlanSetActiveTool {
    fn definition(&self) -> (String, String, serde_json::Value) {
        (
            "plan_set_active".to_string(),
            "Show or set the active plan. Omit plan_id to show the current; pass a plan id to \
            switch."
                .to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "plan_id": {
                        "type": "string",
                        "description": "The plan id to activate (omit to show current)"
                    }
                },
                "additionalProperties": false
            }),
        )
    }
}
