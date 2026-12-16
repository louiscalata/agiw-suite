# Review: Rust Port of `Probes` (`mem_guard_probes.rs`)

## Behaviour Differences

### 1. Non-UTF-8 host environment variable panics/aborts default command runner (`medium`)
- **Python method:** `mem_guard.py`: `_run(runner, args, timeout, env=None)` (via `Probes._cli`, `Probes.vm_stat`, `Probes.simulators`, `Probes._memory_pressure_percent`)
- **Rust function:** `run_command` ([mem_guard_probes.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/src/mem_guard_probes.rs#L579-L590)) calling `host_environment` ([free_pool_lane.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/src/free_pool_lane.rs#L105-L107))
- **Concrete input / sequence:** Run a process whose environment contains any unrelated non-UTF-8 variable (e.g., `FOO=$'\xff'`), construct `Probes::default()`, and call `probes.vm_stat()` (or `read()`, `simulators()`, CLI `sysctl`, `memory_pressure`), all of which pass `env = None`.
- **Expected vs actual:**
  - **Expected (Python):** When `env is None`, `_run` omits `env` from `subprocess.run`, inheriting the OS environment verbatim without decoding unrelated variables; the probe runs normally.
  - **Actual (Rust):** `run_command` calls `host_environment()` -> `std::env::vars().collect()`, which panics (and aborts under `panic = "abort"`) on any non-UTF-8 environment key or value.
- **Caught by parity tests?** No. `injected_probes_match_python_values_and_calls` and `background_refresh_returns_previous_sample_and_coalesces_calls` inject a mock `runner` (bypassing `run_command`), and `live_macos_probes_match_python_structure_and_units` runs with a clean UTF-8 test environment.

### 2. Float-overflowing `vm.swapusage` CLI text panics in `Probes::read` instead of returning `None` (`low`)
- **Python method:** `Probes.read(self, gpu_alloc_bytes=None)` calling `safe(self.swap)` -> `parse_swapusage_text` ([mem_guard_probes.py](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/mem_guard_probes.py#L417-L423))
- **Rust function:** `Probes::read` -> `Probes::swap` -> `parse_swapusage_text` -> `swap_bytes` ([mem_guard_probes.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/src/mem_guard_probes.rs#L135-L148), [mem_guard_probes.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/src/mem_guard_probes.rs#L739-L743), [mem_guard_probes.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/src/mem_guard_probes.rs#L895-L942))
- **Concrete input / sequence:** `sysctl("vm.swapusage", 32)` returns `None`; `/usr/sbin/sysctl -n vm.swapusage` exits `0` with `"total = " + "9"*297 + "T used = 0M"` (length 318 <= 4096, so `_cli` accepts it). Call `probes.read(None)`.
- **Expected vs actual:**
  - **Expected (Python):** `round(float("9"*297) * (1 << 40))` raises `OverflowError` (not caught by `Probes.swap`'s `except ValueError:`), which `Probes.read`'s `safe(self.swap)` catches and turns into `None`, returning a state dict with `swapTotalBytes: None, swapUsedBytes: None` (and allowing `level_file` fallback to populate them). (Direct `Probes.swap()` raises `OverflowError`, matching Rust's panic convention.)
  - **Actual (Rust):** `swap_bytes` hits `assert!(scaled.is_finite(), "float overflow in vm.swapusage")` and panics/aborts `Probes::read`.
- **Caught by parity tests?** No. No test supplies a float-overflowing `vm.swapusage` CLI string.

### 3. Pre-1970 wall clock panics in default `Probes` (`low`)
- **Python method:** `Probes.__init__` default `wall=time.time` / `Probes.read` ([mem_guard_probes.py](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/mem_guard_probes.py#L276))
- **Rust function:** `ProbeOptions::default` ([mem_guard_probes.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/src/mem_guard_probes.rs#L600-L605))
- **Concrete input / sequence:** System wall clock set before `1970-01-01T00:00:00Z`; call `Probes::default().read(None)`.
- **Expected vs actual:**
  - **Expected (Python):** `time.time()` returns a negative `float`.
  - **Actual (Rust):** `SystemTime::now().duration_since(UNIX_EPOCH).expect("wall clock")` panics/aborts.
- **Caught by parity tests?** No.

### 4. `vmStatSampledAt` consistency during concurrent background refresh (`low`, improvement over Python race)
- **Python method:** `Probes.read` ([mem_guard_probes.py](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/mem_guard_probes.py#L426-L433))
- **Rust function:** `Probes::read` / `Probes::vm_sample` ([mem_guard_probes.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/src/mem_guard_probes.rs#L809-L820), [mem_guard_probes.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/src/mem_guard_probes.rs#L913))
- **Concrete input / sequence:** `background=True`, `vm_stat` cached at `t=102.0` with sample `vm1`; at `t=108.0` `read()` starts a background refresh that finishes before Python executes `self._cache.get("vm_stat")`.
- **Expected vs actual:**
  - **Python:** Reads `self._cache.get("vm_stat")` unlocked after `self.vm_stat()` returns, so `state` can contain metrics from `vm1` paired with the new timestamp `108.0` (torn read).
  - **Rust:** `vm_sample()` returns `(at, vm)` atomically under `cache` mutex, so `vmStatSampledAt` always matches `vm` (`102.0`).
- **Caught by parity tests?** No — the gate in `background_refresh_returns_previous_sample_and_coalesces_calls` blocks workers until after `sample()` returns. (Rust's behaviour is strictly better here; documented for completeness.)

---

## Test Weaknesses & Assertions That Cannot Fail

### 1. `live_macos_probes_match_python_structure_and_units`: assertions that cannot fail or allow completely wrong live values (`medium`)
File: [mem_guard_probes_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/tests/mem_guard_probes_parity.rs#L501-L616)

- **`shape()` ignores non-object outer variants (cannot fail on `Null` vs `{}`):**
  At [mem_guard_probes_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/tests/mem_guard_probes_parity.rs#L544-L555), `shape(&Value::Null)` and `shape(&Value::Object(vec![]))` both return `vec![]`. If `vm` is `Value::Null` while `python_vm` is an empty object (or vice versa), `assert_eq!(shape(&vm), shape(python_vm))` still passes.
- **Divisibility checks pass on `0` and never compare live values against Python:**
  - `vmFreeBytes`: [lines 576-581](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/tests/mem_guard_probes_parity.rs#L576-L581) only assert `vmFreeBytes % unit == 0` (and skip completely if `expected["unit"]` is `None`). If `agiw_posix_sys::statvfs_available` returned `Ok(0)` (e.g., wrong struct offset reading zeroed padding) or `f_bsize` instead of `f_frsize`, `0 % unit == 0` passes. There is no `> 0` check and no tolerance comparison with Python's `vmFreeBytes`.
  - `pressure`, `availablePercent`, `swapTotalBytes`, `swapUsedBytes`, `wiredBytes`, `compressedBytes`, `swapInBytes`, `swapOutBytes`: checked only for range or `% page == 0` (where `0` passes), never compared for plausibility against Python's live readings. A broken `sysctl_by_name` returning constant `1` / `50` / `(0, 0)` would pass.
- **Empty `consumers()` / `simulators()` loops execute zero iterations (cannot fail):**
  - [Lines 602-610](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/tests/mem_guard_probes_parity.rs#L602-L610): `for row in groups.iter().flatten()` does not assert `!groups.is_empty()` when `ps` succeeds; if `ps` parsing or `PS_ENV` yielded an empty `Vec` on a live Mac, the loop body never runs and the test passes.
  - [Lines 611-615](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/tests/mem_guard_probes_parity.rs#L611-L615): on a Mac with no booted iOS simulators (the usual state), `names` is empty so `names.iter().all(...)` is vacuously true.
- **Time-sensitive self-consistency check (`low`):**
  - [Lines 537-538](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/tests/mem_guard_probes_parity.rs#L537-L538) and [line 591](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/tests/mem_guard_probes_parity.rs#L591) assert exact equality between `probes.read()` and a subsequent `probes.vm_stat()`, relying on hitting the 5 s cache. On a heavily loaded host where >5 s elapses between the two calls, `wiredBytes`/`compressedBytes` will diverge and spuriously fail.

### 2. `injected_probes_match_python_values_and_calls`: parity coverage gaps (`low`)
File: [mem_guard_probes_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/tests/mem_guard_probes_parity.rs#L247-L343)

- Does not test `cli_failed` backoff under a **backwards clock jump** (`now < failed`, which must keep backoff active unlike `_cached` where `now < at` forces refresh).
- Does not test `Outcome::Exited { code: None, .. }` (signal-killed child) or `Outcome::Undecodable` (non-UTF-8 stdout/stderr) in `Probes::run`.
- Does not test empty/whitespace-only `sysctl -n` output (`""` / `"  \n"`) for `int()` and `swap()` (verifying backoff is **not** set).
- Does not test `vm_stat` with an 8-digit header (`page size of 12345678 bytes`, which does not match `\d{1,7}` and must fall back to `page_size()`).
- Does not test `swap` succeeding via sysctl while `pressure` and `availablePercent` fail and fall back to `level_file` (verifying `swapTotalBytes`/`swapUsedBytes` from sysctl are preserved).

### 3. `background_refresh_returns_previous_sample_and_coalesces_calls`: concurrency & re-entrancy gaps (`low`)
File: [mem_guard_probes_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L1-probes/rust/agiw-orchestrator-mcp/tests/mem_guard_probes_parity.rs#L449-L496)

- Only calls `probes` from a single foreground thread; never exercises concurrent foreground callers sharing a cloned `Probes`.
- `vm_stat` always includes a header (`page size of 4096 bytes`), so the background `vm_stat` worker never exercises the nested `page_size()` -> `int("hw.pagesize")` -> `cli()` lock-acquisition path.
- Does not test `settle(0.0)` or negative timeout (which must return `false` even when `pending` is empty).

---

## Areas Checked — No Finding

- **Conventions (std-only, FFI boundary, citation comments, refusal contract):** **no finding.** `agiw-orchestrator-mcp` forbids `unsafe` and depends only on `agiw-posix-sys` (which has zero third-party deps); FFI calls are confined to `agiw_posix_sys::sysctl_by_name` and `agiw_posix_sys::statvfs_available`; every `fn` in both `mem_guard_probes.rs` and `mem_guard_probes_parity.rs` has one comment citing its Python `def`.
- **Caching (`ram_bytes`, `page_size`, `_cached` TTLs, negative caching, backwards clock expiry, `cli_failed` 30 s retry window):** **no finding.** Intervals (`5.0`, `10.0`, `10.0`, `30.0`, `30.0`), uncached failures for `ram_bytes`/`page_size`, negative caching in `cached`, backwards-clock expiry in `cached` (`(0.0..every).contains(&(now - *at))`), backwards-clock retention in `retry` (`now - at < CLI_RETRY`), and clearing `cli_failed` on `101%` in `memory_pressure_percent` or unparseable text in `_cli` all match Python.
- **Background refresh timing, coalescing, thread naming, `settle`, and lock safety:** **no finding.** `pending` deduplication, thread naming (`mem-guard-{key}`), cleanup on spawn failure, post-probe `clock()` timestamping in `refresh`, real-monotonic polling in `settle` (including `timeout <= 0.0` / `NaN`), and dropping `cache` mutex before invoking probes/subprocesses/clock prevent self-deadlock and match Python semantics (with `Arc<Mutex<Cache>>` eliminating Python's unlocked dict races).
- **Unit conversions & binary/text parsing (`raw_int`, `text_int`, `swap`, `vm_stat_with_fallback`, `statvfs_available`, `parse_ps`, `parse_simctl_booted`, `memory_pressure_match`):** **no finding.** Signed 4-byte `i32` vs unsigned 8-byte `u64` native-endian decoding in `raw_int`, Unicode decimal digit handling (`decimal_value`) and `<= 4096` / `<= 8 << 20` char-count limits, KiB (`* 1024`) RSS conversion, macOS `struct statvfs` ABI layout (`u64` `f_bsize`/`f_frsize`, `u32` `fsblkcnt_t`/`fsfilcnt_t`, `u128` overflow-free `f_bavail * f_frsize`), and `PS_ENV` (`LC_ALL=C`, `TZ=UTC0`, `PATH=...`) all match Python.
- **Fallback order (`sysctl` -> CLI, `vm.swapusage` binary -> text, `vm_stat` header -> `page_size()`, `statvfs` `vm_path` -> `/`, `read` `sysctl` -> `level_file` -> `memory_pressure -Q`):** **no finding.** Order, short-circuit conditions (including out-of-range 4/8-byte raw sysctls **not** falling back to CLI, invalid `xsw_usage` **falling** back to CLI, invalid matched `vm_stat` header **not** falling back to `page_size()`, and `levelSource` precedence) match Python.
- **`consumers` grouping/decoration & `read` state keys / `gpuAllocBytes` filtering:** **no finding.** Pre-grouping `ps_rows` into `Arc<[Value]>` in the `"ps"` cache slot is observationally identical to Python's identity-memoized `_grouped`; `simulators()` is only queried when an `ios-simulator` group is present; `models = Some(&[])` vs `None` handling for `loadedModelCount` vs `gpuAllocBytes` and `STATE_KEYS` ordering match Python.
