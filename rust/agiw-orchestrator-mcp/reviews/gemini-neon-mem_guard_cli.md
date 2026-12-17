# Review: Rust Port of `mem-guard` CLI, Binary Entry Point, and `SIGINT` Wrapper

## Findings

### 1. `mem-guard -- watch` skips `SIGINT` handler registration, breaking shutdown recovery
- **Severity**: `high`
- **Python function**: [mem_guard.py: main](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard.py#L2355-L2381), [`_cmd_watch`](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard.py#L2207-L2233)
- **Rust function**: [mem_guard_main.rs: main](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/mem_guard_main.rs#L115-L125)
- **Concrete input**: `mem-guard -- watch --interval 3600` with a paused job recorded in `paused.json`, followed by `SIGINT` after the first tick.
- **Expected vs actual**:
  - **Expected (Python)**: `argparse` consumes `--`, dispatches to `_cmd_watch`, catches `KeyboardInterrupt`, runs `watchdog.close()` (resuming paused jobs and removing `paused.json`), prints the `{"type": "resume", "why": "shutdown", ...}` event, and exits `0`.
  - **Actual (Rust)**: `argv.first()` is `Some("--")`, so `matches!(argv.first().map(String::as_str), Some("watch" | "hook"))` is `false` and `agiw_posix_sys::record_sigint()` is never installed. `SIGINT` kills the process immediately via `SIG_DFL` (no normal exit code), skipping `watchdog.close(2.0)` and leaving paused jobs stopped on disk.
- **Parity test catches it?**: **No.** `interrupt_resumes_jobs_before_watch_exits` only invokes `["watch", "--interval", "3600"]`.

### 2. Live binary `Registry` omits `libproc`, failing in macOS sandboxes where `/bin/ps` is refused and diverging error text
- **Severity**: `high`
- **Python function**: [mem_guard.py: Context.registry](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard.py#L2063-L2067), [`Registry.identities`](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard.py#L452-L468), [`Registry.tree`](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard.py#L527-L546), [`Registry._sources_failed`](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard.py#L772-L773)
- **Rust function**: [mem_guard_main.rs: run](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/mem_guard_main.rs#L137-L143), [mem_guard_registry.rs: Registry::identities / tree](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/mem_guard_registry.rs#L709-L743), [`registration_tree` / `registration_entry`](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/mem_guard_registry.rs#L394-L440)
- **Concrete input**: Run `mem-guard register --pid <child_pid> --label job` (or `resume-all` / `resume-overdue` / `watch`) inside a macOS agent sandbox that denies `/bin/ps`, or in an environment where `/bin/ps` fails.
- **Expected vs actual**:
  - **Expected (Python)**: `Registry` defaults to `LibProc()` (`/usr/lib/libproc.dylib`) and continues to work when `/bin/ps` is blocked; if both fail, `register` prints `cannot read the process table (libproc and ps both failed)` / `cannot read the process identity (libproc and ps both failed)`.
  - **Actual (Rust)**: `Registry` only shells out to `/bin/ps`. When `/bin/ps` fails, `register` prints `cannot read the process table (ps failed)`, and `resume-all`/`resume-overdue`/`watch` receive `None` from `identities()`/`tree()` and silently fail to resume or pause jobs.
- **Parity test catches it?**: **No.** The Python oracle in `Suite` passes `runner=lambda *a, **k: None` without `procs`, which disables `libproc` in Python (`self._procs = None`), and binary tests run unsandboxed with empty `members: []`.

### 3. Non-UTF-8 `argv` panics (exit `101`) instead of preserving `hook` fail-closed (exit `2`) or argparse errors
- **Severity**: `high`
- **Python function**: [mem_guard.py: main](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard.py#L2355-L2360), [`_cmd_hook`](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard.py#L2236-L2273)
- **Rust function**: [mem_guard_main.rs: main](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/mem_guard_main.rs#L115-L116)
- **Concrete input**: `mem-guard hook $'\xff'` with stdin `{"tool_name":"Read"}` (or invalid stdin `{}`), or `mem-guard status $'\xff'`.
- **Expected vs actual**:
  - **Expected (Python)**: `sys.argv` decodes raw bytes with `surrogateescape`. `hook $'\xff'` with `{"tool_name":"Read"}` exits `0` (empty stderr); with `{}` exits `2` with `mem-guard refused: hook check unavailable; check memory status and retry.\n`. `status $'\xff'` exits `2` with an argparse error.
  - **Actual (Rust)**: `std::env::args().skip(1).collect()` panics with an invalid-UTF-8 panic message on stderr and exits `101` before reaching `cli::main` or `cmd_hook`.
- **Parity test catches it?**: **No.** All parity tests pass valid UTF-8 `&str`/`String` arguments.

### 4. `HOME=""` falls back to the real user's home directory instead of `/`
- **Severity**: `medium`
- **Python function**: [mem_guard.py: STATE_ROOT / CONFIG_PATH](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard.py#L223-L224)
- **Rust function**: [mem_guard_main.rs: run](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/mem_guard_main.rs#L128-L133)
- **Concrete input**: `HOME="" mem-guard status --json` (or `HOME="" mem-guard resume-all` / `HOME="" mem-guard watch` when real entries exist in `~/.local/state/agiw/mem-guard`).
- **Expected vs actual**:
  - **Expected (Python)**: `Path.home()` evaluates to `Path("/")`, so `STATE_ROOT` is `/.local/state/agiw/mem-guard` and `CONFIG_PATH` is `/.config/agiw/mem-guard.json` (isolated from the user's real state/config).
  - **Actual (Rust)**: On Unix, `std::env::home_dir()` treats empty `HOME=""` as unset and falls back to `getpwuid_r`, pointing at the real user's `$HOME/.local/state/agiw/mem-guard` and `$HOME/.config/agiw/mem-guard.json` (meaning `watch`, `resume-all`, or `resume-overdue` can touch real user state and signal real registered/paused processes). Additionally, a non-UTF-8 `HOME` panics in [mem_guard_common.rs: ensure_private_dir](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/mem_guard_common.rs#L369).
- **Parity test catches it?**: **No.** `isolated()` always sets `HOME` to a non-empty UTF-8 temporary directory.

### 5. `notify` runs `/usr/bin/osascript` with a completely cleared environment
- **Severity**: `medium`
- **Python function**: [mem_guard_events.py: OsascriptNotifier.__call__](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard_events.py#L60-L70)
- **Rust function**: [mem_guard_main.rs: notify](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/mem_guard_main.rs#L31-L34)
- **Concrete input**: Live `mem-guard watch` with default config (`"notifications": true`) escalating to `tight` or `critical`.
- **Expected vs actual**:
  - **Expected (Python)**: `subprocess.run(args, capture_output=True, text=True, timeout=5, check=False)` inherits the process environment (`HOME`, `USER`, `TMPDIR`, `PATH`, etc.).
  - **Actual (Rust)**: `process::run(&args, None, &[], Duration::from_secs(5))` calls `command.env_clear().envs(&[])` ([process.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/process.rs#L79-L80)), stripping the entire environment from `osascript`.
- **Parity test catches it?**: **No.** `Suite` injects a mock notifier, and `run_binary` always writes `{"notifications":false}` to `mem-guard.json`.

### 6. `record_sigint` uses `signal(2)` (`SA_RESTART` and overwrites inherited `SIG_IGN`)
- **Severity**: `medium`
- **Python function**: [mem_guard.py: `_cmd_watch`](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard.py#L2207-L2233), [`_cmd_hook`](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard.py#L2236-L2273) (CPython's `sigaction`-based `SIGINT` setup)
- **Rust function**: [agiw-posix-sys/src/lib.rs: record_sigint](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-posix-sys/src/lib.rs#L576-L580)
- **Concrete input**:
  1. Launch `(trap '' INT; mem-guard watch --interval 3600)` (inherited `SIG_IGN`) and deliver `SIGINT`.
  2. Deliver `SIGINT` to `mem-guard watch` while a live probe command (`vm_stat`/`ps`/`ioreg`/`xcrun simctl`/`osascript`) is in flight.
- **Expected vs actual**:
  - **Expected (Python)**: (1) Inherited `SIG_IGN` is preserved, so `SIGINT` is ignored. (2) CPython installs its handler without `SA_RESTART`, interrupting blocking calls immediately with `EINTR`/`KeyboardInterrupt`.
  - **Actual (Rust)**: (1) `ffi::signal(SIGINT, record_interrupt)` unconditionally replaces `SIG_IGN`, causing `watch` to exit on `SIGINT`. (2) On macOS (BSD) and glibc Linux, `signal(2)` sets `SA_RESTART`, so blocking syscalls restart rather than returning `EINTR`; while `Live::sleep` and `HookStdin` mitigate this via 50 ms / 10 ms polling loops, `process::run` in live probes or `notify` waits up to its 2–5 s timeout before `cmd_watch` checks `interrupted()`.
- **Parity test catches it?**: **No.** `interrupt_resumes_jobs_before_watch_exits` runs with default `SIGINT` disposition and sends `SIGINT` only during sleep after the first tick.

### 7. `load_config_file` diverges on parent `ELOOP`, long/missing `file_name()`, and empty cleaned error text
- **Severity**: `low`
- **Python function**: [mem_guard_policy.py: load_config](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard_policy.py#L74-L115)
- **Rust function**: [mem_guard_policy.rs: load_config_file](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/mem_guard_policy.rs#L96-L151)
- **Concrete input**:
  1. `~/.config/agiw` is a symlink loop (`ln -s agiw agiw`) so `open(".../agiw/mem-guard.json")` fails with `ELOOP`, while `path.is_symlink()` fails and returns `false`.
  2. Direct call `load_config_file(Path::new("/"), uid)` (no `file_name()`), or an unreadable path whose filename exceeds 65 characters.
- **Expected vs actual**:
  - **Expected (Python)**: (1) Checks `error.errno == errno.ELOOP`, producing `"config ignored: mem-guard.json is a symlink"`. (2) `Path("/").name` is `""` (returns `"config ignored:  is unreadable"` without crashing); does not run `_clean_text(..., 80)` on the `open`-error message; uses `_clean_text(str(error), 80) or 'unreadable'` on read/parse errors.
  - **Actual (Rust)**: (1) Checks `path.is_symlink()`, producing `"config ignored: mem-guard.json is unreadable"`. (2) `path.file_name().expect("config file name")` panics on `/`; passes the `open`-error message through `clean_text(..., 80)`; omits the `or "unreadable"` fallback if `clean_text` is empty.
- **Parity test catches it?**: **No.** `status_reports_config_diagnostics_like_python` only tests a direct symlink `mem-guard.json -> missing` in a valid directory.

### 8. Help/usage wrapping ignores real TTY column width when `COLUMNS` is unset
- **Severity**: `low`
- **Python function**: [mem_guard.py: `_parser`](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard.py#L2276-L2298) (CPython `shutil.get_terminal_size()`)
- **Rust function**: [mem_guard_main.rs: run](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/mem_guard_main.rs#L147-L148), [argparse.rs: terminal_columns](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/argparse.rs#L160-L165)
- **Concrete input**: `env -u COLUMNS mem-guard --help` on a 120-column (or 50-column) TTY.
- **Expected vs actual**:
  - **Expected (Python)**: Falls back from `COLUMNS` to `ioctl(TIOCGWINSZ)` on stdout and wraps to the real terminal width.
  - **Actual (Rust)**: Always falls back to `80` whenever `COLUMNS` is unset, even on a TTY.
- **Parity test catches it?**: **No.** `isolated()` pins `COLUMNS=80` and redirects stdout to a file.

### 9. `LiveWatchdog::tick_into` mutates watchdog state and invokes `consumers` fallback before `journal` logging succeeds
- **Severity**: `low`
- **Python function**: [mem_guard.py: Watchdog.tick](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/mem_guard.py#L1239-L1273)
- **Rust function**: [mem_guard_watchdog.rs: LiveWatchdog::tick_into](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/mem_guard_watchdog.rs#L412-L428)
- **Concrete input**: `watch` tick with a non-sysctl state (`levelSource: "memory_pressure"`, `availablePercent: 5`, `consumers: []`) when `state_root` is a symlink or file (so `level_file.write` skips non-sysctl without error, and `journal_write` returns `RegistryError`).
- **Expected vs actual**:
  - **Expected (Python)**: `self._log(level_event)` raises `RegistryError` before `self.level`, `_critical_since`, `_critical_episode`, `_last_notice` are updated and before `_notifications()`/`probes.consumers()` run; the next tick retries the transition.
  - **Actual (Rust)**: `self.core.tick_with_consumers(...)` mutates `level`/`last_notice`/`critical_since`/`critical_episode` and calls the `consumers` fallback before `self.log(&event)?` returns `Err`.
- **Parity test catches it?**: **No.** `Suite` never runs `watch` against a symlinked/non-directory `state_root`.

---

## Audit of `unsafe` in `agiw-posix-sys` Diff

In [agiw-posix-sys/src/lib.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-posix-sys/src/lib.rs#L569-L585), there is one new `unsafe` block:

```rust
static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn record_interrupt(_sig: i32) {
    INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn record_sigint() {
    let previous = unsafe { ffi::signal(SIGINT, record_interrupt) };
    assert_ne!(previous, usize::MAX, "signal(SIGINT) returned SIG_ERR");
}
```

- **Memory soundness**: **No finding.** `ffi::signal` matches the POSIX C ABI (`void (*signal(int, void (*)(int)))(int)`), `SIGINT` is `2`, `record_interrupt` is `extern "C" fn(i32)` with no unwind paths, `usize::MAX` matches `(void (*)(int))-1` (`SIG_ERR`), and `record_sigint()` is called on the main thread before spawning the worker thread (no concurrent disposition races).
- **Async-signal safety**: **No finding.** `record_interrupt` performs a single lock-free `AtomicBool::store(true, Ordering::Relaxed)` with no allocation, locking, TLS access, or libc calls. Because only the boolean flag is communicated (no accompanying shared state), `Relaxed` ordering is sound.
- **Signal semantics**: See **Finding 6** above regarding `signal(2)` setting `SA_RESTART` on macOS/glibc and overwriting inherited `SIG_IGN` (and note on SysV systems `signal(2)` would be one-shot, though macOS/glibc preserve the handler). Using `sigaction(2)` without `SA_RESTART` while checking prior `SIG_IGN` would match CPython.

---

## Process-Signaling Safety (Binary and Tests)

- **Parity test suite ([mem_guard_cli_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/tests/mem_guard_cli_parity.rs))**: **Safe — cannot pause or signal unrelated real processes on this machine.**
  - Every test uses a fresh randomized temporary directory for `HOME` and `state_root`.
  - `prepare()` populates `paused.json` with `members: []` and `startTime: "fixture"`, and `pausable/42.json` with invalid `"{}"`, so neither `pause_all` nor `resume` ever sends `SIGSTOP`/`SIGCONT` to any PID.
  - `register` cases in `Suite` and `fuzz()` only pass invalid PIDs or `999999` (equal to the fixture's `self.pid`), which are rejected before reading the process table.
  - `run_binary` sends `SIGINT` only to its own unreaped child (`child.0.id()` before `wait`), so PID reuse cannot redirect the signal.
- **New `mem-guard` binary ([mem_guard_main.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/src/mem_guard_main.rs))**: Follows the same opt-in, same-UID, start-time/comm-verified signaling rules as `mem_guard.py`, **except** for two safety-relevant edge cases noted above:
  1. `HOME=""` falls back via `getpwuid_r` to the real user's `~/.local/state/agiw/mem-guard` (**Finding 4**).
  2. `mem-guard -- watch` misses `record_sigint()`, so `SIGINT` will not resume real paused jobs on exit (**Finding 1**).

---

## Evaluation of the Parity Test and Fuzzer

[mem_guard_cli_parity.rs](file:///Users/Shared/agiw-rust-parallel-20261216/L5-mem-guard-cli/rust/agiw-orchestrator-mcp/tests/mem_guard_cli_parity.rs) is **strong for in-process CLI dispatch and formatting parity**: running real `mem_guard.py` in an oracle process and asserting exact equality on `(exit_code, stdout, stderr, trace)` plus `events.jsonl`, `paused.json`, `pausable/42.json`, and `level.json` will reliably catch regressions in command dispatch, argparse output, `admit` retry/swap-evidence loops, `watch` event ordering, and config-diagnostic JSON errors.

However, it has **significant blind spots** where real differences slip through:

1. **Zero coverage of `HookStdin`'s polling/interrupt loop**: `run_binary` always feeds `stdin` from a regular file (`File::open`), where `poll(2)` returns ready immediately. The `while !pipe_ready` / `if interrupted()` path in `HookStdin::read` and all three `inputs.interrupted()` checks in `check_hook` are never exercised.
2. **No real pause/resume member paths in `watch` or `resume-*`**: `prepare()` always sets `"members": []` and omits `"pauser"`. Thus `pause_all`, `resume("recovered")`, `resume("limit")`, dead-pauser detection, and `resume-all`'s `failed`/`notContinued` stderr + exit `1` path are never hit in this suite.
3. **Fuzzer gaps**:
   - `reading()` never sets `vmStatSampledAt`, `swapInBytes`, or `swapOutBytes`, so the fuzzer never triggers `admit` swap confirmation.
   - `fuzz()` never sets `cfg = Value::Null`, so `load_config_file` is never fuzzed.
   - `fuzz("hook", ...)` only builds valid JSON strings (or truncated prefixes) with `tool_name` + `tool_input.command`, never fuzzing non-object `tool_input`, non-string `command`, MCP simulator tools, or `HOOK_MAX` boundaries.
   - `fuzz("admit", ...)` always passes `--need` and `--wait`, never testing missing required flags or duplicate options.
4. **Live-binary parity blind spots**: `run_binary` disables notifications (`{"notifications":false}`), hardcodes `COLUMNS=80` on a non-TTY, sets a clean UTF-8 `HOME` and UTF-8 `argv`, and `Suite` disables `libproc` in Python — directly masking Findings 1–8.

---

## Areas Checked with No Finding

- **Conventions**: Rust `std` only; FFI confined to `agiw-posix-sys` with one `unsafe` call per wrapper (`record_sigint`); every `fn` in the diff and new files has one comment citing the corresponding Python `def` and no other comments; expected refusals return uppercased Python exception names (`VALUEERROR`, `JSONDECODEERROR`, `RECURSIONERROR`, `UNICODEDECODEERROR`, `KEYBOARDINTERRUPT`, `OSERROR`, `REGISTRYERROR`) and unexpected failures panic — **no finding**.
- **`status` exit codes and stdout/stderr**: `STATUS_EXIT` (`0`/`0`/`10`/`11`/`3`), `indent=2` + `allow_nan=False` JSON output, `_status_text` formatting, skipping `consumers` iff `level == "ok"`, publishing sysctl readings to `level.json` — **no finding**.
- **`admit` wait/timeout timing and swap confirmation**: `need_gb`/`wait` bounds (including `NaN`, `-0.0`, `inf`, `1e-20`), `SWAP_CONFIRM_SECONDS = 5.1`, `SwapEvidence` window/age calculation, `min(2.0, remaining)` sleep, refusal journaling, `EXIT_REFUSED = 75`, and `_source_note` — **no finding**.
- **Argparse grammar, errors, and usage (when `COLUMNS` is set)**: All subcommands, flags, defaults, `SUPPRESS` on `--ticks`, choices, exit code `2`, and `-- hook` falling through to exit `2` — **no finding** (outside Findings 3 and 8).
- **Core `hook` stdin bounds and fail-closed behaviour (`cmd_hook`/`check_hook`/`read_stdin`/`hook_payload`/`hook_decide`)**: Bounded read at `HOOK_MAX + 1`, fail-closed exit `2` with sanitized stderr on oversize/bad UTF-8/bad JSON/invalid payload/strict `resume_overdue` failure/refusal journal error/interruption, silent exit `0` on unguarded tools without touching registry — **no finding** (outside Finding 3 in `mem_guard_main.rs`).
- **`json.rs` `loads_with_message` error formatting (targeting CPython 3.13)**: Trailing commas, `\uXXXX` and surrogate-pair escape positions, control characters, unterminated strings, UTF-8 BOM, extra data, `INT_MAX_STR_DIGITS`, and `RECURSIONERROR` messages — **no finding**.
