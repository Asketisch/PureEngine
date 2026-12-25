//! `operation.*` — Phase-1 bypass over the single Pending slot.
use super::Result;
use crate::{ctx::EngineCtx, project::permission};
use pure_spec::{EngineError, registry::Danger};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StatusParams {
    #[serde(default)]
    pub op_id: Option<String>,
}
#[derive(Debug, Serialize, JsonSchema)]
pub struct OpStatus {
    pub status: String,
    pub capability: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
}

fn pending_op_id(p: &crate::rpc::Pending) -> Option<String> {
    p.id().map(|id| id.to_string())
}
fn status(ctx: &mut EngineCtx, params: StatusParams) -> Result<OpStatus> {
    match &ctx.session().pending {
        Some(p) => {
            let op_id = pending_op_id(p);
            if let Some(want) = &params.op_id
                && op_id.as_deref() != Some(want.as_str())
            {
                {
                    return Ok(OpStatus {
                        status: "unknown".into(),
                        capability: None,
                        op_id: Some(want.clone()),
                    });
                }
            }
            Ok(OpStatus {
                status: "running".into(),
                capability: Some(crate::rpc::pending_capability(p).to_string()),
                op_id,
            })
        }
        None => Ok(OpStatus {
            status: "idle".into(),
            capability: None,
            op_id: params.op_id,
        }),
    }
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CancelParams {
    #[serde(default)]
    pub op_id: Option<String>,
}
fn cancel(ctx: &mut EngineCtx, p: CancelParams) -> Result<Value> {
    if ctx.session().pending.is_none() {
        return Err(EngineError::invalid_state("no operation is pending"));
    }
    if let Some(want) = &p.op_id {
        let cur = pending_op_id(ctx.session().pending.as_ref().unwrap());
        if cur.as_deref() != Some(want.as_str()) {
            return Err(EngineError::invalid_state(format!(
                "pending operation `{}` does not match op_id `{want}`",
                cur.unwrap_or_default()
            )));
        }
    }
    let (cap, progress, is_replay) = {
        let p = ctx.session().pending.as_ref().unwrap();
        (
            crate::rpc::pending_capability(p).to_string(),
            p.step_progress(),
            matches!(p, crate::rpc::Pending::Replay { .. }),
        )
    };
    ctx.session().pending = None;
    ctx.session().actions.steps = 0;
    ctx.session().stepping = false;
    if is_replay {
        crate::replay::cancel_playback(ctx);
    }
    let mut out = json!({"status":"cancelled","capability":cap,"op_id":p.op_id});
    if let Some((requested_frames, completed_frames, inflight_step)) = progress {
        out["requested_frames"] = json!(requested_frames);
        out["completed_frames"] = json!(completed_frames);
        out["inflight_step"] = json!(inflight_step);
    }
    Ok(out)
}
pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<StatusParams, OpStatus>(
            "operation.status",
            "Status of the pending operation (control bypass)",
        )
        .danger(Danger::ReadOnly)
        .handler(status);
    registry
        .capability::<CancelParams, Value>("operation.cancel", "Cancel the pending operation")
        .permission(permission::ENGINE_CONTROL)
        .handler(cancel);
}
