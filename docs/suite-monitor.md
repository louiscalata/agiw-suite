# AGIW Suite Monitor

The Suite Monitor is a local, read-only view of configured machine lanes and local tool metadata. Its JSON contract is shared by `GET /api/suite`, `python3 -B suite_monitor.py --once --json`, and the `/suite` page.

## Map navigation

A successful Mac `GET /api/inference` response includes
`"suitePageAvailable": true`. The Map shows the **Suite** link when it receives
that field. The link starts hidden while the collector is starting, even though
the Mac observer already serves `/suite`. The Windows observer omits the field
and leaves the link hidden. It does not serve the Suite page, assets, or API.

## Schema

The schema identifier is `agiw-suite-monitor/1`. A response contains `generated_at`, `lanes`, `pipeline`, and `errors`. Each lane has a stable `id`, `kind` (`local`, `frontier`, `agent`, or `tool`), `tier`, generic `machine`, optional `model`, `state`, `reason`, `observed_at`, `age_s`, `metrics`, `rate_limit`, `usage`, and `recent` records. State is `up`, `degraded`, `down`, `rate_limited`, `idle`, `unavailable`, or `unknown`. Missing readings remain null or unknown. `unavailable` means no caller is configured on this machine and is distinct from measured `down`.

Metrics and rate limit details are null when not observed. Usage contains non-secret counters such as `runs_started_24h` for Codex CLI. Recent records contain a timestamp, short task label, outcome, and duration. Errors are objects with `lane` and a bounded error string. Strings are bounded and redacted before output.

## Lanes and tiers

| Tier | Lanes | Escalation order |
| --- | --- | --- |
| 0 | `agiw-suite`, `nisi`, `jev` | Suite source, Nisi, Jev |
| 1 | `linux-5080`, `mini-ollama`, `mbp-muse`, `winpc-gptoss`, `macpro-router` | Configured machine LLMs |
| 2 | `codex-cli`, `codex-free-pool`, `gemini-neon`, `claude-code` | Codex, free pool, Gemini Neon, Claude Code |
| 3 | `mythos`, `astra` | Only if needed |

The configured pipeline order is returned in `pipeline.order`; route records include a lane, tier, outcome, and optional `escalated_from` lane.

## Evidence by lane

| Lane | Evidence source |
| --- | --- |
| `agiw-suite` | Local `pyproject.toml` source version. It identifies the observer source and is not a health probe. |
| `nisi` | `nisi` on `PATH` and metadata-only reports under the local Nisi reports directory. |
| `jev` | Jev ledger metadata and the local `agiw-jev` executable. Payload fields are ignored. |
| `linux-5080` | Configured loopback health and inference endpoints. |
| `mini-ollama` | Configured Ollama loopback API. |
| `mbp-muse` | Configured loopback worker endpoint. |
| `winpc-gptoss` | Configured Windows router backend metadata. |
| `macpro-router` | Configured router status metadata. |
| `codex-cli` | Codex session JSONL metadata, completion and rate limit snapshots. Output contains counters and short labels, not message or tool content. `runs_started_24h` counts `task_started` events, with a session start fallback for files without task events. |
| `codex-free-pool` | Free pool ledger status, retry metadata, timestamps and lane choice. |
| `gemini-neon` | Configured lane ledger. |
| `claude-code` | Claude Code project JSONL modification times and first-record timestamps. Project paths are not emitted. |
| `mythos`, `astra` | Configured lane ledgers. |

The local lane URLs and ledger paths can be overridden in `~/.config/agiw/suite-monitor.json`. The starting shape is [suite-monitor.example.json](suite-monitor.example.json). `ledgers.<lane-id>` selects a ledger for a configured lane.

## Unknown and pending checks

Ledger defaults are `~/.local/state/agiw/lanes/gemini-neon.jsonl`, `codex-free-pool.jsonl`, `mythos.jsonl`, and `astra.jsonl`; each can be overridden with `ledgers.<lane-id>`. The Codex Free Pool has state `unavailable` and reason `no caller on this machine` when its ledger is absent and `free_pool_caller` is not configured. Mythos and Astra remain unknown when their ledgers are absent because they are reached through Claude Code or Codex model selection.

The shared JSONL ledger record is `{"at":"ISO","lane":"id","model":null,"exit_code":null,"outcome":"ok|error|429|timeout|empty","http_status":null,"retry_after_s":null,"duration_s":null,"task":null}`. `suite_monitor.py record --lane L` appends a redacted metadata record and parses at most 64 KiB of stderr for 429/RESOURCE_EXHAUSTED and retry delay; stderr content itself is never stored. A future retry keeps the lane `rate_limited`. Once the retry time passes, a later `ok` record returns the lane to `up`; absent a later success, its state remains `rate_limited`.

A missing or stale reading is unknown, never zero or idle.

The Windows tray and Mac app embedding are **NOT_RUN**. Source tests and the web view do not establish acceptance on either device.

## Read-only and privacy rules

The observer listens on `127.0.0.1`. Lane probes are read-only GET requests. The collector never probes port 1234, launches a model or coding task, or records task completions. It returns no secrets, message content, tool content, private hostnames, or project paths.
