use crate::json::Value;
use crate::orchestrator::{tool_schemas, Orchestrator};

pub const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
pub const LATEST_PROTOCOL_VERSION: &str = "2025-06-18";
pub const INSTRUCTIONS: &str =
    "Use status to inspect the front desk, plan to draft a brief, queue_task to queue a \
brief, and task_result to inspect queued or completed work. This server never executes tasks.";

#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Response(Value),
    Silent,
    Raised(&'static str),
}

// JSON-RPC 2.0 Specification, Section 5.1: Error object
pub fn error(id: Value, code: i32, message: &str) -> Value {
    Value::object(vec![
        ("jsonrpc", Value::string("2.0")),
        ("id", id),
        (
            "error",
            Value::object(vec![
                ("code", Value::integer(i128::from(code))),
                ("message", Value::string(message)),
            ]),
        ),
    ])
}

// MCP Specification 2025-06-18, Lifecycle: initialize result
fn initialize(params: &Value) -> Result<Value, &'static str> {
    let version = match params {
        Value::Object(_) => params
            .get("protocolVersion")
            .cloned()
            .unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let chosen = match &version {
        Value::Array(_) | Value::Object(_) => return Err("TypeError"),
        Value::String(text)
            if text
                .as_str()
                .is_some_and(|s| PROTOCOL_VERSIONS.contains(&s)) =>
        {
            text.clone()
        }
        _ => LATEST_PROTOCOL_VERSION.to_string().into(),
    };
    Ok(Value::object(vec![
        ("protocolVersion", Value::String(chosen)),
        (
            "capabilities",
            Value::object(vec![("tools", Value::Object(Vec::new()))]),
        ),
        (
            "serverInfo",
            Value::object(vec![
                ("name", Value::string("agiw-orchestrator")),
                ("version", Value::string("0.1.0")),
            ]),
        ),
        ("instructions", Value::string(INSTRUCTIONS)),
    ]))
}

// agiw-suite, agiw/orchestrator_mcp.py: def dispatch(orchestrator: Orchestrator, request: Any) -> dict[str, Any] | None
pub fn dispatch(orchestrator: &Orchestrator, request: &Value) -> Reply {
    if !matches!(request, Value::Object(_)) {
        return Reply::Response(error(Value::Null, -32600, "Invalid Request"));
    }
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let method = match (request.get("jsonrpc"), request.get("method")) {
        (Some(Value::String(version)), Some(Value::String(method))) if version == "2.0" => {
            method.clone()
        }
        _ => return Reply::Response(error(id, -32600, "Invalid Request")),
    };
    let empty = Value::Object(Vec::new());
    let params = request.get("params").unwrap_or(&empty);
    let notification = !request.contains_key("id");
    if notification && method.starts_with("notifications/") {
        return Reply::Silent;
    }
    let result = match method.as_str() {
        Some("initialize") => match initialize(params) {
            Ok(result) => result,
            Err(exception) => return Reply::Raised(exception),
        },
        Some("ping") => Value::Object(Vec::new()),
        Some("tools/list") => Value::object(vec![("tools", tool_schemas())]),
        Some("tools/call") => match (params, params.get("name")) {
            (Value::Object(_), Some(Value::String(name))) => {
                orchestrator.call_tool(name, params.get("arguments").unwrap_or(&empty))
            }
            _ => return Reply::Response(error(id, -32602, "Invalid params")),
        },
        _ => return Reply::Response(error(id, -32601, "Method not found")),
    };
    if notification {
        return Reply::Silent;
    }
    Reply::Response(Value::object(vec![
        ("jsonrpc", Value::string("2.0")),
        ("id", id),
        ("result", result),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{self, Parsed};
    use crate::orchestrator::Config;

    // agiw-suite, agiw/orchestrator_mcp.py: def __init__(self, config: Config)
    fn orchestrator() -> Orchestrator {
        Orchestrator::new(
            crate::checkout::fixture::root(),
            Config {
                root: "/nonexistent/agiw-root".to_string(),
                free_pool_call: None,
                fleet_configs: Vec::new(),
                gh: "gh".to_string(),
                repos: Vec::new(),
            },
        )
    }

    fn reply(text: &str) -> String {
        let Parsed::Value(request) = json::loads(text, json::LOADS) else {
            panic!("{text}")
        };
        match dispatch(&orchestrator(), &request) {
            Reply::Response(value) => json::dumps(&value, json::DUMPS_COMPACT),
            Reply::Silent => "silent".to_string(),
            Reply::Raised(name) => name.to_string(),
        }
    }

    #[test]
    fn envelope_errors() {
        assert_eq!(reply("[]"), "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32600,\"message\":\"Invalid Request\"}}");
        assert_eq!(reply("{\"id\":3,\"method\":\"ping\"}"), "{\"jsonrpc\":\"2.0\",\"id\":3,\"error\":{\"code\":-32600,\"message\":\"Invalid Request\"}}");
        assert_eq!(reply("{\"jsonrpc\":\"2.0\",\"method\":\"nope\"}"), "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32601,\"message\":\"Method not found\"}}");
        assert_eq!(reply("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{}}"), "{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32602,\"message\":\"Invalid params\"}}");
    }

    #[test]
    fn lifecycle() {
        assert!(reply("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\"}}").contains("\"protocolVersion\":\"2024-11-05\""));
        assert!(
            reply("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":7}")
                .contains("\"protocolVersion\":\"2025-06-18\"")
        );
        assert_eq!(reply("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":[]}}"), "TypeError");
        assert_eq!(
            reply("{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}"),
            "silent"
        );
        assert_eq!(reply("{\"jsonrpc\":\"2.0\",\"method\":\"ping\"}"), "silent");
        assert_eq!(
            reply("{\"jsonrpc\":\"2.0\",\"id\":\"a\",\"method\":\"ping\"}"),
            "{\"jsonrpc\":\"2.0\",\"id\":\"a\",\"result\":{}}"
        );
        assert!(
            reply("{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}")
                .contains("\"name\":\"task_result\"")
        );
    }
}
