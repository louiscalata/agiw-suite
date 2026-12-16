## Review result

I found one high-severity behavior defect, four medium-severity behavior or safety-coverage defects, and six low-severity edge-case, test-coverage, or isolation defects.

Scope note: Findings 1–2 concern the separate untracked `inference_collect` port that is also exported by the current [lib.rs](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/lib.rs:17). `model_control` does not call it, so these are inventory-merging defects in the current checkout rather than defects in `model_control.rs` itself. I included them because the request covered all new Rust files and inventory merging.

## Numbered findings

1. **High — the default Rust inventory collector cannot process an enabled registry**

   **Python function:** `inference_collect.collect_map` at [inference_collect.py:782](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/inference_collect.py:782).

   **Rust functions:** `inference_collect::Collector::new` and `inference_collect::collect_map` at [inference_collect.rs:1181](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect.rs:1181) and [inference_collect.rs:1194](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect.rs:1194).

   **Concrete input:** Call the default collector for `host="mac"` with mocked endpoint reads, a supplied LM Studio node, no explicit `remote_probes`/Rust `RemoteMachines` provider, and a valid registry configuration such as:

   ```json
   {
     "schemaVersion": 1,
     "machines": [{
       "id": "fixture",
       "label": "Remote",
       "replaces": "legacy-pc",
       "lanes": [{
         "id": "foo",
         "label": "Foo",
         "localPort": 19197
       }]
     }]
   }
   ```

   **Expected:** With `remote_probes=None`, Python automatically calls `remote_machines.background_snapshot(remote_config, now=now)` and continues with the returned registry observations.

   **Actual:** `Collector::new` sets `remote: None`. For a valid non-error registry configuration, Rust requires that missing provider and returns `VALUEERROR: registry provider required` at [inference_collect.rs:1221](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect.rs:1221). The natural/default Rust construction is therefore unusable for this ordinary Python path.

   **Would parity tests catch it?** No. The adapter unconditionally assigns `collector.remote = Some(&remote)` before every `collect_map` and `attach` call at [inference_collect_parity.rs:562](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/inference_collect_parity.rs:562), permanently masking the missing default.

2. **Medium — malformed registry freshness is turned into fabricated six-second freshness**

   **Python function:** `remote_machines.project_snapshot`, called by `inference_collect.attach`, at [remote_machines.py:503](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/remote_machines.py:503) and [inference_collect.py:883](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/inference_collect.py:883).

   **Rust functions:** `inference_collect::project_snapshot` and `inference_collect::attach` at [inference_collect.rs:1086](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect.rs:1086) and [inference_collect.rs:1325](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect.rs:1325).

   **Concrete input:** A registry root in `snapshot["inference"]["nodes"]` containing:

   ```json
   {
     "id": "registry:fixture",
     "machine": "registry:fixture",
     "role": "machine",
     "label": "Remote",
     "observationSource": "registry",
     "probeIntervalSeconds": null
   }
   ```

   **Expected:** Python sees that `probeIntervalSeconds` is present with value `None`, then `2 * interval` raises `TypeError` at [remote_machines.py:536](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/remote_machines.py:536). Projection occurs after `attach`’s collector exception handler, so this exception propagates rather than manufacturing freshness.

   **Actual:** Rust treats a present non-number exactly like an omitted value, substitutes `3.0`, and emits `"freshForSeconds": 6.0` at [inference_collect.rs:1112](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect.rs:1112). That converts malformed or unknown freshness evidence into valid-looking evidence.

   **Would parity tests catch it?** No. The registry result fixture omits the field rather than setting it to `null`, and the randomized cases mutate endpoint responses, not registry roots or projected machine rows.

3. **Medium — oversized journal times return `JOURNALERROR` instead of the Python `OVERFLOWERROR`/panic path**

   **Python functions:** `durable_model_journal._finite_time` and `_validate` at [durable_model_journal.py:34](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/durable_model_journal.py:34).

   **Rust functions:** `model_control::journal::finite_time` and `validate` at [journal.rs:55](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/model_control/journal.rs:55).

   **Concrete input:** An otherwise valid pending journal whose `startedAt` and `updatedAt` are both the literal integer `10**309`—a `1` followed by 309 zeroes, not exponent notation.

   **Expected:** Python accepts the JSON integer, but `math.isfinite(value)` attempts to convert it to a float and raises `OverflowError: int too large to convert to float`. `DurableModelJournal.read()` does not catch that exception, and `ModelControl.__init__` catches only `JournalError`, so startup propagates the unexpected `OverflowError`. Under the stated Rust convention, this unexpected Python path should panic.

   **Actual:** Rust parses the integer through `f64`, obtains positive infinity, lets `finite_time` return false, and returns `JOURNALERROR: Invalid journal time.` `ModelControl::new` then catches that journal error and returns a blocked controller at [model_control.rs:346](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/model_control.rs:346), rather than panicking.

   **Would parity tests catch it?** No. The fixed journal cases cover generation bounds and a comparison around `2**53`, not a time greater than `f64::MAX`. The mutation loop changes no more than four characters in a small valid record, so it cannot synthesize a 310-digit timestamp.

4. **Medium — the Rust parity suite does not exercise the process-ownership topology that makes negative-PID signaling safe**

   **Python function:** `model_control._run_cli`.

   **Rust functions:** `model_control::cli::run_cli` and `Leader::{collect,reap,cleanup}` at [cli.rs:123](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/model_control/cli.rs:123).

   **Concrete input:** A temporary fake `lms` executable that spawns a sleeping descendant inheriting stdout/stderr, records both PIDs, and immediately exits. Cancel while the descendant still holds the output pipe and the leader is an unreaped zombie.

   **Expected:** The leader must remain unreaped until the inherited pipe reaches EOF or cleanup begins. Its zombie continues reserving the PID/PGID, so cancellation can safely signal only the process group created by this invocation. Python explicitly tests this at [test_model_control_ownership.py:416](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/test_model_control_ownership.py:416).

   **Actual:** The current Rust source appears to preserve the correct ordering, so I did not establish a current behavior difference. The test defect is that every long-lived Rust mock uses `exec /bin/sleep`, leaving the original leader alive; for example [model_control_parity.rs:329](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/model_control_parity.rs:329). It never exercises leader-exited/descendant-holds-pipe behavior.

   **Would parity tests catch it?** No. A future change that reaped the leader before signaling—making a later negative-PID signal unsafe after PGID reuse—could pass all current Rust parity cases.

5. **Medium — shared-journal parity omits the cross-controller and write-fault invariants**

   **Python functions:** `DurableModelJournal.begin`, `DurableModelJournal._write_locked`, and `ModelControl.request`.

   **Rust functions:** `DurableModelJournal::begin`, `DurableModelJournal::write_locked`, and `ModelControl::request`.

   **Concrete input:** Provision one ready journal, construct two controllers over the same path, block the first controller’s runner after its durable admission, and issue a second unload request through the other controller. A second concrete fault input is a zero-progress temporary-file write during `begin`.

   **Expected:** Only the first controller may dispatch; the second must be refused while the first exact operation remains pending. A zero-progress write must leave the ready journal intact and remove the temporary file. Python covers these invariants at [test_durable_model_journal.py:333](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/test_durable_model_journal.py:333) and [test_durable_model_journal.py:367](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/test_durable_model_journal.py:367).

   **Actual:** The Rust implementation uses a stable lock file and `write_all`, and it appears intended to meet these requirements, but its journal parity sequence is single-threaded and sequential at [journal.rs:65](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/model_control/journal.rs:65). There is no two-controller admission test and no injected short/zero write, rename failure, file-fsync failure, directory-fsync failure, or cleanup failure.

   **Would parity tests catch it?** No. The differential protocol serializes each operation and cannot expose a broken lock or an interleaving between two controllers. The current implementation may be correct, but the parity result cannot establish that safety property.

6. **Low — a truthy sequence memory configuration accepted by Python is refused by Rust**

   **Python functions:** `model_control._memory_gate` and `mem_guard_policy._cfg` at [model_control.py:168](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/model_control.py:168) and [mem_guard_policy.py:133](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/mem_guard_policy.py:133).

   **Rust functions:** `model_control::inventory::memory_gate` and `mem_guard_policy::admit` at [inventory.rs:302](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/model_control/inventory.rs:302) and [mem_guard_policy.rs:479](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/mem_guard_policy.rs:479).

   **Concrete input:**

   ```text
   row = {"id":"Publisher/model","name":"Model","sizeBytes":1}
   memory = {"ramBytes":64*GiB,"availablePercent":60,"pressure":1}
   config() = [["floor_gib",0.0],["floor_fraction",0.0]]
   ```

   **Expected:** Despite the callback’s `dict` annotation, Python’s runtime accepts this truthy list of key/value pairs because `dict.update(cfg)` accepts such sequences. The resulting decision admits the load. I confirmed this with a no-bytecode Python probe.

   **Actual:** Rust receives a truthy `Value::Array`. `mem_guard_policy::admit` treats any truthy non-object override as an internal failure, fail-closes heavy work, and `_memory_gate` returns a 409 refusal.

   **Would parity tests catch it?** No. The configuration cases at [inventory.rs:288](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/model_control/inventory.rs:288) use only objects or `None`; the randomized loop likewise creates only object overrides.

7. **Low — lone-surrogate normalization changes the journal refusal message**

   **Python functions:** `durable_model_journal._unique_pairs` and `_validate` at [durable_model_journal.py:38](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/durable_model_journal.py:38).

   **Rust functions:** `json::Scanner::unicode_escape` and `DurableModelJournal::read_locked` at [json.rs:338](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/json.rs:338) and [journal.rs:210](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/model_control/journal.rs:210).

   **Concrete input:**

   ```json
   {"\ud800":1,"\ufffd":2}
   ```

   **Expected:** CPython preserves the lone surrogate and U+FFFD as distinct string keys. Duplicate-key validation succeeds, then envelope validation returns `JOURNALERROR: Invalid journal envelope.`

   **Actual:** Rust cannot represent a lone surrogate as `char` and maps it to U+FFFD. The two keys then collide, producing `JOURNALERROR: Duplicate journal key.` Both sides fail closed with the same exception class, but the exact behavior and message differ.

   **Would parity tests catch it?** No. The token corpus includes a valid surrogate pair, not a lone surrogate or a lone-surrogate/U+FFFD collision.

8. **Low — the Rust action-guard abstraction cannot reproduce exception suppression**

   **Python function:** `ModelControl._work` at [model_control.py:758](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/model_control.py:758).

   **Rust function:** `ModelControl::work` and the `ActionGuard`/`GuardExit` types at [model_control.rs:137](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/model_control.rs:137) and [model_control.rs:725](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/model_control.rs:725).

   **Concrete input:** A valid unload request, an injected runner that raises `ControlError(502, "bad output")`, and this guard:

   ```python
   @contextmanager
   def guard():
       try:
           yield
       except ControlError:
           pass
   ```

   **Expected:** Python’s context manager suppresses the runner exception. Execution then reaches final publication with `result` unassigned, raises `UnboundLocalError`, and kills the worker while retained status remains `"running"`. Under the supplied convention, Rust should panic on that unexpected path.

   **Actual:** Rust stores the `run_and_verify` error before invoking an error-blind exit closure. An `Ok(())` exit cannot suppress it, so Rust publishes a normal failed/unconfirmed result rather than panicking.

   **Would parity tests catch it?** No. The guard fixture covers normal exit, entry refusal, cancellation, and late cancellation at [model_control_parity.rs:410](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/model_control_parity.rs:410). Its Rust type cannot express a Python `__exit__` that observes and suppresses the body exception. The production router guard does not suppress exceptions, which limits this finding’s present impact.

9. **Low — a double fault during journal temporary-file cleanup returns the wrong class**

   **Python function:** `DurableModelJournal._write_locked` at [durable_model_journal.py:171](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/durable_model_journal.py:171).

   **Rust function:** `DurableModelJournal::write_locked` at [journal.rs:243](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/model_control/journal.rs:243).

   **Concrete input:** During a valid `begin`, make the temporary-file write return zero or fail, and then make deletion of that temporary file fail with `PermissionError`.

   **Expected:** Python first constructs a `JournalError`, but the `PermissionError` raised by `temp.unlink()` in the `finally` block at [durable_model_journal.py:204](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/durable_model_journal.py:204) replaces it. The final Python class is therefore unexpected `PermissionError`, which should correspond to a Rust panic under the stated convention.

   **Actual:** Rust explicitly ignores every `remove_file` error with `let _ = ...` at [journal.rs:274](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/model_control/journal.rs:274) and returns the original `JOURNALERROR`.

   **Would parity tests catch it?** No. Neither the differential journal sequence nor its mutation loop can inject both a write failure and a cleanup failure.

10. **Low — the randomized controller “fuzzer” excludes every durable, recovery, and real-CLI mode**

   **Python functions:** `ModelControl.request`, `ModelControl._work`, `ModelControl.reconcile`, and `_run_cli`.

   **Rust functions:** `ModelControl::{request,work,reconcile}` and `run_cli`.

   **Concrete input:** A `mode="durable"`, `mode="recovery_pending"`, or `mode="cli_cancel"` controller case combined with a generated model ID and randomized speculative configuration.

   **Expected:** If this is intended to be a behavioral fuzzer, it should be capable of combining randomized identifiers/configuration with the stateful journal, recovery, and process modes.

   **Actual:** All modes receive one fixed fixture per action, but the randomized loop chooses only `modes[..16]`, ending at `"invalid"`, at [model_control_parity.rs:551](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/model_control_parity.rs:551) and [model_control_parity.rs:602](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/model_control_parity.rs:602). Durable, recovery, and CLI modes can never be randomized. The separate `run_cli` corpus is also fixed and compares returned success/error data, not every `Operation` cleanup flag for overflow and timeout cases.

   **Would parity tests catch it?** Only when a difference happens to appear in the fixed fixture. They cannot find interactions unique to generated IDs/configuration and the excluded stateful modes. This is a deterministic randomized differential generator, not a coverage-guided fuzzer.

11. **Low — the literal “no non-temp path” condition is not met by the process tests**

   **Python function:** `_run_cli`.

   **Rust function:** `run_cli` and its parity fixture.

   **Concrete input:** The Rust `cli_cancel` fixture executes `exec /bin/sleep 8` at [model_control_parity.rs:329](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/model_control_parity.rs:329). The Python ownership test invokes `/bin/ps` at [test_model_control_ownership.py:442](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/test_model_control_ownership.py:442). The oracles also execute the installed Python interpreter and read source from the checkout.

   **Expected:** If “use a non-temp path” is literal, all test executables and inputs would need to be temporary or mocked.

   **Actual:** All mutable data and fake model-control executables are temporary, but the tests read or execute those non-temp system/source paths. They do not modify them.

   **Would parity tests catch it?** No; those paths are test infrastructure. If the requirement meant only “do not write state outside a temporary directory,” there is no finding: all observed writes, links, chmods, renames, receipts, homes, journals, and fake `lms` executables are under `mkdtemp` or `TemporaryDirectory`.

## Areas checked with no finding

- **Load and unload command construction — no finding.** Python and Rust both construct `lms load <model-id> --yes` and `lms unload <model-id>`, preserving the model ID as one argument.

- **CLI discovery and capability — no finding.** Both require `.lmstudio`, `bin`, and `lms` to be owned by the current user and not group/other writable. Both reject symlinks, non-regular executables, non-executable files, and hard-linked executables.

- **CLI output and exit handling — no finding for the implemented paths.** Stdout and stderr are merged, output is bounded at 64 KiB, diagnostic text cleaning matches, positive exit codes produce the same messages, signal termination is represented as a negative exit code, and load/unload timeouts match.

- **Current cancellation signal ownership — no finding.** Cancellation itself only sets a flag. The worker creates a new session, stores the PID from the child it started, sends `SIGKILL` to `-child_pid` only before reaping that leader, and does not issue another group signal after reap. I found no current test path that can signal a process it did not start. Finding 4 is about the missing regression test for this invariant.

- **Core model-control inventory logic — no finding.** `_target`, `_source_live`, `load_need_bytes`, `_exact_loaded_instance`, `_observed`, and `_positive_settlement` matched for the inspected freshness, duplicate-row, source-state, identity, and unload-instance-list cases.

- **Normal journal behavior — no finding apart from Findings 3, 7, and 9.** Envelope validation, generation checks, begin/finish/confirm transactions, exact operation identity, private-file checks, link checks, stable lock identity, atomic replacement, file synchronization, and directory synchronization align in ordinary operation.

- **Argparse errors and program exit codes — no finding because there is no such parity surface.** Neither `model_control.py` nor `inference_collect.py` defines a `main`, imports `argparse`, or raises `SystemExit`. The uncommitted Rust ports are library modules and do not alter the existing Rust parser or binary. The only relevant CLI exit status is the spawned LM Studio child’s status, covered above.

- **Other shared-file edits — no finding.** The `http_client`, `inference_stats`, `telemetry_inventory`, and `telemetry_live` changes are visibility or extraction changes for the new ports. The ordinary `mem_guard_policy` callback refactor preserves existing behavior. The JSON constant change correctly allows the journal to distinguish non-finite constants; the separate surrogate behavior is Finding 7.

- **Rust conventions — no finding.** The new model-control module uses `std` plus the local `agiw-posix-sys` crate, contains no direct `unsafe`, and routes process/session/signal FFI through that crate. The relevant FFI wrappers each contain one unsafe operation. The model-control source has one Python-`def` citation comment per function and no unrelated comments. Modeled refusal codes are produced by uppercasing the Python exception-class name.

- **Real model-server and protected-port safety — no finding.** Model-control tests install a fake `lms` under a temporary home. Inference transport tests inject an in-memory connector, and the Python oracle replaces `HTTPConnection.connect`; port-looking URLs are fixture data. The existing Python HTTP control test binds `127.0.0.1:0`, an ephemeral port, rather than a model or protected port.

## Parity-suite judgment and execution status

The differential machinery is useful for the cases it actually supplies: it compares exact serialized values, exception classes, messages, status values, journal contents, and output line counts against CPython. It can catch deterministic differences inside that generated JSON domain.

It cannot establish concurrency, process scheduling, process-group ownership after leader exit, uncommon filesystem failures, macOS end-to-end spawning, or broad interactions between randomized data and the durable/CLI modes. The inference random loop also does not mutate registry-root structure, which is why Findings 1–2 escape it.

The full suites were **NOT_RUN locally**. This checkout is read-only, while Cargo execution requires build artifacts, and the installed `python3` is 3.15.2 while the oracle hard-asserts Python 3.13.18 at [model_control_parity.rs:32](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/model_control_parity.rs:32). CI does install 3.13.18, but the full orchestrator/model-control suite runs only on Ubuntu; the macOS job tests only `agiw-posix-sys` at [rust-orchestrator-mcp.yml:45](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/.github/workflows/rust-orchestrator-mcp.yml:45). Consequently, the production macOS `start_new_session` path is not exercised end to end by model-control parity.

No files were changed.