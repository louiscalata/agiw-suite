Review result: I found **7 behavioral differences** and **4 material test-harness weaknesses**. None rises to high severity, but the folded-header, Veritas-type, Unicode-surrogate, and live-timeout gaps should be addressed before treating the port as behaviorally equivalent.

No code was written or changed.

## Numbered findings

1. **Medium — folded `Transfer-Encoding` is not recognized in non-strict mode**

   - **Python function:** `loopback_get`
   - **Rust function:** `transport::read_body`, using `http_client::header_source_parse`
   - **Concrete input:**

     ```text
     HTTP/1.1 200 OK\r\n
     Transfer-Encoding:\r\n
      chunked\r\n
     \r\n
     1\r\n
     x\r\n
     0\r\n
     \r\n
     ```

     with `strict=False` and `limit=20`.

   - **Expected Python:** CPython’s HTTP header handling recognizes the folded value as `chunked`, decodes the chunks, and returns status `200` with body `"x"`.
   - **Actual Rust:** `header_source_parse` preserves the leading `"\r\n "` in the continuation value. The non-strict branch compares the unstripped value directly against `"chunked"`, fails to recognize chunked framing, and returns the raw framing bytes as the body:

     ```text
     1\r\nx\r\n0\r\n\r\n
     ```

     With a peer that keeps the connection open, the same mistake can instead turn into a timeout because Rust attempts a close-delimited read.
   - **Would parity tests catch it?** **No.** The generated header vocabulary contains only single-line headers. Its byte mutation can corrupt a line but does not construct a valid folded continuation header.
   - **Evidence:** [Python `loopback_get`](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/inference_collect.py:165), [Rust `read_body`](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect/transport.rs:238), [shared header parser](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/http_client.rs:153), [transport corpus](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/inference_collect/transport.rs:282)

2. **Medium — a non-string Veritas URL is silently converted to “not configured”**

   - **Python function:** `collect_map` → `_read_veritas`
   - **Rust function:** `collect_map` → `read_veritas`
   - **Concrete input:**

     ```python
     collect_map(
         "mac",
         {
             "targets": [],
             "veritas_url": 1,
             # otherwise valid options and injected LM Studio data
         },
     )
     ```

   - **Expected Python:** `_read_veritas` eventually passes integer `1` to `urlsplit`, raising:

     ```text
     ATTRIBUTEERROR: 'int' object has no attribute 'decode'
     ```

   - **Actual Rust:** `text(field(options, "veritas_url")).unwrap_or_default()` converts the invalid integer into `""`. `read_veritas` then returns a normal node with `health="not_measured"` and `reason="not_configured"`.
   - **Convention impact:** This is neither the uppercase Python exception nor a panic. It silently converts an unexpected input type into a successful collection result.
   - **Would parity tests catch it?** **No.** Collection cases always supply a string URL, and the direct Veritas-reader URL corpus contains only strings.
   - **Evidence:** [Python `_read_veritas`](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/inference_collect.py:674), [Rust option conversion](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect.rs:1244), [collection fixture](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/inference_collect_parity.rs:868)

3. **Medium — lone JSON surrogate escapes silently change model identity**

   - **Python function:** `parse_props`; the same decoder path affects `parse_router_models`, `_lmstudio_loaded`, and `_read_veritas`
   - **Rust function:** `parse_props` through `json::Scanner::unicode_escape`
   - **Concrete input:**

     ```python
     parse_props(r'{"model_alias":"\ud800"}')
     ```

   - **Expected Python:** Python’s JSON decoder preserves a one-code-point string containing lone surrogate U+D800. The result is logically:

     ```python
     {"model": "\ud800", "context": None}
     ```

   - **Actual Rust:** `char::from_u32(0xD800)` fails because a Rust `char` cannot represent surrogate code points. The shared decoder substitutes U+FFFD, so the model identifier becomes `"�"`.
   - **Convention impact:** If the Rust representation cannot preserve the Python result, this should be an explicit refusal or panic under the stated policy, not silent replacement.
   - **Would parity tests catch it?** **No.** Rust `String` values and the current generated string corpus cannot contain surrogate scalar values. The explicit malformed corpus only covers `{`, a 4,301-digit integer, `null`, and `[]`; it does not include an escaped surrogate in the JSON source.
   - **Evidence:** [shared Unicode decoder](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/json.rs:337), [Rust `parse_props`](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect.rs:321), [malformed corpus](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/inference_collect_parity.rs:416)

4. **Medium — the production socket and total-deadline implementation is not exercised**

   - **Python function:** `loopback_get`; transitively `collect_map`
   - **Rust function:** production `transport::loopback_get`, `TimedStream::read`, and `TimedStream::write`; transitively `collect_map`
   - **Concrete input:** An owned fixture bound to `127.0.0.1:0` accepts a connection, sends:

     ```text
     HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{
     ```

     and then stalls for longer than a `0.4` second timeout.

   - **Expected Python:** The total timer expires, closes the request, and produces `PROBEERROR` with message `"timeout"`. Collection should also preserve its shared remaining-time budget across sequential probes.
   - **Actual/observed Rust test behavior:** **NOT_RUN.** The tests call `loopback_get_with` using an in-memory `Read + Write` object and a canned clock. They never call the production `loopback_get`, never instantiate `TcpStream` or `TimedStream`, and cannot demonstrate that partial reads, kernel timeout rounding, multiple reads, writes, or the collection-wide deadline behave like Python.
   - **Would parity tests catch a production deadline regression?** **No.** A defect confined to `TimedStream` or `TcpStream::connect_timeout` is outside the exercised path.
   - **Evidence:** [synthetic connector](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/inference_collect/transport.rs:93), [production `TimedStream`](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect/transport.rs:405), [production `loopback_get`](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect/transport.rs:441)

5. **Medium — Python-only oracle changes do not trigger the Rust parity workflow**

   - **Python function:** Any ported function; a concrete example is `parse_metrics`
   - **Rust function:** Corresponding Rust `parse_metrics`
   - **Concrete input:** Suppose a Python-only change alters the interpretation of:

     ```text
     llamacpp:requests_deferred 8
     ```

     without modifying anything under `rust/`.

   - **Expected:** Because `inference_collect.py` is the parity oracle, a change to it or one of its directly used Python modules should run the Rust parity suite and expose any stale Rust behavior.
   - **Actual:** The workflow path filter includes the Rust crates, `agiw/orchestrator_mcp.py`, `agiw/free_pool_lane.py`, and `mem_guard*.py`, but omits `inference_collect.py`, `inference_stats.py`, and other Python modules used by this port such as `remote_machines.py`. A Python-only semantic change can therefore merge without running this parity suite.
   - **Would the parity test catch it?** **Only if manually invoked or triggered by another included file.** CI itself will skip the job for the concrete Python-only change.
   - **Evidence:** [workflow path filters](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/.github/workflows/rust-orchestrator-mcp.yml:3), [Cargo test step](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/.github/workflows/rust-orchestrator-mcp.yml:42)

6. **Medium — request-order differences are normalized away**

   - **Python function:** `_read_llama`
   - **Rust function:** `read_llama`
   - **Concrete mutation:** Swap the relative order of the `/metrics` and `/slots` fetches. Use a fetch callback whose first call times out but whose later replies are valid.
   - **Expected:** Because probes consume a shared deadline and fetch callbacks can be stateful, parity should compare the actual ordered call sequence and detect the changed output.
   - **Actual:** The Python and Rust call lists are sorted before comparison, while fixture replies are selected only by URL path. A reordered implementation therefore receives the same static replies and presents the same sorted request multiset.
   - **Current behavior:** The implementations currently use the same order; this is a test weakness rather than a presently observed output difference.
   - **Would parity tests catch it?** **No.** They preserve multiplicity, so an extra duplicate request would be caught, but pure reordering is deliberately hidden.
   - **Evidence:** [Python oracle recording](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/inference_collect_parity.rs:86), [Rust-side sorting](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/inference_collect_parity.rs:199), [Python `_read_llama`](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/inference_collect.py:447), [Rust `read_llama`](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect.rs:548)

7. **Low — `_speed` turns Python type errors and Boolean arithmetic into `null`**

   - **Python function:** `_speed`
   - **Rust function:** `speed`
   - **Concrete input:**

     ```python
     prev = {"x": "a"}
     counters = {"x": "b"}
     elapsed = 1.0
     tokens = "x"
     seconds = "s"
     ```

   - **Expected Python:**

     ```text
     TYPEERROR: unsupported operand type(s) for -: 'str' and 'str'
     ```

   - **Actual Rust:** Its numeric extractor returns `None`, and `speed` returns JSON `null`.
   - **Additional concrete input:** `prev={"x": False}`, `counters={"x": True}`. Python treats `bool` as an integer and returns `1.0`; Rust rejects Booleans as numbers and returns `null`.
   - **Convention impact:** The string case is an unexpected Python exception, so the Rust side should panic under the stated convention rather than produce an ordinary unmeasured value.
   - **Would parity tests catch it?** **No.** The rate corpus supplies floating-point counters and occasional `null`, but not strings or Booleans.
   - **Severity rationale:** Production metric parsing normally produces numeric counters, limiting practical reachability.
   - **Evidence:** [Python `_speed`](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/inference_collect.py:103), [Rust `speed`](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect.rs:158), [rate corpus](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/inference_collect_parity.rs:446)

8. **Low — the extreme-timeout exception message is not exact**

   - **Python function:** `loopback_get`
   - **Rust function:** `loopback_get_with`, transitively production `loopback_get`
   - **Concrete input:**

     ```text
     timeout = 9223372036.854776
     ```

   - **Expected Python:**

     ```text
     OVERFLOWERROR: timestamp out of range for C PyTime_t
     ```

   - **Actual Rust:**

     ```text
     OVERFLOWERROR: timestamp out of range for platform time_t
     ```

   - **Would parity tests catch it?** **No.** All transport parity cases use `timeout=1.0`.
   - **Evidence:** [Rust overflow mapping](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect/transport.rs:373), [fixed test timeout](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/inference_collect/transport.rs:108)

9. **Low — `usize::MAX` changes close-delimited response-bound behavior**

   - **Python function:** `loopback_get`
   - **Rust function:** `transport::read_body`
   - **Concrete input on a 64-bit host:**

     ```text
     response = HTTP/1.1 200 OK\r\n\r\nx
     limit = 18446744073709551615
     strict = false
     ```

   - **Expected Python:** Python attempts `response.read(limit + 1)` and raises:

     ```text
     OVERFLOWERROR: cannot fit 'int' into an index-sized integer
     ```

   - **Actual Rust:** `limit.saturating_add(1)` remains `usize::MAX`; the close-delimited body is read and returned successfully as `"x"`.
   - **Would parity tests catch it?** **No.** Random transport limits are below `65` for chunk tests and below `12` for response tests.
   - **Severity rationale:** This input is artificial, but it is still an observable exception-class and response-bound difference.
   - **Evidence:** [Rust saturating bound](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect/transport.rs:287), [generated limits](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/inference_collect/transport.rs:194)

10. **Low — integer registry intervals become floating-point JSON values**

    - **Python function:** `remote_machines.project_snapshot`
    - **Rust function:** `project_snapshot`
    - **Concrete input:**

      ```json
      {"probeIntervalSeconds": 3}
      ```

    - **Expected Python:** `freshForSeconds` is the JSON integer `6`.
    - **Actual Rust:** The interval is converted through `f64`, producing JSON floating-point `6.0`.
    - **Reachability:** An exact integer interval is accepted by the Python `BackgroundProbes` validator.
    - **Would parity tests catch it?** **No.** The remote fixture omits `probeIntervalSeconds`, causing both implementations to use the floating-point default `3.0`. If the integer field were added, the exact JSON comparison should detect `6` versus `6.0`.
    - **Evidence:** [Python projection](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/remote_machines.py:534), [Rust projection](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/src/inference_collect.rs:1111), [remote fixture](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/inference_collect_parity.rs:879)

11. **Low — the local parity command resolves the wrong Python and fails before comparison**

    - **Python scope:** The complete `inference_collect.py` oracle
    - **Rust function:** Parity harness oracle-spawn path
    - **Concrete environment:** In this checkout’s current environment, generic `python3` resolves to `/opt/homebrew/bin/python3`, version `3.15.2`, while the required `3.13.18` interpreter is installed at `/Users/louiscalata/.local/bin/python3.13`.
    - **Expected:** The harness should invoke the intended interpreter or have a documented/automatic way to resolve it.
    - **Actual:** It invokes generic `python3` and immediately asserts that the interpreter is exactly `3.13.18`. A normal local invocation therefore aborts before any behavior comparison unless `PATH` is rewritten.
    - **Would parity tests catch differences in this state?** **No.** This fails closed rather than producing a false green. GitHub CI does install and place Python `3.13.18` on its path, so the problem is local execution rather than the configured CI job.
    - **Evidence:** [oracle startup](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/rust/agiw-orchestrator-mcp/tests/inference_collect_parity.rs:25), [CI Python setup](/Users/Shared/agiw-rust-parallel-20261216/L8-model-control/.github/workflows/rust-orchestrator-mcp.yml:33)

## Parity-suite and fuzzer judgment

The suite is a real differential test within its generated domain: it runs the Python oracle and Rust implementation and compares complete JSON results, uppercase exception outcomes, messages, and recorded calls. It can catch ordinary parsing, collection, and error-message drift covered by its hand-written generators.

It is not a coverage-guided fuzzer. It uses a deterministic XorShift generator, defaults to 128 cases, has no coverage feedback, shrinking, persisted regression corpus, or stateful/live transport generation. In particular, its current input domains exclude every concrete mismatch above:

- folded HTTP headers;
- real socket reads, writes, stalls, and total deadlines;
- escaped lone surrogates;
- non-string URL option values;
- string and Boolean counter arithmetic;
- integer registry intervals;
- extreme response limits and timeouts;
- ordered or call-sensitive fetch behavior.

The fuzzer is therefore useful against mutations inside the existing grammar, but it cannot establish broad Python equivalence.

## Areas checked with no finding

- **Ordinary HTTP confinement and refusal behavior — no finding.** Redirects are not followed, accepted URLs remain loopback-only, and the ordinary refused/reset/timeout mappings in the synthetic transport corpus agree with Python.

- **Ordinary response bounds and strict framing — no finding.** For covered sizes and single-line headers, strict `Content-Length`, strict chunk decoding, ambiguous framing, missing length, invalid length, oversize, incomplete body, and invalid UTF-8 results and messages agree.

- **Core inference-stat parsing — no finding beyond finding 7.** Valid scalar metrics, slots, props, router models, LM Studio rows, the 16-model cap, model-length selection, strict `is True` behavior, malformed-JSON handling, large-integer refusal, and model-mismatch behavior agree for the tested domains.

- **Tracked `http_client.rs` edits — no direct finding.** The outgoing edits expose `int_from_hex_bytes` and extract/expose `parse_status`; they do not themselves change the existing parsing logic. Finding 1 comes from the new transport reusing the existing continuation-header representation without applying Python-equivalent normalization in its non-strict branch.

- **Tracked `json.rs` finite-constant edits — no additional finding.** `PARSE_CONSTANT` is handled by the journal reader, and normal `loads` maps it to invalid as intended. Finding 3 concerns the pre-existing shared surrogate-replacement behavior now used by the port.

- **Tracked `telemetry_live.rs` and `telemetry_inventory.rs` edits — no finding.** The reviewed changes are visibility-only and do not change behavior.

- **Rust-standard-library and FFI boundary — no finding.** The orchestrator crate uses `std` plus the local `agiw-posix-sys` crate. No direct FFI or unsafe operation was added to the reviewed collector, model-control, or shared-file changes; the crate continues to forbid unsafe code.

- **Python-definition citation comments — no finding.** The newly added or changed port functions follow the one Python-definition citation convention, and I did not find extra explanatory comments in those functions.

- **Test network safety — no finding.** Inference collection replaces `loopback_get` with callbacks. Transport parity monkeypatches Python’s connection method and injects an in-memory Rust connector. Literal ports such as `1234` and `43210` are therefore never contacted. Other reviewed HTTP tests bind `127.0.0.1:0` and communicate only with the fixture listener they started.

- **Test process-signal safety — no finding.** The Python-oracle child guard can signal only the child it spawned. The model-control cancellation test starts its own fake CLI in a new session before targeting that process group. I found no test path capable of signaling an unrelated PID.

- **Test filesystem safety — no finding.** Oracle `HOME`, `TMPDIR`, and working directory are placed under a private temporary directory. Model-control and collection fixtures use temporary paths. I found no write to a fixed non-temporary path.

## Verification performed

- Read `git status`, `git diff HEAD`, the Python implementation, every new file under the relevant Rust source and test trees, and the shared-file diffs.
- `git diff --check HEAD`: **PASS**.
- Pinned CPython command:

  ```sh
  PYTHONDONTWRITEBYTECODE=1 /Users/louiscalata/.local/bin/python3.13 \
    -B -m unittest test_inference_collect.py -q
  ```

  Result: **14 tests passed**, no failures or skips reported.

- Direct CPython `3.13.18` probes confirmed the folded-header result, non-string Veritas exception, lone-surrogate preservation, `_speed` type behavior, and exact extreme-timeout message.
- Registry transport tests: **NOT_RUN** for behavioral purposes. The restricted review environment denied even an owned `127.0.0.1:0` bind, so those cases stopped with environment `PermissionError`s before exercising their assertions.
- Rust Cargo/parity suite: **NOT_RUN**. The review environment did not permit creation of a Cargo build/temporary output directory, and there was no prebuilt parity-test binary to execute.
- Hardware, real model-server, and protected-port testing: **NOT_RUN**, intentionally. Static inspection confirms the reviewed tests do not attempt those operations.