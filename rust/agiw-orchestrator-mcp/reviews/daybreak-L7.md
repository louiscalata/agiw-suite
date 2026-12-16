# Review result

No high-severity implementation defect was found. I found four low-severity behavior differences and three medium-severity weaknesses in the parity evidence. The core finite-clock unload policy is otherwise a close port.

## Numbered findings

### 1. Low — a recoverable `NaN` monotonic reading changes the tight-memory decision

- **Python function:** `AutoUnloader._tight_held` at [auto_unload.py:881](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/auto_unload.py:881)
- **Rust function:** `Engine::tight_held` at [auto_unload.rs:621](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/src/auto_unload.rs:621)
- **Concrete input:** After construction, inject fresh `memory.level = "tight"` snapshots at monotonic readings `100, 110, 120, 130, 140, 150, NaN, 160`. Keep wall time finite and each sample fresh. Include the protected resident pair plus one confirmed, otherwise-idle LLM. Configure `enabled=true`, `idleMinutes=5`, and `tightIdleMinutes=1`.
- **Expected from Python:** At the `NaN` tick, `mono - tight_seen > 10` is false, so Python retains `tight_since = 100`. At `mono=160`, the tight hold has reached exactly 60 seconds. The target has also accumulated 60 idle seconds, receives the 60-second tight threshold, and is eligible for the injected unload callback.
- **Actual in Rust:** Rust retains the old start only when `mono - seen <= 10`. That comparison is also false for `NaN`, so Rust replaces the start with `NaN`. When the clock recovers to `160`, it restarts the hold at `160`, applies the normal 300-second threshold, and does not unload.
- **Would the parity tests or fuzzer catch it?** **No.** The generated scenarios use only a small finite set of monotonic deltas at [scenarios.rs:347](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/tests/auto_unload_parity/scenarios.rs:347). The one directed `NaN` is applied to wall time at [drive.rs:252](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/tests/auto_unload_parity/drive.rs:252). The driver only adds deltas to its monotonic value at [drive.rs:145](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/tests/auto_unload_parity/drive.rs:145), so once it becomes `NaN`, it cannot express a later recovery to a finite value.

This affects only an injected non-finite clock; the production `Instant` clock cannot produce `NaN`.

### 2. Low — strict JSON collapses Python-distinct lone-surrogate keys before checking uniqueness

- **Python function:** `_strict_json` at [auto_unload.py:146](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/auto_unload.py:146)
- **Rust functions:** `strict_json` at [files.rs:55](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/src/auto_unload/files.rs:55), using `unicode_escape` at [json.rs:332](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/src/json.rs:332)
- **Concrete input:** Raw bytes equivalent to:

  ```json
  {"\ud800":1,"\ud801":2}
  ```

- **Expected from Python:** CPython 3.13.18 preserves these as two distinct string keys, with code points `U+D800` and `U+D801`. The `object_pairs_hook` accepts the two-key object.
- **Actual in Rust:** `unicode_escape` converts each unpaired surrogate to `U+FFFD`. The object decoder therefore sees two equal keys and `strict_json` returns `VALUEERROR` with `duplicate key`.
- **Would the parity tests or fuzzer catch it?** **No.** The directed corpus covers decoded-equivalent ordinary keys such as `"a"` and `"\u0061"`, a nested duplicate, and the non-finite constants at [auto_unload_parity.rs:228](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/tests/auto_unload_parity.rs:228). The token soup contains only a valid surrogate pair, `\ud83d\ude00`, at [fuzz_support/mod.rs:126](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/tests/fuzz_support/mod.rs:126). A Rust `String` also cannot directly represent an unpaired surrogate scalar, so this input must be generated as raw escaped JSON.

I verified the expected result directly with the pinned CPython 3.13.18 interpreter: both escaped keys remain distinct.

### 3. Low — NUL-bearing state paths do not produce Python’s expected `VALUEERROR`

- **Python functions:** `read_config`, `_config_signature`, and `_private_dir` at [auto_unload.py:192](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/auto_unload.py:192), [auto_unload.py:226](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/auto_unload.py:226), and [auto_unload.py:236](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/auto_unload.py:236)
- **Rust functions:** `read_config`, `config_signature`, and `private_dir` at [files.rs:142](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/src/auto_unload/files.rs:142), [files.rs:189](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/src/auto_unload/files.rs:189), and [files.rs:256](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/src/auto_unload/files.rs:256)
- **Concrete input:** A path under the test’s temporary root whose final component is the byte sequence `bad\0name`, for example `root.join(OsStr::from_bytes(b"bad\0name"))`. No real filesystem object can be reached because the syscall rejects the path before lookup.
- **Expected from Python:** `os.open`, `os.lstat`, and `mkdir` raise `ValueError` for an embedded NUL. The parity wire should report `VALUEERROR`.
- **Actual in Rust:**
  - `read_config` catches the `InvalidInput` error and returns an ordinary successful tuple containing defaults plus `"config unreadable or a symlink"`.
  - `config_signature` returns `Signature::Error`.
  - `private_dir` reaches `mem_guard_common::os_error`, whose `raw_os_error().expect(...)` at [mem_guard_common.rs:526](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/src/mem_guard_common.rs:526) panics because Rust’s NUL-path error has no OS errno.
- **Would the parity tests or fuzzer catch it?** **No.** File cases use a fixed set of ordinary temporary names at [auto_unload_parity.rs:338](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/tests/auto_unload_parity.rs:338), and the generator never varies state paths.

This is an edge path that cannot name a real file, but it violates the specified refusal convention: Python’s expected `ValueError` should be surfaced as `VALUEERROR`, not converted to an ordinary fallback or an aborting panic.

### 4. Low — callback refusals narrow Python’s arbitrary-precision status to `i128`

- **Python function:** `AutoUnloader._attempt` at [auto_unload.py:1029](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/auto_unload.py:1029)
- **Rust function:** `AutoUnloader::attempt` and `CallbackError::Refused` at [auto_unload.rs:713](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/src/auto_unload.rs:713) and [auto_unload.rs:194](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/src/auto_unload.rs:194)
- **Concrete input:** On an eligible unload, make the injected Python callback throw an exception with `status = 2**127` and `message = "busy"`.
- **Expected from Python:** `type(status) is int` is true, so the attempt is journaled as `result="refused"` with a message beginning with the full decimal status.
- **Actual in Rust:** That status is not representable by `CallbackError::Refused { status: i128, ... }`. If supplied to the current parity driver as a JSON integer, its `parse::<i128>().unwrap()` at [drive.rs:34](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/tests/auto_unload_parity/drive.rs:34) panics instead of comparing behavior.
- **Would the parity tests or fuzzer catch it?** **No.** Directed and generated refusals use status `409`; no callback status boundary is generated.

This has negligible practical effect for real HTTP status codes, but it is an exact input-domain mismatch.

### 5. Medium — state-file and ownership race behavior is not measured

This is a test weakness, not a demonstrated Rust/Python behavior difference.

- **Python functions:** `_config_signature`, `_take_lock`, `_open_journal`, and `_compact`
- **Rust functions:** `config_signature`, `take_lock`, `open_journal`, and `compact` in [files.rs](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/src/auto_unload/files.rs:188)
- **Concrete schedule:** Make a target ready to unload, then from a second thread or process:
  1. replace the journal or lock after directory validation but before the final `open`;
  2. exchange the journal inode while compaction is reading it;
  3. release one owner while two other unloaders attempt takeover simultaneously.
- **Expected:** The two implementations should remain behaviorally equal, never block on a FIFO, never follow a substituted final-component symlink, never produce two owners, and never invoke two unload callbacks for one ownership interval.
- **Actual evidence:** **NOT_RUN / not measured.** Unsafe nodes are planted before construction by [oracle.py:40](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/tests/auto_unload_parity/oracle.py:40), while later obstruction happens only between sequential tick calls at [drive.rs:157](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/tests/auto_unload_parity/drive.rs:157). The second-unloader scenarios use sequential `second` and `switch` actions, not concurrent contenders.
- **Would the parity tests or fuzzer catch a race difference?** **No.** The driver is a single sequential loop, and the seeded generator has no concurrent scheduler or file-swap operation.

The ordinary, non-racing file behavior compares equal; the weakness is that the security-sensitive interleavings remain unestablished.

### 6. Medium — the callback-only safety invariant is true in the current source but not enforced by the Rust parity tests

This is also a test weakness; I found no current direct unload or signal path.

- **Python function/test:** `_attempt`, with the explicit structural regression test `test_module_has_no_load_or_process_path` at [test_auto_unload.py:1191](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/test_auto_unload.py:1191)
- **Rust function/tests:** `AutoUnloader::attempt` at [auto_unload.rs:713](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/src/auto_unload.rs:713) and `ticks_match_python` at [auto_unload_parity.rs:387](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/tests/auto_unload_parity.rs:387)
- **Concrete regression input:** An ordinary eligible tight-memory tick after 60 observed idle seconds, with a fake unload callback. Add a direct `Command`, socket, or safe `agiw_posix_sys::kill` call to Rust in addition to the callback while leaving state, journal, and callback trace unchanged.
- **Expected test behavior:** The suite should fail because a process/model action bypasses the injected callback.
- **Actual test behavior:** The differential oracle checks returned state, journal bytes, and callback trace. An additional side effect that preserves those values is outside the oracle, and there is no Rust equivalent of the Python source-path test.
- **Would the parity tests or fuzzer catch it?** **No.**

Current source inspection is clean: the only unload call is `(self.options.unload_fn)(&target.instance)` at [auto_unload.rs:758](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/src/auto_unload.rs:758), and busy, status, and fresh-route checks are injected probes. This finding is about preventing a future invisible safety regression.

### 7. Medium — the production-target macOS file and lock behavior is absent from CI

- **Python functions:** `_take_lock`, `_open_journal`, `_compact`
- **Rust functions:** `take_lock`, `open_journal`, `compact`
- **Concrete input:** Run the existing competing-owner, FIFO journal, hard-link, permission-repair, and compaction-collision cases on macOS—the host for this Mac LM Studio auto-unloader.
- **Expected:** CI should execute the Rust/Python auto-unload parity suite on macOS so `O_NOFOLLOW`, nonblocking FIFO opens, permission modes, and `File::try_lock` are checked on the production OS.
- **Actual:** The `agiw-orchestrator-mcp` format, clippy, and test job runs on `ubuntu-latest` at [rust-orchestrator-mcp.yml:25](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/.github/workflows/rust-orchestrator-mcp.yml:25). The macOS job at [rust-orchestrator-mcp.yml:45](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/.github/workflows/rust-orchestrator-mcp.yml:45) tests only `agiw-posix-sys`, not `agiw-orchestrator-mcp`.
- **Would the current parity tests or fuzzer catch a macOS-only difference?** **No.** They are useful differential tests on the OS where they run, but the workflow provides no target-OS result for this module.

## Areas checked with no finding

- **Unload decisions and thresholds for finite clocks: no finding.** Startup/new-instance grace, normal versus tight thresholds, the inclusive 60-second tight hold, `min(tight, normal)`, the embedding exception, stale/unknown activity resets, TTL-increase evidence, at-most-one unload per tick, most-idle selection, model-key cooldown, hourly budgeting, and pending-result blocking match.
- **Idle clocks and boundaries for ordinary finite values: no finding.** Both use monotonic time for idle tracking, hold duration, observation gaps, cooldown, the hourly window, and outcome timeout; wall time is used for feed freshness, journal timestamps, and displayed age. Exactly 10 seconds preserves observation continuity; greater than 10 resets it. Exactly 60 seconds satisfies the tight hold; pending status becomes unconfirmed only after more than 60 seconds.
- **Strict JSON ordinary hooks: no finding.** Decoded-equivalent duplicate keys, nested duplicates, `NaN`, `Infinity`, `-Infinity`, suffix forms such as `NaNextra`, invalid UTF-8, the integer-digit limit, and numeric overflow such as `1e400` are covered and compare correctly. The lone-surrogate case in finding 2 is the exception.
- **Non-racing state files: no finding.** Missing/default configuration, exact types and ranges, mode and UID checks, final-component no-follow opens, FIFO nonblocking behavior, journal/lock hard-link rejection, 0600 repair, write-and-fsync, retry with a leading newline, bounded compaction, 64 KiB tail seeding, cut-line handling, exact large timestamp comparisons, restart cooldown, and hourly-budget reconstruction match.
- **Current action injection: no finding.** The production Rust module has no `Command`, socket, network, signal, or direct model-server path. Unload, status, busy, and fresh-router behavior is injected.
- **Current test isolation: no finding.** Every mutable config, journal, lock, request, answer, and fixture path is under a randomly created temporary directory. The oracle receives temporary `cwd`, `HOME`, and `TMPDIR` at [auto_unload_parity.rs:69](/Users/Shared/agiw-rust-parallel-20261216/L7-auto-unload/rust/agiw-orchestrator-mcp/tests/auto_unload_parity.rs:69). The repository path is used read-only to import the canonical Python source. No test contacts LM Studio or a model server. The only spawned process is the Python oracle, and the timeout/cleanup path can signal only the `Child` it just started.
- **Port conventions: no finding, apart from finding 3’s refusal edge.** The new production module uses `std`, internal crate helpers, and the permitted `agiw-posix-sys` boundary; `unsafe_code` remains forbidden in the orchestrator crate. The port adds no FFI. The production auto-unload tree contains 72 Rust function items and 72 single comments citing their Python definition, with no other comments.

## Parity-test and fuzzer judgment

The directed differential tests are useful and fairly strong inside their chosen grammar. They exercise ordinary threshold boundaries, large TTLs, stale/future feed times, wall rollback, callback failures, pending outcomes, cooldown/hour boundaries, lock ownership, unsafe pre-planted node types, journal retry, compaction, restart seeding, duplicate keys, and non-finite JSON constants.

The randomized portion is a deterministic seeded case generator, not coverage-guided fuzzing. Increasing `AGIW_FUZZ_CASES` samples more combinations from the same bounded choices; it does not introduce arbitrary raw bytes, arbitrary escaped keys, independent clock outputs, clock recovery after `NaN`, path values, concurrent calls, concurrent inode replacement, or operating-system variation. Consequently, it cannot catch findings 1–3 or 5–7 regardless of case count.

## Checks actually run

- `cargo fmt --check`: **PASS**
- `git diff --check HEAD`: **PASS**
- Existing compiled parity test binary with `--list`: **PASS**, listing three tests; this did not execute them.
- Pinned CPython 3.13.18 read-only probes: **PASS**, confirming distinct lone-surrogate keys, `ValueError` for NUL paths, and Python’s `NaN` tight-hold comparison behavior.
- Full Rust/Python parity suite: **NOT_RUN**. It requires creating and mutating temporary fixture directories, which this review environment forbids. I therefore do not claim a parity-suite pass.
- Files changed by this review: **none**.