# Rust Port Review: `jev_connection`, `local_callers`, `machine_state`, `pc_tunnel`

Review only; no files were modified.

---

## 1. Conventions Check

- **Rust `std` only:** **No finding** (with one noted workspace-local FFI shim). [Cargo.toml](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/Cargo.toml) has no third-party crates; it depends only on workspace-local [agiw-posix-sys](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-posix-sys/Cargo.toml) (zero external dependencies, thin `extern "C"` wrappers for `proc_pidpath` in [local_callers.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/local_callers.rs) and `kill`/`SIGTERM` in [pc_tunnel.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/pc_tunnel.rs)). `jev_connection.rs` and `machine_state.rs` use `std` and internal crate modules only.
- **One comment citing the Python `def` per `fn`:** **No finding.** Verified across all 4 source files and all 4 parity test files: every `fn` has exactly one preceding comment citing a Python `def`.
- **Expected refusals return uppercased Python exception class name; anything else panics:** **Findings noted below** (`Association::snapshot_locked` fails to panic on `"idle"`/`"checking"` where Python raises `KeyError`; `LocalCallers::sample` fails to panic on non-dict `models` rows where Python raises `AttributeError`; `bounded_command` panics on non-finite/huge timeout where Python raises a catchable `ValueError`/`OverflowError`). All returned error strings themselves (`TIMEOUTEXPIRED`, `VALUEERROR`, `TIMEOUTERROR`, `OSERROR`, `UNICODEDECODEERROR`, `OVERFLOWERROR`, `TYPEERROR`, `PERMISSIONERROR`, `ATTRIBUTEERROR`, `KEYERROR`, `JSONDECODEERROR`) follow the uppercased class-name convention.

---

## 2. Behaviour Findings

### Module 1: `jev_connection`

#### 1.1 `snapshot_locked` accepts `"idle"` and `"checking"` as finished probe results instead of panicking
- **Severity:** medium
- **Python function:** `JevConnection._snapshot_locked` in [jev_connection.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/jev_connection.py#L144-L160)
- **Rust function:** `Association::snapshot_locked` in [jev_connection.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/jev_connection.rs#L321-L354)
- **Concrete input:** Put `Association` in `Configured("A")` + `Checking("A")`, call `transition_locked("finish", None, Some("A"), Some("idle"))` (or `Some("checking")`), then call `snapshot_locked()`.
- **Expected vs actual:**
  - **Expected (Python):** `self._probe.state` is `FINISHED` and `self._probe.result` is `"idle"`, which is not in `_CHECK_STATES` -> raises `KeyError: 'idle'` (so by port convention Rust should panic).
  - **Actual (Rust):** `snapshot_locked` collapses `ProbeState::NotRun => "idle"`, `ProbeState::Checking => "checking"`, and `ProbeState::Finished => self.probe.result` into a single `state` string before matching `"idle"` / `"checking"`, so it returns `{"configured": true, "state": "idle", "message": "Connection check has not been run."}` (or `"checking"`).
- **Would parity test catch it?** No. [jev_connection_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/jev_connection_parity.rs#L363-L433) only passes `result` drawn from `STATES`, which excludes `"idle"` and `"checking"`.

#### 1.2 `default_helper` requires `Resources/jev_connection.py` to exist when launched from `Contents/MacOS/`
- **Severity:** medium
- **Python function:** `_default_helper` in [jev_connection.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/jev_connection.py#L48-L57)
- **Rust function:** `default_helper` in [jev_connection.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/jev_connection.rs#L81-L97)
- **Concrete input:** macOS app bundle `Example.app/Contents/MacOS/agiw-orchestrator` and `Example.app/Contents/MacOS/JevKeychain`, with no `Example.app/Contents/Resources/jev_connection.py` file on disk.
- **Expected vs actual:**
  - **Expected:** Locate the sibling `Contents/MacOS/JevKeychain` helper inside the installed app bundle.
  - **Actual (Rust):** When `current_exe()` is inside `MacOS/`, `default_helper` calls `directory.parent()?.join("Resources/jev_connection.py").canonicalize().ok()?`, which returns `None` if the Python script is absent.
- **Would parity test catch it?** No. `helper_discovery_matches_python` in [jev_connection_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/jev_connection_parity.rs#L437-L473) only tests `bundled_helper` and never calls `default_helper()`.

#### 1.3 `helper_command` swallows reader-thread spawn failure as `Ok(None)` instead of panicking
- **Severity:** low
- **Python function:** `JevConnection._helper_command` in [jev_connection.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/jev_connection.py#L67-L80)
- **Rust function:** `helper_command` in [jev_connection.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/jev_connection.rs#L125-L180)
- **Concrete input:** Valid absolute helper executable when `thread::Builder::new().spawn(...)` fails in `drain()` (e.g., `EAGAIN` under thread-limit exhaustion).
- **Expected vs actual:**
  - **Expected (Python):** `subprocess.run` raises `RuntimeError` (not caught by `except OSError:`), propagating out of `status()` / `request_check()` (so by convention Rust should panic).
  - **Actual (Rust):** `let Ok(stdout) = drain(...) else { return Ok(None); };` silently converts it to `Ok(None)` -> `Credential(Unavailable)`.
- **Would parity test catch it?** No. `helper_command` is not parity-tested under thread exhaustion.

---

### Module 2: `local_callers`

#### 2.1 `bounded_command` kills only the direct child on timeout/oversize instead of the process group (`killpg`), and uses `setpgid` instead of `setsid`
- **Severity:** high
- **Python function:** `telemetry._bounded_command` (called by `LocalCallers._pids`) in [telemetry.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/telemetry.py#L253-L330) and [local_callers.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/local_callers.py#L122-L124)
- **Rust function:** `bounded_command` in [local_callers.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/local_callers.rs#L252-L329) (with `ChildGuard::drop` in [process.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/process.rs#L9-L15))
- **Concrete input:** Command spawning a grandchild that inherits stdout/stderr and sleeps (`["/bin/sh", "-c", "sleep 10 & sleep 10"]`) with `timeout = 0.1`.
- **Expected vs actual:**
  - **Expected (Python):** `start_new_session=True` creates a new session (`setsid`) and `os.killpg(process.pid, signal.SIGKILL)` kills the entire process group on timeout or oversize, terminating both parent and grandchild.
  - **Actual (Rust):** `.process_group(0)` calls `setpgid(0, 0)` (not `setsid`), and `ChildGuard::drop` calls `self.0.kill()`, which sends `SIGKILL` only to the direct child PID — leaking any grandchild processes.
- **Would parity test catch it?** No. [local_callers_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/local_callers_parity.rs) never exercises `LocalCallers::new(None, None, None)` (`bounded_command`), and the unit test in [local_callers.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/local_callers.rs#L548-L580) only runs `/bin/sleep 5` (no grandchild).

#### 2.2 `bounded_command` panics on `NaN`, `+inf`, or very large `timeout` values instead of returning an error
- **Severity:** medium
- **Python function:** `LocalCallers._pids` / `LocalCallers.sample` in [local_callers.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/local_callers.py#L118-L125) and [local_callers.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/local_callers.py#L202-L227)
- **Rust function:** `LocalCallers::pids` and `bounded_command` in [local_callers.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/local_callers.rs#L277) and [local_callers.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/local_callers.rs#L404-L429)
- **Concrete input:** `LocalCallers::new(None, Some(Box::new(|| f64::NAN)), None)` calling `sample(...)` with a busy Mac model, or `pids("LISTEN", 4321, f64::INFINITY)` / `pids("LISTEN", 4321, 1e20)`.
- **Expected vs actual:**
  - **Expected (Python):** `remaining <= 0` is `False` for `NaN`/`inf`/`1e20`; `_bounded_command` raises `ValueError`/`OverflowError`, which `sample()` catches in `except Exception:` and converts into `(None, source("unavailable", "Could not list local callers or verify listener"))`.
  - **Actual (Rust):** `Duration::from_secs_f64(timeout)` panics (aborting the process under `panic = "abort"`).
- **Would parity test catch it?** No. `local_callers_parity.rs` never tests `bounded_command` and never passes `NaN`/`Infinity`/`1e20` for `clock` or `deadline`.

#### 2.3 `LocalCallers::sample` silently ignores non-dict items in `models` instead of panicking
- **Severity:** medium
- **Python function:** `LocalCallers.sample` in [local_callers.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/local_callers.py#L179-L189)
- **Rust function:** `LocalCallers::sample` in [local_callers.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/local_callers.rs#L492-L497)
- **Concrete input:** `sample(&[Value::Null], &Value::integer(4321), Some(&[Value::integer(982), Value::string("/bin/app")]), &Value::Bool(true))`.
- **Expected vs actual:**
  - **Expected (Python):** `row.get("host")` on `None` raises `AttributeError` (so by port convention Rust should panic).
  - **Actual (Rust):** `Value::get` returns `None` for non-`Value::Object`, so `sample` silently ignores the element and returns `(None, source("not-checked", "Not sampled; no local model requests observed"))`.
- **Would parity test catch it?** No. `sampling_identity_budget_and_cache_match_python` in [local_callers_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/local_callers_parity.rs#L422-L560) always puts JSON objects in `tick.models`.

---

### Module 3: `machine_state`

#### 3.1 `key()` equates distinct `NaN` floats via `to_bits()`, breaking grouping, instance coverage, and peer deduplication
- **Severity:** high
- **Python functions:** `_local_model_counts` ([machine_state.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/machine_state.py#L114-L137)) and `machines_summary` ([machine_state.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/machine_state.py#L168-L191))
- **Rust functions:** `key`, `activity`, `local_model_counts`, `machines_summary` in [machine_state.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/machine_state.rs#L508-L518)
- **Concrete inputs (verified against Python):**
  1. `_local_model_counts([{"id": float("nan"), "loaded": True}, {"id": float("nan"), "loaded": False}], False)`
     - **Expected (Python):** `[{"loadedState": "loaded", "activity": "unknown"}, {"loadedState": "inactive", "activity": "unknown"}]` (2 groups; `float("nan") != float("nan")`).
     - **Actual (Rust):** `[{"loadedState": "loaded", "activity": "unknown"}]` (merged into 1 group because `Key::Float(f64::NAN.to_bits())` compares equal to itself).
  2. `_local_model_counts([{"id": "m", "loaded": True, "source": "lmstudio-api", "loadedInstanceIds": [float("nan")]}, {"modelKey": "m", "id": "a", "instanceId": float("nan"), "loaded": True, "source": "lms-ps", "state": "idle"}], True)`
     - **Expected (Python):** `[{"loadedState": "loaded", "activity": "unknown"}]` (`{nan} <= {nan}` is `False` for distinct float objects, so instance coverage is not proven).
     - **Actual (Rust):** `[{"loadedState": "loaded", "activity": "idle"}]` (falsely claims `"idle"`).
  3. `machines_summary({"sampledAt": 1800000000}, [{"source": {"platform": "windows", "host": "pc", "node": float("nan")}}, {"source": {"platform": "windows", "host": "pc", "node": float("nan")}}])`
     - **Expected (Python):** 3 rows (mac + 2 windows rows).
     - **Actual (Rust):** 2 rows (second peer silently dropped as duplicate).
- **Would parity test catch it?** No. Neither `model_aliases_match_python` nor `local_and_peer_rows_match_python` in [machine_state_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/machine_state_parity.rs#L574-L744) constructs a case with two `NaN` keys in the same `models`/`peers` list, and random sampling almost never generates two `NaN` keys in the same small list.

#### 3.2 `iso_clock` encodes CPython 3.13 `datetime.fromisoformat` parser quirks that diverge on Python 3.14+ (used in CI) and Python 3.9–3.10
- **Severity:** medium
- **Python function:** `observation_age` in [machine_state.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/machine_state.py#L51-L64)
- **Rust function:** `iso_clock` / `observed_timestamp` in [machine_state.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/machine_state.rs#L255-L310)
- **Concrete inputs (verified against Python 3.14.10 and 3.15.2):**
  - `report = {"observedAt": "2020-01-01T24:00:00Z"}`, `now = 0.0`: Python 3.14 accepts `24:00:00` (`age = -1577923200.0`); Rust rejects (`seconds < 86400` -> `None`).
  - `report = {"observedAt": "2027-01-15T12.123Z"}` or `"1970-01-01T09:12:13:4Z"`, `now = 0.0`: Python 3.14 rejects (`ValueError` -> `None`); Rust accepts (emulating a CPython 3.13 `parse_isoformat_time` bug).
  - `report = {"observedAt": "1970-01-01T12:00:00-05:60"}`, `now = 0.0`: Python 3.15 rejects (`minute must be in 0..59` -> `None`); Rust accepts (`!zone` guard skips minute/second range check for offsets).
- **Would parity test catch it?** No — [python_version/mod.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/python_version/mod.rs#L3) pins the oracle strictly to CPython `3.13.18`, whereas `AGENTS.md` states Python 3.9 is the supported minimum and CI also runs Python 3.14.

---

### Module 4: `pc_tunnel`

#### 4.1 `pc_tunnel::main` does not register `SIGTERM`/`SIGINT` signal handlers or print status output
- **Severity:** high
- **Python function:** `main` in [pc_tunnel.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/pc_tunnel.py#L268-L281)
- **Rust function:** `main` in [pc_tunnel.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/pc_tunnel.rs#L532-L541)
- **Concrete input:** Running `main` with a runnable config and sending `SIGTERM` or `SIGINT` to the process.
- **Expected vs actual:**
  - **Expected (Python):** Installs `SIGTERM` and `SIGINT` handlers that set `stop`, causing `supervise` to cleanly terminate (and if needed kill) the `ssh` child and return exit code `0`. When not runnable, prints the JSON status line and returns `1`.
  - **Actual (Rust):** Takes an external `&Stop`, installs no signal handlers (leaving `SIGTERM`/`SIGINT` at default termination without terminating the `ssh` child unless the caller wires signals itself), and returns `(i32, Option<String>)` without printing.
- **Would parity test catch it?** No. [pc_tunnel_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/pc_tunnel_parity.rs#L361) only calls `tunnel::main_output()`, never `tunnel::main()`, and the Python oracle monkey-patches `t.signal` and `t.supervise` to no-ops.

#### 4.2 `config_file` ignores non-string truthy `AGIW_PC_SSH_CONFIG` instead of flagging `config_invalid`
- **Severity:** medium
- **Python functions:** `_config_file` and `load_config` in [pc_tunnel.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/pc_tunnel.py#L85-L108)
- **Rust functions:** `config_file` and `load_config` in [pc_tunnel.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/pc_tunnel.rs#L127-L144) and [pc_tunnel.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/pc_tunnel.rs#L195-L219)
- **Concrete input:** `load_config(None, Some({"AGIW_PC_SSH_CONFIG": 1}))` (verified against Python).
- **Expected vs actual:**
  - **Expected (Python):** `_config_file` returns `1`; `Path(1)` raises `TypeError`, caught by `load_config`, returning `{"user": None, "host": None, "identityFile": None, "forwards": [], "error": "config_invalid"}`.
  - **Actual (Rust):** `if let Some(Value::String(path)) = env.get(CONFIG).filter(|v| v.truthy())` does not match `Value::Integer("1")`, returns `None`, and `load_config` returns a valid blank config without `"error": "config_invalid"`.
- **Would parity test catch it?** No. `paths_match_python` in [pc_tunnel_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/pc_tunnel_parity.rs#L304-L313) only sets `AGIW_PC_SSH_CONFIG` to `""` or `"./explicit"`.

#### 4.3 `home_file` panics when `HOME` is unset instead of falling back to the passwd database like `Path.home()`
- **Severity:** medium
- **Python function:** `_config_file` in [pc_tunnel.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/pc_tunnel.py#L85-L93)
- **Rust function:** `home_file` in [pc_tunnel.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/pc_tunnel.rs#L147-L152)
- **Concrete input:** `load_config(None, None)` in an environment where `HOME` is unset (common in launchd/daemon contexts) and `AGIW_PC_SSH_CONFIG` is unset.
- **Expected vs actual:**
  - **Expected (Python):** `Path.home()` falls back to `pwd.getpwuid(os.getuid()).pw_dir` and checks `~/.config/agiw/pc-tunnel.json`.
  - **Actual (Rust):** `std::env::var("HOME").expect("HOME is set")` panics (aborts).
- **Would parity test catch it?** No. `paths_match_python` passes a closure stub instead of calling `home_file`, and never calls `load_config(None, None)`.

#### 4.4 `load_config` / `config_from_bytes` silently replaces lone JSON surrogates in `identityFile` with `U+FFFD`
- **Severity:** low
- **Python function:** `load_config` in [pc_tunnel.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/pc_tunnel.py#L96-L109)
- **Rust function:** `apply_file` / `config_from_bytes` in [pc_tunnel.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/pc_tunnel.rs#L155-L172) (via [json.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/json.rs#L326))
- **Concrete input:** Config file bytes `b'{"identityFile":"/a\\ud800b"}'` with empty `env`.
- **Expected vs actual:**
  - **Expected (Python):** `json.loads` preserves the lone surrogate -> `config["identityFile"] == "/a\ud800b"` (JSON `"identityFile": "/a\ud800b"`).
  - **Actual (Rust):** `json::loads` replaces `\ud800` with `U+FFFD` -> `config["identityFile"] == "/a\u{FFFD}b"` (JSON `"identityFile": "/a\ufffdb"`).
- **Would parity test catch it?** No. `config_commands_and_listeners_match_python` in [pc_tunnel_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/pc_tunnel_parity.rs#L398-L419) never feeds a lone-surrogate escape in `identityFile`.

#### 4.5 `port_accepts` with zero timeout and `Child::force_kill` blocking `wait()`
- **Severity:** low
- **Python functions:** `port_accepts` ([pc_tunnel.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/pc_tunnel.py#L163-L171)) and `supervise` ([pc_tunnel.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/pc_tunnel.py#L260-L264))
- **Rust functions:** `port_accepts` ([pc_tunnel.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/pc_tunnel.rs#L298-L300)) and `Child::force_kill` ([pc_tunnel.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/pc_tunnel.rs#L466-L469))
- **Concrete input:**
  1. `port_accepts(listening_port, Duration::ZERO)`: Rust's `TcpStream::connect_timeout` unconditionally returns `Err(InvalidInput)` (`false`) for `Duration::ZERO`, whereas on macOS loopback Python's non-blocking `sock.connect()` can succeed immediately (`True`).
  2. `Child::force_kill` calls `self.wait().expect("reap ssh")` unconditionally after `self.kill()` (good for avoiding zombies, but blocks indefinitely if the child is stuck in uninterruptible sleep, whereas Python returns immediately after `proc.kill()`).
- **Would parity test catch it?** No. Neither `port_accepts` nor `ForwardProcess for Child` is called in any test.

---

## 3. Parity Test Weaknesses

### [jev_connection_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/jev_connection_parity.rs)
- **`JevConnection` concurrency & state orchestration bypassed in parity tests:** `helper_timeouts_match_python` and `association_sequences_match_python` ([L285-L433](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/jev_connection_parity.rs#L285-L433)) do not test `JevConnection::{status, request_check, run_probe}` at all — `sequence()` re-implements their logic inline over `Association` (even manually translating `"<timeout>"` via `check_state(None)`). Bugs in `JevConnection` itself are invisible to the parity suite.
- **`default_helper()` untested:** `helper_discovery_matches_python` ([L437-L473](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/jev_connection_parity.rs#L437-L473)) tests only `bundled_helper` with a synthetic `exists` filter, and the oracle stubs `Path.resolve` and `Path.is_file`.
- **No parity test of a working helper executable:** `unavailable_helpers_match_python` ([L477-L494](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/jev_connection_parity.rs#L477-L494)) only passes paths that all yield `unavailable` (missing, directory, relative, or `/bin/echo`). Real `helper_command` execution returning valid `status-revision` / `check` JSON, non-zero exit codes, signals, >1024-byte stdout, or timeouts is never compared against Python.
- **Missing edge cases in `transition_locked`:** Never tests `finish` with `result` in `{"idle", "checking", "start-failed", "bogus"}` (would have caught Finding 1.1) or `start` when not `Configured`.

### [local_callers_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/local_callers_parity.rs)
- **`bounded_command` and `proc_pidpath` excluded from parity:** Every test supplies a mocked runner and mocked `executable`; `LocalCallers::new(None, None, None)` is never parity-tested against Python's `_bounded_command` / `_listener_executable` (hiding Finding 2.1 and 2.2).
- **Incomplete unit test for `bounded_command`:** `bounded_metadata_preserves_bytes_and_checks_exit_status` in [local_callers.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/local_callers.rs#L548-L580) never tests stderr merging, invalid UTF-8 output, signal termination, `ENOENT`, non-finite/large timeouts, or process-group termination of grandchildren.
- **Skipped inputs in `sample_case`:** Never tests non-dict elements in `models` (hiding Finding 2.3), non-finite `clock()` values, PIDs `> i32::MAX` in `listener`, or non-empty `stderr` / `returncode == 1` with non-empty stdout / `returncode == 2` inside `sample()`.

### [machine_state_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/machine_state_parity.rs)
- **Repeated `NaN` keys never tested:** `model_aliases_match_python` and `local_and_peer_rows_match_python` never place two `NaN` values as `id`/`modelKey`/`instanceId`/`loadedInstanceIds`/`node` in the same call, completely missing Finding 3.1.
- **Symlink & error branches in `resolve()` / `find_jaryo_root()` untested:** `jaryo_roots_match_python` ([L203-L250](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/machine_state_parity.rs#L203-L250)) runs its randomized loop against `jaryo_root_at` (bypassing `resolve` and `metadata` error handling) and never creates real symlinks, symlink loops, broken symlinks, or unreadable (`EACCES`) directories.
- **Skipped error-path inputs:** `expire_machines` is not tested with non-empty string or non-empty dict `rows` (`ATTRIBUTEERROR` path in `records()`); `local_summary` is not tested with non-empty string/dict `sources` or `models`.
- **Single-CPython pin masks CI version drift:** Pinning `python_version::require_python()` to `3.13.18` guarantees the suite will fail on systems with Python 3.14 (used in CI) and masks Finding 3.2.

### [pc_tunnel_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/pc_tunnel_parity.rs)
- **`port_accepts`, `ForwardProcess for Child`, `home_file`, and `main` completely untested:**
  - [pc_tunnel.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/pc_tunnel.rs) has zero `#[cfg(test)]` unit tests.
  - `supervisor_matches_python` ([L513-L520](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/pc_tunnel_parity.rs#L513-L520)) calls `tunnel::supervise(&valid, &stop)` only *after* `stop.stop()`, so `spawn`, `Child::running`, `Child::terminate`, `Child::wait_for_exit`, and `Child::force_kill` are never executed.
  - `config_commands_and_listeners_match_python` calls `config_from_bytes` and `main_output`, never `load_config` or `main`.
  - `port_accepts` is never called in any test.
- **Non-oracle self-assertions for `load_config`:** Lines [330-341](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/pc_tunnel_parity.rs#L330-L341) assert `tunnel::load_config` only against Rust's own `blank()` / `invalid` (not against Python), and never test reading a valid JSON config file from disk, `load_config(None, None)`, or unset `HOME` (hiding Finding 4.3).
- **Skipped inputs:** Never tests non-string truthy `AGIW_PC_SSH_CONFIG` (hiding Finding 4.2) or lone-surrogate escapes in `identityFile` (hiding Finding 4.4).

---

## 4. Areas Checked with No Finding

- **`jev_connection`:** `bundled_helper` path-parent matching (`Contents/Resources` -> `Contents/MacOS/JevKeychain`); `key_status` JSON schema, exact-3-key check, bool-vs-int discrimination, revision regex `[A-Za-z0-9:-]{1,128}`, 1024-byte ceiling, and invalid UTF-8 handling; `check_state` single-key `"state"` validation and `_CHECK_STATES` membership; `Association::transition_locked` (`reset`, `observe`, `start`, `finish`, unknown event -> `"VALUEERROR"`); `JevConnection::new` pure-path normalization and NUL-byte `is_file()` handling (`False` in Python 3.13+ and Rust). **No finding.**
- **`local_callers`:** `endpoint` (host bracket stripping, IPv4/IPv6 canonicalization including `::`, `::ffff:127.0.0.2`, `::ffff:0.0.0.0`, scoped IPv6, 4300-digit port cap); `listeners` (loopback + unspecified detection including `::ffff:0.0.0.0`, `splitlines` Unicode separators, >4300-digit PID `VALUEERROR`); `parse` (socket half pairing, wildcard/loopback/`local_addresses` symmetry check, 1..=64 printable non-blank process name check, case-insensitive `(name.lower(), pid)` sorting); `runner_output` and `validate_output` (1 MiB character limit for runner, `split('\n')` vs `splitlines()` diagnostic checks, `0 < pid < 2**31` and `p`/`c`/`n` state machine); `LocalCallers::sample` identity validation, `busy`/`complete` calculation on valid object rows, and 2-second cache `ageSeconds` update. **No finding.**
- **`machine_state`:** `finite_number` (bool rejection, huge-int overflow -> `false`); `utc_iso` and `utc_iso_milliseconds` (ties-to-even microsecond rounding, floor truncation for negative floats including `-1e-17`/subnormals, negative-year formatting on macOS, `VALUEERROR`/`OVERFLOWERROR`/`OSERROR`/`TYPEERROR` boundaries); `platform_name`; `machine_summary` (all `reasonCode` precedence branches, `freshForSeconds` exact comparison above `2^53` via `older()`, `handsOff`, token rates, `modelsComplete`/`loadedCount`/`busyCount`, unhashable `reason` -> `TYPEERROR`); `local_summary` (`lmstudio-api`/`lms-ps` liveness, `loadedInstanceCount` comparison including `bool`/`float` equality, `observedAt` integer subtraction, `reasonCode` missing vs `null`); `expire_machines` in-place mutation and `ageSeconds` clamping (`max(0.0, age)` preserving `int` vs `float` `0.0`); `resolve()` stopping on symlink loops without raising (matches Python `Path.resolve(strict=False)`). **No finding.**
- **`pc_tunnel`:** `port`, `identity` (Unicode char-length 400 cap, leading `/`, `\n`/`\0` rejection, `\r` allowance), `forwards` (1..=8 items, `_NAME` regex, colon stripping on `id`, default `pc:{name}`), `apply` (unknown-key rejection, field validation order and partial mutation on failure), `apply_file` (universal newlines + 8192-char limit), `runnable`, `ssh_command` (argv order and `"VALUEERROR"` when not runnable), `describe` (refusal precedence, closed-port list formatting, missing-identity detail suffix), `targets` (duplicate forward-name last-wins map and `base: None` fallback), and `supervise_with` loop/wait/terminate/kill ordering. **No finding.**
