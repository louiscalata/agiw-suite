# Lane evidence sources

| Lane | Evidence source and projection |
| --- | --- |
| codex-cli | `~/.codex/sessions/**/*.jsonl` metadata event timestamps, response completion count, and nested rate-limit snapshots; bounded to 256 KB per file. No message or tool content is returned. |
| codex-free-pool | `~/.local/state/agiw/free-pool-ledger.jsonl` or `~/.local/state/agiw/lanes/free-pool.jsonl`; status, retry-after, timestamps and lane choice only. |
| gemini-neon | Search of `~/bin`, `~/.local/bin`, `~/.local/state/agiw`, and `~/.config` for a lane-named ledger. No matching ledger is reported as unknown. |
| mythos | Same metadata-only ledger search as Gemini Neon. |
| astra | Same metadata-only ledger search as Gemini Neon. |
| claude-code | `~/.claude/projects/**/*.jsonl` file modification time for active-session count and first-record timestamp for recent starts. Project paths are not emitted. |
| jev | `~/.local/state/agiw/lanes/jev.jsonl` metadata fields and presence of `~/bin/agiw-jev`; route/triage events can contribute routes. Payload fields are ignored. |
| nisi | `nisi` executable on PATH and metadata-only report files under `~/.local/state/nisi/reports`; version is the installed CLI version. |
| agiw-suite | Local `pyproject.toml` source version (1.1.0); this identifies the observer source, not a health probe. |

All paths support config overrides in `suite_lanes_frontier.py`. Unknown or absent evidence remains null/unknown; collectors do not launch models or make network calls.
