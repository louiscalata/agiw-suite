# Advanced configuration

Optional routing, recovery and memory controls require separately configured components. Start with the [release installation guide](../README.md#install-the-mac-app).

## Resident model budget

For separately configured external routing, the Mac Nisi route selects two distinct LLMs already resident in LM Studio. It prefers Gemma 4 as author when present and chooses another resident LLM as reviewer; it does not load an extra model for those roles. Jev uses a separate remote adapter and does not need a Mac model resident. Core 6 is a catalog view, not a request to hold six models in RAM.

Automatic unloading is off by default. When explicitly enabled, it protects the current resident Nisi pair, considers only other observed idle Mac models, and refuses to unload anything if the pair cannot be established from a fresh snapshot. These policies do not establish that a live routed task succeeded.

## LM Studio port and NVIDIA PAIR

The telemetry sampler does not poll NVIDIA PAIR. It selects the Mac LM Studio port from `AGIW_LMSTUDIO_API_PORT`, otherwise `lms server status`, with 1234 as the fallback when no status is available. The notes below describe the historical PAIR file reader; a new sample does not add a PAIR row.

The [telemetry sampler](../telemetry.py) reads LM Studio's native inventory (`/api/v1/models`) on loopback. It takes the port from `AGIW_LMSTUDIO_API_PORT` when set (a decimal port; any other value is an error, and no other port is tried), otherwise from a fresh `lms server status --json`. The sampler runs `lms` only when LM Studio is already open for this user, because `lms` would otherwise start it. A missing `lms` CLI causes a 60-second status backoff; other status failures are retried on the next sample. Only when no status is available does port selection fall back to the legacy 1234. A direct inventory requires `running:true`, a matching port, and the same local LM Studio listener before and after the read. Unknown owners are not queried and cannot supply model rows or a known loaded count. A listener that is not LM Studio is not sampled. PAIR's data folder and peer engine reports never establish local endpoint identity. The HTTP read has a one-second total deadline covering connection, headers, and body. Reading LM Studio's own port keeps the inventory independent of PAIR. Repair's inventory probe uses the same endpoint-selection rules (`AGIW_LMSTUDIO_API_PORT`, otherwise `lms server status`, otherwise 1234) and requires a verified direct LM Studio endpoint. Its free-port bind check and server-start command remain fixed at `127.0.0.1:1234`.

The `/monitor` map uses a separate [collector](../inference_collect.py), attached by [server.py](../server.py). In the Mac sampler it reuses the verified direct LM Studio inventory and endpoint from telemetry, including its port override, listener identity and completeness checks. It makes no second LM Studio request. Any loaded model is accepted; incomplete or unverified inventory stays `not_measured`. Other optional map probes have a 0.4-second total request deadline and a shared 0.8-second HTTP collection budget, and run after the memory-watchdog tick.

Historically, the NVIDIA PAIR row read PAIR's own files under `~/Library/Application Support/Nvidia Corporation/Personal AI Router` and nothing else: the settings, the cluster members and admission epoch, the workload history and the last 64 KiB of its log. It never opens `node.key`, the node certificate or the trusted-peer records, and it never contacts PAIR. It retains directory handles and opens allowlisted filenames relative to them, so replacing a directory during a read cannot redirect it through a symlink. PAIR counts as up only when it wrote a readable log entry within 2 minutes or valid, bounded workload history within 5.5 minutes; otherwise its state is unknown, never down. An invalid or oversized history file's modification time is not freshness evidence. Engine flags and peer ports appear as what PAIR says, because they have contradicted LM Studio's own status. A node's model counts and loaded model list become unknown when its last-seen time is missing, invalid, more than 5 seconds in the future, or older than 30 seconds.

## Optional hardware access for nearby workers

For setup or recovery of nearby headless machines, an [Openterface Mini-KVM](https://openterface.com/minikvm/) or compatible KVM is recommended for direct keyboard, video and mouse access through USB and HDMI. See the [Mini-KVM FAQ](https://docs.openterface.com/products/minikvm/faq/) for connection requirements. Network inference still requires configured workers/model endpoints and their network transport; a KVM is optional and does not pool RAM or GPUs or increase token throughput. Native AGIW KVM integration has not been verified.

## Share recovery settings

The source contains no address or login name for the owner's actual PC. To let route diagnostics recognize the configured SMB hosts and account, set both environment variables in the observer process environment before launch:

```sh
AGIW_SHARE_HOSTS='<primary-private-ipv4>,<secondary-private-ipv4>,<trusted-dns-name>'
AGIW_SHARE_USERNAME='<smb-account>'
```

These are placeholders, not valid configuration values; replace them with the configured SMB hosts and account. `AGIW_SHARE_HOSTS` accepts one or two numeric IPv4 addresses in the `10/8`, `172.16/12`, or `192.168/16` private ranges and optionally a third trusted DNS name or address for matching the mounted share. `AGIW_SHARE_USERNAME` is the registered SMB account; this repository stores no password. Guest and Anonymous are refused. If `login-agent.sh install` runs with both variables exported, it stores only these non-password settings in the private per-user LaunchAgent. A partial pair is refused. A share already mounted as Guest or from an unconfigured host is not treated as healthy; route recovery stops without remounting it.

Route recovery requires `--l2-open` after verified L2 handover; the native launcher does not pass this flag. An unhealthy share requires manual recovery in Finder. The monitor never unmounts or remounts it.

## ECI tuning dataset for a login-started app

A login-started Inference Monitor reads only the environment in its LaunchAgent. To have it load a configured ECI tuning dataset, export `AGIW_ECI_TUNING_DATASET_DIR` with an absolute path before running `login-agent.sh install`:

```sh
AGIW_ECI_TUNING_DATASET_DIR='<absolute-dataset-directory>' ./login-agent.sh install
```

The installer stores the path in the private per-user LaunchAgent's `EnvironmentVariables`. An empty or relative value is refused before the LaunchAgent is written. When the variable is unset, no key is stored. It can be combined with the share recovery settings above. The value is read only at install time. Install refuses while the login agent is loaded or the app is running, so this setting never reloads or restarts a running app. Changing the value later needs `login-agent.sh uninstall`, a normal Quit of the app, and a new install, because an existing LaunchAgent with different contents is refused.

## Running the memory guard from source

Keep `mem_guard.py`, `mem_guard_common.py`, `mem_guard_consumers.py`, `mem_guard_events.py`, `mem_guard_policy.py`, and `mem_guard_probes.py` in the same directory. Use `python3 -I /path/to/mem_guard.py --help` to verify the entry point. If a sibling is missing, the Claude Code hook refuses the tool call with exit code 2. The Mac app bundles these six files together.

## Memory readings for sandboxed callers

When the Mac Monitor can read the kernel memory counters, its sampler writes a short-lived `level.json` under `~/.local/state/agiw/mem-guard/`. The directory is owner-only and the file is mode `0600`. A sandboxed memory-guard caller can use this file for up to three seconds when it cannot read the counters directly. The sampler never renews the file from an older file reading or fallback.

`mem-guard status` reports one sample. When high swap use is its only TIGHT signal, `mem-guard admit` can take 5.1 seconds for a second direct kernel sample, even with `--wait 0`. Heavy work is admitted in that special case only if pressure and headroom remain healthy and swap use and swapouts do not grow. Missing counters, fallback data, or another TIGHT reason still refuse admission. Use the `admit` exit code as the gate; `status` is informational.

## Linking with the Windows edition

The inspector, chip, Sources and map labels below describe the earlier dashboard at `/`; the native `/monitor` page has a separate map and details view.

The [Windows edition](../windows/README.md) and this Mac can exchange status files through the shared folder. Reading the PC is always on and read-only. Whatever the transport, what the panel shows is the PC's own report of its state, not a measurement made on this Mac. From the paired LAN peer link, when it is connected, the Windows PC inspector shows **From <host> · paired link**: the link proves which machine signed the report, not what that machine is doing. Otherwise the inspector shows **Unsigned report from <host>**, taken from the newest `llm-lab/status/agiw-peers/<host>.json` or `windows-status.json` observed in the last 30 s. Anyone who can write to the share can write such a file with a current time, so a share report is never called live: its **Windows** row under Sources reads `recorded` (the paired LAN feed reads `live`), and token rates read **<n> tok/s reported** on both paths. The PC's memory row keeps every level the PC emits (`ok`, `watch`, `tight`, `critical`). The map's Windows PC node then leads with **LINKED VIA LAN** (paired, signed) or **REPORTED VIA SHARE** (unsigned file), the PC edition's words for its Mac node, and with neither once the feed is stale. Inside that same 30 s window the PC chip leads with the PC's own report (**Reports 2 loaded · idle**, or **Reports idle** when space is short), and the node puts it after the link word in place of "worker advertised · inference unknown" while no dispatcher job or recent answer speaks for the PC. A report never makes the chip or node pulse; only a job in flight does. When the PC reports itself **down** or **degraded**, that word stays even in the shortest chip form (**Reports degraded**), an OK chip turns to its warning tone, and the node says **PC REPORTS DOWN** (or **PC REPORTS DEGRADED**) so it never reads as the link being down. The PC report panel also lists every graphics adapter the PC reports (the AMD card as well as the NVIDIA one), as whole-card load, not a running model.

The monitor never changes this Mac's peer-link state folder itself: it reads the control token and never tightens, repairs or rotates anything (that stays with the peer link). A running peer link (`peerLink` on, or `python3 peer_link.py run`) re-checks the folder and the token on every control request, the monitor's included, and repairs what it finds wrong. So the monitor contacts it only when the state folder and token need no repair. A running peer link also maintains its own trust store on its own schedule (every few seconds, whether or not anything asks): it tightens the `trusted` folder and quarantines an exposed pairing record. A status request from the monitor can make that maintenance happen a little sooner, but never causes anything the peer link would not do by itself; with no peer link running, the monitor changes nothing at all. No control token at all means no peer link is set up on this Mac: nothing is attempted and nothing is created, and the **Windows** row says only that the LAN link is not connected. Otherwise the LAN feed is unavailable, and the **Windows** source row says why while the share fallback still runs, in these cases:

- the token is unreadable or malformed;
- the token is readable by others, owned by another user, or a symbolic link;
- the token appears under a case-variant name;
- the state folder is not this user's, has any mode other than owner-only `0700` (`0750` and `0755` included), or carries an extended access list;
- the process on the peer-link port does not first prove it holds the token. Then nothing derived from the token is sent to it.

The share is read without following links: every folder from the share root down is opened descriptor-relatively, and `agiw-peers` is listed once, from its own descriptor, within 256 entries (the PC reader's own budget). A symbolically linked `agiw-peers` or status folder, an `agiw-peers` holding more than 256 entries, or one replaced while it is read makes the whole share feed unavailable, never a partial answer.

Options (`~/Library/Application Support/AGIW/config.json`):

```json
{ "publishStatus": true, "peerLink": true }
```

`publishStatus` writes this Mac's presence to `llm-lab/status/agiw-peers/<host>.json` every 10 s, where the PC edition shows the Mac node as reported via the share. It never writes `mac-status.json`, which belongs to the Mac status script. `peerLink` publishes the same presence and also starts the LAN peer link: this Mac announces itself on the LAN and serves its status, read-only, to machines paired with a typed PIN. Both are off by default. `--publish-status` and `--peer-link` turn an option on whatever the file says; `--config <path>` reads another file. The file must be a regular file owned by you and not writable by group or others (`chmod 600` it), holding a strict JSON object of at most 16 KB; `publishStatus` and `peerLink`, when present, must be `true` or `false`, and other keys are ignored. A UTF-8 byte order mark is accepted, as on the PC. A malformed file, a symbolic link, a file owned by another user, or one that group or others can write leaves both off and shows an **AGIW config** error under Sources naming the reason; the monitor still starts, and `--publish-status` / `--peer-link` still turn their options on. The LAN link starts after the monitor is serving; if it cannot start (a busy port, a damaged file in the peer-link state folder), Sources shows an **AGIW peer link (LAN)** error and everything else keeps running.

The presence file uses the PC's schema 1 shape (`kind: "agiw-peer"`, `platform: "macos"`, `edition: "mac"`): short host name, app version, observation time, health, Mac model IDs with loaded state and verified activity (a registry-style ID such as `publisher/model` as it is; a path-shaped ID, with more than one `/`, a model-file extension such as `.gguf` anywhere in a name (`.gguf.part` too), or a first folder such as `Users`, `home`, `private` or `var`, only as its final name cut before that extension, and not at all when that final name is an account name, as in `Users/alice`. A two-part relative path that looks like `publisher/model`, such as `alice/models`, cannot be told from one and is published as it is), GPU load, memory level, the loopback dashboard port and the files this Mac reads. It also carries `components`: this Mac's **Nisi** and **Jev** states as the monitor sees them (for example Nisi `ready`, `partial` or `needs-action`, Jev `configured` or `unavailable`, plus how long ago Jev last judged a route), each with a fixed description; a state the monitor cannot establish is published as `unknown`, never left out. Components reach both the share file and the paired LAN link (whose status allowlist carries only the `nisi` and `jev` entries, as short words and one age); the PC edition does not show them yet. The presence file reports Nisi and Jev; it does not start or route through them. It holds no prompts or keys, and no paths beyond that two-part case. When neither LM Studio inventory source answers, the Mac's model list is unknown, so no presence is written (the last file ages out after 30 s) rather than a list of zero models. Each write must first pass the LAN link's status rules and the PC reader's rules, then goes to a temp file in the same folder and is renamed over the old one, so a refused or failed write leaves the previous file. Temp files this Mac left behind more than five minutes earlier (a dropped share, a killed process) are removed before the next write. `llm-lab/status` must already exist on the mounted share, and a symbolically linked folder is refused. Writes run on one background thread: if the share hangs, Sources shows **AGIW presence (share)** as stuck and no further write is queued behind it.

Return to the [README](../README.md).
