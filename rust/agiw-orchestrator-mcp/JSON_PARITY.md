# JSON equality in the Rust port

The comparison sites below use paths relative to `src/`. The audit covers direct `Value` equality and comparisons through options, pairs and collections where CPython 3.13 compares dictionaries or numbers. It excludes arithmetic on native Rust numbers, serialized byte comparisons, null checks and Python identity checks such as `is True`.

`json.rs:65–95` compares object entries in order and distinguishes booleans, integers and floats. The port relies on those distinctions for exact-type checks. The four sites below now call `fleet_state::equal`, which matches object members by key, preserves array order and compares numbers by value.

## Differences reproduced against Python

| Rust comparison | Python reference | Can real input change the answer? | Differential test |
| --- | --- | --- | --- |
| `telemetry_router_owners.rs:345` compares a reread of `active.json` with the earlier record | `telemetry.py:1189` | Yes. A writer can reorder the record or change nested evidence from `1` to `true` or `1.0`. Rust returned `unknown` while Python kept `processing`. Changing the value to `2` still yields `unknown`. | `reread_route_equality` |
| `inference_collect.rs:1124` matches a lane's `machine` to a root's `id` through `remote_machines.rs:1070` | `remote_machines.py:540` | Yes for a supplied snapshot. Rust lost a lane with reordered nested identifiers containing `0` and `false`. The built-in registry emits string IDs. | `projected_lane_identity` |
| `peer_feed/summary.rs:585` compares two sources' `trust` values | `peer_feed.py:571` | Only with a supplied reader. Equivalent dictionaries made Python select the newer feed and Rust keep the older one. Built-in readers assign string labels. | `equivalent_feed_trust` |
| `telemetry_router_projection.rs:448` compares `routeId` with `runId` | `telemetry_router_projection.py:252` | Only with supplied projection values. Python promoted the matching route to `running` and Rust left it `unresolved`. The router validates string IDs. | `live_route_identity` |

## Comparisons left unchanged

Each row groups locations with the same reachability argument. These conclusions come from tracing producers and Python validation, unless a test is named above.

| Rust locations | Why ordinary input cannot produce an equality difference |
| --- | --- |
| `server/handler.rs:667,681–683` | The component action has one string field. The owner action checks two fields independently and Python requires an actual boolean for `reviewed` (`server.py:841–852`). |
| `online_code_repair/route.rs:189`, `telemetry_windows_worker.rs:354` | The required objects contain one fixed string field or no fields. Neither permits an ordering or numeric alternative. |
| `model_control.rs:464` | Reconciliation compares an internal status with its clone for the same operation. A caller cannot resubmit an equivalent reordered status. |
| `server/store.rs:485`, `invariant_pipeline/publisher.rs:270` | Expiration compares the previous state and reason with their clones or replacement string labels. |
| `telemetry_inventory_collect.rs:297`, `telemetry_inventory.rs:108` | The listener reader emits an integer PID and two strings. The status parser requires an integer port. A replacement callback could manufacture a float PID or port. |
| `inference_collect.rs:561,648,777,785`, `remote_machines.rs:621` | HTTP transports return integer status codes. A test double could supply `200.0`. |
| `inference_collect.rs:684` | Lane IDs come from the fixed lane definitions. Production supplies no numeric or dictionary keys here. |
| `activity/history.rs:330`, `activity/projection.rs:337–338,346`, `bundled_components.rs:392` | The active count is normalized. Archive versions, exit codes and model call counts require integers. |
| `agiw_status.rs:457`, `contract.rs:62,90`, `peer_feed/summary.rs:58,129`, `peer_feed/presence.rs:851` | Status and presence validators require integer schema versions and model totals. |
| `remote_machines.rs:254`, `machine_links.rs:442`, `model_control/journal.rs:84`, `nisi_v02.rs:917`, `windows_worker_receipt_check.rs:235,270` | The corresponding configuration, journal, inventory and receipt validators require integer versions. |
| `telemetry.rs:66,139,143`, `telemetry_live.rs:494`, `telemetry_online_code_mode.rs:36` | The active record, checkpoint, note and receipt require integer versions and sequence numbers. The note reader also requires an integer PID before `telemetry_router_owners.rs:40–49`. |
| `online_code_repair/nisi.rs:746`, `online_code_repair/route.rs:151,166,170,247,1004` | Readiness, route, checkpoint and repair evidence require integer versions and sequences. |
| `fleet_windows_admission.rs:146,191,195,200`, `speculative_telemetry.rs:195` | Admission requires integer versions and idle counts. Draft counts pass integer validation before comparison with zero. |
| `worker_service.rs:117–118`, `eci_fast_check.rs:721–728`, `eci_tuning/ingest.rs:123` | The permissive paths already handle `true` and `1.0`. The normalized tuning format requires an integer version. |
| `suite_monitor/cli.rs:245`, `fleet_repo_patch.rs:1501` | The exit code and edit counts are computed integers. |
| `mem_guard_policy.rs:248`, `mem_guard_registry.rs:468,505,581,592,962,1112,1142,1314,1328,1331,1374,1380,1445`, `online_code_repair/nisi.rs:314,342,346,348` | RAM sizes and registry IDs are validated integers. Process IDs, parent IDs and user IDs come from integer process records. |
| `eci_job_host/registry.rs:333`, `eci_jobs/dataset.rs:39`, `eci_jobs/journal.rs:42–43`, `eci_jobs.rs:478–479,485` | Versions, journal sequence, sample count and token limit require integers. Wall budgets use exact decimal strings. |
| `eci_fast_check.rs:494,602,654,952,1091,1245,1250,1426`, `eci_fast_check/runner.rs:536` | Versions and file sizes require integers. Attempt counts are generated integers. Chance, alpha and policy thresholds are decimal strings (`eci_fast_check.py:104`). |
| `eci_fast_check/assessment.rs:367,376,724`, `eci_fast_check_adapter.rs:259,363,374,390`, `eci_fast_check_adapter/scoring.rs:178` | Model counts, file sizes, epoch counts, context sizes, slot counts and memory readings are validated or generated as integers. |

## Other candidate sites

The following operands look unconstrained at the comparison site. Their producers or the other operand limit them to text, optional text or collections of text. Reordering an object or mixing numeric types cannot change the answer on that path.

| Rust locations | Operand contract |
| --- | --- |
| `activity/active.rs:198,204,221`, `activity/readers.rs:229–230`, `activity/history.rs:190,194–195`, `activity/projection.rs:137,143–144,178,279,344`, `invariant_two_sided.rs:95,99–100`, `invariant_pipeline.rs:708` | Run, attempt and source IDs, layout, hashes, status and reason labels |
| `telemetry.rs:140–142`, `telemetry_router_observation.rs:445,538,559,565`, `online_code_repair/route.rs:173,183–184` | Run IDs, stage and hashes |
| `telemetry_inventory.rs:590–591,637,662,680,723–724,767,794`, `model_control/inventory.rs:129,157`, `auto_unload.rs:823,828`, `online_code_repair/nisi.rs:1253` | Model names and keys, instance IDs and operation IDs |
| `vendor_sync.rs:489,495,500` | Manifest metadata, license and Node requirement |
| `eci_fast_check.rs:685,775,800,860,1025,1132–1133,1231,1310,1404`, `eci_fast_check/runner.rs:109–110,116,165,635`, `eci_fast_check/assessment.rs:366,371`, `eci_fast_check_adapter.rs:213,271,350,356` | Validated benchmark, item and model names, IDs, hashes, source strings and quantization labels |

`fleet_jev.rs:314–327` already uses Python equality for request and evidence dictionaries. `fleet_router_client.rs:123` has its own Python comparison routine. Canonical JSON and file readback checks compare strings or bytes.
