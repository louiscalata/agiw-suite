# AGIW Suite Monitor

The Suite Monitor is a local, read-only view of configured machine lanes and local tool metadata. Its JSON contract is shared by `GET /api/suite`, `python3 -B suite_monitor.py --once --json`, and the `/suite` page.

## Schema

The schema identifier is `agiw-suite-monitor/1`. A response contains `generated_at`, `lanes`, `pipeline`, and `errors`. Each lane has a stable `id`, `kind` (`local`, `frontier`, `agent`, or `tool`), `tier`, generic `machine`, optional `model`, `state`, `reason`, `observed_at`, `age_s`, `metrics`, `rate_limit`, `usage`, and `recent` records. State is `up`, `degraded`, `down`, `rate_limited`, `idle`, or `unknown`. Missing readings remain null or unknown.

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

The free pool, Gemini Neon, Mythos, and Astra have no ledger yet, so their usage and rate limit remain unknown. Add a `ledgers.<lane-id>` path when a metadata ledger is available. A missing or stale reading is unknown, never zero or idle.

The Windows tray and Mac app embedding are **NOT_RUN**. Source tests and the web view do not establish acceptance on either device.

## Read-only and privacy rules

The observer listens on `127.0.0.1`. Lane probes are read-only GET requests. The collector never probes port 1234, launches a model or coding task, or records task completions. It returns no secrets, message content, tool content, private hostnames, or project paths.
