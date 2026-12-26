//! A session: one MCP client bound to one workspace. Every tool call made
//! through it carries `workspace` (ADR-0002 D3); nothing here ever calls
//! `me.set_current_workspace`, whose pointer every session on a token shares.

use std::rc::Rc;

use serde_json::{Map, Value};

use crate::mcp::{McpClient, McpError};

pub struct Session {
    pub client: Rc<McpClient>,
    workspace: String,
    instance: Option<String>,
}

impl Session {
    /// `client` may be one that other sessions share.
    pub fn new(
        client: impl Into<Rc<McpClient>>,
        workspace: impl Into<String>,
        instance: Option<String>,
    ) -> Self {
        Self {
            client: client.into(),
            workspace: workspace.into(),
            instance,
        }
    }

    pub fn workspace(&self) -> &str {
        &self.workspace
    }

    /// The arguments with this session's `workspace` (and `instance`, when set).
    pub fn with_scope(&self, mut args: Map<String, Value>) -> Map<String, Value> {
        args.insert("workspace".into(), Value::String(self.workspace.clone()));
        if let Some(i) = &self.instance {
            args.entry("instance")
                .or_insert_with(|| Value::String(i.clone()));
        }
        args
    }

    /// Call a tool in this session's workspace.
    pub async fn call(&self, tool: &str, args: Value) -> Result<Value, McpError> {
        let map = match args {
            Value::Object(m) => m,
            Value::Null => Map::new(),
            other => {
                return Err(McpError::Protocol(format!(
                    "tool arguments must be a JSON object, not {other}"
                )));
            }
        };
        self.client
            .call_tool(tool, Value::Object(self.with_scope(map)))
            .await
    }
}
