use crate::json::{self, Parsed};
use crate::json_rpc::{dispatch, error, Reply};
use crate::orchestrator::Orchestrator;
use std::io::{BufRead, Write};

// agiw-suite, agiw/orchestrator_mcp.py: def _safe_json_loads(text: str) -> Any | None
fn reply_to_line(
    orchestrator: &Orchestrator,
    line: &(impl json::text::Text + ?Sized),
) -> Option<json::Value> {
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

// CPython 3.13, Python/initconfig.c: config_init_stdio_encoding
fn stdin_surrogateescape() -> bool {
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()));
    match locale.as_deref() {
        None | Some("C") | Some("POSIX") | Some("C.UTF-8") | Some("C.utf8") | Some("UTF-8") => true,
        // Unknown locale name is a documented gap: treated as strict.
        _ => false,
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
        let response = if let Ok(line) = std::str::from_utf8(&buffer) {
            reply_to_line(orchestrator, line)
        } else if stdin_surrogateescape() {
            let line = crate::python_str::fsdecode(
                <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&buffer),
            );
            reply_to_line(orchestrator, &line)
        } else {
            let line = std::str::from_utf8(&buffer).expect("stdin is UTF-8");
            reply_to_line(orchestrator, line)
        };
        if let Some(response) = response {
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
                root: "/nonexistent/agiw-root".into(),
                free_pool_call: None,
                fleet_configs: Vec::new(),
                gh: "gh".into(),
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
