# agiw-orchestrator-mcp

Phase 1 of the Rust rewrite of AGIW Suite: a port of `agiw/orchestrator_mcp.py` (the `agiw-orchestrator` MCP server) and the parts of `agiw/free_pool_lane.py` it calls. It uses only the Rust standard library. The Python server stays the shipped one; this binary is not wired into `pyproject.toml`, the Mac app or any login agent.

## Rule for failures and proof

Louis set this rule on Dec 14, 2026. Tests and CI prove behaviour, and parity with the Python code is shown by compiling and running them. Expected refusals keep the fixed wire codes the Python server sends. Any other failure aborts the process.

## Run

```sh
cargo run --release -- --stdio --no-auth --root /tmp/agiw-root
cargo run --release -- --port 18795 --token-file ~/.config/agiw/orchestrator-mcp.token
```

The flags, defaults, exit codes and messages follow `agiw-orchestrator --help`.

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --release --locked
cargo kani --lib
```

`cargo test` runs the unit tests in every module and three Python-vs-Rust parity suites. They need `python3` 3.13, whose Unicode 15.1 tables and HTTP server behaviour they compare against, and import `agiw/` from this checkout. CI pins 3.13 for that reason.

| Suite | What it compares |
| --- | --- |
| `tests/parity.rs` | JSON load/dump, secret and raw-log filters, `_json_object`, `_script_fields`, `_parse_plan_brief`, `_ci_status`, slug, task id, `int()`, `splitlines`, `strip`, float repr and SHA-256 on fuzzed inputs, plus the Unicode tables over every code point. |
| `tests/stdio_parity.rs` | Both servers in `--stdio` mode on the same fuzzed JSON-RPC stream, and `plan`/`status` through a fake `free_pool_call.py` (replies, receipt codes, the PAUSED marker). |
| `tests/http_parity.rs` | Both servers over HTTP: status codes and JSON bodies for the routes, auth, origin and body-size cases. |

`AGIW_FUZZ_SEED` and `AGIW_FUZZ_CASES` change the corpus. Kani harnesses (`#[cfg(kani)]`) cover `civil_from_days`, `decimal_value`, `compare_digest` and JSON loading of short inputs.

## Differences from the Python server

- `--fleet-config` is not ported. Each configured file reports `{"config": <name>, "error": "NOT_PORTED"}` under `machines`.
- Unix only. Windows builds stop with a `compile_error!`.
- `free_pool_call.py` and a `.py` `--gh` run with `python3` from `PATH`, not the Python that runs the server.
- Failures abort the process. Python's named wire codes are kept (every refusal code, `INBOX_FULL`, `RESULT_UNREADABLE`, `QUEUE_COLLISION`, `BUDGET_UNAVAILABLE`, `TIMEOUT`, and for `gh` `FILENOTFOUNDERROR`, `PERMISSIONERROR`, `TIMEOUTEXPIRED`, `RUNTIMEERROR`). Other failures that Python's catch-all turned into a code, such as an unexpected I/O error, abort instead. In HTTP mode one abort stops the whole server; Python's threaded server keeps serving.
- No per-request log line on stderr.
- HTTP errors raised while parsing the request line or headers (400, 414, 431, 501, 505) have no HTML body, the `Server` header has no Python version, HTTP/0.9 requests get 400, and header lines without a colon are ignored.
- A JSON `\uD800`-style lone surrogate becomes U+FFFD. The nesting limit is fixed at 9,998 levels.
- `argparse` prefix abbreviations such as `--std` are not accepted.
- `shutil.which` is approximated with execute mode bits, `gettempdir` takes `TMPDIR`, `TEMP` or `TMP` when it is a directory and otherwise `/tmp`, and `~` expands from `HOME` only.
- `str.isspace`, `str.isalnum` and `\d` use tables generated from Unicode 15.1 (Python 3.13); lowercasing uses Rust's Unicode version.
