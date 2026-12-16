> **Scope note:** The prompt text was truncated (`<truncated 91760 bytes>`) at line 195 of [gpu_probe.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/gpu_probe.rs). To complete the review, I read the remainder of [gpu_probe.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/gpu_probe.rs), [gpu_probe_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/gpu_probe_parity.rs), and the next module in alphabetical order ([inference_stats.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/inference_stats.py), [inference_stats.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/inference_stats.rs), [inference_stats_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/inference_stats_parity.rs)), plus shared helpers they invoke ([machine_state.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/machine_state.rs), [json_bytes.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/json_bytes.rs), [telemetry_records.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/telemetry_records.rs), [posix_path.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/posix_path.rs), [process.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/process.rs)). All parity comparisons below are against CPython 3.13 semantics (as pinned by [python_version/mod.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/python_version/mod.rs)).

---

## Behaviour & Convention Findings

### 1. `client_models`

#### 1.1. `opencode_query` SQL ordering diverges from Python on empty-string / mixed-type `time_updated`
- **Severity:** High
- **Python function:** `_opencode_observations` ([client_models.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/client_models.py#L418-L422))
- **Rust function:** `opencode_query` / `opencode_observations` ([client_models.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/client_models.rs#L651-L670))
- **Concrete input:** A `session` table with 8 rows having `time_updated = ''` (empty string) and 1 row `('s1', '{"id":"gpt-5"}', 1700000000)`. (Also: a `session` table mixing an ISO string `'2024-01-01T00:00:00Z'` and an integer `1700000000` or `NULL`.)
- **Expected vs Actual:**
  - *Empty string:* Python evaluates `row[2] or 0`, turning `''` into `0`, so `1700000000` sorts first and `'gpt-5'` is selected in `sessions[:8]`. Rust's SQL uses `ORDER BY coalesce(time_updated, 0) DESC`, which keeps `''` as `TEXT`; because SQLite sorts `TEXT > INTEGER`, the 8 empty-string rows sort above `1700000000` and `'s1'` is dropped completely.
  - *Mixed `str` and `int`/`NULL`:* Python's `sessions.sort(key=lambda row: row[2] or 0, reverse=True)` raises `TypeError: '<' not supported between instances of 'str' and 'int'`. Rust's SQLite query succeeds and silently ranks `TEXT` rows above numeric rows.
- **Parity test catches it?** No. `bounded_sql_queries_match_python` in [client_models_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/client_models_parity.rs#L401-L450) only inserts positive integer `time_updated` values (`1700000000 + i % 11`).

#### 1.2. `unique_pairs` misclassifies invalid JSON containing `NaN`/`Infinity`/`-Infinity` as `VALUEERROR` instead of `JSONDECODEERROR`
- **Severity:** High
- **Python function:** `_read_subagent_feed` / `unique_pairs` ([client_models.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/client_models.py#L105-L115))
- **Rust function:** `unique_pairs` / `parse_subagent_feed` / `read_subagent_feed` ([client_models.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/client_models.rs#L368-L379))
- **Concrete input:** `raw = b'{"x": NaN,'` (or `b'[Infinity'`)
- **Expected vs Actual:** Python's `json.loads(line, object_pairs_hook=unique_pairs)` permits `NaN`/`Infinity`, reaches the trailing syntax error, and raises `JSONDecodeError` (`JSONDECODEERROR`). Rust's `unique_pairs` falls back to `telemetry_records::json_object`, whose `JsonLimitScanner` immediately returns `LimitScan::Refused` on `NaN`/`Infinity`/`-Infinity`, returning `Err("VALUEERROR")`.
- **Parity test catches it?** No. `feed_refusals_match_python` ([client_models_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/client_models_parity.rs#L325-L348)) tests valid `b'{"x":NaN}'` (which succeeds on the `LOADS_UNIQUE` fast path) and `b'{'`, but never invalid JSON containing `NaN`/`Infinity`.

#### 1.3. `client_models::fromisoformat` diverges from CPython `datetime.fromisoformat` on week-date numeric separators, trailing NUL/single-char/post-fraction text, and `Z` as separator
- **Severity:** Medium
- **Python functions:** `_timestamp`, `collect_claude_subagents`, `normalize_claude_subagent_hook` ([client_models.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/client_models.py#L39-L63), [#L145-L150](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/client_models.py#L145-L150), [#L239-L249](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/client_models.py#L239-L249))
- **Rust functions:** `iso_date`, `iso_clock`, `fromisoformat`, `timestamp`, `event_time`, `normalize_claude_subagent_hook` ([client_models.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/client_models.rs#L62-L159), [#L181-L248](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/client_models.rs#L181-L248))
- **Concrete inputs:**
  1. `"2024W011012Z"` (basic week date `2024W011`, digit separator `'0'`, time `12Z`)
  2. `"2024-01-01T12:00:00Z\0"`, `"2024-01-01T12345Z"`, `"2024-01-01T00:00:00.123456xyzZ"`, `"2024-01-01T000000123456Z"`
  3. `normalize_claude_subagent_hook(valid_payload, "2024-01-01Z00:00:00+00:00")` (where `Z` is the date/time separator)
- **Expected vs Actual:**
  1. Python `_timestamp("2024W011012Z")` returns `1704110400.0` (`2024-01-01T12:00:00Z`). Rust's `iso_date` checks `tail.bytes().take_while(is_ascii_digit).count() % 2 == 1` (which is `false` for 4 digits `"1012"`), fails to consume weekday `'1'`, and returns `None` (and `malformed-event` / `VALUEERROR` in subagent functions).
  2. Python `datetime.fromisoformat` accepts all four CPython parser quirks; Rust `client_models::iso_clock` rejects all four (`None`).
  3. Python `datetime.fromisoformat("2024-01-01Z00:00:00+00:00")` succeeds (`2024-01-01T00:00:00Z`), whereas Rust `normalize_claude_subagent_hook` calls `observed_at.replace('Z', "+00:00")` unconditionally, corrupting the separator into `"2024-01-01+00:0000:00:00+00:00"` and returning `Err(("VALUEERROR", ...))`.
- **Parity test catches it?** No. Neither `models_and_timestamps_match_python` nor `normalization_matches_python` generates any of these inputs.

#### 1.4. `roots()` diverges on `HOME=""` and panics when `HOME` is unset
- **Severity:** Medium
- **Python function:** `_roots` ([client_models.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/client_models.py#L191-L212))
- **Rust function:** `roots` ([client_models.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/client_models.rs#L331-L365))
- **Concrete inputs:**
  1. Environment with `HOME=""`
  2. Environment with `HOME` unset
- **Expected vs Actual:**
  1. With `HOME=""`, Python `Path.home()` returns `PosixPath('/')`, so `claude` is `"/.claude/projects"`. Rust computes `posix_path::join("", ".claude/projects")` = `".claude/projects"` (relative path).
  2. With `HOME` unset, Python `Path.home()` falls back to `pwd.getpwuid(os.getuid()).pw_dir` (e.g. `"/Users/<user>"`). Rust calls `std::env::var("HOME").expect("home directory")` and panics.
- **Parity test catches it?** No. `isolated_clients_and_paths_match_python` only calls `m::roots()` once with the ambient test-process environment.

#### 1.5. `safe()` rejects empty root `Path::new("")` where Python `Path("")` normalizes to `"."`
- **Severity:** Low
- **Python function:** `_safe` ([client_models.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/client_models.py#L215-L232))
- **Rust function:** `safe` ([client_models.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/client_models.rs#L372-L399))
- **Concrete input:** `path = Path("client_models.py")`, `root = Path("")`, `directory = False` (in a trusted cwd)
- **Expected vs Actual:** Python `Path("")` is `PosixPath('.')`, so `_safe` returns `True`. Rust's `root == Path::new(".")` is `false` for `Path::new("")`, so `current.symlink_metadata()` calls `lstat("")` (`ENOENT`) and returns `false`.
- **Parity test catches it?** No. `isolated_clients_and_paths_match_python` only tests 4 absolute paths under `CARGO_MANIFEST_DIR/src`.

#### 1.6. `parse_tail` / `observed_message` / `session_choice` silently drop deeply nested JSON instead of propagating `RecursionError`
- **Severity:** Medium
- **Python functions:** `_tail_records`, `observed_message`, `_opencode_observations` ([client_models.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/client_models.py#L314-L320), [#L393-L397](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/client_models.py#L393-L397), [#L432-L435](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/client_models.py#L432-L435))
- **Rust functions:** `parse_tail`, `observed_message`, `session_choice` ([client_models.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/client_models.rs#L525-L534), [#L618-L648](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/client_models.rs#L618-L648))
- **Concrete input:** `b'{"a":' * 600 + b'1' + b'}' * 600` (valid UTF-8, `< MAX_LINE` bytes, deeper than Python's default recursion limit of 1000)
- **Expected vs Actual:** Python catches only `(UnicodeError, ValueError)` / `ValueError`, so `RecursionError` escapes uncaught. Rust maps `Parsed::TooDeep` to `None` (and uses `DEPTH_LIMIT = 9998`), silently dropping the record.
- **Parity test catches it?** No. Deeply nested JSON is never passed to `tail` or `opencode` tests.

#### 1.7. Surrogate bytes in JSON (`json_bytes::decode`) diverge from Python's `errors="surrogatepass"`
- **Severity:** Low
- **Python functions:** `_read_subagent_feed`, `_tail_records` ([client_models.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/client_models.py#L112), [#L316](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/client_models.py#L316))
- **Rust functions:** `unique_pairs`, `parse_tail` via `json_bytes::decode` ([json_bytes.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/json_bytes.rs#L53-L108))
- **Concrete inputs:**
  1. UTF-8 surrogate sequence `b'{"a":"\xed\xa0\x80"}'`
  2. UTF-16LE with lone surrogate `b'\xff\xfe{\0"\0a\0"\0:\0"\0\x00\xd8"\0}\0'`
- **Expected vs Actual:**
  1. Python `json.loads` decodes UTF-8 with `'surrogatepass'` and returns `{'a': '\ud800'}`. Rust `String::from_utf8` fails, causing `unique_pairs` to return `UNICODEDECODEERROR` (and `parse_tail` to drop the line).
  2. For UTF-16/UTF-32 lone surrogates, Python preserves `\ud800` while Rust replaces it with `U+FFFD` (`\u{fffd}`).
- **Parity test catches it?** No. Neither `feed_refusals_match_python` nor `bounded_tails_and_records_match_python` tests UTF-8/UTF-16/UTF-32 surrogates.

#### 1.8. Convention: `opencode_observations`, `tail_records`, and `is_windows_reparse_point` return `io::Result` instead of uppercased Python exception names
- **Severity:** Low
- **Python functions:** `_opencode_observations`, `_tail_records`, `_is_windows_reparse_point`
- **Rust functions:** `opencode_observations`, `parse_opencode_rows`, `tail_records`, `is_windows_reparse_point` ([client_models.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/client_models.rs#L316-L328), [#L537-L553](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/client_models.rs#L537-L553), [#L686-L774](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/client_models.rs#L686-L774))
- **Concrete input:** `opencode_observations(Path::new("relative.db"), deadline)`
- **Expected vs Actual:** Python raises `ValueError` (`VALUEERROR` by convention). Rust returns `Err(io::Error::other("relative path can't be expressed as a file URI"))` (and `io::Result` for all SQLite/OS errors rather than uppercased Python exception class names). Inside `collect_clients` this is masked because all errors collapse to `source["state"] = "error"`, but direct callers of these `pub fn`s do not get the uppercased exception convention.
- **Parity test catches it?** No. `isolated_clients_and_paths_match_python` only asserts `.is_err()`.

---

### 2. `fleet_state`

#### 2.1. `fleet_state::stamp` (via `machine_state::iso_clock`) accepts invalid colon-after-seconds timestamps
- **Severity:** High
- **Python function:** `_stamp` ([fleet_state.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/fleet_state.py#L34-L41))
- **Rust function:** `stamp` ([fleet_state.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/fleet_state.rs#L103-L105)) calling `machine_state::observed_timestamp` / `iso_clock` ([machine_state.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/machine_state.rs#L255-L310))
- **Concrete inputs:**
  1. `"1970-01-01T00:00:00:123456Z"`
  2. `"1970-01-01T00:00:00+00:00:00:123456"`
- **Expected vs Actual:** In `machine_state::iso_clock`, at `index == 2` in extended format (`extended == true`), `else if extended { input = input.strip_prefix(':')?; }` strips a `:` after seconds and then `if decimal || index == 2` parses the following digits as microseconds. Rust returns `Some(0.123456)` (and `Some(-0.123456)` for the offset form), whereas Python `datetime.fromisoformat` raises `ValueError`, so `_stamp` returns `None`. In `build_fleet_state`, a malformed `observedAt` of this form is treated as `"fresh"` instead of `"unknown"`/`"not_observed"`.
- **Parity test catches it?** No. `producer_clocks_match_python` ([fleet_state_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/fleet_state_parity.rs#L139-L195)) never tests `:` after seconds.

#### 2.2. `fleet_state::clock` panics instead of returning `VALUEERROR` when `default` is `NaN`
- **Severity:** Low
- **Python function:** `_clock` ([fleet_state.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/fleet_state.py#L44-L66))
- **Rust function:** `clock` / `iso` ([fleet_state.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/fleet_state.rs#L106-L171))
- **Concrete input:** `clock({"observedAt": "1970-01-01T00:00:00Z"}, 0.0, f64::NAN)`
- **Expected vs Actual:** `expires` becomes `NaN`. Python's `_iso(float('nan'))` raises `ValueError: Invalid value NaN (not a number)`. Rust's `utc_iso` returns `Err("VALUEERROR")`, then `fleet_state::iso` calls `utc_parts(seconds).expect("finite timestamp with invalid year")` and panics. (Unreachable through `build_fleet_state`, which only passes `3.0` or `30.0`, but reachable on `pub fn clock`.)
- **Parity test catches it?** No. `producer_clocks_match_python` only passes `3.0` and `30.0` for `default`.

---

### 3. `gpu_probe`

#### 3.1. `gpu_probe::parse` misses `"model"` when preceded immediately by an empty `"model" = ""` (overlapping delimiter)
- **Severity:** Medium
- **Python function:** `parse` ([gpu_probe.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/gpu_probe.py#L36-L52))
- **Rust function:** `parse` ([gpu_probe.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/gpu_probe.rs#L83-L99))
- **Concrete input:** `r#""model" = ""model" = "Apple M5" "PerformanceStatistics" = {}"#`
- **Expected vs Actual:** Python's `_MODEL.search(output)` fails the 1..64 char match at index 0, advances to index 10, and matches `"Apple M5"`. Rust uses `output.match_indices("\"model\" = \"")`, which only finds **non-overlapping** occurrences: bytes `0..11` consume the opening `"` of the second `"model" = "Apple M5"`, so `match_indices` skips it and Rust returns `"model": null`.
- **Parity test catches it?** No. Line 187 of [gpu_probe_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/gpu_probe_parity.rs#L187) inserts a space (`"model" = "" "model" = "😀"`), preventing overlap, and `listing()` never emits adjacent `"model" = ""model" = "..."`.

---

### 4. `inference_stats`

#### 4.1. `Key::Float(n.to_bits())` treats distinct `NaN` values as equal in `edges_for`, `machine_node`, and `expire_map`
- **Severity:** High
- **Python functions:** `edges_for`, `machine_node`, `expire_map` ([inference_stats.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/inference_stats.py#L77-L83), [#L227-L245](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/inference_stats.py#L227-L245), [#L293-L294](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/inference_stats.py#L293-L294))
- **Rust functions:** `key`, `edges_for`, `machine_node`, `expire_map` ([inference_stats.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/inference_stats.rs#L187-L211), [#L368-L409](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/inference_stats.rs#L368-L409), [#L512-L520](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/inference_stats.rs#L512-L520), [#L827-L844](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/inference_stats.rs#L827-L844))
- **Concrete inputs:**
  1. `edges_for([{"id": float("nan"), "role": "machine"}, {"id": "l", "machine": float("nan"), "role": "llama"}])`
  2. `machine_node("pc", "PC", [{"health": "down", "reason": float("nan")}, {"health": "down", "reason": float("nan")}])`
  3. `expire_map({"nodes": [{"id": float("nan"), "role": "llama"}], "edges": [{"kind": "caller", "from": float("nan"), "to": "x"}]}, 1000.0)`
- **Expected vs Actual:** In Python, two distinct `float('nan')` values are never equal (`nan != nan`), so:
  1. `edges_for` returns `[]` in Python, but Rust emits a spurious `{"from": NaN, "to": "l", "kind": "hosts"}` edge.
  2. `machine_node` sees `len({nan1, nan2}) == 2 != 1`, keeps `reason = None`, and succeeds in Python; Rust collapses both into `reasons.len() == 1`, assigns `reason = Float(NaN)`, and fails in `make_node` with `Err(ValueError("text"))`.
  3. `expire_map` retains the edge in Python (`{nan1}.intersection((nan2, "x"))` is empty), whereas Rust deletes the edge.
- **Parity test catches it?** No. None of `ports_and_graphs_match_python`, `totals_and_local_rows_match_python`, or `expiry_and_rollups_match_python` passes `NaN` into node `id`, `machine`, `reason`, or edge `from`/`to`.

#### 4.2. `expire_map` inherits the `machine_state::iso_clock` colon-after-seconds bug
- **Severity:** High
- **Python function:** `expire_map` ([inference_stats.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/inference_stats.py#L30-L45))
- **Rust function:** `expire_map` / `age` ([inference_stats.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/inference_stats.rs#L672-L687)) calling `machine_state::observation_age` -> `observed_timestamp`
- **Concrete input:** `expire_map({"observedAt": "1970-01-01T00:00:00:123456Z", "tunnel": {"state": "ok"}, "nodes": [{"id": "n", "machine": "pc", "role": "llama", "health": "ok", "observedAt": "1970-01-01T00:00:00:123456Z"}]}, 0.5)`
- **Expected vs Actual:** Python raises `ValueError` on `fromisoformat`, sets `age = math.inf`, marks `tunnel` stale, and expires node `"n"` (`health: "not_measured"`, `reason: "stale"`). Rust parses the timestamp as `0.123456` (`age = 0.376544`), leaving both `tunnel` and node `"n"` fresh and unexpired.
- **Parity test catches it?** No. `expiry_and_rollups_match_python` ([inference_stats_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/inference_stats_parity.rs#L792-L806)) never tests `:` after seconds.

#### 4.3. `sum` and `expire_nodes` compare `machine` using Rust `Value::PartialEq` instead of Python equality
- **Severity:** Low
- **Python functions:** `_sum`, `expire_map` ([inference_stats.py](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/inference_stats.py#L65-L70), [#L265](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/inference_stats.py#L265))
- **Rust functions:** `sum`, `expire_nodes` ([inference_stats.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/inference_stats.rs#L466), [#L772](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/inference_stats.rs#L772))
- **Concrete inputs:**
  1. `sum([{"machine": 1.0, "role": "llama", "promptTokensPerSecond": 5}], 1, "promptTokensPerSecond")`
  2. `expire_map({"nodes": [{"role": "machine", "machine": 1, "label": "X"}, {"machine": 1.0, "role": "llama"}]}, 1000.0)`
- **Expected vs Actual:**
  1. Python returns `5` (`1.0 == 1`); Rust's `field(node, "machine") != machine` is `true` (`Float(1.0) != Integer("1")`), returning `Null`.
  2. In `expire_map`, Python includes the child (`1.0 == 1`) and `machine_node` raises `KeyError('health')`; Rust excludes the child and fails later in `make_node` with `ValueError("text")`.
- **Parity test catches it?** No. `totals_and_local_rows_match_python` and `expiry_and_rollups_match_python` only pass string `machine` values.

---

## Convention Checks

- **Rust std only:** **No finding.** [Cargo.toml](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/Cargo.toml) depends only on the local workspace crate [agiw-posix-sys](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-posix-sys/Cargo.toml) (which itself has zero dependencies); no third-party crates are used.
- **One comment per `fn` citing the Python `def`:** **No finding.** Every `fn` across [client_models.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/client_models.rs), [fleet_state.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/fleet_state.rs), [gpu_probe.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/gpu_probe.rs), [inference_stats.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/src/inference_stats.rs), and all four `*_parity.rs` files has exactly one comment citing a Python `def`.
- **Expected refusals return uppercased Python exception class names; anything else panics:**
  - `fleet_state.rs` (`FleetError`), `gpu_probe.rs` (`parse`), `inference_stats.rs` (`StatsError`): **No finding** (except the `clock` panic on `default = NaN` in Finding 2.2).
  - `client_models.rs`: **Finding 1.8** above (`opencode_observations`, `tail_records`, `is_windows_reparse_point` return `io::Result` instead of uppercased Python exception names).

---

## Parity Test Weaknesses

### [client_models_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/client_models_parity.rs)
1. **Conditional assertion can silently skip (`isolated_clients_and_paths_match_python`, lines 529–531):** `if m::safe(&file, &root, false) { assert!(m::opencode_observations(&file, ...).is_err()); }` silently skips testing `opencode_observations` whenever the checkout directory or `src/lib.rs` is group-writable (`0o022`) or owned by another user. Even when it runs, it only passes a Rust source file (`src/lib.rs`) expecting an error — never a real SQLite DB, WAL file, relative path, 4 GiB cap, or timeout.
2. **Real filesystem functions are bypassed by in-memory helpers:**
   - `feed_refusals_match_python` and `lifecycle_and_feed_bounds_match_python` call `m::parse_subagent_feed(raw)` instead of `m::read_subagent_feed(path)`, leaving `lstat`, `mode & 0o077`, `nlink != 1`, `uid != getuid()`, `O_NOFOLLOW`, `O_NONBLOCK`, NUL-byte rejection, and the `identity` TOCTOU check completely untested against Python.
   - `recent_files_match_python` never calls `m::recent_files` — only `m::newest_files` on synthetic `(t, PathBuf)` tuples — skipping Codex 4-day `YYYY/MM/DD` directory traversal, missing day directories, Claude directory scan, `.jsonl` filtering, 128/256 entry limits, and `deadline`.
   - `bounded_tails_and_records_match_python` never calls `m::file_observations` or `m::deep_observation` (`CODEX_DEEP` cache) on real files; `tail_records` is only called on `src/lib.rs` (0 JSON lines, never `size > limit`).
   - `isolated_clients_and_paths_match_python` only calls `m::collect_clients` with all-missing client dirs and `subagent_feed_path = None`; it never tests default roots (`paths = None`), live `CACHE` hits/misses through `collect_clients`, or `collect_clients` with a real subagent feed.
   - `safe` is never tested with symlinks, hardlinks (`nlink > 1`), group/world-writable modes (`0o022`), or relative roots (`"."`, `""`).
   - `roots` is never tested with `XDG_DATA_HOME`, `XDG_CONFIG_HOME`, `HOME=""`, or unset `HOME`.
3. **Important skipped inputs:** `time_updated = ''` / `NULL` / ISO strings in `bounded_sql_queries_match_python`; `b'{"x": NaN,'` in `feed_refusals_match_python`; `"2024W011012Z"` and `"2024-01-01Z00:00:00+00:00"` in timestamp/hook tests; deeply nested JSON (`RecursionError`); surrogate bytes.

### [fleet_state_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/fleet_state_parity.rs)
1. **Skipped inputs:** Extended ISO timestamps with trailing `:digits` (`"1970-01-01T00:00:00:123456Z"`); `fleet::clock` with `default = NaN` or non-finite `now`; `snapshot.host = []` (unhashable); `replaces: "legacy-pc"` on a root with `id: ""`; Windows rows with non-string `id` (`1`, `2`) in `_prepare_reports`; cross-type float/int matching in `_report_metadata` (`source.id = 1.0` vs `row.sourceId = 1`).

### [gpu_probe_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/gpu_probe_parity.rs)
1. **Untested production entrypoint:** `gpu::mac_gpu()` (the real `process::run` wrapper) is never called; only `mac_gpu_with` with a mocked runner is tested.
2. **Ambient-only env check:** `working_set_ceiling(None)` (line 200) only runs once against the ambient process environment (typically unset), never with `AGIW_GPU_WORKING_SET_BYTES` set to valid/invalid values.
3. **Skipped input:** Overlapping `"model" = ""model" = "Apple M5"` (line 187 has a space separating `""` and `"model"`, and `listing()` always inserts spaces before `"model"`).
4. **Minor harness discrepancy:** In `Cases::snapshot` (lines 111–115 vs `ORACLE` line 41), when `status == "-9"`, Rust ignores `padding` whereas Python appends `"é" * padding` (currently masked because `padding` is only non-zero when `status == "0"`).

### [inference_stats_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L3-server-leaves/rust/agiw-orchestrator-mcp/tests/inference_stats_parity.rs)
1. **Skipped inputs:** `Float(f64::NAN)` in `id`, `machine`, `reason`, and edge `from`/`to` (would immediately catch Finding 4.1); `"1970-01-01T00:00:00:123456Z"` in `expire_map` (would catch Finding 4.2); non-string `machine` values in `_sum` and `expire_map` (would catch Finding 4.3); non-list `models` on `pc:router` (`"models": "abc"`, `{"k": 1}`, `true`) in `edges_for`; `now = 10**309` or `now = "bad"` in `expire_map`.

---

## Areas Checked with No Finding

- **`client_models`:**
  - `_model` / `model` and `_SUBAGENT_ID` / `subagent_id` character classes and 1..160 length bounds: **no finding**.
  - `_timestamp` / `timestamp` numeric branch (int/float/bool rejection, `> 1e11` ms scaling, `946684800..=4102444800` bounds, `OverflowError` on huge ints): **no finding**.
  - `local_timestamp` DST spring-forward and fall-back resolution (both negative and positive UTC offsets): **no finding**.
  - `_subagent_unknown` / `subagent_unknown`, `summarize_subagents` lifecycle state machine, stable sort on equal timestamps, `schema_one` (`1`/`1.0`/`True`), and `rounded_age` tie-to-even rounding: **no finding**.
  - `parse_subagent_feed` line splitting (`\r`, `\n`, `\r\n`, empty input, 256-event cap, 128 KiB byte cap): **no finding**.
  - `_project` / `project` (future-record filtering, observed-over-configured priority, top-3 deduplication, `0` int vs `0.0` float `ageSeconds` semantics): **no finding**.
  - `refresh_cached` cache hit/invalidation and `ageSeconds` recomputation: **no finding**.
  - `_codex_turn_contexts` / `record_observations` / `session_observations` / `deep_observation`: **no finding**.
- **`fleet_state`:**
  - `_clock` / `clock` window selection (`freshForSeconds` > `2 * probeIntervalSeconds` > `default`), integer `2 * probeIntervalSeconds` overflow to `OVERFLOWERROR`, `invalid_expiry` / `unknown` / `stale` / `fresh` precedence, and `ageSeconds` clamping: **no finding** (except `default = NaN` in Finding 2.2).
  - `_fact`, `_identity_only`, `_machine_state`, `_coverage`, `_build_roots`, `_local_identity`, `_report_metadata` (including `equal` cross-type bool/int/float/list/dict comparisons), `_prepare_reports`, `_merge_root_rows` (including empty-string `replaces` root and synthetic Windows placeholder filtering), `_build_lane_facts`, `_build_machine_facts` / `reconcile_local`, `_build_registry`, `_compose_summary`, and `build_fleet_state` `loaded`/`busy` arbitrary-precision `PyInt` totals: **no finding**.
- **`gpu_probe`:**
  - `_percent` / `percent` and `_bytes` / `bytes` range checks: **no finding**.
  - `parse` `_STAT` extraction, `_PAIR` `statistics` tokenizer (including Unicode `Nd` digits, 1..64 char key length, 20-digit cap, duplicate keys, adjacent pairs), and `_CORES` first-match + `1..=1024` filtering: **no finding**.
  - `working_set_ceiling` ASCII-only `[1-9][0-9]{0,15}` validation and `1<<30..=1<<50` bounds: **no finding**.
  - `mac_gpu_result` / `mac_gpu_with` argv, 1.5s timeout, `MAX_OUTPUT` character count, detail strings, and fallback preserving Metal ceiling on failure: **no finding**.
- **`inference_stats`:**
  - `_text` / `text`, `_models` / `models`, `_callers` / `callers`, `make_node` / `node_fields` validation and error ordering: **no finding**.
  - `_url_port` / `url_port` (Unicode `Nd` digits, `1..=65535` range, 4300-digit `ValueError`, IPv6 `]` handling): **no finding**.
  - `client_nodes`: **no finding**.
  - `add` (`PyInt` summation and `OverflowError` on >`f64::MAX` int + float), `apply_rates` / `assign` platform & local-row selection: **no finding**.
  - `public_map` bounds (`MAX_MAP_NODES`, `MAX_MAP_EDGES`), registry fields, `probeTimeoutSeconds`, `replaces`, `contextTokens`, `thinking`: **no finding**.
  - `registry_fresh` exact `PyInt` boundary comparison for large integer `probeIntervalSeconds` and `set.intersection` short-circuiting on `expired.len() == 1` in `expire_map`: **no finding**.
