//! rmcp server handler: advertises scope-filtered tools and dispatches calls.

use std::{sync::Arc, time::Instant};

use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
        GetPromptRequestParams, GetPromptResponse, GetPromptResult, InitializeResult,
        ListPromptsResult, ListToolsResult, PaginatedRequestParams, Prompt, PromptMessage, Role,
        ServerCapabilities, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    auth::{AuthContext, scopes::Scope},
    config::ServerConfig,
    observability::{OperationalLogEntry, ToolCallResult, log_operational, redact_arguments},
    runtime::{DispatchError, Runtime},
    tools::registry::{
        ToolDefinition, ToolEffect, create_tool_registry, input_schema_for_tool,
        list_tools_for_scopes,
    },
    vault::audit::WriteActor,
};

/// Shared server state behind the rmcp handler.
#[derive(Clone)]
pub struct SecondBrainHandler {
    inner: Arc<HandlerState>,
}

struct HandlerState {
    log_args: bool,
    tools: Vec<ToolDefinition>,
    runtime: Arc<Runtime>,
}

impl std::fmt::Debug for SecondBrainHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecondBrainHandler").finish_non_exhaustive()
    }
}

impl SecondBrainHandler {
    /// Build the handler from config and runtime (tool set depends on OCR flag).
    #[must_use]
    pub fn new(config: &ServerConfig, runtime: Arc<Runtime>) -> Self {
        Self {
            inner: Arc::new(HandlerState {
                tools: create_tool_registry(config.ocr.enabled),
                log_args: config.logging.log_args,
                runtime,
            }),
        }
    }

    /// Tools visible to the given auth context, as `(name, description, schema)`.
    #[must_use]
    pub fn visible_tools(&self, auth: &AuthContext) -> Vec<(&'static str, &'static str, Value)> {
        list_tools_for_scopes(&auth.scopes, &self.inner.tools)
            .into_iter()
            .map(|tool| {
                (
                    tool.name,
                    tool.description,
                    input_schema_for_tool(tool.name),
                )
            })
            .collect()
    }

    /// One descriptor format for both MCP tools/list and HTTP GET /tools.
    pub(crate) fn tool_descriptors(&self, auth: &AuthContext) -> Vec<Tool> {
        list_tools_for_scopes(&auth.scopes, &self.inner.tools)
            .into_iter()
            .map(tool_to_rmcp)
            .collect()
    }

    /// Whether the named tool may be called with the given scopes.
    #[must_use]
    pub fn tool_allowed(&self, auth: &AuthContext, name: &str) -> ToolAccess {
        match self.inner.tools.iter().find(|tool| tool.name == name) {
            None => ToolAccess::Unknown,
            Some(tool) if auth.scopes.contains(&tool.required_scope) => ToolAccess::Allowed,
            Some(_) => ToolAccess::Forbidden,
        }
    }
}

/// Result of a scope check for a named tool.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolAccess {
    /// Caller may invoke the tool.
    Allowed,
    /// Tool exists but the caller lacks the scope.
    Forbidden,
    /// No such tool.
    Unknown,
}

fn tool_to_rmcp(tool: &ToolDefinition) -> Tool {
    let schema = if let Value::Object(object) = input_schema_for_tool(tool.name) {
        object
    } else {
        Map::new()
    };
    let annotations = ToolAnnotations::new()
        .read_only(tool.effect == ToolEffect::ReadOnly)
        .destructive(tool.effect == ToolEffect::Destructive)
        .open_world(false);
    Tool::new(tool.name, tool.description, Arc::new(schema)).with_annotations(annotations)
}

impl ServerHandler for SecondBrainHandler {
    fn get_info(&self) -> InitializeResult {
        InitializeResult::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .build(),
        )
        .with_server_info(rmcp::model::Implementation::new(
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION"),
        ))
    }

    fn initialize(
        &self,
        request: rmcp::model::InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<InitializeResult, ErrorData>> + Send {
        let info = self
            .get_info()
            .with_protocol_version(request.protocol_version.clone());
        if context.peer.peer_info().is_none() {
            context.peer.set_peer_info(request);
        }
        std::future::ready(Ok(info))
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + Send {
        let tools =
            request_auth(&context).map_or_else(Vec::new, |auth| self.tool_descriptors(auth));
        std::future::ready(Ok(ListToolsResult::with_all_items(tools)))
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        if !request_auth(&context).is_some_and(|auth| auth.scopes.contains(&Scope::SkillsRead)) {
            return Err(forbidden_scope());
        }
        let prompts = self
            .inner
            .runtime
            .loaded_skills()
            .await
            .into_iter()
            .map(|skill| Prompt::new(skill.name, Some(skill.description), None))
            .collect();
        Ok(ListPromptsResult::with_all_items(prompts))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        if !request_auth(&context).is_some_and(|auth| auth.scopes.contains(&Scope::SkillsRead)) {
            return Err(forbidden_scope());
        }
        let skill = self
            .inner
            .runtime
            .loaded_skills()
            .await
            .into_iter()
            .find(|skill| skill.name == request.name)
            .ok_or_else(|| {
                ErrorData::new(rmcp::model::ErrorCode(-32601), "Method not found", None)
            })?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, skill.content)])
                .with_description(skill.description)
                .into(),
        )
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        use opentelemetry::{global, trace::Tracer};
        let parent = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<opentelemetry::Context>())
            .cloned();
        let mut span = parent
            .map(|cx| global::tracer("second-brain-rs").start_with_context("mcp.tools.call", &cx));
        let started = Instant::now();
        let name = request.name.to_string();
        let auth = request_auth(&context);
        let (subject, client_id) = auth.map_or_else(
            || ("anonymous".to_owned(), None),
            |auth| (auth.subject.clone(), auth.client_id.clone()),
        );
        let access = auth.map_or(ToolAccess::Forbidden, |auth| self.tool_allowed(auth, &name));
        let args: Map<String, Value> = request.arguments.clone().unwrap_or_default();
        let actor = auth.map_or_else(|| WriteActor::new("anonymous"), WriteActor::from);

        let (result, outcome) = match access {
            ToolAccess::Unknown => (
                Err(ErrorData::new(
                    rmcp::model::ErrorCode(-32601),
                    "Method not found",
                    None,
                )),
                ToolCallResult::Error,
            ),
            ToolAccess::Forbidden => (Err(forbidden_scope()), ToolCallResult::ForbiddenScope),
            ToolAccess::Allowed => match self.inner.runtime.dispatch(&actor, &name, &args).await {
                Ok(value) => (Ok(structured_result(&value)), ToolCallResult::Ok),
                Err(DispatchError::NotImplemented) => (
                    Ok(CallToolResult::error(vec![ContentBlock::text(
                        "not_implemented",
                    )])),
                    ToolCallResult::Error,
                ),
                Err(DispatchError::UnknownTool(_tool)) => (
                    Err(ErrorData::new(
                        rmcp::model::ErrorCode(-32601),
                        "Method not found",
                        None,
                    )),
                    ToolCallResult::Error,
                ),
                Err(DispatchError::Invalid(message)) => (
                    Err(ErrorData::invalid_params(message, None)),
                    ToolCallResult::Error,
                ),
                Err(DispatchError::Coded { code, message }) => (
                    Err(ErrorData::invalid_params(
                        message,
                        Some(json!({"code": code})),
                    )),
                    ToolCallResult::Error,
                ),
                Err(DispatchError::Write(error)) => (
                    Err(ErrorData::invalid_params(
                        error.to_string(),
                        serde_json::to_value(&error).ok(),
                    )),
                    ToolCallResult::Error,
                ),
                Err(DispatchError::Internal(_message)) => (
                    Err(ErrorData::internal_error(
                        {
                            tracing::error!("tool failed");
                            "Internal tool error"
                        },
                        None,
                    )),
                    ToolCallResult::Error,
                ),
            },
        };

        if let Some(span) = &mut span {
            record_tool_result(span, &name, access, outcome);
        }
        log_operational(&OperationalLogEntry {
            ts: now_rfc3339(),
            sub: subject,
            client_id,
            tool: name,
            args_hash: hash_args(&args),
            args: self
                .inner
                .log_args
                .then(|| redact_arguments(&Value::Object(args.clone()))),
            result: outcome,
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        });
        result.map(Into::into)
    }
}

fn record_tool_result(
    span: &mut impl opentelemetry::trace::Span,
    name: &str,
    access: ToolAccess,
    outcome: ToolCallResult,
) {
    use opentelemetry::{KeyValue, trace::Status};
    if !matches!(access, ToolAccess::Unknown) {
        span.set_attribute(KeyValue::new("mcp.tool.name", name.to_owned()));
    }
    let outcome_label = match outcome {
        ToolCallResult::Ok => "ok",
        ToolCallResult::Error => "error",
        ToolCallResult::ForbiddenScope => "forbidden_scope",
    };
    span.set_attribute(KeyValue::new("mcp.tool.result", outcome_label));
    if !matches!(outcome, ToolCallResult::Ok) {
        span.set_status(Status::error(outcome_label));
    }
}

fn request_auth(context: &RequestContext<RoleServer>) -> Option<&AuthContext> {
    context
        .extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<AuthContext>())
}

fn forbidden_scope() -> ErrorData {
    ErrorData::new(rmcp::model::ErrorCode(-32003), "forbidden_scope", None)
}

fn structured_result(value: &Value) -> CallToolResult {
    let mut result = CallToolResult::success(vec![ContentBlock::text(value.to_string())]);
    let structured = if value.is_object() {
        value.clone()
    } else {
        json!({ "result": value })
    };
    result.structured_content = Some(structured);
    result
}

fn hash_args(args: &Map<String, Value>) -> String {
    let serialized = serde_json::to_string(args).unwrap_or_default();
    format!(
        "sha256:{}",
        hex::encode(Sha256::digest(serialized.as_bytes()))
    )
}

fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::{auth::scopes::Scope, config::parse_config};

    async fn handler() -> SecondBrainHandler {
        let dir = tempfile::tempdir().unwrap();
        let toml = format!(
            "listen = \"127.0.0.1:0\"\npublic_base_url = \"http://127.0.0.1:3000\"\n\
             vault_path = \"{path}\"\nstate_path = \"{path}\"\n\
             [auth]\nmode = \"development\"\naudience = \"a\"\n\
             trusted_issuers = [\"https://i.example.com/\"]\n\
             discovery_authorization_server = \"https://i.example.com/\"\n\
             jwks_cache_ttl_seconds = 60\n\
             [index]\nsqlite_path = \":memory:\"\nwatcher_polling = false\nignored_globs = []\n\
             [writes]\ncooldown_seconds = 0\n[daily_note]\ncapture_default_pattern = \"B\"\n\
             [logging]\nlog_args = false\n",
            path = dir.path().display()
        );
        let config = Arc::new(parse_config(&toml).unwrap());
        let runtime = Runtime::create(Arc::clone(&config)).await.unwrap();
        SecondBrainHandler::new(&config, runtime)
    }

    fn ctx(scopes: &[Scope]) -> AuthContext {
        AuthContext {
            subject: "t".to_owned(),
            issuer: "test".to_owned(),
            audience: "test".to_owned(),
            token_id: None,
            scopes: scopes.iter().copied().collect(),
            client_id: None,
        }
    }

    #[tokio::test]
    async fn list_filters_by_scope() {
        let handler = handler().await;
        let names: HashSet<_> = handler
            .visible_tools(&ctx(&[Scope::VaultRead]))
            .into_iter()
            .map(|(name, _, _)| name)
            .collect();
        assert!(names.contains("read_note"));
        assert!(!names.contains("create_note"));
    }

    #[tokio::test]
    async fn tool_access_enforces_scope() {
        let handler = handler().await;
        assert_eq!(
            handler.tool_allowed(&ctx(&[Scope::VaultRead]), "read_note"),
            ToolAccess::Allowed
        );
        assert_eq!(
            handler.tool_allowed(&ctx(&[Scope::VaultRead]), "create_note"),
            ToolAccess::Forbidden
        );
        assert_eq!(
            handler.tool_allowed(&ctx(&[Scope::VaultRead]), "no_such"),
            ToolAccess::Unknown
        );
    }
}
