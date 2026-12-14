# Behaviour Parity Review: `rust/agiw-orchestrator-mcp` vs Python (`agiw/orchestrator_mcp.py`, `agiw/free_pool_lane.py`)

Excludes all deliberate differences listed in [README.md](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/README.md) (`--fleet-config`, Unix-only, `python3` from `PATH`, abort-on-unexpected-failure policy, no stderr request logs, empty error bodies / `Server` header / HTTP/0.9 / colon-less header lines, lone surrogates / 9,998 depth limit, `argparse` prefix abbreviations, `which` mode-bit approximation / `gettempdir` / `HOME`-only `~`, and Unicode 15.1 / lowercasing version).

---

## High Severity

### 1. Empty `PATH=""` causes `which` to search the current working directory
- **Severity**: `high`
- **Python**: `resolve_free_pool_call` ([agiw/free_pool_lane.py:200-208](file:///Users/Shared/agiw-rust-agents/agiw/free_pool_lane.py#L200-L208)), calling `shutil.which`
- **Rust**: `which` and `resolve_free_pool_call` ([free_pool_lane.rs:34-69](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/free_pool_lane.rs#L34-L69))
- **Concrete input**: Run with `PATH=""`, `AGIW_FREE_POOL_CALL` unset, no `--free-pool-call`, and an executable `./free_pool_call.py` in the server's current working directory; call `status` or `plan`.
- **Expected (Python)**: `shutil.which` checks `if not path: return None` and does not search CWD. `status` reports `free_pool_call_found: false` and `pool_today: {"error": "FREE_POOL_UNAVAILABLE"}`; `plan` refuses with `FREE_POOL_UNAVAILABLE`.
- **Actual (Rust)**: `"".split(':')` yields `[""]`, and `if directory.is_empty()` constructs `"free_pool_call.py"` relative to CWD. Rust resolves and executes `./free_pool_call.py` from CWD instead of refusing.

### 2. HTTP `Origin` check bypassed by RFC 5322 folded continuation line containing `:`
- **Severity**: `high`
- **Python**: `_handler_class.<Handler>.do_POST` ([agiw/orchestrator_mcp.py:873-877](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L873-L877)), via `http.client.parse_headers`
- **Rust**: `parse_request` and `do_post` ([http.rs:228-233](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/http.rs#L228-L233), [http.rs:263-273](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/http.rs#L263-L273))
- **Concrete input**:
  ```http
  POST /mcp HTTP/1.1\r\n
  Authorization: Bearer secret-token\r\n
  Origin: https://chatgpt.com\r\n
   a:b\r\n
  Content-Length: 40\r\n
  \r\n
  {"jsonrpc":"2.0","id":1,"method":"ping"}
  ```
- **Expected (Python)**: `http.client.parse_headers` folds the indented continuation line into `Origin`, producing `"https://chatgpt.com\r\n a:b"`, which is not in `allow_origins` → `HTTP/1.0 403 Forbidden` with `{"error":"forbidden"}`.
- **Actual (Rust)**: Because `" a:b"` contains a colon (so it is not covered by the README's colon-less line rule), `parse_request` stores it as a separate header `(" a", "b")` and leaves `Origin` as `"https://chatgpt.com"` → `HTTP/1.0 200 OK` with `{"jsonrpc":"2.0","id":1,"result":{}}`.

---

## Medium Severity

### 3. Bare `\r` line endings in `--stdio` mode are not treated as line delimiters
- **Severity**: `medium`
- **Python**: `run_stdio` ([agiw/orchestrator_mcp.py:745-758](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L745-L758)) reading `sys.stdin` in universal-newlines text mode
- **Rust**: `run_stdio` ([stdio.rs:22-37](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/stdio.rs#L22-L37)) using `input.read_until(b'\n', &mut buffer)`
- **Concrete input**:
  `b'{"jsonrpc":"2.0","id":1,"method":"ping"}\r{"jsonrpc":"2.0","id":2,"method":"ping"}\r'`
- **Expected (Python)**: Universal newlines split on `\r`, dispatching two requests and writing two lines:
  `{"jsonrpc":"2.0","id":1,"result":{}}\n{"jsonrpc":"2.0","id":2,"result":{}}\n`
- **Actual (Rust)**: Reads both objects as one line and fails `json::loads` with trailing garbage, writing a single error line:
  `{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}\n`
  (Similarly, `b'{"jsonrpc":"2.0","id":1,"method":"ping"}\r\r'` produces a ping result plus a `-32700` Parse error in Python, but only the ping result in Rust.)

### 4. Subprocess `stderr` with invalid UTF-8 silently succeeds in Rust instead of failing with `UNICODEDECODEERROR`
- **Severity**: `medium`
- **Python**: `Orchestrator._github` ([agiw/orchestrator_mcp.py:359-384](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L359-L384)), `Orchestrator._pool_today` ([agiw/orchestrator_mcp.py:397-426](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L397-L426)), `Orchestrator.plan` ([agiw/orchestrator_mcp.py:526-560](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L526-L560)) — all call `subprocess.run(..., capture_output=True, text=True)`
- **Rust**: `process::run` ([process.rs:61-75](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/process.rs#L61-L75))
- **Concrete input**: A `--gh` or `--free-pool-call` script that exits `0`, prints valid JSON to `stdout`, and writes raw invalid UTF-8 (e.g. `b"\xff"`) to `stderr`.
- **Expected (Python)**: `subprocess.run` decodes both `stdout` and `stderr` as UTF-8 and raises `UnicodeDecodeError`:
  - `_github`: records `{repo: {"error": "UNICODEDECODEERROR"}}`
  - `_pool_today`: propagates to `call_tool` → tool error `{"code": "UNICODEDECODEERROR"}`
  - `plan`: writes a `BLOCKED` receipt with `code: "UNICODEDECODEERROR"` and returns tool error `{"code": "UNICODEDECODEERROR"}`
- **Actual (Rust)**: `process::run` drains `stderr` into a `Vec<u8>` and discards it without UTF-8 validation, so all three calls succeed normally.

### 5. HTTP header loop treats `\r\r\n` as end-of-headers and allows body smuggling
- **Severity**: `medium`
- **Python**: `_handler_class.<Handler>.do_POST` ([agiw/orchestrator_mcp.py:868-908](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L868-L908)) via `http.client._read_headers`
- **Rust**: `Connection::line` and `parse_request` ([http.rs:92](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/http.rs#L92), [http.rs:222-224](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/http.rs#L222-L224))
- **Concrete input**:
  ```http
  POST /mcp HTTP/1.1\r\n
  Authorization: Bearer secret-token\r\n
  Content-Length: 40\r\n
  \r\r\n
  {"jsonrpc":"2.0","id":1,"method":"ping"}
  ```
- **Expected (Python)**: `_read_headers` only stops on `b'\r\n'`, `b'\n'`, or `b''`, so `\r\r\n` does not end header reading; the JSON body is consumed into the header block, `rfile.read(40)` returns `b""`, and the connection closes with an empty response.
- **Actual (Rust)**: `trim_end_matches(['\r', '\n'])` turns `"\r\r\n"` into `""`, breaking out of the header loop and reading the following 40 bytes as the body → `HTTP/1.0 200 OK` with `{"jsonrpc":"2.0","id":1,"result":{}}`.

### 6. HTTP requests terminated by EOF without a trailing `\n` or blank line are dropped
- **Severity**: `medium`
- **Python**: `BaseHTTPRequestHandler.parse_request` / `http.client._read_headers` used by `_handler_class` ([agiw/orchestrator_mcp.py:794-910](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L794-L910))
- **Rust**: `Connection::line` and `parse_request` ([http.rs:84-101](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/http.rs#L84-L101), [http.rs:185-189](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/http.rs#L185-L189), [http.rs:217-221](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/http.rs#L217-L221))
- **Concrete input**: Send `b"GET /healthz HTTP/1.1"` or `b"GET /healthz HTTP/1.1\r\nHost: localhost"` and half-close the client write side (`shutdown(SHUT_WR)`).
- **Expected (Python)**: `readline` returns the buffered line at EOF, `_read_headers` stops on `b""`, and the server replies `HTTP/1.0 200 OK` with `{"ok":true}`.
- **Actual (Rust)**: `Connection::line` discards buffered bytes without `\n` when `self.fill()` sees EOF and returns `Line::Closed`, and `parse_request` returns `Err(None)`, closing the socket with zero bytes sent.

### 7. `posix_path::join` and `posix_path::abspath` invert `/` vs `//` anchors
- **Severity**: `medium`
- **Python**: `Orchestrator.inbox` / `results` / `receipts` ([agiw/orchestrator_mcp.py:166-176](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L166-L176)) and `resolve_free_pool_call` ([agiw/free_pool_lane.py:205](file:///Users/Shared/agiw-rust-agents/agiw/free_pool_lane.py#L205)) via `pathlib.Path` / `os.path.abspath`
- **Rust**: `posix_path::join` and `posix_path::abspath` ([posix_path.rs:73-84](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/posix_path.rs#L73-L84))
- **Concrete input**:
  - `--root /` (or `--root ///`) calling `queue_task` (or checking `inbox()`)
  - `--root //` calling `queue_task`
  - `resolve_free_pool_call(Some("free_pool_call.py"))` when `cwd` is `"/"`
- **Expected (Python)**:
  - `Path("/") / "inbox"` → `"/inbox"` (`queue_task` `"path": "/inbox/<id>.json"`)
  - `Path("//") / "inbox"` → `"//inbox"` (`queue_task` `"path": "//inbox/<id>.json"`)
  - `os.path.abspath("free_pool_call.py")` from `/` → `"/free_pool_call.py"`
- **Actual (Rust)**:
  - `format!("{base}/{name}")` with `base = "/"` produces `"//inbox"`, which `pure()` preserves as `"//inbox"` (`queue_task` returns `"//inbox/<id>.json"`).
  - With `base = "//"`, `format!` produces `"///inbox"`, which `pure()` collapses to `"/inbox"`.
  - `abspath("free_pool_call.py")` from `/` formats `"//free_pool_call.py"` → `normpath` returns `"//free_pool_call.py"`.

### 8. CLI flag `--stdio=VALUE`, `--no-auth=VALUE`, and `--help=VALUE` silently ignore inline values
- **Severity**: `medium`
- **Python**: `_parser` and `main` ([agiw/orchestrator_mcp.py:945-962](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L945-L962))
- **Rust**: `parse_arguments` ([main.rs:40-53](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/main.rs#L40-L53))
- **Concrete input**: `agiw-orchestrator --stdio=false` (or `--no-auth=0`, `--help=1`)
- **Expected (Python)**: Exits with code `2` and stderr:
  `agiw-orchestrator: error: argument --stdio: ignored explicit argument 'false'`
- **Actual (Rust)**: Splits on `=`, ignores `inline`, enables `--stdio` (or `--no-auth` / `--help`), and runs normally with exit code `0`.

### 9. CLI `--port` parsing uses `strip().parse::<u16>()` instead of Python `int`
- **Severity**: `medium`
- **Python**: `_parser` ([agiw/orchestrator_mcp.py:949](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L949), `type=int`)
- **Rust**: `parse_arguments` ([main.rs:63-71](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/main.rs#L63-L71))
- **Concrete inputs**:
  1. `agiw-orchestrator --stdio --port 70000`
  2. `agiw-orchestrator --stdio --port -1`
  3. `agiw-orchestrator --stdio --port 1_8795` or `--port ١٨٧٩٥`
  4. `agiw-orchestrator --stdio --port $'\x1c18795'`
- **Expected (Python)**:
  - Inputs 1–3 are valid `int` values; in `--stdio` mode (where no socket is bound) the server runs and exits `0`.
  - Input 4 fails with exit `2`: `argument --port: invalid int value: '\x1c18795'` (Python `int()` rejects ASCII `\x1c`).
- **Actual (Rust)**:
  - Inputs 1 and 3 fail with exit `2` (`invalid int value`); input 2 fails with `expected one argument` (or `invalid int value` with `--port=-1`).
  - Input 4 is accepted as port `18795` because `strip()` trims U+001C.

### 10. CLI option values `-`, negative numbers, and dash-prefixed strings containing spaces are rejected
- **Severity**: `medium`
- **Python**: `_parser` ([agiw/orchestrator_mcp.py:945-958](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L945-L958))
- **Rust**: `parse_arguments` ([main.rs:56-61](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/main.rs#L56-L61))
- **Concrete inputs**:
  - `agiw-orchestrator --stdio --root -`
  - `agiw-orchestrator --stdio --root -1`
  - `agiw-orchestrator --stdio --root "-a b"`
- **Expected (Python)**: `argparse` accepts `"-"` (single dash), negative-number literals (`"-1"`), and strings containing spaces (`"-a b"`) as option values and runs normally (exit `0`).
- **Actual (Rust)**: `!argv[index].starts_with('-')` rejects all three with exit `2`: `agiw-orchestrator: error: argument --root: expected one argument`.

### 11. `is_loopback` rejects IPv4-mapped IPv6 loopback (`::ffff:127.0.0.1`) and scoped IPv6 loopback (`::1%lo0`)
- **Severity**: `medium`
- **Python**: `_is_loopback` ([agiw/orchestrator_mcp.py:925-929](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L925-L929))
- **Rust**: `http::is_loopback` ([http.rs:176-181](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/http.rs#L176-L181))
- **Concrete input**: `--host ::ffff:127.0.0.1` or `--host ::1%lo0` (with missing token file in HTTP mode, or direct call to `is_loopback`).
- **Expected (Python)**: `_is_loopback` returns `True` for both (so startup advances past the loopback check to `_read_token`, reporting `"token file is required"` when absent).
- **Actual (Rust)**: `"::ffff:127.0.0.1".parse::<IpAddr>()` has `is_loopback() == false`, and `"::1%lo0".parse::<IpAddr>()` returns `Err`, so `is_loopback` returns `false` and CLI exits `2` with `"host must be a loopback address"`.

### 12. `status` token totals clamp/saturate to `i128` instead of arbitrary-precision integers
- **Severity**: `medium`
- **Python**: `Orchestrator.status` ([agiw/orchestrator_mcp.py:434](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L434), [442](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L442))
- **Rust**: `int_of` ([orchestrator.rs:96-112](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/orchestrator.rs#L96-L112)), `status` ([orchestrator.rs:572-581](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/orchestrator.rs#L572-L581)), and `int_from_str` ([python_str.rs:113-118](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/python_str.rs#L113-L118))
- **Concrete input**: A receipt line dated today in `receipts/orchestrator-lane.jsonl` with `"usage": {"total_tokens": 1000000000000000000000000000000000000000}` (40 digits), or `"total_tokens": 1e39`, or `"total_tokens": "-170141183460469231731687303715884105728"`.
- **Expected (Python)**: Exact arbitrary-precision integers (`1000000000000000000000000000000000000000`, `1000000000000000019884624838656000000000`, `-170141183460469231731687303715884105728`).
- **Actual (Rust)**: Clamped/saturated to `170141183460469231731687303715884105727` (`i128::MAX`) for the first two, and `-170141183460469231731687303715884105727` (`-i128::MAX`, off by 1) for the third. Sums across multiple rows also saturate at `i128::MAX` / `i128::MIN`.

---

## Low Severity

### 13. `-h` / `--help` omits the `options:` listing
- **Severity**: `low`
- **Python**: `_parser` ([agiw/orchestrator_mcp.py:945-958](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L945-L958))
- **Rust**: `parse_arguments` ([main.rs:9](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/main.rs#L9), [main.rs:48-51](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/main.rs#L48-L51))
- **Concrete input**: `agiw-orchestrator --help`
- **Expected (Python)**: Prints the `usage:` block followed by a blank line and the `options:` section listing every flag (`-h, --help`, `--stdio`, `--host HOST`, etc.).
- **Actual (Rust)**: Prints only the `usage:` block (`USAGE`).

### 14. Multiple unrecognized CLI arguments report only the first token
- **Severity**: `low`
- **Python**: `_parser` ([agiw/orchestrator_mcp.py:945-958](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L945-L958))
- **Rust**: `parse_arguments` ([main.rs:82](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/main.rs#L82))
- **Concrete input**: `agiw-orchestrator foo bar`
- **Expected (Python)**: Exit `2`, stderr ends with `agiw-orchestrator: error: unrecognized arguments: foo bar`.
- **Actual (Rust)**: Exit `2`, stderr ends with `agiw-orchestrator: error: unrecognized arguments: foo`.

### 15. HTTP 4+ word request line ending in `HTTP/2.0` returns `400` instead of `505`
- **Severity**: `low`
- **Python**: `BaseHTTPRequestHandler.parse_request` used by `_handler_class` ([agiw/orchestrator_mcp.py:794](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L794))
- **Rust**: `parse_request` ([http.rs:194-210](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/http.rs#L194-L210))
- **Concrete input**: `b"GET /healthz extra HTTP/2.0\r\n\r\n"`
- **Expected (Python)**: Checks `words[-1]` whenever `len(words) >= 3` before checking `len(words) <= 3` → `HTTP/1.0 505`.
- **Actual (Rust)**: Checks `if words.len() != 3` first → `HTTP/1.0 400 Bad Request`.

### 16. HTTP request lines separated by ASCII control separators `\x1c`–`\x1f` return `400` instead of `200`
- **Severity**: `low`
- **Python**: `BaseHTTPRequestHandler.parse_request` (`requestline.split()`)
- **Rust**: `parse_request` ([http.rs:190](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/http.rs#L190), `request_line.split_whitespace()`)
- **Concrete input**: `b"GET\x1c/healthz\x1cHTTP/1.1\r\n\r\n"`
- **Expected (Python)**: Python `str.split()` treats U+001C–U+001F as whitespace → `HTTP/1.0 200 OK` with `{"ok":true}`.
- **Actual (Rust)**: Rust `str::split_whitespace()` does not treat `\x1c`–`\x1f` as whitespace → `words.len() == 1` → `HTTP/1.0 400 Bad Request`.

### 17. `task_result` listing panics on files with mtime before Unix epoch (1970-01-01)
- **Severity**: `low`
- **Python**: `Orchestrator.task_result` ([agiw/orchestrator_mcp.py:647](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L647))
- **Rust**: `Orchestrator::task_listing` ([orchestrator.rs:931-935](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/orchestrator.rs#L931-L935))
- **Concrete input**: A valid `.json` or `.md` file in `inbox/` or `results/` whose mtime is set before 1970-01-01 (e.g. `os.utime(path, (-10, -10))`), then calling `task_result` with `{}`.
- **Expected (Python)**: `path.stat().st_mtime` returns `-10.0`, sorts cleanly, and returns `{"tasks": [...]}`.
- **Actual (Rust)**: `meta.modified().expect("mtime").duration_since(UNIX_EPOCH).expect("mtime after 1970")` panics and aborts the server.

### 18. Temp-directory cleanup does not `chmod 0o700` read-only entries before deleting
- **Severity**: `low`
- **Python**: `_cleanup` ([agiw/free_pool_lane.py:258-272](file:///Users/Shared/agiw-rust-agents/agiw/free_pool_lane.py#L258-L272))
- **Rust**: `cleanup` ([free_pool_lane.rs:113-116](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/free_pool_lane.rs#L113-L116))
- **Concrete input**: A `free_pool_call.py` script that creates a `0o500` subdirectory with a file inside its `cwd`/`TMPDIR` workdir during `plan` or `status`.
- **Expected (Python)**: `shutil.rmtree`'s error callback `chmod`s the directory to `0o700` and retries, removing the entire temp directory.
- **Actual (Rust)**: `drop(std::fs::remove_dir_all(workdir))` fails silently and leaks the temp directory on disk.

### 19. Non-UTF-8 token file aborts instead of exiting with code `2`, and `SIGINT` in HTTP mode does not exit `0`
- **Severity**: `low`
- **Python**: `_read_token` / `main` ([agiw/orchestrator_mcp.py:932-942](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L932-L942), [971-975](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L971-L975), [995-1001](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L995-L1001))
- **Rust**: `read_token` ([main.rs:95](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/main.rs#L95)) and `main` ([main.rs:159-174](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/main.rs#L159-L174))
- **Concrete inputs**:
  1. Start in HTTP mode with a `0o600` token file containing `b"\xff"`.
  2. Start in HTTP mode and send `SIGINT` (Ctrl-C).
- **Expected (Python)**:
  1. `UnicodeDecodeError` (a `ValueError` subclass) is caught in `main()`, prints the message to stderr, and returns exit code `2`.
  2. `KeyboardInterrupt` is caught, the server closes cleanly, and `main()` returns exit code `0`.
- **Actual (Rust)**:
  1. Panics (`token file is UTF-8`) and exits with panic status (`101`) instead of exit `2`.
  2. Terminates with default `SIGINT` signal disposition instead of exit `0`.

---

## Areas Checked — No Finding

- **JSON-RPC 2.0 & MCP lifecycle `dispatch`** ([agiw/orchestrator_mcp.py:709-742](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L709-L742) vs [json_rpc.rs:18-104](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/json_rpc.rs#L18-L104)): no finding. Request-envelope checks, `null` handling in stdio (`-32700`) vs HTTP (`-32600`), notification suppression, `initialize` protocol version negotiation (including `TypeError` on unhashable `protocolVersion`), `ping`, `tools/list`, `tools/call`, and JSON-RPC error codes/messages match.
- **`tool_schemas`, `call_tool`, `_tool_result`, and `_tool_error`** ([agiw/orchestrator_mcp.py:186-260](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L186-L260), [677-706](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L677-L706) vs [orchestrator.rs:38-65](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/orchestrator.rs#L38-L65), [274-292](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/orchestrator.rs#L274-L292), [1003-1030](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/orchestrator.rs#L1003-L1030)): no finding. Tool schemas, argument-type/allowlist validation order, `indent=1` text encoding, and error payload shape match.
- **`_parse_plan_brief`** ([agiw/orchestrator_mcp.py:129-158](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L129-L158) vs [orchestrator.rs:225-254](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/orchestrator.rs#L225-L254)): no finding. Closed 6-key validation, duplicate-key rejection, non-blank string checks, list limits (`8`/`5`/`3`), `lane_hint` allowlist, and `OUTPUT_INVALID` mapping match.
- **`_ci_status`** ([agiw/orchestrator_mcp.py:307-329](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L307-L329) vs [orchestrator.rs:134-184](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/orchestrator.rs#L134-L184)): no finding. Falsy rollups, non-list iterables (`str`/`dict` → `"pending"`, numeric/bool → `TYPEERROR`), item checks, and failure/pending/success precedence match.
- **`_slug` and `ID_RE`** ([agiw/orchestrator_mcp.py:64](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L64), [579-581](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L579-L581) vs [orchestrator.rs:187-222](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/orchestrator.rs#L187-L222)): no finding (within the README's lowercasing note).
- **`plan` admission, invocation, pausing, and receipt format** ([agiw/orchestrator_mcp.py:462-576](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L462-L576) vs [orchestrator.rs:625-809](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/orchestrator.rs#L625-L809)): no finding (beyond Findings 1, 4, and 18). Validation order, tuple-vs-dict unhashability (`project` vs `model`), `REFUSED_MARKERS`, `PAUSED` gating and creation, prompt text/SHA-256, child arguments, exit-code mapping, and sorted compact receipt fields on both `COMPLETED` and `BLOCKED` paths match.
- **`queue_task` validation, inbox cap, and record serialization** ([agiw/orchestrator_mcp.py:583-625](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L583-L625) vs [orchestrator.rs:812-898](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/orchestrator.rs#L812-L898)): no finding (beyond Finding 7 for `--root /` and `--root //`).
- **`task_result` lookup by ID and `_safe_result_path`** ([agiw/orchestrator_mcp.py:627-675](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L627-L675) vs [orchestrator.rs:901-1000](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/orchestrator.rs#L901-L1000)): no finding (beyond Finding 17 for pre-1970 mtimes in listing).
- **`free_pool_lane` helpers (`_map_exit`, `_child_env`, `_write_prompt`, `_json_object`, `_token`, `_usage_counts`, `_script_fields`)** ([agiw/free_pool_lane.py:217-345](file:///Users/Shared/agiw-rust-agents/agiw/free_pool_lane.py#L217-L345) vs [free_pool_lane.rs:14-214](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/free_pool_lane.rs#L14-L214)): no finding (beyond Findings 1 and 18).
- **Secret and raw-log scanning (`_SECRET`, `_ASSIGNMENT`, `_contains_secret`, `_LOG_LINE`, `_is_log_line`, `_check_text`)** ([agiw/free_pool_lane.py:66-153](file:///Users/Shared/agiw-rust-agents/agiw/free_pool_lane.py#L66-L153) vs [secret_scan.rs:5-296](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/secret_scan.rs#L5-L296)): no finding. Patterns, Unicode `re.IGNORECASE` extras (`İ`, `ı`, `ſ`, `K`), word-boundary handling, `x`-only assignment filtering, syslog/ISO/month/level/JSON log matching, BOM stripping, `splitlines`, and threshold counts match.
- **JSON codec, SHA-256, and UTC / IMF-fixdate formatting** ([json.rs](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/json.rs), [sha256.rs](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/sha256.rs), [civil_time.rs](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/civil_time.rs)): no finding (within the README's lone-surrogate and 9,998 depth-limit notes).
- **HTTP routing, auth header comparison, `Content-Length` bounds, `MAX_LINE`/`MAX_HEADERS` counts (for colon headers), and `//` path normalization** ([agiw/orchestrator_mcp.py:789-910](file:///Users/Shared/agiw-rust-agents/agiw/orchestrator_mcp.py#L789-L910) vs [http.rs](file:///Users/Shared/agiw-rust-agents/rust/agiw-orchestrator-mcp/src/http.rs)): no finding (beyond Findings 2, 5, 6, 11, 15, and 16).
