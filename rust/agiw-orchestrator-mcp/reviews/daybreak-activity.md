# Review result

I found five behavior differences: one medium-severity evidence-validation issue and four low-severity parity/edge-case issues. I found no high-severity issue. The normal, valid-data paths for completion projection, receipt projection, history selection and bounds, ordering, timestamp parsing, and file-race defenses otherwise match the Python implementation.

The full Rust parity suite is **NOT_RUN**: the managed filesystem is read-only, while the suite and Cargo build create temporary files and build artifacts. I did run read-only CPython 3.13.18 probes for the reported exception and surrogate cases. No repository files were changed.

## Numbered findings

1. **Medium — lone-surrogate normalization can turn mismatched lifecycle evidence into a verified call**

   - **Python functions:** `_read_archive`, via `_json_object`; `_verified_stage_call`; `_project_archive`.
   - **Rust functions:** `read_archive`, via `json::unicode_escape`; `verified_stage_call`; `project_archive`.
   - **Concrete input:** Start with the otherwise-valid archive fixture and encode these two lifecycle values as literal JSON escapes:

     ```text
     result.stages.backend.stages.draft.result.receipts[0]
       .lifecycle.settled = "\uD800"

     result.stages.backend.roleEvidence.author
       .lifecycle.settled = "\uFFFD"
     ```

     All hashes, bindings, models, usage, elapsed time, and candidate fingerprints remain valid and equal.

   - **Expected:** CPython keeps a lone `\uD800` surrogate distinct from U+FFFD. The lifecycle dictionaries therefore differ, so `_verified_stage_call` returns `None` at [activity.py](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/activity.py:601). `_project_archive` falls back to `_role_identity_only`, projecting the author call with `state: "unknown"`, `elapsedMs: null`, and null token usage at [activity.py](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/activity.py:749).
   - **Actual:** The shared Rust JSON decoder converts an unpaired surrogate to U+FFFD at [json.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/src/json.rs:332). The two lifecycle values become equal, so `verified_stage_call` accepts the receipt at [projection.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/src/activity/projection.rs:164) and projects `state: "complete"`, `elapsedMs: 7`, and the measured usage. The general surrogate conversion is documented in [README.md](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/README.md:63), but its ability to strengthen evidence is consequential for this port.
   - **Would the parity tests catch it?** **No.** The projection fixtures use ordinary Rust strings and mutate lifecycle values to normal JSON values at [fixtures.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/tests/activity/fixtures.rs:342). Rust strings cannot represent a lone surrogate. The raw reader corpus at [readers.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/tests/activity/readers.rs:54) contains no unpaired surrogate escape, and the token-soup generator contains only a valid paired surrogate escape.
   - **Additional manifestation:** A raw object with distinct keys `{"\uD800":1,"\uFFFD":2}` succeeds in Python, but Rust normalizes both keys to U+FFFD and reports `VALUEERROR: duplicate key`.

2. **Low — non-object projection inputs return successful `null`/`false` instead of the exact Python exception**

   - **Python functions:** `_project_monitor_receipt`, `_project_archive`, `_completion_owner_bound`; the same pattern also affects direct calls to `_role_identity_only` and `_verified_stage_call`.
   - **Rust functions:** `project_monitor_receipt`, `project_archive`, `completion_owner_bound`, `role_identity_only`, `verified_stage_call`.
   - **Concrete inputs:**

     ```python
     _project_monitor_receipt(None, 0.0)
     _project_archive(None, 0.0)
     _completion_owner_bound(None, {}, "r", "x")
     ```

   - **Expected:** Each Python call raises:

     ```text
     ATTRIBUTEERROR
     'NoneType' object has no attribute 'get'
     ```

     The first dereferences are visible at [activity.py](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/activity.py:873), [activity.py](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/activity.py:705), and [activity.py](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/activity.py:675).
   - **Actual:** Rust’s tolerant field access and `Option` chains return `None` for the projectors and `false` for `completion_owner_bound`; for example, [projection.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/src/activity/projection.rs:621). The oracle adapter would encode these as successful `["ok", null]` or `["ok", false]`, rather than an uppercased Python exception class and exact message. This also violates the stated convention that an unexpected dynamic-shape failure must not silently become an ordinary projected value.
   - **Would the parity tests catch it?** **No.** Archive and receipt generation only mutates fields inside an object fixture at [fixtures.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/tests/activity/fixtures.rs:475); it never replaces the top-level value with `null`, a list, or another non-object. The dispatcher then treats Rust `None` as successful JSON `null` at [activity_parity.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/tests/activity_parity.rs:293).
   - **Reachability:** The production archive/receipt reader guarantees a top-level object, so this is direct-helper parity drift rather than a normal collector-path failure.

3. **Low — malformed history rows are silently accepted instead of raising `ATTRIBUTEERROR`**

   - **Python function:** `_bounded_history`; `_flagged` has the same underlying issue when called directly with `None`.
   - **Rust function:** `bounded_history`; likewise `flagged`.
   - **Concrete input:**

     ```python
     _bounded_history([None], 0)
     ```

   - **Expected:** Python reaches `row.get("source")` at [activity.py](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/activity.py:1091) and raises:

     ```text
     ATTRIBUTEERROR
     'NoneType' object has no attribute 'get'
     ```

   - **Actual:** Rust’s `field(Null, "source")` produces `Null`, which is hashable, so [bounded_history](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/src/activity/history.rs:91) succeeds with:

     ```text
     kept = []
     dropped = [null]
     ```

     In oracle form, that is a successful `["ok", [[], [null]]]`.
   - **Would the parity tests catch it?** **No.** The history generator always constructs object rows at [collection.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/tests/activity/collection.rs:72). It fuzzes fields such as `source` and `ageSeconds`, including an unhashable source case, but never replaces a complete row with `null` or another non-object.
   - **Reachability:** The collector supplies only internally projected objects, so this primarily affects direct helper parity and exception-contract coverage.

4. **Low — `_run_evidence` suppresses a nested Python `ATTRIBUTEERROR`**

   - **Python function:** `_run_evidence`.
   - **Rust function:** `run_evidence`.
   - **Concrete input:**

     ```json
     {
       "runId": "r",
       "calls": [
         {
           "usage": null
         }
       ]
     }
     ```

     Supply any valid 64-character lowercase hexadecimal digest, such as 64 `d` characters.

   - **Expected:** Python evaluates `call.get("usage", {}).get("totalTokens")` at [activity.py](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/activity.py:435). Because the explicitly present value is `None`, it raises:

     ```text
     ATTRIBUTEERROR
     'NoneType' object has no attribute 'get'
     ```

   - **Actual:** Rust’s nested tolerant lookup at [mod.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/src/activity/mod.rs:221) treats the missing `totalTokens` under `null` as `Null`. It successfully returns the row with `reportedCallCount: 1` and `measuredCallCount: 0`.
   - **Would the parity tests catch it?** **No.** Every generated call in `run_row` has a usage object at [evidence.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/tests/activity/evidence.rs:60). The fuzzer varies token values and call counts but not the structural type of `usage`.
   - **Reachability:** Current archive, receipt, and active projections construct their own well-shaped calls, so this is another direct-helper exception-contract difference.

5. **Low — the default clock panics before the Unix epoch, while Python returns a negative timestamp**

   - **Python function:** `collect_activity`.
   - **Rust function:** `collect_activity`.
   - **Concrete input:** Call with `now=None` while the system clock reports one second before the Unix epoch.
   - **Expected:** Python uses `time.time()` at [activity.py](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/activity.py:1266), so collection proceeds with `sampledAt: -1.0`.
   - **Actual:** Rust calls `SystemTime::now().duration_since(UNIX_EPOCH).expect("epoch")` at [history.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/src/activity/history.rs:358), so it panics instead of returning a sample. Supplying `Some(-1.0)` explicitly does not have this problem.
   - **Would the parity tests catch it?** **No under ordinary execution.** The only `now=None` case first obtains the Rust result, then injects that already-produced `sampledAt` into Python at [collection.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/tests/activity/collection.rs:449). The harness cannot synthesize a pre-epoch `SystemTime`.

## Parity tests and fuzzer judgment

The oracle is strong inside its generated domain:

- It runs the named Python function, captures an expected refusal as the uppercased exception class plus exact `str(exc)`, and compares exact compact JSON at [activity_parity.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/tests/activity_parity.rs:45) and [activity_parity.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/tests/activity_parity.rs:136).
- A Rust `ActivityError` is compared by exact code and message. A Rust panic fails the test rather than being converted into a passing refusal.
- Valid completion tuples, owner bindings, projected receipts, timestamps, active records, history selection, and bounds receive exact differential comparisons.
- The drop-time count assertion checks that every named helper receives its configured fixed plus generated case count.

Its limitations are material:

- The “fuzzer” is deterministic structured sampling controlled by `AGIW_FUZZ_SEED` and `AGIW_FUZZ_CASES`, not coverage-guided fuzzing and not a raw-byte mutator.
- It cannot generate a lone surrogate in a Rust `String`, so finding 1 is outside its value domain.
- Its projection mutations preserve a valid top-level object and generally mutate one field at a time, which misses findings 2–4 and multi-field consistency collisions.
- File tests are single-threaded. They do not exercise replacement, unlink, rewrite, or identity changes between `lstat`, `open`, reads, and the final identity check. I found no concrete Rust/Python race difference, but those branches are not dynamically verified.
- The oracle captures Python stdout and stderr, but constructs the Rust side as though both streams were always empty at [activity_parity.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/tests/activity_parity.rs:150). A future `println!` or `eprintln!` in a Rust activity function could therefore pass parity even when Python stays silent. There is no such print in the current activity source.

## Test-safety audit

No safety finding in the activity parity suite:

- `Oracle::new` creates a private temporary home, then uses it as the Python child’s `HOME`, `TMPDIR`, and working directory at [activity_parity.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/tests/activity_parity.rs:98).
- All mutable router, receipt, active, archive, stderr, hard-link, and symlink fixtures are descendants of that temporary home. The checkout is used only as a read-only Python import path.
- The only child process is the `python3` oracle spawned by the test. `ChildGuard` kills and waits on that owned `std::process::Child` at [process.rs](/Users/Shared/agiw-rust-parallel-20261216/L6-activity/rust/agiw-orchestrator-mcp/src/process.rs:10); there is no arbitrary-PID signaling path.
- I found no socket, HTTP, model-client, or model-server call in the activity harness. `telemetry.last_router_observation` is replaced with the supplied fixture before Python calls the live functions.
- Therefore, no activity test can signal a process it did not start, contact a real model server, or mutate a non-temporary fixture path.

## Areas checked with no finding

- **Evidence validation:** Apart from finding 1 and malformed direct inputs, attempt IDs, digest/parent/attempt conflict detection, role identity, role receipt hashes, usage totals, lifecycle equality, intake binding, and active-observation input binding match.
- **Completion projection:** Exact field set, integer type restrictions, 0–64 criterion bounds, verdict derivation, sorted unique indices, fingerprints, progress/stop-reason rules, dispatch refusal, and completed-owner binding match.
- **Receipt projection:** The eight-call cap, author/reviewer call IDs, other-role allowlist, reported/requested model handling, usage completeness, owner status, review fields, and conflicting container binding behavior match.
- **History selection and bounds:** Source-newest pinning, the four-flag limit, half-room reservation, stable age order, dropped-row accounting, `cut_mtime`, scan/read failure floors, duplicate-attempt merge, and active-history exclusion match for valid projected rows.
- **Ordering:** Per-run/history path ordering, stable equal-time ordering across receipts and archives, live-before-unknown active ordering, and trace-key order match.
- **File reads and races:** Active reads have matching no-follow opens, same-UID/private-mode checks, link-count handling, device/inode comparison, bounded reads, post-read size/mtime/ctime identity checks, removal classification, and three 20 ms retries. Archive reads intentionally lack a post-read identity check in both implementations.
- **Symlink enumeration:** No finding. Rust’s `DirEntry::metadata()` does not traverse symlinks and is equivalent to `symlink_metadata` on Unix, so `history_files` agrees with Python’s `follow_symlinks=False` checks. [Official Rust `DirEntry::metadata` documentation](https://doc.rust-lang.org/std/fs/struct.DirEntry.html#method.metadata).
- **Timestamp and age handling:** For the pinned CPython 3.13.18 target, finite-number restrictions, two-second future tolerance, nonnegative clamping, tie-to-even millisecond rounding, timezone-aware receipt requirements, basic/week dates, fractional components, offsets, invalid dates, and stable missing-date ordering match, other than the pre-epoch default-clock edge.
- **Covered exception messages:** Absent paths, embedded NULs, directories, file symlinks, unsafe modes, hard links, oversized files, invalid UTF-8, malformed JSON, duplicate keys, invalid numbers, and live-observation iteration/hash errors have matching class codes and messages in the reviewed implementations.
- **Rust conventions:** No finding. The crate remains standard-library-only apart from the permitted local `agiw-posix-sys` dependency; the activity files add no `unsafe` or direct FFI. `getuid` is called through the single-operation wrapper in `agiw-posix-sys`. A mechanical check found 125 function declarations and 125 adjacent Python-`def` citation comments across the new activity implementation and tests, with no additional comments.
- **Tracked support changes:** The four tracked edits only expose existing helpers as `pub(crate)` and add `pub mod activity`; I found no behavioral change in them.

Verification status: the complete Rust parity suite is **NOT_RUN** because its build and fixtures require writes that the current managed filesystem forbids. Read-only CPython 3.13.18 probes confirmed the exact `ATTRIBUTEERROR` messages in findings 2–4 and the distinct-surrogate rejection behavior in finding 1. No file, process, server, branch, or remote state was changed.