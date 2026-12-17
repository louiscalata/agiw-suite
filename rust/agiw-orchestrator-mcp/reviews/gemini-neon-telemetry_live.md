## Review Summary

- **Conventions**: No finding.
  - `telemetry_live.rs` and `agiw-posix-sys` use Rust `std` only.
  - All FFI and `unsafe` live in `agiw-posix-sys`, with one `unsafe` call per wrapper.
  - Every `fn` in `telemetry_live.rs`, `telemetry_live_parity.rs`, and the `agiw-posix-sys` diff carries one comment citing its Python `def`, with no extra comments.
  - Refusal strings match uppercased Python exception class names (modulo the two exception-mapping findings below).

---

## Findings by Area

### 1. Subprocess Timeouts and Output Bounds

#### Finding 1.1 — Deadline overshoot allows late exit or oversized output to bypass timeout
- **Severity**: High
- **Python function**: `telemetry._bounded_command`, `telemetry._bounded_lms_json`
- **Rust function**: `telemetry_live::system_run`
- **Concrete input**:
  1. `return_on_exit = false` (`_bounded_command`), `timeout = 0.05s`, child sleeps `0.050s`, writes `"ok"`, and exits `0` during the final `sleep(5ms.min(remaining))` tick (which wakes at `t >= 0.051s`).
  2. `return_on_exit = true` (`_bounded_lms_json`), `timeout = 0.001s`, child closes stdout (`exec 1>&-`) at `t = 0.0015s` and exits at `t = 0.005s` (like `lms-eof` under slight load).
  3. `return_on_exit = true` (`_bounded_lms_json`), `timeout = 0.05s`, child exits immediately while a descendant writes a chunk right at `t = 0.050s` (`read_data == true` when `now >= deadline`) and then goes silent.
- **Expected vs Actual**:
  - **Expected (Python)**: At the top of every loop iteration, both `_bounded_command` and `_bounded_lms_json` check `remaining = deadline - time.monotonic(); if remaining <= 0: raise TimeoutError(...)` *before* calling `os.read` or `process.wait`. Once the deadline passes, all three inputs raise `TIMEOUTERROR`.
  - **Actual (Rust)**: `system_run` does not check `Instant::now() >= deadline` at the top of the loop. In (1), waking past `deadline` still calls `drain_pipe` and `try_wait()`, returning `CommandOutcome::Exited` (or `CommandOutcome::Oversized`) instead of `TimedOut`. In (2), seeing `PipeProgress::Eof` *after* `deadline` still enters `eof_wait` and grants a fresh `Instant::now() + 10ms` grace period instead of timing out. In (3), `read_data == true` skips the `!read_data && now >= wait_window` check, hits `remaining.is_zero()` with `if request.return_on_exit { continue; }`, and on the next iteration returns `Exited` past `deadline`.
- **Caught by parity test?**: No. The timeout tests either sleep far longer than the deadline (`sleep 5` vs `0.05s`/`0.2s`) or use `0.0` / `1e-9`s. (`lms-eof` actually sits right on this boundary and can flake depending on `/bin/sh` startup latency.)

#### Finding 1.2 — `bounded_lms_json` reports `JSONDECODEERROR` instead of `VALUEERROR` for > 4300-digit JSON integers
- **Severity**: Medium
- **Python function**: `telemetry._bounded_lms_json`
- **Rust function**: `telemetry_live::bounded_lms_json`
- **Concrete input**: `lms` stdout = `"1" + "0" * 4300` (4301 digits), `limit = 8192`.
- **Expected vs Actual**:
  - **Expected (Python)**: `json.loads` hits CPython 3.13's `sys.int_max_str_digits` (4300) and raises `ValueError` (`VALUEERROR`).
  - **Actual (Rust)**: `json::loads(&raw, json::LOADS)` returns `Parsed::Invalid`, which `bounded_lms_json` maps unconditionally to `Err(TelemetryError("JSONDECODEERROR"))`. (Unlike `telemetry_records::json_object`, `bounded_lms_json` does not distinguish digit-limit `ValueError` from `JSONDecodeError`.)
- **Caught by parity test?**: No. `lms_cli_inventory_matches_python` only tests `"not json"` for invalid JSON.

#### Finding 1.3 — `bounded_command` omits `cancel` and cannot match negative (signal) `ok_codes`
- **Severity**: Low
- **Python function**: `telemetry._bounded_command`
- **Rust function**: `telemetry_live::bounded_command`, `telemetry_live::CommandSpec`
- **Concrete input**:
  1. `cancel` event already set (or set mid-run) with `timeout = 5.0`.
  2. `arguments = ["/bin/sh", "-c", "kill -TERM $$"]`, `ok_codes = (-15,)`.
- **Expected vs Actual**:
  - **Expected (Python)**: (1) Raises `TIMEOUTERROR` immediately without waiting for `timeout` (and without spawning if already set). (2) `process.wait()` returns `-15`, which is in `ok_codes`, so it succeeds with `""`.
  - **Actual (Rust)**: (1) `CommandSpec` has no `cancel` hook at all. (2) `status.code()` returns `None` for signal termination, so `bounded_command` unconditionally returns `OSERROR` even if `ok_codes` contains `-15`. (No current ported caller passes `cancel` or negative `ok_codes`, so impact is limited to future callers of `bounded_command`, e.g. the Windows worker probe.)
- **Caught by parity test?**: No. Neither `cancel` nor signal-terminated children are tested.

#### Finding 1.4 — `error_code` maps OS `EINVAL` to `VALUEERROR` and `ETIMEDOUT` to `OSERROR`
- **Severity**: Low
- **Python function**: `telemetry_records._safe_file`, `telemetry._bounded_command`, `telemetry._real_root`
- **Rust function**: `telemetry_live::error_code`, `telemetry_live::system_run`
- **Concrete input**: Any syscall returning `errno = EINVAL` (22) or `errno = ETIMEDOUT` (60 on macOS / 110 on Linux) during `open`/`read`/`lstat`/`spawn`.
- **Expected vs Actual**:
  - **Expected (Python)**: OS `EINVAL` raises `OSERROR`; OS `ETIMEDOUT` raises `TIMEOUTERROR`. Only pre-syscall embedded NUL validation raises `VALUEERROR`.
  - **Actual (Rust)**: `error_code` maps all `ErrorKind::InvalidInput` to `"VALUEERROR"` (conflating `Command::spawn`'s synthetic NUL-byte `InvalidInput` with OS `EINVAL`) and falls through `ErrorKind::TimedOut` to `"OSERROR"`. Furthermore, `CommandOutcome::NotStarted(ErrorKind)` / `ReadFailed(ErrorKind)` discard `raw_os_error()`, making OS `EINVAL` indistinguishable from a synthetic `InvalidInput`.
- **Caught by parity test?**: No. Only embedded NUL bytes (which legitimately expect `VALUEERROR`) are tested.

---

### 2. Descriptor and Process Cleanup

#### Finding 2.1 — `system_run` reaps the child early during the read loop, creating a PID/PGID reuse window before `kill(-self.group, SIGKILL)`
- **Severity**: High
- **Python function**: `telemetry._bounded_command`
- **Rust function**: `telemetry_live::system_run`, `telemetry_live::ChildGuard::drop`
- **Concrete input**: `kill_process_group = true`, `return_on_exit = false`, child runs `sleep 0.04 & exit 0` with `timeout = 0.05` (or descendant writes `limit + 1` bytes after child exits).
- **Expected vs Actual**:
  - **Expected (Python)**: `_bounded_command` does **not** call `process.wait()` until stdout hits EOF (`b""`). While waiting for pipe EOF (or hitting `Oversized`/`TimedOut`), the direct child remains a zombie holding its PID/PGID in the kernel table, so `os.killpg(process.pid, signal.SIGKILL)` in `finally:` cannot target a recycled PGID.
  - **Actual (Rust)**: `system_run` calls `guard.child.try_wait()` on every iteration of the read loop even when `return_on_exit == false`. As soon as the direct child exits, Rust reaps it and releases its PID while `guard.child` remains `Some(...)` and `guard.group` still holds the old PGID. If the descendant exits just before `Oversized`/`TimedOut` triggers `ChildGuard::drop`, that PID/PGID is free to be reassigned, and `agiw_posix_sys::kill(-self.group, SIGKILL)` can kill an unrelated process group.
- **Caught by parity test?**: No. `command-held` does not even assert that the descendant was killed, let alone test PID reuse or reap ordering.

#### Finding 2.2 — `start_new_session` on macOS leaks all inheritable descriptors on a second `Command::spawn()` call
- **Severity**: Medium
- **Python function**: `telemetry._bounded_command` (`close_fds=True, start_new_session=True`)
- **Rust function**: `agiw_posix_sys::start_new_session` (`#[cfg(target_os = "macos")]`), `mark_descriptors_close_on_exec`
- **Concrete input**: Call `agiw_posix_sys::start_new_session(&mut cmd)` and invoke `cmd.spawn()` twice while an inheritable FD > 2 is open.
- **Expected vs Actual**:
  - **Expected**: Every spawned child closes all inherited FDs > 2.
  - **Actual**: `start_new_session` opens `/dev/fd` once in the parent and moves the `File` into the `FnMut` `pre_exec` closure. On macOS, `getdirentries64` advances the shared open file description's seek offset to EOF during the first `spawn()` (verified: first call reads entries and advances offset to `400`; second call returns `0`). Because `mark_descriptors_close_on_exec` never rewinds the FD (`lseek(fd, 0, SEEK_SET)`), any second `spawn()` on the same `Command` reads 0 bytes and skips `FD_CLOEXEC` for every descriptor. (Does not affect `system_run`, which spawns once per `Command`, but `start_new_session` is `pub` and `std::process::Command` supports repeated spawns.)
- **Caught by parity test?**: No. `command-close-fds` only spawns once per `Command`, and `posix_sys.rs` has no tests for `start_new_session`.

#### Finding 2.3 — `start_new_session` on Linux fails prematurely if `sysconf(_SC_OPEN_MAX)` overflows `i32` or returns `-1`, and does not fall back on `EPERM` from `close_range`
- **Severity**: Low
- **Python function**: `telemetry._bounded_command` (`close_fds=True`)
- **Rust function**: `agiw_posix_sys::open_descriptor_limit`, `mark_descriptors_close_on_exec`, `start_new_session` (`#[cfg(target_os = "linux")]`)
- **Concrete input**: Linux host/container with `RLIMIT_NOFILE > i32::MAX` (or `sysconf(_SC_OPEN_MAX) == -1` indeterminate), or a seccomp profile returning `EPERM` (1) for `close_range`.
- **Expected vs Actual**:
  - **Expected**: Spawning succeeds (`close_range` does not need `SC_OPEN_MAX`, and seccomp `EPERM` falls back to iterating FDs).
  - **Actual**: `start_new_session` calls `open_descriptor_limit()?` unconditionally before `fork()`. When `limit` is `-1` (no `errno` set) or `> i32::MAX`, `ok_or_else(std::io::Error::last_os_error)` returns a stale or zero `errno` error and aborts spawning before `close_range` is tried. If `close_range` returns `EPERM`, only `EINVAL` (22) and `ENOSYS` (38) fall back.
- **Caught by parity test?**: No. Not tested (and macOS hosts don't compile the Linux branch).

---

### 3. Path Resolution (`realpath`, `which`, symlinks)

#### Finding 3.1 — `inventory_listener` compares executable paths via `PathBuf` component equality instead of exact string equality
- **Severity**: Low
- **Python function**: `telemetry._inventory_listener`
- **Rust function**: `telemetry_live::inventory_listener`
- **Concrete input**: `executable` callback returns `"/Applications//LM Studio.app/Contents/MacOS/LM Studio"` (or `"/Applications/./LM Studio.app/Contents/MacOS/LM Studio"` or trailing `"/"`).
- **Expected vs Actual**:
  - **Expected (Python)**: `executable == str(root / "LM Studio.app/Contents/MacOS/LM Studio")` is exact string equality -> returns `None`.
  - **Actual (Rust)**: `accepted.contains(&found)` uses `PathBuf::eq`, which compares normalized components (`Path::components()`), so redundant slashes, `.`, and trailing `/` all match and return `Some((pid, "lmstudio", found))`.
- **Caught by parity test?**: No. Only clean canonical paths are passed to `inventory_listener`.

#### Finding 3.2 — `default_search_path` fails on `CS_PATH` > 4096 bytes and `find_lms` resolves relative `roots.home` against process CWD instead of `roots.current_dir`
- **Severity**: Low
- **Python function**: `telemetry._find_lms` (`shutil.which` / `os.confstr("CS_PATH")` / `_HOME`)
- **Rust function**: `agiw_posix_sys::default_search_path`, `telemetry_live::find_lms`
- **Concrete input**:
  1. `confstr(_CS_PATH)` longer than 4096 bytes (theoretical).
  2. `TelemetryRoots { home: PathBuf::from("rel-home"), current_dir: other_dir, .. }` with `path = Some("")`.
- **Expected vs Actual**:
  - **Expected (Python)**: (1) `os.confstr` dynamically allocates the required size. (2) `_HOME / ".lmstudio/bin/lms"` is resolved relative to `os.getcwd()` (modeled by `roots.current_dir`).
  - **Actual (Rust)**: (1) Fixed 4096-byte buffer returns `None`. (2) `find_lms` resolves relative `PATH` entries against `roots.current_dir`, but passes relative `roots.home.join(".lmstudio/bin/lms")` directly to `executable_file` (process CWD).
- **Caught by parity test?**: No. `roots.home` is always absolute in tests.

- **`_real_root` / `real_root`**: **No finding.** The stack-based `RealPathPart::{Name, Marker}` algorithm matches CPython 3.13.18's `posixpath.realpath` (including `seen` loop handling, `..` collapsing, `lstat`/`readlink` error ignoring, and NUL rejection).
- **`_afm_status` / `afm_status`**, **`_router_namespace_initialized` / `router_namespace_initialized`**, **`_private_dir` / `private_dir`**, **`_router_listing` / `router_listing`**, **`pathlib_path`**: **No finding.** Trailing-slash normalization, `//` vs `///` handling, NUL `VALUEERROR` propagation, symlink/mode/uid/nlink checks, `suffix == ""` empty-match behavior, and `ROUTER_SCAN = 4096` truncation boundary match Python.

---

### 4. `lsof` / `ps` Parsing

#### Finding 4.1 — `listener_owners` swallows non-decimal Unicode digits and > 4300-digit PIDs instead of aborting like Python's `int()`
- **Severity**: High
- **Python function**: `telemetry._inventory_listener`
- **Rust function**: `telemetry_live::listener_owners`
- **Concrete input**:
  1. `lsof` output = `"p\u{00b2}\np41\nf5\nn127.0.0.1:1235\n"` (superscript two `²`, where `"²".isdigit()` is `True` but `int("²")` raises `ValueError`).
  2. `lsof` output = `"p" + "1" * 4301 + "\np41\nf5\nn127.0.0.1:1235\n"` (> `sys.int_max_str_digits`).
- **Expected vs Actual**:
  - **Expected (Python)**: `line[1:].isdigit()` is `True`, then `int(line[1:])` raises `ValueError`, caught by `_inventory_listener`'s outer `except (OSError, ValueError, TimeoutError):`, which immediately aborts parsing and returns `None` (verified on CPython 3.13).
  - **Actual (Rust)**: `listener_owners` sets `pid = None` (because `decimal_value('²')` is `None` and 4301 digits overflow `i128`) and **continues the loop**, then parses `p41\nn127.0.0.1:1235` and returns `Some((41, "lmstudio", executable))`. (Note: `telemetry::parse_lsof` already handles `NON_DECIMAL_DIGIT_RANGES` and `INT_MAX_STR_DIGITS` accurately, but `listener_owners` did not reuse that logic.)
- **Caught by parity test?**: No. `local_command_callers_match_python` never passes non-decimal Unicode digits or oversized PIDs to `inventory_listener`.

#### Finding 4.2 — PIDs exceeding `i128::MAX` (40–4300 digits) are dropped or fail parsing in `process_line`, `router_openers`, and `listener_owners`
- **Severity**: Low
- **Python function**: `telemetry._process_table`, `telemetry._router_openers`, `telemetry._inventory_listener`
- **Rust function**: `telemetry_live::process_line`, `telemetry_live::openers`, `telemetry_live::listener_owners`
- **Concrete input**: A synthetic `ps` or `lsof` line containing a 40-digit PID (`10**39`), e.g. `"1000000000000000000000000000000000000000 Tue Feb 29 12:34:56 2024 /bin/tool\n"` or `"p1000000000000000000000000000000000000000\nf3\nau\nn/owner.lock\n"`.
- **Expected vs Actual**:
  - **Expected (Python)**: Arbitrary-precision `int()` accepts 40..=4300 digit PIDs, returning the row in `_process_table` / `_router_openers` and invoking `_listener_executable(10**39)` in `_inventory_listener`.
  - **Actual (Rust)**: `parse::<i128>()` fails; `process_line` drops the line, `openers` returns `None` for the entire `router_openers` result, and `listener_owners` sets `pid = None`. (Unreachable with real OS PIDs, which are 32-bit, but observable with injected `runner` fixtures.)
- **Caught by parity test?**: No. Tests only use small PIDs (`41`, `42`, `123`–`131`) and `pid + (1 << 32)` for `listener_executable`.

- **`days_from_civil` and `process_line` date/time arithmetic**: **No finding.** Validating `year in 1..=9999` and rolling over `day`/`hour`/`minute`/`second` via `days_from_civil(year, month, 1) + day - 1` matches `calendar.timegm` (which delegates to `datetime.date(year, month, 1).toordinal()`). Unicode `\s`/`\d` handling via `isspace`/`decimal_value` matches Python `re`.
- **`_listener_executable` / `listener_executable`**: **No finding.** Truncating `pid as i32` matches `ctypes.c_int` wrapping, and `.into_string().ok()` matches `UnicodeDecodeError` -> `None`.

---

### 5. `shlex.split`

#### Finding 5.1 — `shell_words` discards backslash-newline (`\\\n`) outside quotes, whereas `shlex.split` keeps `\n`
- **Severity**: Low
- **Python function**: `telemetry._process_table` (`shlex.split`)
- **Rust function**: `telemetry_live::shell_words`
- **Concrete input**: `shell_words("a\\\nb")`
- **Expected vs Actual**:
  - **Expected (Python)**: `shlex.split("a\\\nb")` returns `['a\nb']` (verified on CPython 3.13; `shlex` in POSIX mode treats `\n` after `\` as a literal escaped character, not a shell line continuation).
  - **Actual (Rust)**: `if escaped != '\n' { word.push(escaped); }` drops the `\n`, returning `Some(["ab"])`.
  - **Note on reachability**: `shell_words` is private and only called from `process_line` after `splitlines(&listing)`, so `\n` cannot reach it today; it is a latent divergence if `shell_words` is ever reused or exposed.
- **Caught by parity test?**: No (`\n` cannot survive `splitlines`). All other `shlex.split` rules (single quotes, double-quote `\"`/`\\` escaping, unclosed quotes, trailing `\`, empty quotes `""`, whitespace `' \t\r\n'`) match CPython 3.13.

---

### 6. File-Identity Races and Record Reading

- **`_safe_file` / `safe_file`**, **`_observe_retry` / `observe_retry`**, **`_router_record` / `router_record`**, **`_router_note` / `router_note`**: **No finding** on core logic.
  - `safe_file` preserves router invariant I9 (`lstat` -> `open(O_RDONLY | O_NOFOLLOW | O_NONBLOCK)` -> `fstat` `(dev, ino)` equality and `nlink in {0, 2}` -> `_RECORDCHANGED` -> mode/uid/reg/nlink==1 -> `VALUEERROR` -> bounded `limit + 1` read -> post-read `fstat` and `lstat` identity match -> `_json_object`).
  - `file_identity` computes `i128::from(sec) * 1_000_000_000 + i128::from(nsec)`, matching `st_mtime_ns`/`st_ctime_ns` including pre-1970 timestamps.
  - Minor edge case: `limit as u64 + 1` in `safe_file` overflows if `limit == usize::MAX` (harmless for all real limits, easily hardened with `saturating_add(1)`).
  - `router_record` cache lookup/invalidation (`identity` + `nlink == 1`) and `router_note` closed schema validation match Python.

---

### 7. LMS Status and Activity Collection

#### Finding 7.1 — `collect_lms_activity` / `incomplete_detail` reports the wrong error detail when an invalid/duplicate ID row precedes a non-object row
- **Severity**: Medium
- **Python function**: `telemetry._collect_lms_activity` (via `telemetry_inventory._parse_lms`)
- **Rust function**: `telemetry_live::collect_lms_activity`, `telemetry_live::incomplete_detail`
- **Concrete input**: `lms ps --json` returns `[{}, "not-an-object"]` (or `[{"identifier": "dup"}, {"identifier": "dup"}, 123]`).
- **Expected vs Actual**:
  - **Expected (Python)**: `_parse_lms` checks rows sequentially, hits row 0's missing/duplicate identifier first, and appends `detail: "Local inventory incomplete: invalid or duplicate model identifier; this source cannot establish the loaded count"`.
  - **Actual (Rust)**: `incomplete_detail` scans the entire array with `models.iter().any(|row| !matches!(row, Value::Object(_)))` *before* falling through to the identifier error, so it reports `"Local inventory incomplete: invalid model row; this source cannot establish the loaded count"`.
- **Caught by parity test?**: No. `lms_cli_inventory_matches_python` only tests `[{"identifier":"dup"},{"identifier":"dup"}]` for `_IncompleteInventoryError`.

- **`_lms_server_status` / `lms_server_status`** and **`_bounded_lms` / `bounded_lms`**: **No finding** (aside from Finding 1.2 propagated from `bounded_lms_json`).

---

## Soundness Audit of Every `unsafe` Block in `agiw-posix-sys` Diff

1. **`file_status_flags` (`ffi::fcntl(fd, F_GETFL)`)** — **No finding** (sound). Private helper; caller supplies valid FD via `AsFd`; variadic signature matches POSIX `int fcntl(int, int, ...)`.
2. **`replace_file_status_flags` (`ffi::fcntl(fd, F_SETFL, flags)`)** — **No finding** (sound). `flags: i32` matches C `int` default argument promotion.
3. **`access_executable` (`ffi::access(path.as_ptr(), X_OK)`)** — **No finding** (sound). `CString` ensures NUL termination and outlives the call; `X_OK == 1` on macOS and Linux.
4. **`default_search_path` (`ffi::confstr(CS_PATH, buffer.as_mut_ptr().cast(), buffer.len())`)** — **No finding** for memory soundness. Buffer is initialized (`vec![0_u8; 4096]`), `length == 0 || length > buffer.len()` guards `length - 1` against underflow and OOB truncation, and `CS_PATH` (`1` on macOS, `0` on Linux) is correct. (See Finding 3.2 for the 4096-byte truncation behavior.)
5. **`process_path` (`darwin::proc_pidpath(pid, buffer.as_mut_ptr(), buffer.len() as u32)`)** — **No finding** (sound). macOS-only; links `libproc`; buffer size `4096` equals `PROC_PIDPATHINFO_MAXSIZE`; `status <= 0` checked; NUL search bounded by `buffer.len()`.
6. **`descriptor_flags` (`ffi::fcntl(fd, F_GETFD)`)** — **No finding** (sound). Valid FD, async-signal-safe.
7. **`replace_descriptor_flags` (`ffi::fcntl(fd, F_SETFD, flags)`)** — **No finding** (sound). Valid FD, async-signal-safe.
8. **`create_session` (`ffi::setsid()`)** — **No finding** (sound). Async-signal-safe, `-1` checked.
9. **`open_descriptor_limit` (`ffi::sysconf(SC_OPEN_MAX)`)** — **Memory-sound**, but has a logic bug (Finding 2.3): reads `errno` via `last_os_error()` even when `sysconf` did not set `errno` (indeterminate `-1`, `<= 3`, or `> i32::MAX`). `SC_OPEN_MAX == 4` is correct on Linux.
10. **`close_range_on_exec` (`ffi::close_range(3, u32::MAX, CLOSE_RANGE_CLOEXEC)`)** — **No finding** for soundness on glibc >= 2.34 (signature `(u32, u32, i32) -> i32`, `CLOSE_RANGE_CLOEXEC == 4`, async-signal-safe). Note: links directly against glibc `close_range` (fails to link on glibc < 2.34), and does not treat `EPERM` as fallback (Finding 2.3).
11. **`read_directory_entries` (`ffi::syscall(SYS_GETDIRENTRIES64, fd, buffer.as_mut_ptr(), buffer.len(), base as *mut i64)`)** — **Sound at its sole current call site (`[0_u8; 16_384]`), with two latent hazards**:
    - `SYS_GETDIRENTRIES64 = 344` and `struct dirent` offsets (`d_reclen` at `+16`, `d_namlen` at `+18`, `d_name` at `+21`) match 64-bit-inode Darwin `dirent`.
    - However, `ffi::syscall` is declared returning `i32` (matching macOS's deprecated `int syscall(int, ...)`), while `getdirentries64` returns `ssize_t`, and `if count == -1` does not guard negative values `< -1` or `buffer.len() > i32::MAX as usize`. If `read_directory_entries` were ever passed a buffer `> i32::MAX`, `count` could truncate negative and cast to a huge `usize` (triggering a panic inside `pre_exec` on slice indexing). Preferring non-variadic `extern "C" { fn __getdirentries64(fd: i32, buf: *mut u8, bufsize: usize, basep: *mut i64) -> isize; }` (as CPython's `_posixsubprocess.c` does) also avoids deprecated `syscall(2)` and Apple ARM64 variadic stack-slot ABI subtleties.
12. **`start_new_session` macOS (`command.pre_exec(...)`)** — **Async-signal-safe** (closure only invokes `setsid`, `syscall(344)`, `fcntl`, byte-slice parsing, and non-allocating `io::Error` constructors; `directory` is owned by the closure and not dropped in the child before `exec`), **but** has the repeated-spawn FD-leak bug (Finding 2.2).
13. **`start_new_session` Linux (`command.pre_exec(...)`)** — **No finding** for soundness (closure is async-signal-safe: only calls `setsid`, `close_range`, `fcntl`, and non-allocating `io::Error`).

---

## Parity Test Weaknesses

1. **`command-held` does not verify process-group cleanup**: In `local_command_callers_match_python`, `command-held` immediately calls `scratch.clear_script_pid` after asserting `TIMEOUTERROR` without checking `kill(child_pid, 0)` first. Breaking `kill(-self.group, SIGKILL)` in `ChildGuard::drop` would go undetected (compare `lms-timeout-child`, which does check `kill(child_pid, 0)`).
2. **Timing-fragile subprocess tests**: `lms-eof` (`exec 1>&-; sleep 0.005; exit 0` with `timeout = 0.001`) and `command-zero`/`lms-zero` (`timeout = 1e-9`) race `/bin/sh` startup and macOS `mach_absolute_time` (~41.67 ns tick) against the deadline; under load `lms-eof` can flip between `TIMEOUTERROR` and `JSONDECODEERROR`, and `1e-9` can miss the pre-loop deadline check.
3. **Missing live `system_run` coverage**: No test runs `system_run` with `env_remove`/`env_set` (`process_table` mocks the runner), non-zero exit codes or signal-killed children under `_bounded_command`, invalid UTF-8 stdout, or early-stdout-close (`exec 1>&-; sleep 5`) with `return_on_exit = false`.
4. **Oracle bypasses `shutil.which` and `_bounded_lms`**: The first three `find_lms` cases mock `shutil.which` instead of running it, and `collect_lms_activity` mocks `_bounded_lms` instead of exercising `bounded_lms_json`. Multi-entry `PATH`, relative `PATH` directories, trailing slashes, and symlink/broken-symlink entries are untested.
5. **No real file-identity race or `nlink >= 3` tests**: `safe_file` tests `nlink == 2` (`_RECORDCHANGED`), but never tests `nlink == 3` (`VALUEERROR`), directories, FIFOs, invalid UTF-8/JSON, or an actual mid-read replacement/unlink race. `router_record` passes `limit = 4096` in Rust while Python uses `_MAX_STATE = 3 * 1024 * 1024`.
6. **Weak parsing edge-case coverage**:
   - `inventory_listener`: misses non-decimal Unicode digits (`p²`), > 4300-digit PIDs, and unnormalized executable paths.
   - `process_table`: line 125 (`"125 Xxx Feb 30 25:99:99 2024 invalid\n"`) is actually *accepted* by `calendar.timegm` as a rolled-over date rather than rejected; there is no test for an actually invalid year (`0000`) or month (`Foo`), unclosed quotes, trailing `\`, empty quotes `""`, empty `pids`, or `pids.len() > 16`.
   - `real_root`: misses symlink loops, relative paths, `..` at `/`, absolute symlink targets, and repeated traversal of the same symlink.
   - `router_note` / `router_listing` / `router_namespace_initialized`: minimal negative coverage (no `ROUTER_SCAN` truncation test, no `suffix = ""`, no malformed note fields beyond `operation: ""`, no bad-mode/hard-link `owner.lock` tests).
   - `posix_sys.rs`: tests only `set_nonblocking`, leaving `start_new_session` (including repeated spawns), `access_executable`, `default_search_path`, `process_path`, and `set_inheritable` without direct unit tests.
