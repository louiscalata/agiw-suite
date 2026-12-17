# agiw-orchestrator-mcp

The Rust rewrite of AGIW Suite, phases 1 and 2: a port of `agiw/orchestrator_mcp.py` (the `agiw-orchestrator` MCP server), the parts of `agiw/free_pool_lane.py` it calls, and the fleet probe behind `--fleet-config` (`load_workers` and `FleetRouterClient.probe` from `agiw/fleet_router_client.py`, `load_token` from `agiw/windows_worker.py`, and the lane defaults from `agiw/fleet_local_pilot.py`). It uses only the Rust standard library. The Python server stays the shipped one; this binary is not wired into `pyproject.toml`, the Mac app or any login agent.

## Rule for failures and proof

Louis set this rule on Dec 14, 2026. Tests and CI prove behaviour, and parity with the Python code is shown by compiling and running them. Expected refusals keep the fixed wire codes the Python server sends. Any other failure aborts the process.

## Observer modules

The pure logic of the observer core was drafted by Louis's own agents on his Mac and checked here against Python 3.13.18 before being wired into `lib.rs`:

| Agent | Modules | Parity suite | Not ported |
| --- | --- | --- | --- |
| Codex Astra 6.3 | `mem_guard*.rs` (mem_guard, common, events, policy, probes, consumers, hooks, registry, watchdog) | `tests/mem_guard_parity.rs`, 13 tests | Live OS calls (process sampling, signals, notifications) |
| Codex Daybreak | `telemetry_records.rs`, `telemetry_inventory.rs`, `telemetry.rs` (5 pure functions) | `tests/telemetry_parity.rs`, 3 tests | Everything in `telemetry.py` that touches processes, sockets, files or threads |

Reviews by Gemini 4 Neon (phase 1) and the Codex free pool (mem_guard_common) are in `reviews/`. The observer modules are not called by the Rust MCP server.

## Run

From `rust/agiw-orchestrator-mcp`:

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
```

`cargo test` runs the unit tests and eight Python-vs-Rust parity suites. They need `python3` to be CPython 3.13.18, and each suite stops with a message when it is not. Patch releases of 3.13 differ in exactly what these suites compare: 3.13.14 accepts a lowercase `v` only in bracketed IPvFuture hosts and has no `_check_bracketed_netloc`. The suites import Python modules from this checkout, and CI pins 3.13.18. On a Mac, install that interpreter with `uv python install 3.13.18` and put it first on `PATH`.

| Suite | What it compares |
| --- | --- |
| `tests/parity.rs` | JSON load/dump, secret and raw-log filters, `_json_object`, `_script_fields`, `_parse_plan_brief`, `_ci_status`, slug, task id, `int()`, `splitlines`, `strip`, float repr and SHA-256 on fuzzed inputs, plus the Unicode tables over every code point. |
| `tests/stdio_parity.rs` | Both servers in `--stdio` mode on the same fuzzed JSON-RPC stream, and `plan`/`status` through a fake `free_pool_call.py` (replies, receipt codes, the PAUSED marker). |
| `tests/http_parity.rs` | Both servers over HTTP: status codes and JSON bodies for the routes, auth, origin, body-size, request-line and HTTP/0.9 cases, and the exit code and message for refused token files. |
| `tests/argparse_parity.rs` | Fuzzed command lines and `COLUMNS` values through Python's `_parser()` and the Rust port: the parsed values, or the exit code with the exact help, usage and error text. |
| `tests/rmtree_parity.rs` | `_cleanup` (the `shutil.rmtree` retry) on fuzzed temp trees with mixed modes and symlinks: what is left, every mode, and when Python raises `TypeError`. Permissions only matter when it runs as a normal user, as CI does; as root everything is removable. |
| `tests/fleet_parity.rs` | `status` → `machines` from both servers over fuzzed fleet configs: token files (modes, symlinks, sizes, whitespace, encodings), worker URLs (ports, brackets, userinfo, NFKC netloc characters), lane options, and fake workers whose `/v1/ready` replies vary the status line, headers, chunked framing, lengths and JSON bodies. |

`AGIW_FUZZ_SEED` and `AGIW_FUZZ_CASES` change the corpus. With Kani installed, `cargo kani --lib` runs the `#[cfg(kani)]` harnesses for `civil_from_days`, `decimal_value`, `compare_digest` and JSON loading of short inputs.

## Differences from the Python server

- A worker with `allow_lan: true` and a non-loopback URL is probed at the `hostname` and `port` that `urlsplit` gives, with the netloc as the `Host` header. Python's `urllib.request` re-parses the raw URL; the two agree for plain `http://host:port` values, which is all the parity suite checks in LAN mode.
- Lane defaults are read from `preview-pilot/fleet-workers.json` in the checkout the binary was built from.
- Unix only. Windows builds stop with a `compile_error!`.
- `free_pool_call.py` and a `.py` `--gh` run with `python3` from `PATH`, not the Python that runs the server.
- Failures abort the process. Python's named wire codes are kept (every refusal code, `INBOX_FULL`, `RESULT_UNREADABLE`, `QUEUE_COLLISION`, `BUDGET_UNAVAILABLE`, `TIMEOUT`, and for `gh` `FILENOTFOUNDERROR`, `PERMISSIONERROR`, `TIMEOUTEXPIRED`, `RUNTIMEERROR`). Other failures that Python's catch-all turned into a code, such as an unexpected I/O error, abort instead. In HTTP mode one abort stops the whole server; Python's threaded server keeps serving.
- No per-request log line on stderr.
- Ctrl-C in HTTP mode ends the process with the default SIGINT status. Python catches `KeyboardInterrupt` and exits 0. Catching the signal needs `unsafe` FFI, which this crate forbids.
- Temp cleanup ports `shutil.rmtree` with path-based calls instead of `dir_fd`. The results match; only protection against a symlink swapped in during the walk differs.
- `task_result` without an id aborts on a file name in `inbox/` or `results/` that is not UTF-8. Python lists it with surrogate escapes.
- HTTP errors raised while parsing the request line or headers (400, 414, 431, 501, 505) have the standard reason phrase and no HTML body, and the `Server` header has no Python version. HTTP/0.9 requests (`GET /path` with no version) are answered like Python: the body only, with no status line.
- A JSON `\uD800`-style lone surrogate becomes U+FFFD. The nesting limit is fixed at 9,998 levels.
- The command line is parsed by a port of `argparse` for this parser, including abbreviations such as `--std`. Help and usage wrap at `COLUMNS`, or at 80 columns when it is unset; Python also asks the terminal for its width, which needs `unsafe` here. Arguments that are not UTF-8 abort. An out-of-range `--port` in HTTP mode aborts where Python exits 1 with a traceback.
- `shutil.which` is approximated with execute mode bits, `gettempdir` takes `TMPDIR`, `TEMP` or `TMP` when it is a directory and otherwise `/tmp`, and `~` expands from `HOME` only.
- `str.isspace`, `str.isalnum` and `\d` use tables generated from Unicode 15.1 (Python 3.13); lowercasing uses Rust's Unicode version.
