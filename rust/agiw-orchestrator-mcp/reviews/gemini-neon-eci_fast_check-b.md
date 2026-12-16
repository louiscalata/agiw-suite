## Review: Helper Modules & Parity Tests (`eci_fast_check.py` Rust Port)

No code was modified. All behavioral comparisons below were checked against CPython `3.13.18` (the oracle target pinned by the test suite) as well as CI's Python `3.14` where relevant.

---

### 1. Helper Module Findings

#### Finding 1 — `python_sum::sum` stays in Neumaier compensation after integers outside `i64` (`>= 2^63` or `< -2^63`)
* **Severity:** High
* **Python function:** `builtins.sum` (`Python/bltinmodule.c: builtin_sum_impl`), called by [eci_fast_check.py](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/eci_fast_check.py) `summarize` / `_summarize_v1` (`total("seconds")`)
* **Rust function:** `python_sum::sum` in [python_sum.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/src/python_sum.rs#L4-L39)
* **Concrete inputs:**
  1. All-nonnegative, valid `observation["seconds"]` list: `[9223372036854775808, 1024.0, 1024.0, 1024.0]` (i.e. `[2**63, 1024.0, 1024.0, 1024.0]`), or `[4611686018427387904, 4611686018427387904, 1024.0, 1024.0, 1024.0]`, or `[1024.0, 9223372036854775808, 1024.0, 1024.0]`.
  2. Float compensation flushed by an oversized int: `[1e17, 1.0, 9223372036854775808, -9223372036854775808.0, -1e17]`.
* **Expected (CPython 3.13.18):**
  * Input 1: `9.223372036854776e+18`. CPython's `int` and `float` fast paths check signed `long` (`i64` on 64-bit Unix); once an integer (or running integer sum) exceeds `2**63 - 1` or falls below `-2**63`, CPython flushes `f_result += c` and permanently exits to the uncompensated `PyNumber_Add` fallback loop. Each `+ 1024.0` rounds to even back to `2**63`.
  * Input 2: `0.0` (flushing `1e17 + 1.0` loses `1.0` upon exiting the float fast path at `2**63`).
* **Actual (Rust):**
  * Input 1: `9.223372036854778e+18` (`python_sum::sum` keeps `integers` as `PyInt` without exiting the fast path and continues Neumaier compensation on subsequent floats, accumulating `compensation = 2048.0`).
  * Input 2: `1.0` (never flushes `compensation` or exits Neumaier).
* **Impact:** Directly reachable via valid `observations[i]["seconds"]` in `summarize()` / `_summarize_v1()`, altering `answer_seconds`, `tokens_per_s`, `validate_record()` (`"summary disagrees with observations"`), and `record_id` digests.
* **Caught by parity tests?** **No.** [python_sum_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/python_sum_parity.rs#L36-L49) only mixes floats with `i64`-bounded integers (`v >> 20` and `v as i64`); its only `> i64::MAX` case (`[i128::MAX, i128::MAX]`) has no floats. [assessment.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/assessment.rs#L371-L377) only generates integer `seconds < 100`.

---

#### Finding 2 — `python_sum::sum` returns `f64::INFINITY` instead of panicking (`OverflowError`) on `> f64::MAX` integer + float
* **Severity:** High
* **Python function:** `builtins.sum` (`Python/bltinmodule.c: builtin_sum_impl`), called by `summarize` / `_summarize_v1`
* **Rust function:** `python_sum::sum` in [python_sum.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/src/python_sum.rs#L15-L21)
* **Concrete input:** `[10**308, 10**308, 0.5]` (every item is `<= sys.float_info.max` and passes `validate_observation`), or `[1.0, 10**309]`.
* **Expected (CPython 3.13.18):** Raises uncaught `OverflowError: int too large to convert to float` (Rust should panic).
* **Actual (Rust):** `digits.parse::<f64>().unwrap()` and `integers.lexeme().parse::<f64>().unwrap()` return `f64::INFINITY` without panicking, producing `Value::Float(f64::INFINITY)` (which later panics as `ValueError` in `canonical()` instead of `OverflowError`, or silently produces `Infinity` if not canonicalized).
* **Caught by parity tests?** **No.** Neither [python_sum_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/python_sum_parity.rs) nor [assessment.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/assessment.rs) tests `> f64::MAX` integers with floats, and `oracle()` cannot assert uncaught exceptions.

---

#### Finding 3 — `python_datetime::fromisoformat` accepts timezone delimiters (`+`, `-`, `Z`) in fractional tails beyond 6 bytes
* **Severity:** Medium
* **Python function:** `datetime.fromisoformat` (CPython 3.13 `Lib/_pydatetime.py` / `Modules/_datetimemodule.c`)
* **Rust function:** `python_datetime::fromisoformat` in [python_datetime.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/src/python_datetime.rs#L57-L63)
* **Concrete input:** `"2024-01-01T00:00:00.123456++00:00"`, `"2024-01-01T00:00:00.123456Z+00:00"`, or `"2024-01-01T00:00:00.123456+00:00+00:00"`.
* **Expected (CPython 3.13.18):** Raises `ValueError: Invalid isoformat string` (`None`), because CPython stops scanning fractional seconds upon seeing `+`, `-`, or `Z`.
* **Actual (Rust):** Strips the final 6 bytes (`+00:00`), parses only `decimal.get(..6)` (`"123456"`), ignores all bytes after index 6, and returns `Some(1704067200123456)`.
* **Note:** `eci_fast_check::timestamp` rejects these inputs earlier via its regex check, so this only affects direct callers of `pub fn python_datetime::fromisoformat`.
* **Caught by parity tests?** **No.** [python_datetime_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/python_datetime_parity.rs#L32-L41) only tests 8 digit/Unicode-digit fraction strings.

---

#### Finding 4 — `python_sum::fsum` returns `NaN` on intermediate overflow and non-finite inputs
* **Severity:** Medium (Low in `eci_fast_check::rank` where inputs are bounded to `[0.0, 1.0]`, Medium for `pub fn fsum`)
* **Python function:** `math.fsum` (CPython 3.13 `Modules/mathmodule.c: math_fsum_impl`)
* **Rust function:** `python_sum::fsum` in [python_sum.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/src/python_sum.rs#L42-L77)
* **Concrete inputs:**
  * `[1e308, 1e308]` or `[1e308, 1e308, -1e308]`
  * `[1.0, f64::INFINITY]`
* **Expected (CPython 3.13.18):**
  * `[1e308, 1e308]` / `[1e308, 1e308, -1e308]`: Raises uncaught `OverflowError: intermediate overflow in fsum` (panic).
  * `[1.0, f64::INFINITY]`: Returns `f64::INFINITY`.
* **Actual (Rust):**
  * `[1e308, 1e308]`: Computes `partials = [-inf, inf]` and returns `NaN`.
  * `[1.0, f64::INFINITY]`: Computes `low = 1.0 - (inf - inf) = NaN` and returns `NaN`.
* **Caught by parity tests?** **No.** [python_sum_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/python_sum_parity.rs#L45) masks every random float with `0xbfff_ffff_ffff_ffff`, forcing `|x| < 2.0`.

---

#### Finding 5 — `python_str::int_from_str` is off by 1 at `i128::MIN`
* **Severity:** Low
* **Python function:** `PyLong_FromUnicodeObject` (saturated to `i128`)
* **Rust function:** `python_str::int_from_str` in [python_str.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/src/python_str.rs#L141-L149)
* **Concrete input:** `"-170141183460469231731687303715884105728"` (`i128::MIN`)
* **Expected (true `i128` saturation):** `Some(-170141183460469231731687303715884105728)` (`Some(i128::MIN)`).
* **Actual (Rust):** Accumulates magnitude in signed `i128` (saturating at `i128::MAX`) and then negates, returning `Some(-170141183460469231731687303715884105727)` (`i128::MIN + 1`).
* **Caught by parity tests?** **No.** [python_str.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/src/python_str.rs#L238-L247) only checks small integers (`12`, `1000`, `-3`, `7`).

---

#### Finding 6 — `python_casefold::casefold` couples case mappings to `rustc`'s Unicode version while pinning `isprintable` to Unicode 15.1
* **Severity:** Low
* **Python function:** `str.casefold` (CPython 3.13 `Objects/unicodeobject.c`, Unicode 15.1.0)
* **Rust function:** `python_casefold::casefold` in [python_casefold.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/src/python_casefold.rs#L4-L18)
* **Concrete detail:** On current `rustc 1.100.1` vs CPython `3.13.18`, all 1,112,064 scalar values match (no current runtime difference). However, delegating to `char::to_uppercase().flat_map(char::to_lowercase)` relies on `rustc`'s bundled Unicode version rather than a pinned Unicode 15.1 table; compiling on an older `rustc` (Unicode `< 15.1`) or a future `rustc` whose Unicode release adds a lowercase counterpart to an already-printable Unicode 15.1 code point will silently diverge from CPython 3.13. Conversely, against CI's Python 3.14 (Unicode 16.0+), inputs like `"\u{1c89}"` and `"\u{a7cb}"` fold to `"\u{1c8a}"` and `"\u{0264}"` in Python 3.14 but remain unchanged in Rust.
* **Caught by parity tests?** Caught for CPython `3.13.18` by [python_casefold_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/python_casefold_parity.rs#L11-L31) (`every_scalar`), not tested against Python 3.9/3.14.

---

#### Finding 7 — CPython 3.13.18 version pinning in `python_datetime.rs` and `oracle()` diverges from Python 3.14+ (CI target)
* **Severity:** Low
* **Python function:** `datetime.fromisoformat` / `eci_fast_check.py: timestamp`
* **Rust function:** `python_datetime::fromisoformat` ([python_datetime.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/src/python_datetime.rs#L27-L66)) and `oracle` ([eci_support/mod.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/mod.rs#L17-L24))
* **Concrete inputs:**
  * `"2024-01-01T24:00:00Z"`: rejected in CPython 3.13.18 and Rust, **accepted** as `2024-01-02T00:00:00+00:00` in Python 3.14+.
  * `"2024-01-01T00:00:00+22:99"`: **accepted** in CPython 3.13.18, 3.14, and Rust, rejected in Python 3.15+.
  * Running `cargo test` when `python3` in `PATH` is not exact `3.13.18` (e.g. `3.15.2` on this host or `3.14` in CI) immediately aborts every parity test at `assert sys.version_info[:3] == (3, 13, 18)`.
* **Caught by parity tests?** Masked by the exact `3.13.18` assertion in `oracle()`.

---

#### Finding 8 — Comment convention omission on `#[test]` / `#[kani::proof]` functions in `python_str.rs`
* **Severity:** Low (convention)
* **Rust functions:** `splitlines_matches_cpython`, `int_from_str_matches_cpython`, `character_classes`, `decimal_value_is_below_ten` in [python_str.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/src/python_str.rs#L226-L270)
* **Detail:** Unlike every other `fn` across the helper modules and `tests/*.rs`, these 4 functions omit the one-line comment citing the Python definition.

---

### 2. Test & Fuzzer Weakness Findings

#### Test Finding 1 — `parity_with()` sorts all object keys, collapses tuples, and cannot test uncaught panics
* **Severity:** High
* **Location:** [eci_fast_check_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_fast_check_parity.rs#L16-L40)
* **What it misses:**
  1. `assert_eq!(json::dumps(&actual, json::DUMPS_COMPACT_SORTED), json::dumps(&want, json::DUMPS_COMPACT_SORTED))` sorts every returned JSON object's keys before comparison. Any key-ordering difference in `unique_object`, `load`, `statistics`, `mcnemar`, `decision`, `pre_check`, `post_check`, `_post_check_v1`, `summarize`, `_summarize_v1`, `outcomes`, `baseline_outcomes`, `baseline_snapshot`, `comparisons`, `pair_verdict`, `screening_evidence`, `screening_baseline_evidence`, or `rank` passes undetected. (Only `make_plan` key order is indirectly checked via `main_parity` writing `indent=2` JSON.)
  2. `json.loads(json.dumps(result, default=encode))` silently converts Python tuples (`wilson_exact`, `pair_verdict`, `_pair_verdict_validated`) into JSON arrays.
  3. `except e.ValidationError` crashes the oracle on any other Python exception, so `parity()` never tests panic parity for uncaught `TypeError` / `OverflowError` / `ValueError` / `ZeroDivisionError`.

---

#### Test Finding 2 — `run_check_golden` skips 8/283 cases (2 completely untested), strips `checkpoint_*` events, and `run_check_gates_golden` drops 277/341 cases
* **Severity:** High
* **Location:** [runner.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/runner.rs#L70-L89), [runner.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/runner.rs#L201-L208), [runner.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/runner.rs#L253-L331)
* **What it misses:**
  1. Of the 8 skipped golden cases, **`checkpoint_append_failure`** (verifying write/fsync failure handling and lock cleanup during `checkpoint_append`) and **`provenance_214`** (`{"x": (1,)}` Python tuple rejected by `json_value`) have **no replacement test** anywhere (`decode` maps `$tuple` to `Value::Array`).
  2. `compare_run` filters out all `checkpoint_*` events (`!starts_with("checkpoint_")`) and ignores `streams_closed`, so it never verifies that `checkpoint_append` happens before the next `answer` call or that `checkpoint_open` runs at the right stage.
  3. `callback_result` hardcodes the exact retained partial keys for `$iter_error_dict` / `$contains_error_dict` inside the test harness rather than exercising `run_check`'s actual field-extraction order on failing adapter dicts.
  4. `run_check_gates_golden` skips 277/341 cases (`receipt == &Value::Null`), never forwards `clock` ticks to Rust's `capture_run` (relying on default `0`), and skips checkpoint/event assertions on the 3 failing gate cases.

---

#### Test Finding 3 — `python_sum_parity.rs` restricts floats to `|x| < 2.0`, ints mixed with floats to `i64`, and uses `==` instead of bit-exact float equality
* **Severity:** High
* **Location:** [python_sum_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/python_sum_parity.rs#L36-L68)
* **What it misses:**
  * Missed Findings 1, 2, and 4 above (`[2**63, 1024.0, 1024.0, 1024.0]`, `[10**308, 10**308, 0.5]`, `[1e308, 1e308]`, `[1.0, inf]`).
  * Bitmask `v & 0xbfff_ffff_ffff_ffff` clears exponent bit 10, keeping every random float strictly inside `(-2.0, 2.0)`.
  * Never constructs exact half-ULP tie cases for `fsum`'s final rounding branch (e.g. `[1.0, 2^-53, 2^-106]` vs `[1.0, 2^-53, -2^-106]`).
  * `assert_eq!(Value::Array(...), expected)` uses Rust `f64 == f64`, which treats `-0.0 == +0.0` as equal (unlike `to_bits()` in `python_decimal_parity.rs`).

---

#### Test Finding 4 — Exact statistics tests never reach `u128`-overflowing sample sizes (`n >= 131`, including default `n = 200`) or exact rational gate boundaries
* **Severity:** Medium
* **Location:** [assessment.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/assessment.rs#L20-L78), [assessment.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/assessment.rs#L109-L114), [assessment.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/assessment.rs#L496-L545)
* **What it misses:**
  * `binomial_upper_tail` caps `planned <= 30` (`math.comb(30, 15)` fits in `u32`), never testing `n >= 67` (`u64` overflow), `n >= 131` (`u128` overflow), or default `n = 200`, nor high-precision fractional `chance` strings.
  * `mcnemar` caps `n <= 69` (never `n >= 128` where `2^d` and `comb(d, k)` exceed `u128`).
  * `post_check` / `_post_check_v1` caps `planned <= 100` and never constructs exact rational boundary inputs for `4 * half2 == max_interval_width^2` (width equality must reject), `binomial_upper_tail == alpha` (equality must pass), or `top_answer_count / parsed == 0.90` (equality must reject).
  * `statistics` and `wilson_exact` force `c = n` whenever `n = 10^40` (`mode 3`), short-circuiting the upper interval endpoint to `1.0` instead of exercising `centre + half` with big `n`, and never test `n = 10^155` (where `4 * n * n` overflows `f64::MAX` -> `OverflowError`).

---

#### Test Finding 5 — `random_json` bitmask excludes all odd-exponent floats and float-formatting boundary values
* **Severity:** Medium
* **Location:** [eci_fast_check_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_fast_check_parity.rs#L58), [eci_values_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_values_parity.rs#L19)
* **What it misses:**
  * `f64::from_bits(rng.next_u64() & 0xffef_ffff_ffff_ffff)` clears exponent bit 0 (bit 52), so `random_json` **never** generates any float with an odd IEEE-754 exponent (`1.0`, `0.1`, `0.3`, `1e-4`, `f64::MIN_POSITIVE`) and virtually never generates `0.0`, `-0.0`, `1e-5`, `1e15`, `1e16`, `5e-324`, `f64::MAX`, or `-f64::MAX` — the exact boundary values where shortest-representation float formatting (`canonical` / `digest`) is most error-prone.
  * `hashing_and_json_validation` tests `json_value` with `NaN` but never `Infinity`, `-Infinity`, or `-10**310`.
  * `eci_values_parity.rs` only tests `frac()` on positive floats in `[0, 1.84e5]` (no `-0.0`, subnormals, or scientific-notation floats).

---

#### Test Finding 6 — `run_check_fuzz` and `checkpoint_append_and_open_fuzz` leave major control-flow paths unfuzzed
* **Severity:** Medium
* **Location:** [runner.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/runner.rs#L368-L425), [runner.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/runner.rs#L469-L550)
* **What it misses:**
  * `run_check_fuzz` always reuses the single 4-item `arc` fixture from `corpus()[0]` with no `checkpoint`, `wall_budget_s`, `baseline`, `score`, `provenance`, `post_options`, non-default `alpha`, `pre != CHECK`, multi-benchmark plans, or exception measurement attributes (`prompt_tokens`, `completion_tokens`, `seconds`, `attempts`).
  * `checkpoint_append_and_open_fuzz` only writes 1 line per file; it never fuzzes multi-entry hash chains, valid or non-trailing `supersedes_sha256` replacement, 3-consecutive-error stop enforcement inside checkpoints, torn lines without trailing `\n`, or `file_sha256: null`.

---

#### Test Finding 7 — Targeted validation & boundary blind spots in `assessment.rs`, `records.rs`, `eci_fast_check_parity.rs`, and `python_decimal_parity.rs`
* **Severity:** Low
* **Details:**
  * `fit_gate` ([assessment.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/assessment.rs#L204)): only mutates fields to `false`; never tests `true` where Python `True == 1` (`advertised_models`, `n_ctx`, `total_slots`, `file_size_bytes == 1`), `is_sleeping: true`, `is_sleeping: 0`, `slots_idle: 1`, reordered `evidence_sources`, or non-null `available_memory_bytes`.
  * `validate_observation` ([assessment.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/assessment.rs#L405-L420)): never tests an exact 128-char multi-byte `answer_value` (`"😀".repeat(128)`, must pass), leading/trailing Unicode whitespace (`"\u{00a0}A"`), or `ord(c) == 31` vs `32`.
  * `validate_record` ([records.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/records.rs#L112-L174)): `CORRUPT` misses the exact `wall_time_s` tolerance boundary (`+0.000001` pass vs `+0.000001000001` fail), schema v1 with `provenance` or `parsed_unit`, `stop_reason == "budget"` without a budget, and a 4th observation after 3 consecutive errors.
  * `rank` ([records.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_support/records.rs#L247-L273)): never tests `>= 3` eligible records in the same screening group (multi-way dominance, `tie_with` ordering, equal-`normalized_score` tie-breaking by `record_id`). (Note: it *does* test equal-instant different-timezone `as_of` tie-breaking with `"2024-01-01T00:00:00Z"` vs `"2024-01-01T01:00:00+01:00"`.)
  * `unique_object` ([eci_fast_check_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_fast_check_parity.rs#L345-L348)): only passes 2-pair lists (never empty or 3+ pairs with non-adjacent duplicates).
  * `python_decimal_parity.rs` ([python_decimal_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/python_decimal_parity.rs#L30-L36)): all long `chance` strings are repeating single digits plus `"5"`; never tests `p - c` carrying across 28 nines to 29 digits while `1 - c` stays 28 digits (e.g. `raw = "0.3"`, `chance = "0.200000000000000000000000000001"`), uppercase `'E'` exponents, or near-1 cancellation (`p = 0.9999999999999999`, `c = 0.999999999999999899999999999999`).
  * `timestamp_validation` ([eci_fast_check_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_fast_check_parity.rs#L257-L299)): never tests trailing `\n` (`"2024-01-01T00:00:00Z\n"`).

---

### 3. Areas Checked — No Finding

* **`python_decimal::normalized` (Decimal 28-digit subtraction, half-even rounding, and division)** ([python_decimal.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/src/python_decimal.rs)): **no finding** on its valid `[0, 1] × [0, 1)` domain. `shift = 29 + lb - la` never underflows (`la <= 29`, `lb >= 1`), guarantees `quotient >= 10^28` (29 or 30 digits), preserves exact sticky remainder rounding for both 29- and 30-digit quotients, handles 28-nine carry-to-29-digit cases (`10^28`) identically to CPython `Decimal`, clamps `-0.0` to `+0.0`, and matches `float(Decimal)` IEEE-754 rounding.
* **`python_casefold::casefold`** ([python_casefold.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/src/python_casefold.rs)): **no finding** for behavioral differences against CPython `3.13.18` on all 1,112,064 Unicode scalar values (low-severity `rustc` Unicode-version coupling noted in Finding 6).
* **`python_datetime::fromisoformat` as called by `eci_fast_check::timestamp`** ([python_datetime.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/src/python_datetime.rs)): **no finding** on CPython `3.13.18` for regex-validated inputs (proleptic Gregorian leap years `0001..=9999`, epoch offset `719_163`, microsecond truncation, signed offset arithmetic, and `i64` bounds are all exact; direct-call and Python 3.14+ issues noted in Findings 3 and 7).
* **`python_str` helpers** (`decimal_value`, `isspace`, `isalnum`, `isprintable`, `is_word`, `strip`, `lstrip`, `splitlines`, `universal_newlines`, `repr`, `int_digits`, `float_from_str`, `utf8_decode`) ([python_str.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/src/python_str.rs)): **no finding** against CPython `3.13.18` (including `INT_MAX_STR_DIGITS = 4300` counting leading zeros, ASCII vs non-ASCII whitespace split in `int`/`float`, underscore validation, and WHATWG/CPython UTF-8 error formatting; `int_from_str` at `i128::MIN` and test comments noted in Findings 5 and 8).
* **`main_parity` assertions** ([eci_fast_check_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L4-eci/rust/agiw-orchestrator-mcp/tests/eci_fast_check_parity.rs#L592-L727)): **no finding** on comparison rigor for the covered cases (checks exit code, exact stdout, exact `COLUMNS`-wrapped stderr, and exact written plan bytes including key order and `indent=2`).
