# Model fast check

The fast check screens daily model candidates on a fixed sample before spending
6–12+ hours on a full benchmark. The core remains offline; an explicit
[loopback HTTP adapter](eci-model-tuning.md#run-a-fast-check-against-an-existing-server)
can query an already running server. The examples are instructions for running
a check. A fast-check result alone cannot select a model for live routing.

The owner's division of responsibility is preserved: pre decides whether a
model fits the hardware and is worth checking; Nisi supplies the run-journal
reference; post decides whether the measurements are admissible. Here pre and
post are deterministic local functions. Optional advisory objects are data,
never requests to Jev or another model. The adapter requires an explicit endpoint,
model and local sample files; no lane is inferred or started here.

## Freeze one plan for every candidate

`eci_fast_check.make_plan` accepts benchmark descriptors containing `items`, an
optional `revision`, optional `chance`, optional `answer_options` and optional
`stratum_key`. `answer_options` is an integer of at least two for a choice
benchmark, or null for an unspecified answer space. It is inferred from supplied
choice lists, known ARC/Winogrande metadata, or at least two options for a nonzero
chance baseline. It is frozen in the plan; choice benchmarks cannot hide it with
null. A chance-zero benchmark with at least two possible answers must declare it.
Every item
has a unique string `id`. The adapter owns scoring; keep the reference `answer`,
question, choices and all scorer inputs in the item so the
content hash pins them too. Example input:

```json
{"arc":{"revision":null,"items":[
  {"id":"example-1","question":"Synthetic example","answer":"A","subject":"example"},
  {"id":"example-2","question":"Synthetic example","answer":"B","subject":"example"}
]}}
```

The default is 200 items per benchmark, capped at the available population.
The seed is SHA-256 of the benchmark ID and plan version. Item priorities are
SHA-256 of that seed and item ID, so selection is stable across input ordering,
Python versions and model identity. Use the same saved plan for all candidates.

Selection is simple random sampling without replacement from the whole
benchmark, represented by a deterministic SHA-256 priority order. Subject strata
are detected first, then task strata; an explicit `stratum_key` overrides detection.
Missing labels form a recorded null stratum. Strata population and selected counts
are information only: they never change selection, and a stratum may have zero
selected items. There is no forced minimum per stratum. If the requested count is
at least the dataset size, the plan uses the whole dataset and explicitly records
that fact. The plan records population, selected IDs, seed, benchmark, revision
(null if unknown), version and a hash of the full canonical dataset. The plan ID
hashes the entire plan, including count and wall budget.

```sh
python3 -B -m eci_fast_check plan datasets.json --count 200 \
  --version fast-check-plan-v1 --wall-budget-s 1800 --output plan.json
```

This reads only the named JSON and creates a new file exclusively. It refuses
to replace an existing plan. The runner reconstructs the plan from the supplied
dataset before any answer call, rejecting changed content, strata or selection.
No datasets are downloaded or discovered.

## Statistics and interpretation

Primary accuracy is correct / **all planned items**, including items not yet
attempted. Truncated, unparsed and error outcomes are not correct; none is dropped
from the primary denominator or normalized score. Every benchmark reports counts
and rates for `correct`, `wrong`, `truncated_empty`, `unparsed` and `error`, with
rates over the planned item count. Attempted and parsed coverage remain explicit.
Accuracy over parsed items is a separate, clearly labelled diagnostic; it does not
replace the primary score. With no parsed items that diagnostic is null.

Each benchmark has a two-sided Wilson 95% interval with
`z = 1.959963984540054`. At zero correct its lower endpoint is exactly zero; at
all correct its upper endpoint is exactly one. The calculation works for one
item and does not use a zero-width normal approximation at the extremes.

Normalization matches the existing admission rule at
the benchmark runner's `admit.py` (lines 47–49 at the time of writing):

```text
normalized = min(1, max(0, (raw - chance) / (1 - chance)))
```

Decimal conversion from the decimal string matches that rule, including its
inclusive boundaries. The same monotone transform is applied to both Wilson
endpoints. The admission file declares ARC chance 0.25, GSM8K 0 and Winogrande
0.5 at line 28; those values are fixed here. Other benchmarks must explicitly
supply chance or retain null normalized scores and remain unranked. Fast checks
do not apply the full-run informative-band filter or fit an ECI posterior.

Against a verified baseline, complete expected scored item IDs form four counts: both correct, both
wrong, candidate only correct (`b`), and baseline only correct (`c`). The
two-sided exact McNemar probability is:

```text
p = min(1, 2 * sum(comb(b+c, k), k=0..min(b,c)) / 2**(b+c))
```

A conclusive verdict requires both sides to contain the complete expected attempted
item set from the same frozen plan. Otherwise the verdict is INCONCLUSIVE with
reason `incomplete pairs` and the expected, candidate, baseline and shared counts.
A complete comparison is BETTER when `b > c` and `p < alpha`, WORSE for the
reverse, and INCONCLUSIVE otherwise. Equality to alpha is not significant. Default
alpha is the exact decimal string `"0.05"`. Values above `"0.05"` are relaxed
policy and remain UNKNOWN/unranked; alpha must be strictly below 1. With no
discordant pairs p is 1. Attempted non-correct outcomes count as false in the
paired table for unparsed and truncated answers. Transport-error rows are missing
pairs, so they cannot add a wrong answer or establish a directional verdict.
The exact reduced numerator and denominator are retained as decimal strings;
verdicts compare rational numbers, so floating underflow in the display p value
does not change the decision.

The candidate binds its comparison to the full validated baseline record, its
record ID and a SHA-256 of the baseline per-item outcomes used. The full baseline
must have the same plan ID and item set, hardware and complete runtime settings.
Validation and ingest revalidate that evidence and recompute the binding and
comparison. An unresolved or unverifiable baseline comparison is UNVERIFIED and
INCONCLUSIVE; its claimed ID alone is insufficient. This is supplied evidence,
not runtime attestation.

## Local pre, journal and post

Pre records file size, quantization, supplied available memory and safety margin.
Default safety margin is the exact decimal string `"0.25"`: CHECK requires
`file_size_bytes <= available_memory_bytes * (1 - safety_margin)`.
The file size already reflects quantization; no invented quantization multiplier
is used. Missing size, quantization or available memory gives UNKNOWN. An
oversized file gives SKIP. Available memory is an input, not a system probe, and
cannot exceed a supplied hardware total. Fit is an estimate: KV cache, context,
backend allocations, concurrent load and actual residency still need verification.

`journal` is a Nisi journal ID or null. The seam does not create a journal or
claim that a null journal was reconciled. Model name, optional file SHA-256,
quantization, hardware identity and runtime settings remain in the result.

Post records configurable thresholds and alpha as exact decimal strings and
compares counts with rational arithmetic. Defaults require complete planned
coverage, a raw Wilson interval width strictly below `"0.20"`, error rate at most
`"0.01"`, cutoff-without-answer rate at most `"0.05"`, and unparsed rate at most
`"0.10"`. Unparsed rate is (attempted - errors - parsed) / (attempted - errors),
including cutoffs without an extracted answer but excluding transport failures.
An error rate above its bound makes model quality UNKNOWN, even if other
quality gates would reject; transport failures do not diagnose parser incompatibility. The separate complete-coverage gate accounts
for unattempted items. Rate equality passes; Wilson width equality rejects.

Above the unparsed bound, post REJECTs with
`runtime/model incompatibility suspected: answers could not be parsed`.
With adequate transport evidence, zero parsed answers independently REJECTs with
`runtime/model incompatibility suspected`, including on chance-zero benchmarks.
Excessive cutoff-without-answer rate REJECTs with
`answers cut off at the token limit: raise the limit and re-run`.

For nonzero chance, post tests H0: p <= chance with the one-sided exact binomial
upper-tail probability over all planned items. It rejects H0 when p-value <= the
record's alpha (default `"0.05"`), using exact fractions throughout. There is no
fixed chance margin. A result that is not significantly above chance is:

- REJECT with `runtime/model incompatibility suspected` if unparsed rate exceeds
  its bound or the answer distribution is degenerate: one normalized answer value
  accounts for at least 90% of parsed answers on a benchmark with at least two
  answer options.
- Otherwise UNKNOWN with `not distinguishable from chance on this sample: weak
  model or incompatible runtime; re-run with a larger sample or check the runtime`.
  It is never admitted or ranked.

Chance-zero benchmarks skip the chance test and use parseability, degeneracy and
the other gates. Degeneracy rejects independently there when at least two answer
options are declared. On a nonzero-chance benchmark, degeneracy only corroborates
a not-above-chance result: 200/200 correct at chance 0.9 is admitted when the other
gates pass. Unknown finish evidence on a returned response stays UNKNOWN until resolved.
An exhausted request error has no response finish reason; it is governed by the
error-rate gate instead. Incomplete benchmarks remain UNKNOWN with their stop
reason and do not assert model incompatibility or chance-level performance.

At n=200, chance 0.5 and alpha 0.05, the smallest significant correct count is
113; 112 or fewer is not distinguishable from chance. Assuming independent items,
true accuracy 0.55, complete parsed observations and a nondegenerate answer
distribution, the probability of UNKNOWN is
`sum(comb(200,k) * .55**k * .45**(200-k), k=0..112)` =
**0.6380034604943883 (63.80034604943883%)**. Accuracy alone produces zero false
incompatibility labels by construction: all those nonsignificant samples are
UNKNOWN. This is a binomial planning assumption, not a measured failure rate on
real models or a finite-population power claim. Use larger independent samples
when screening models close to chance.

Thresholds remain configurable for local inspection. A policy looser than any of
the standard defaults above yields at most UNKNOWN, even if its own gates pass.
It cannot rank the reviewer's 190-error/10-correct record. Stricter policies can
admit, but rankings group by the exact admission policy as well as hardware,
plan, settings and alpha, preventing comparisons across different policies.
Wilson width decisions use rational centre and squared half-width calculations;
displayed intervals remain floating-point values. Throughput never affects
admission or rank. These are local statistical gates, not runtime attestation.

Advisories have exactly `{"decision": ..., "reasons": [...]}`. Pre decisions
can tighten CHECK → UNKNOWN → SKIP; post can tighten ADMIT → UNKNOWN → REJECT.
Both local and final decisions, all inputs and the advisory are retained.
An optimistic advisory never relaxes a local refusal or unknown decision.

## Callable runner seam and record contract

`run_check` invokes only the supplied adapter. New callbacks may accept
`answer(item, *, benchmark, spec)` and `score(prediction, item, *, benchmark,
spec)`; benchmark is the frozen benchmark key and spec is a defensive copy of its
plan entry. Either keyword may be accepted independently. Legacy one-argument
answer and two-argument score callbacks remain supported. Signature binding occurs
before invocation; an internal TypeError is never retried as another signature. It supplies each
item's explicit `outcome` (`correct`, `wrong`, `truncated_empty`, `unparsed` or
`error`), whether an answer was `parsed`, its short normalized `answer_value` (1–128
characters, without outer whitespace or control characters, or null when
unparsed), explicit boolean `cut_off`, raw `finish_reason` (or null), and available
`seconds`, `prompt_tokens` and `completion_tokens`. The adapter owns extraction
and scoring and identifies its scorer in runtime settings. Missing measurements
are null; outcome classification and the cutoff boolean must be explicit. A null
finish reason is retained and keeps admissibility UNKNOWN. Invalid or contradictory
adapter evidence raises ValidationError; it is not rewritten as a runtime failure.
Actual runtime exceptions remain error observations. No harness, server client,
process manager or model is imported. For example, a synthetic adapter result is:

```python
{"outcome": "correct", "parsed": True, "answer_value": "A",
 "cut_off": False, "finish_reason": "stop",
 "prompt_tokens": 8, "completion_tokens": 4, "seconds": 2, "error": None}
```

The existing harness's cutoff signals are `length`, `max_tokens`, `model_length`
and any non-null `sample.limit`, regardless of finish reason. Adapters must OR
these signals into `cut_off`; `token_limit`, `sample.limit` and `sample_limit`
finish labels are also recognized. Preserve the raw finish reason: a sample-limit
cutoff can legitimately have `finish_reason="stop"`. A recognized length reason
with `cut_off=False` is inconsistent and rejected. Every `cut_off=True` item with
no parsed answer is canonicalized to `truncated_empty`, whatever class the adapter
claimed. A cutoff item with a parsed answer retains its scored class and is not
counted as an empty truncation. All no-answer cutoff items count toward the rate.
Per benchmark, `answer_counts`, `top_answer_count` and `top_answer_share` are
recomputed from item values, so a supplied aggregate cannot hide degeneracy.

The seam derives `correct` from the outcome and adds the frozen `item_id`. Optional
`prediction` supports an explicit `score` checker; disagreement is a validation error. Exceptions may expose measured `seconds`,
`prompt_tokens` and `completion_tokens` attributes. If seconds are absent on an
exception, the seam records elapsed call time from its supplied monotonic clock.

The optional plan budget is an exact positive decimal string of seconds, global
across benchmarks in the current invocation and checked between calls. Each resume
gets a fresh invocation budget; the frozen plan records that budget unchanged.
It never starts another item after expiry. An in-flight call may finish after
the deadline; its outcome and actual wall time are retained. A strict wall bound
therefore requires the adapter's own per-call deadline, ideally capped by the
remaining budget. The seam handles a raised TimeoutError without leaving a
thread or subprocess. It cannot interrupt an arbitrary hung Python callable.
The optional checkpoint is an append-only JSONL file with fsynced per-item
observations. Its identity binds the plan, model, hardware and runtime settings;
resume validates every observation against the frozen execution prefix before
calling the adapter. A restarted run reuses the persisted prefix except for its
trailing error rows. It re-asks that trailing suffix and appends replacements with
`supersedes_sha256` bound to each old entry; earlier evidence and the hash chain
remain intact. Only errors in this invocation count toward the three-error stop. A different plan or identity refuses to reuse the checkpoint. An incomplete
or corrupt checkpoint cannot silently mix observations. Cancellation of an
in-flight arbitrary callable remains adapter-owned. Supply `checkpoint=Path(...)`
to enable persistence; absent that argument the seam writes no checkpoint. An exclusive nonblocking OS lock owns the read/append lifetime; a second writer
is refused before adapter execution. Resume of any nonempty checkpoint requires
a stable model file SHA-256. A fresh unhashed run may write evidence but cannot
resume it. Each row has a chained SHA-256 over its binding, predecessor and
observation, so valid-looking accidental edits are refused. This detects damage,
not intentional rewriting with recomputed hashes. The Windows lock branch still
needs native Windows execution. Only successfully persisted observations are
reused; recovery of an interrupted final JSONL line is an explicit custody step,
and the seam refuses that torn file instead of silently dropping evidence.

One JSON record contains a single model/hardware/plan check and all its benchmark
summaries and item outcomes. It records attempted, parsed and planned counts,
outcome counts/rates, errors/timeouts, the number of retried items (`retried`),
raw and normalized intervals, per-item transport `attempts`, prompt/completion tokens and seconds, aggregate completion tokens, answer seconds,
token throughput, current-invocation wall time and stop reason. For a successful
retry, `seconds` measures only the successful attempt; total wall time includes
the failed attempt.

New records carry `schema_version` 2. Schema version 2 changed two derived
claims: a transport error no longer counts in `unknown_finish` or `parsed`, and
an unparsed answer is paired as wrong in comparisons (an error stays unpaired).
Records written before that change carry `schema_version` 1 and remain valid:
the validator recomputes their summaries, comparisons and post decisions with
the original version 1 rules (`_summarize_v1`, `_outcomes_v1`, `_post_check_v1`).
A version 1 record cannot carry version 2 evidence (`provenance`, per-item
`attempts` or `parsed_unit`, or an `errors` stop). The protocol stays
`agiw-fast-check-v1`.
`wall_time_s` measures only the adapter-execution phase of the current invocation;
it does not invent prior adapter overhead or elapsed downtime on resume. Per-item
answer seconds and their aggregate retain measured values from checkpointed calls. Missing measurements remain
null; partial totals never masquerade as complete throughput. If an exception
occurs after measurements become available, known tokens/seconds are retained.
Only exception class names are retained, avoiding prompts in exception text.

Hardware identity is a validated free-form JSON object requiring
`machine_label`, `cpu`, `gpu`, `memory` and `runtime_build_id`. The machine label
and runtime build ID are nonempty strings or null; CPU, GPU and memory are nonempty text, nonempty JSON objects, or null. Optional `memory_bytes` supplies a positive
integer total for the fit sanity check. Additional JSON fields are preserved.
All five required fields must be known for ranking; a machine without a GPU can
record `{"present": false}` instead of claiming an unknown GPU. Exact complete
hardware objects participate in grouping, so
three-machine results remain distinct. Committed examples and fixtures use
placeholders; they contain no real machine names or addresses. A synthetic
hardware descriptor is:

```json
{"machine_label":"fixture-machine-a","cpu":"fixture-cpu",
 "gpu":{"label":"fixture-gpu"},"memory":{"bytes":1000},
 "memory_bytes":1000,"runtime_build_id":"fixture-build"}
```

`eci_fast_check.schema.json` publishes the contract. Python validation adds
finite-number, boolean/integer, hash, identity, coverage, timing and recomputed
score/test/decision checks. Extra or missing record fields are rejected; unknown
optional evidence uses explicit null. Content hashes detect changes, not fraud.
No schema or local gate proves the file was served or a model actually ran.
The schema describes representation; Python validation additionally recomputes
hashes, statistics, exact threshold decisions, completeness and baseline binding.

## Offline ingest and best-model view

```sh
python3 -B -m eci_fast_check validate candidate.fast.json
python3 -B -m eci_tuning ingest fast-check-collection.json --output tuning.fast.json
python3 -B -m eci_tuning validate tuning.fast.json
python3 -B -m eci_tuning rank tuning.fast.json
python3 -B -m eci_tuning status tuning.fast.json
```

Normalized dataset v1 gains optional `fast_checks`. This dedicated root
collection is the only accepted ingest location for fast-check records:
`{"schema_version":1,"runs":[],"items":[],"fast_checks":[...records...]}`.
Standalone fast records and lists of them are rejected. Before dropping or
normalizing fields, ingest recursively validates provenance on envelopes, runs,
items, components, metadata and every alias. Fast-check markers anywhere outside
the dedicated collection (including arbitrary strings and mapping keys) and
conflicting protocol aliases or parent/child fields reject the entire input.
Direct ranking, recommendation and policy apply enforce the same barrier. Fast checks use protocol
`agiw-fast-check-v1` and remain outside ECI runs, components and recommendations.
The Mac and Windows endpoints can read an explicitly configured, validated local
`dataset.json` and show `rankings.fast_check.hardware_views` separately from full
ECI. See [dataset configuration](eci-model-tuning.md#rankings-and-uncertainty).
Without configuration the endpoints use the shipped catalog, which contains no
actual fast-check results. Named-file ingest does not change policy or run a check.

Views group by exact hardware identity, plan ID, runtime settings, alpha and admission policy.
Required known comparison settings are `scorer_id`, `prompt_template_id`,
`backend`, `backend_version`, `temperature`, `max_tokens`, `ctx`, `seed`, `stop`,
`system_message`, `n_epochs`. Record explicit empty arrays/messages when known;
null or missing settings keep a record pending. Additional runtime settings
are retained and also participate in grouping. Unknown hardware identity, chance, or a fit/admission refusal cannot produce a best
model. Missing throughput measurements remain null and do not affect admission or
rank.
Relaxed policies and incomplete samples stay pending; competitive ranking requires
the entire plan and a policy within the standard safety bounds.

The view says “Screening results as of” the latest supplied record
timestamp in its group. It describes only those supplied records. Rows are
labelled **fast check**, ordered by equal-weight mean normalized component
score, and carry per-component intervals. Displayed aggregate bounds are means
of the component Wilson endpoints, **not a joint 95% confidence interval**.

Every pair is recomputed from complete expected scored item sets; incomplete pairs remain INCONCLUSIVE. Across benchmarks, a directional
screening verdict requires at least one significant benchmark in that direction
and none significantly in the other direction; conflicting directions are
INCONCLUSIVE. This is a screening rule, not a pooled hypothesis test. Exact
per-benchmark counts/tests remain in output. INCONCLUSIVE pairs are explicitly
ties; ties need not be transitive and score order is not evidence of superiority.
An undominated candidate is flagged as a finalist for a full run, with full run
NOT_RUN. A sole candidate is provisional, INCONCLUSIVE, and a finalist.

Wilson intervals describe binomial screening uncertainty on the whole-benchmark
simple random sample. Strata counts are descriptive and do not reweight the
unweighted estimator. Repeated adaptive reuse and model comparisons remain
unadjusted for multiplicity. Do not tune against these IDs or treat a tie as
equivalence. Finalists need independent full runs and full admission before
changing routing policy or claiming an ECI improvement.

## Loopback harness adapter

From the source checkout, explicitly select an already running OpenAI-compatible
HTTP server on **127.0.0.1**. The port must not be in
`remote_machines.PROTECTED_PORTS`. Root and `/v1` base URLs are accepted; DNS,
credentials, proxies and redirects are not used. The adapter only reads metadata
and submits chat completions; it never starts, stops, loads or reconfigures a server.

Supply one or more local JSON files in the fast-check descriptor format, for example:

```json
{"arc":{"revision":"example-v1","items":[
  {"id":"example-1","question":"Which number is even?",
   "choices":["3","4","5","7"],"answer":"B"}
]}}
```

Each file maps benchmark names to descriptors with `items` and optional
`revision`, `chance`, `answer_options` and `stratum_key`. Benchmark names must be
distinct across files. Every item needs string `id`, `question` and canonical
string `answer`. Choice lists contain text (labels A–Z) or `{ "label": "1",
"text": "..." }` objects with unique single uppercase-letter/digit labels;
the reference is a label. GSM8K references are numeric final answers, optionally
after `####`. Other items use short exact string answers. No dataset download or
official-harness/scorer equivalence is implied.

```sh
python3 -B -m eci_fast_check_adapter \
  --base-url http://127.0.0.1:9000/v1 --model example-model \
  --samples arc-sample.json gsm8k-sample.json --output-dir ../fast-check-output \
  --file-size-bytes ACTUAL_GGUF_BYTES
```

The default is a deterministic sample of up to 200 items per benchmark,
**16,384 completion tokens per item**, temperature 0, seed 42, and a 180-second
per-request deadline. Use `--count`, `--max-tokens` (integer at least 8192), `--timeout`
or an exact decimal `--wall-budget-s` to change them. A wall budget is checked
between items; a request may finish after that budget. The completion budget
includes reasoning on servers that account for it there. Each request is capped
below reported context minus a conservative UTF-8 byte estimate of both prompts
and fixed chat framing; one further token stays reserved. A prompt with no room
for generation is refused before a completion request. This is an estimate, not
a measurement from the server tokenizer. Empty/whitespace final
content with `reasoning_content` is always `truncated_empty`, even with finish
reason `stop`. The separate `reasoning_content` field is never scored or stored.
Only the final content is passed to the screening parser; raw replies are not
retained. The following versioned screening rules apply, with no ECI-score or
official-harness equivalence claim.

### Screening answers, version 4 and explicit templates, version 2

`scorer_id=fast-check-screening-final-v4` and
`parse_version=fast-check-parse-v4` identify these rules. Every returned item
records `parse_rule` (null when unparsed), which survives checkpoint/resume.
Use a new output directory for version 4. Earlier checkpoints and baselines
fail the settings check and remain intact. Legacy generic callable records
may omit the parse rule. A failed parse stays unparsed;
it is never rescued by looking at a question's numbers or reference answer.

- GSM8K normalizes **both** reference and reply to an exact finite `Decimal`
  representation. Valid comma thousands groups, `$`/`£`/`€`/`¥`, trailing units
  and a terminal period are normalized: `2,125` becomes `2125`, `1,000.50` becomes
  `1000.5`, and `$12` / `12 dollars` become `12`. Signs, fractional digits and
  scientific notation preserve their exact value; there is no tolerance or
  rounding. When both answers specify units, the units must agree. For
  example, `5 minutes` is wrong for `5 hours`. No unit conversion is performed.
  Units use the conservative
  `UNITS` allowlist in the adapter (currencies, time, length, mass, volume,
  and common count nouns); arbitrary prose is refused. Word units and
  multi-letter abbreviations match in any case (`72 Dollars`, `5 usd`, `12 KM`)
  and are recorded casefolded. The litre symbol accepts `l` and `L` (`5 L`).
  The one-letter units `m` and `g` are case-sensitive, so `12 M` and `12 G`
  (scale words) stay unparsed.
  Percent signs and the `percent` suffix are evidence only: `12%` scores as `12`,
  with no division by 100. Cents still require a matching reference suffix. The parsed
  unit is retained as `parsed_unit` for review; no conversion is inferred.
  A whole answer, a terminal `####` / `Answer:` / `Final answer:` line, or a
  terminal balanced `\boxed{...}` answer is accepted, including `$...$`,
  `\(...\)` and `\[...\]` wrappers. Rules are `numeric_complete`,
  `numeric_marked_final` and `numeric_boxed_final`. Embedded numbers such as
  `abc12`, invalid grouping such as `12,34`, and alternatives such as `12 or 13`
  remain unparsed. `12` remains valid when it also appears in the question.
- Choices accept a terminal `Answer: X` / `Final answer: X` line or the last
  standalone label line, case-insensitively, with balanced optional parentheses
  and one optional period. Labels take priority over choice-text fallback:
  ARC can contain text `C` at choice A while C is the correct **label**.
  Otherwise the terminal candidate must match exactly one choice text after
  trimming the reply and case folding (no substring matching; one terminal period is accepted).
  Rationale mentioning several labels is ignored when followed by a final
  answer. Conflicting explicit answer lines, duplicate matching choice texts,
  `A or B` and malformed labels remain unparsed. Balanced Markdown emphasis and
  a final `B. choice text` or `B) choice text` are accepted only when the suffix matches the selected
  choice exactly; conflicting or unrelated suffix text stays unparsed.
  Rules are `mc_explicit_label`, `mc_last_standalone_label`,
  `mc_explicit_choice_text`, `mc_exact_choice_text`,
  `mc_explicit_label_choice_text` and `mc_last_label_choice_text`. Balanced quotes
  and backticks are presentation wrappers; numeric boxes may use double-dollar delimiters.

Prompts request one final line: choices use `Answer: <choice label>`, GSM8K uses
`#### <number>`, and other short answers use `Answer: <short answer>`.
Results record `prompt_template_id=fast-check-question-choices-v2`,
`prompt_template_version=fast-check-template-v2`, the complete `prompt_template`
manifest, and `prompt_template_sha256` (SHA-256 of its UTF-8 canonical JSON:
sorted keys, compact separators, ASCII escapes). The manifest contains system,
question/choice, demonstration and few-shot templates plus the actual rendered
demonstrations. Changing a parse/template ID, version, hash or any other runtime
setting refuses paired comparison, separates ranking groups and refuses checkpoint
reuse. Historical records can still validate in their original settings cohort;
missing version/hash fields cannot match a new adapter result. Records whose old
derived summaries disagree with corrected error, coverage or stop-reason semantics
fail validation; ingestion does not silently promote or rewrite that evidence. This is a screening
protocol; changing these rules can change results.

GSM8K descriptors may supply a `demonstrations` list, separate from `items`:

```json
{"gsm8k":{"items":[
  {"id":"test-example","question":"A test question?","answer":"12"}
],"demonstrations":[
  {"id":"training-example","question":"A separate training question?",
   "answer":"Add 1 and 2.\n#### 3"}
]}}
```

Each demonstration requires `question` and `answer`, with optional `id` and
`rationale`. Worked reasoning is retained and its final number is normalized
to `#### <number>`. The list order is preserved. Duplicate or test-overlapping
questions (case/whitespace normalized), overlapping IDs, malformed examples and
non-GSM8K demonstration blocks are refused before server discovery. Examples
are never synthesized from test items. Without this list, the prompt is
explicitly zero-shot; supply the five actual training demonstrations to reproduce
that aspect of the reference harness. The result hash pins their rendered content
and order; plan population/selection still hashes only the test items. This
does not by itself establish reference-harness parity.

Metadata GETs use `/props` and `/v1/models`; unsupported endpoints may return
404/405. The selected model must be advertised. Recognized model facts are
`sha256` (or `file_sha256`), `quantization`, `file_size_bytes` in `/props.model`
or the selected `/v1/models.data[].meta`. Recognized `/props` facts include
`hardware.cpu`, `hardware.gpu`, `hardware.memory_bytes`,
`hardware.available_memory_bytes`, `build_info.version` and
`default_generation_settings.n_ctx`; these may also be supplied in the selected
model's `meta` when `/props` omits them. Missing hardware/build facts remain null;
raw payloads, model paths and machine/device identifiers are omitted. These are
server reports, not independently measured hardware or artifact attestation.

Each hardware fact is read from `/props.hardware` and from the selected model's
`meta.hardware` separately, key by key; one source's `hardware` object never
hides a key that only the other reports, and a `hardware` value that is not an
object refuses in either source.

- `hardware.memory_bytes` and `hardware.available_memory_bytes`: both sources
  are validated whenever the key is present. Absent or null is unknown. Any
  other value must be a non-boolean integer, at least `1` for the total and at
  least `0` for available memory; a negative, boolean, text, fractional, list
  or object value in either source refuses, so a valid value in one source
  never covers an invalid one in the other. A reading from either source is
  known, zero included. When both report, the two values must be equal or
  discovery refuses.
- `hardware.cpu` and `hardware.gpu`: `/props` decides whenever it reports the
  key, even when the descriptor is dropped as non-public; `meta.hardware` is
  used only when `/props` omits the key or reports null.
- `build_info` and the context size keep the earlier top-level rule: a key
  present in `/props` wins and the `meta` key is used only when `/props` has
  no such key. A `/props` `default_generation_settings.n_ctx` that is not a
  positive integer falls through to a top-level `n_ctx`, from `/props` first
  and otherwise from `meta`. `--already-loaded` does not rely on this: it
  requires both context sizes (see the adapter section).

Memory is read nowhere else. A non-null `available_memory_bytes` at any other
place in the `/props`, `/v1/models` or `/slots` responses, another model's
entry included, is never used as a reading; with `--already-loaded` it
refuses, and without the flag available memory stays unknown. An explicit
`--available-memory-bytes` is the operator's figure and decides the default
path even beside a different valid server reading
(`provenance.available_memory_source` is `explicit`); an invalid server value
still refuses. `--memory-bytes` must equal a server-reported total.

The existing fit gate needs model size, quantization and sufficient available
memory; resume needs the actual artifact SHA-256. When available memory is
unknown and the lane already serves the model, `--already-loaded` records an
operator statement instead (see
[the adapter section](eci-model-tuning.md#run-a-fast-check-against-an-existing-server)):
`pre` stays `UNKNOWN`, `provenance.fit_gate` is `already_loaded`, and the
record is screening only. Always supply the actual GGUF
file size with `--file-size-bytes`; a server size may describe tensor storage.
For other missing facts add `--file-size-bytes BYTES --quantization QUANT --available-memory-bytes BYTES
--model-sha256 SHA256` using verified values. Conflicting hash or quantization facts are refused. File-size provenance records
`declared_file_size_bytes` and `server_reported_size_bytes` separately, with
`size_match` set to `equal` only when they agree and `unverified` otherwise. A
size mismatch does not refuse the run, and a server value never populates
`model.file_size_bytes`. The selected model's `meta.size` and normalized
`meta.ftype` remain server-reported size/quantization evidence. A caller-supplied
hash is explicitly marked unverified. The adapter labels caller-supplied facts and refuses
inference when the hash or fit evidence is missing; it never invents a hash from
the model ID or probes the host to fill gaps.

Supply a public, non-identifying hardware description with `--machine-label`,
`--cpu`, `--gpu`, `--memory-bytes` and `--runtime-build-id` when those facts are
known. The local hostname and its short form (case-insensitive), `.local`, `.lan`,
`.home`, dotted IPv4 and any `::` value are refused as labels. Server-supplied
machine labels remain ignored. Missing facts remain null.
`--model-label` allows a safe display identity when the selected server model ID
is path-shaped; the raw path is used only for the request, never the record.
Model/fit provenance and an opaque endpoint digest are retained separately from `runtime_settings`,
so different artifacts can share a comparison group while settings must still
match. Provenance remains bound to the checkpoint and record identity.

For a lane whose default includes thinking, set `--disable-thinking` in that
lane's invocation. It sends `chat_template_kwargs` with `enable_thinking: false`.
The flag defaults off and is part of comparison settings; it is not inferred from
a model name. The effective token cap is limited by the reported context.

A transient request failure gets one retry, with the same bounded request
deadline. HTTP 408, 429, 500, 502, 503 and 504, timeouts and transport errors are
retryable; malformed responses are not. After three consecutive exhausted item
errors, the core stops with `stop_reason=errors`. No unattempted answer is invented.

Output contains `plan.json`, `checkpoint.jsonl`, `adapter.lock` and `result.json`.
Every item is checkpointed with flush/fsync before the next request. Repeat the
same command to resume after interruption (exit 130), a wall-budget stop or an
error stop. Resume re-asks trailing error/timeout rows as superseding checkpoint
entries and starts a fresh consecutive-error count; earlier rows are reused.
Changed data, artifact, endpoint, settings, fit inputs, reported hardware or
corrupt/torn checkpoints are refused. Use a fresh output directory to change settings.
Result publication is atomic. Exit 0 means a complete protocol result was written;
read its separate post decision and outcome counts before judging the model. An
incomplete result prints its benchmark stop reasons, explains how to resume, and exits 3. Input or metadata
failures exit 2. Results use `agiw-fast-check-v1` and validate with:

```sh
python3 -B -m eci_fast_check validate ../fast-check-output/result.json
```

Real inference, server identity, native hardware and full ECI remain **NOT_RUN**
for this implementation; verification uses in-memory HTTP transport doubles,
including deadline shutdown, without binding or contacting ports. Real HTTP
transport behavior needs a separately authorized runtime check.

## Verification

Tests are root `test_*.py` unittest files and `test_*.mjs` Node tests, discovered
by `.github/workflows/source-checks.yml` (Python 3.9/3.14, Node 22). No CI change
or new dependency is needed. The focused source checks are:

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest discover -p 'test_eci*.py' -v
PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest test_package_resources -v
node --require ./test_support/warnings-as-errors.cjs --test test_eci_tuning_ui.mjs
node --check web/eci-tuning.mjs
for script in build.sh package-release.sh; do bash -n "$script" || exit 1; done
# On macOS, if /usr/bin/python3 is Python 3.9:
PYTHONDONTWRITEBYTECODE=1 /usr/bin/python3 -B -m unittest test_eci_fast_check test_eci_tuning test_package_resources -v
```

Record the interpreter versions, pass and skip counts, and source revision for
each run. These commands exercise source contracts. Hosted CI, native Windows
installation, Mac packaging and the wrapper build have separate checks.

Tests use only synthetic data, fake callables and fake clocks, including error,
timeout and budget paths. Browser rendering, hardware/native acceptance, real
models, served identity, actual Nisi journals and hosted advisories are NOT_RUN.
