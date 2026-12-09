//! Tool registry with JSON Schema validation and the permission gate.
//!
//! [`ToolRegistry::execute`] is the only way to run a tool: it parses and
//! validates arguments, asks [`crate::permissions::Permissions`] for approval,
//! and keeps cancellation and failures out of the agent loop's control flow.

use std::collections::BTreeMap;

use serde_json::Value;

use super::{Tool, ToolContext, ToolOutput, finish};
use crate::providers::{ToolCall, ToolSpec};

/// Tools available to the agent, keyed by name.
#[derive(Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Box<dyn Tool>>,
}

impl ToolRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// A registry with the built-in filesystem, search and shell tools.
    pub fn with_builtin_tools() -> Self {
        let mut registry = Self::new();
        registry.register(Box::new(super::filesystem::ReadFile));
        registry.register(Box::new(super::filesystem::WriteFile));
        registry.register(Box::new(super::filesystem::EditFile));
        registry.register(Box::new(super::filesystem::ListDir));
        registry.register(Box::new(super::search::Grep));
        registry.register(Box::new(super::search::FindFiles));
        registry.register(Box::new(super::shell::RunCommand));
        registry
    }

    /// Add a tool, replacing any tool with the same name.
    pub fn register(&mut self, tool: Box<dyn Tool>) {
        self.tools.insert(tool.spec().name, tool);
    }

    /// Tool specs advertised to the model.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.values().map(|tool| tool.spec()).collect()
    }

    /// Registered tool names, in sorted order.
    pub fn names(&self) -> Vec<&str> {
        self.tools.keys().map(String::as_str).collect()
    }

    /// Look up a tool by name.
    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools.get(name).map(|tool| tool.as_ref())
    }

    /// Execute `call`, returning a model-facing result for every outcome.
    pub async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> ToolOutput {
        let Some(tool) = self.get(&call.name) else {
            return ToolOutput::error(format!(
                "unknown tool `{}`; available tools: {}",
                call.name,
                self.names().join(", ")
            ));
        };

        let args = match parse_arguments(&call.arguments) {
            Ok(args) => args,
            Err(message) => return ToolOutput::error(message),
        };

        let spec = tool.spec();
        if let Err(message) = validate(&spec.parameters, &args) {
            return ToolOutput::error(format!("invalid arguments for `{}`: {message}", call.name));
        }

        match ctx.permissions.authorize(&call.name, &args).await {
            Ok(decision) => {
                tracing::debug!(
                    tool = %call.name,
                    decision = decision.as_str(),
                    "permission granted"
                );
            }
            Err(error) => return ToolOutput::error(error.to_string()),
        }

        tokio::select! {
            biased;
            _ = ctx.cancellation.cancelled() => {
                ToolOutput::error(format!("`{}` was cancelled before it finished", call.name))
            }
            result = tool.run(&args, ctx) => finish(result),
        }
    }
}

/// Parse the raw JSON arguments of a tool call.
fn parse_arguments(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    serde_json::from_str(trimmed)
        .map_err(|error| format!("tool call arguments are not valid JSON: {error}"))
}

/// Validate arguments against the subset of JSON Schema the built-in tools use.
///
/// Supports `type: object`, `properties` with primitive/array/object types and
/// a `required` list. Unknown schema keywords are ignored on purpose.
pub(crate) fn validate(schema: &Value, args: &Value) -> Result<(), String> {
    if !args.is_object() {
        return Err("expected a JSON object of arguments".to_string());
    }

    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for name in required {
            let Some(name) = name.as_str() else {
                continue;
            };
            match args.get(name) {
                None | Some(Value::Null) => {
                    return Err(format!("missing required argument `{name}`"));
                }
                Some(_) => {}
            }
        }
    }

    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (name, property) in properties {
            let Some(value) = args.get(name) else {
                continue;
            };
            if value.is_null() {
                continue;
            }
            let Some(expected) = property.get("type").and_then(Value::as_str) else {
                continue;
            };
            if !type_matches(expected, value) {
                return Err(format!("argument `{name}` must be a {expected}"));
            }
        }
    }

    Ok(())
}

fn type_matches(expected: &str, value: &Value) -> bool {
    match expected {
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "integer" => {
            value.as_i64().is_some()
                || value.as_u64().is_some()
                || value.as_f64().is_some_and(|number| number.fract() == 0.0)
        }
        "number" => value.is_number(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        // Unsupported schema types are not enforced.
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::permissions::{Confirmer, Permissions, Policy, Workspace};
    use crate::test_support::TempDir;

    struct NeverConfirmed;

    impl Confirmer for NeverConfirmed {
        fn confirm<'a>(
            &'a self,
            _tool: &'a str,
            _preview: &'a str,
        ) -> crate::permissions::policy::ConfirmFuture<'a> {
            Box::pin(async { false })
        }
    }

    fn context(dir: &TempDir, policy: Policy) -> ToolContext {
        let workspace = Workspace::new(dir.path()).expect("workspace");
        ToolContext::new(
            workspace,
            Arc::new(Permissions::new(policy, Arc::new(NeverConfirmed))),
            crate::agent::state::Cancellation::new(),
        )
    }

    fn call(name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: "call_1".to_string(),
            name: name.to_string(),
            arguments: arguments.to_string(),
        }
    }

    #[test]
    fn builtin_registry_exposes_sorted_specs() {
        let registry = ToolRegistry::with_builtin_tools();
        let names = registry.names();
        assert_eq!(
            names,
            vec![
                "edit_file",
                "find_files",
                "grep",
                "list_dir",
                "read_file",
                "run_command",
                "write_file",
            ]
        );
        for spec in registry.specs() {
            assert!(!spec.description.is_empty());
            assert_eq!(spec.parameters["type"], "object");
        }
    }

    #[tokio::test]
    async fn unknown_tool_is_an_error_result() {
        let dir = TempDir::new("unknown-tool");
        let registry = ToolRegistry::with_builtin_tools();
        let output = registry
            .execute(&call("nope", "{}"), &context(&dir, Policy::conservative()))
            .await;
        assert!(output.is_error);
        assert!(output.content.contains("unknown tool"));
    }

    #[tokio::test]
    async fn malformed_arguments_do_not_panic() {
        let dir = TempDir::new("malformed");
        let registry = ToolRegistry::with_builtin_tools();
        let output = registry
            .execute(
                &call("read_file", "{not json"),
                &context(&dir, Policy::conservative()),
            )
            .await;
        assert!(output.is_error);
        assert!(output.content.contains("not valid JSON"));
    }

    #[tokio::test]
    async fn missing_required_argument_is_reported() {
        let dir = TempDir::new("required");
        let registry = ToolRegistry::with_builtin_tools();
        let output = registry
            .execute(
                &call("read_file", "{}"),
                &context(&dir, Policy::conservative()),
            )
            .await;
        assert!(output.is_error);
        assert!(output.content.contains("missing required argument `path`"));
    }

    #[tokio::test]
    async fn wrong_argument_type_is_reported() {
        let dir = TempDir::new("types");
        let registry = ToolRegistry::with_builtin_tools();
        let output = registry
            .execute(
                &call("read_file", r#"{"path": 42}"#),
                &context(&dir, Policy::conservative()),
            )
            .await;
        assert!(output.is_error);
        assert!(output.content.contains("must be a string"));
    }

    #[tokio::test]
    async fn empty_arguments_string_is_an_empty_object() {
        let dir = TempDir::new("empty-args");
        dir.write("a.txt", "content");
        let registry = ToolRegistry::with_builtin_tools();
        let output = registry
            .execute(
                &call("list_dir", ""),
                &context(&dir, Policy::conservative()),
            )
            .await;
        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.contains("a.txt"));
    }

    #[tokio::test]
    async fn denied_tools_never_run() {
        let dir = TempDir::new("denied");
        let registry = ToolRegistry::with_builtin_tools();
        let output = registry
            .execute(
                &call("write_file", r#"{"path":"a.txt","content":"x"}"#),
                &context(&dir, Policy::conservative()),
            )
            .await;

        assert!(output.is_error);
        assert!(output.content.contains("permission denied"));
        assert!(!dir.path().join("a.txt").exists(), "tool must not run");
    }

    #[tokio::test]
    async fn cancellation_is_fed_back_to_the_model() {
        let dir = TempDir::new("cancelled");
        let ctx = context(&dir, Policy::conservative());
        ctx.cancellation.cancel();

        let registry = ToolRegistry::with_builtin_tools();
        let output = registry.execute(&call("list_dir", "{}"), &ctx).await;
        assert!(output.is_error);
        assert!(output.content.contains("cancelled"));
    }

    #[test]
    fn validator_enforces_required_and_types() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "limit": { "type": "integer" },
                "case_sensitive": { "type": "boolean" },
                "args": { "type": "array" },
            },
            "required": ["path"],
        });

        assert!(validate(&schema, &serde_json::json!({"path": "a"})).is_ok());
        assert!(validate(&schema, &serde_json::json!({})).is_err());
        assert!(validate(&schema, &serde_json::json!({"path": 1})).is_err());
        assert!(validate(&schema, &serde_json::json!({"path": "a", "limit": 1.5})).is_err());
        assert!(validate(&schema, &serde_json::json!({"path": "a", "limit": 3})).is_ok());
        assert!(
            validate(
                &schema,
                &serde_json::json!({"path": "a", "case_sensitive": "yes"})
            )
            .is_err()
        );
        assert!(validate(&schema, &serde_json::json!({"path": "a", "args": "x"})).is_err());
        assert!(validate(&schema, &serde_json::json!([])).is_err());
    }
}
