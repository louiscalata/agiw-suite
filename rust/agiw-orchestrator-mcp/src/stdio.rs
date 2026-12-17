use crate::json::{self, Parsed};
use crate::json_rpc::{dispatch, error, Reply};
use crate::orchestrator::Orchestrator;
use std::io::{BufRead, Write};

// agiw-suite, agiw/orchestrator_mcp.py: def _safe_json_loads(text: str) -> Any | None
fn reply_to_line(orchestrator: &Orchestrator, line: &str) -> Option<json::Value> {
    match json::loads(line, json::LOADS) {
        Parsed::Value(json::Value::Null) | Parsed::Invalid => {
            Some(error(json::Value::Null, -32700, "Parse error"))
        }
        Parsed::Value(request) => match dispatch(orchestrator, &request) {
            Reply::Response(value) => Some(value),
            Reply::Silent => None,
            Reply::Raised(exception) => panic!("{exception} raised by dispatch"),
        },
        Parsed::TooDeep => panic!("RecursionError in json.loads"),
    }
}

// agiw-suite, agiw/orchestrator_mcp.py: def run_stdio(orchestrator: Orchestrator, input_stream: TextIO, output_stream: TextIO) -> None
pub fn run_stdio(orchestrator: &Orchestrator, mut input: impl BufRead, mut output: impl Write) {
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        if input.read_until(b'\n', &mut buffer).expect("read stdin") == 0 {
            return;
        }
        let line = std::str::from_utf8(&buffer).expect("stdin is UTF-8");
        if let Some(response) = reply_to_line(orchestrator, line) {
            output
                .write_all((json::dumps(&response, json::DUMPS_COMPACT) + "\n").as_bytes())
                .expect("write stdout");
            output.flush().expect("flush stdout");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::Config;

    #[test]
    // agiw-suite, agiw/orchestrator_mcp.py: def run_stdio(orchestrator: Orchestrator, input_stream: TextIO, output_stream: TextIO) -> None
    fn lines_in_lines_out() {
        let orchestrator = Orchestrator::new(
            crate::checkout::fixture::root(),
            Config {
                root: "/nonexistent/agiw-root".to_string(),
                free_pool_call: None,
                fleet_configs: Vec::new(),
                gh: "gh".to_string(),
                repos: Vec::new(),
            },
        );
        let input = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\nnull\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/x\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}";
        let mut output = Vec::new();
        run_stdio(&orchestrator, &input[..], &mut output);
        assert_eq!(
            String::from_utf8(output).expect("ASCII"),
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\
{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"Parse error\"}}\n\
{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"Parse error\"}}\n\
{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n"
        );
    }
}
