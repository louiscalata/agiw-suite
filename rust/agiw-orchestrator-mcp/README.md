# agiw-orchestrator-mcp

AGIW Suite monitors machines that run local models. This Unix-only [crate](Cargo.toml) builds a library and several programs, including these two.

- `agiw-orchestrator` lets a client plan work, queue tasks and read results. It uses the Model Context Protocol (MCP), a way for clients to call tools.
- `mem-guard` checks whether the Mac has enough memory for a task. It can watch memory pressure and pause or resume registered jobs.

The [library](#modules) also covers monitoring, job routing and machine pairing. The crate uses the Rust standard library and [agiw-posix-sys](../agiw-posix-sys/README.md). Only that second crate may use `unsafe` code to call the operating system directly.

## Mac release and source checkout

The [Mac app 1.2.0 (build 16)](../../docs/status.md#release-status) includes the `agiw-orchestrator` MCP server 0.1.0 at `Contents/MacOS/agiw-orchestrator`. That binary is signed with the app and is not a separate download. In that release, lane defaults are compiled into the binary from `preview-pilot/fleet-workers.json`.

The Mac build scripts freeze both crates’ full source trees and always build the MCP server. Both scripts compile the [lane defaults](#checkout-root) into the executable and leave the lane file out of the app’s resources. A checkout around the app cannot change those defaults.

The `agiw-orchestrator` command installed by [Python packaging](../../pyproject.toml) runs [the Python server](../../agiw/orchestrator_mcp.py). The Mac app launches [`server.py`](../../server.py) by default. Building with `MONITOR_SERVER=rust` adds `agiw-monitor` and `agiw-status` and selects the Rust observer. See the [build inputs and manifest](../../docs/rust-cutover-draft.md#build-inputs-and-manifest).

For development, start with the [checkout root](#checkout-root), [parity tests](#parity-tests) and [commands for both crates](#run-the-checks).

## Run

From `rust/agiw-orchestrator-mcp`, name the program you want to run.

```sh
cargo run --release --locked --bin agiw-orchestrator -- --help
cargo run --release --locked --bin mem-guard -- --help
```

Try a local `ping` over standard input and output. The orchestrator reads one request per line. It uses JSON, a text format, for requests and replies.

```sh
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"ping"}' |
  cargo run --release --locked --bin agiw-orchestrator -- --stdio --no-auth
```

The reply should be `{"jsonrpc":"2.0","id":1,"result":{}}`. The server accepts `--no-auth` only with `--stdio`.

The orchestrator can also serve web requests over HTTP. It listens on a loopback address, which only this machine can reach. Use `--token-file` to point to a private file containing the access token. Ctrl-C exits with status 0 in HTTP mode.

## Checkout root

When `status` first needs a worker default from a `--fleet-config` entry, [`Orchestrator::for_executable`](src/orchestrator.rs) selects the source for the lifetime of the server. [Discovery](src/checkout.rs) starts at the resolved executable, independent of the working directory and `--root`.

The server treats `Contents/MacOS` as an app location when the enclosing directory ends in `.app` or `Contents` has `Resources` or `Info.plist`. This also applies when a symlink launches the app’s server.

In an app, the server checks only `Contents/Resources/preview-pilot/fleet-workers.json`. No checkout markers are needed. A missing file selects the compiled copy. An unreadable or invalid file, a broken link or a link outside `Contents` produces a configuration error.

Outside an app, the server walks upward looking for [`bundle_nisi.py`](../../bundle_nisi.py) and a [`pyproject.toml`](../../pyproject.toml) whose `[project]` name is `agiw`.

- The nearest directory with both markers wins. The server reads [`preview-pilot/fleet-workers.json`](../../preview-pilot/fleet-workers.json) there on every lookup. Missing or invalid data produces the same configuration error as in Python.
- If discovery finds no valid checkout, a lone `bundle_nisi.py`, an invalid project manifest beside it, or an `agiw` manifest missing its companion module produces a configuration error.
- With no AGIW checkout markers, the server reads the copy of the router file compiled into the executable. Tool schemas are already part of the executable. Explicit fleet configuration files still come from disk.

Other programs retain their own checkout requirements. `mem-guard` needs no checkout.

The `--root` option selects a separate directory for queued tasks, results and receipts. A receipt records what happened to a task.

## Parity tests

A parity test gives Rust and Python the same inputs. The Python process is the **oracle**. Its output tells the test what to expect. The suites import Python modules from this checkout. Use **CPython 3.13.18**, the version pinned in CI. Even a different patch release can change parsing or error messages.

Use [`tests/oracle_io`](tests/oracle_io/mod.rs) to send requests to the oracle and read its replies. For a whole batch of inputs, [`tests/oracle_batch`](tests/oracle_batch/mod.rs) uses the same child process code.

- `oracle_io::python()` finds `python3` on `PATH` and returns its absolute path. Pass that path to the command that starts the child.
- The helper starts the child in its own process group. This separates it from signals sent to the test runner’s group.
- If a read or write fails, the helper reports the child’s process ID, exit status and standard error (`stderr`). It also reports a missing or incomplete reply. If the child has no exit status after two seconds, the report says it is still running or gives the wait error.

Some children started by the bare name `python3` intermittently received `SIGKILL`, a signal that ends a process immediately. The sender is unknown. The test used to report only a broken pipe, meaning the child had stopped reading requests. The helper now shows what happened to the child.

Some older checks that run a single command still call `python3` by name. The [POSIX tests](../agiw-posix-sys/tests/posix_sys.rs) are one example.

For a new suite, put the Python code in `tests/<name>.pyfragment` and load it with `include_str!`. Compare return values, exception classes and messages exactly. For commands, also compare standard output, standard error and exit status.

Set `AGIW_FUZZ_SEED` to repeat a sequence of generated inputs. Set `AGIW_FUZZ_CASES` to change how many inputs a suite generates.

## Run the checks

Start at the checkout root. Use Rust 1.89 or later with rustfmt and Clippy. On a Mac, install CPython 3.13.18 with `uv python install 3.13.18`. Put its directory first on `PATH`, ahead of Cargo and the system tools. This example uses the default installation directory for `uv` on an Apple silicon Mac. Adjust the first directory if your installation is elsewhere.

```sh
export PATH="$HOME/.local/share/uv/python/cpython-3.13.18-macos-aarch64-none/bin:$HOME/.cargo/bin:$PATH"
(
  set -e
  python3 -c 'import sys; assert sys.implementation.name == "cpython" and sys.version_info[:3] == (3, 13, 18)'
  for crate in agiw-posix-sys agiw-orchestrator-mcp; do
    (
      cd "rust/$crate"
      cargo fmt --check
      cargo clippy --all-targets --locked -- -D warnings
      cargo test --release --locked
    )
  done
)
```

`cargo fmt --check` verifies formatting. Clippy checks the code and treats warnings as errors. The last command runs the release tests with the dependency versions in `Cargo.lock`. To run only the documentation tests, use `cargo test --release --locked --doc` in each crate.

On macOS, [`tests/mem_guard_registry_parity.rs`](tests/mem_guard_registry_parity.rs) runs zero tests. That suite is compiled only on Linux.

## NOT_RUN

These checks did not run for phase 4.

| Check | Reason |
| --- | --- |
| Opus, Fable and Mythos API reviews | The reviews hit API limits and the gateway was down. |
| Gemini Neon review | The quota was exhausted. |
| Free pool and Colab reviews | The configuration files were absent. |
| Windows runtime tests | No Windows runner was used. |
| Windows target checks | The Windows targets were not installed. |

## Modules

Each row lists a file under [`src/`](src/) and the source it follows. A module can port just part of a Python file. Paths starting with `Lib/`, `Modules/`, `Objects/` or `Python/` refer to the CPython source tree. Some built-in Python operations are written in C.

A **worker** is a program that runs a job on a machine. A **route** selects where a model request goes. Nisi runs a sequence of steps for a job. Jev reviews tasks. The **free pool** is a project with a daily allowance for model requests.

### Programs and task requests

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`lib.rs`](src/lib.rs) | Exposes the Rust modules and forbids unsafe code. | Rust only |
| [`checkout.rs`](src/checkout.rs) | Finds the checkout that contains the running program. | Rust equivalent of the module directory in [`bundle_nisi.py`](../../bundle_nisi.py) |
| [`main.rs`](src/main.rs) | Starts the orchestrator over standard input and output or HTTP. | [`agiw/orchestrator_mcp.py`](../../agiw/orchestrator_mcp.py) |
| [`orchestrator.rs`](src/orchestrator.rs) | Plans and queues tasks, reports status and retrieves results. | [`agiw/orchestrator_mcp.py`](../../agiw/orchestrator_mcp.py) |
| [`orchestrator_bundle.rs`](src/orchestrator_bundle.rs) | Limits lane file discovery to the Mac app’s resources. | [`agiw/fleet_local_pilot.py`](../../agiw/fleet_local_pilot.py) |
| [`orchestrator_launch.rs`](src/orchestrator_launch.rs) | Selects the free-pool caller. | [`agiw/free_pool_lane.py`](../../agiw/free_pool_lane.py) |
| [`json_rpc.rs`](src/json_rpc.rs) | Routes JSON requests to tools and builds replies. | [`agiw/orchestrator_mcp.py`](../../agiw/orchestrator_mcp.py) |
| [`stdio.rs`](src/stdio.rs) | Reads one request per line and writes each reply to standard output. | [`agiw/orchestrator_mcp.py`](../../agiw/orchestrator_mcp.py) |
| [`http.rs`](src/http.rs) | Serves local HTTP requests and checks who may send them. | [`agiw/orchestrator_mcp.py`](../../agiw/orchestrator_mcp.py), `Lib/http/server.py` |
| [`free_pool_lane.rs`](src/free_pool_lane.rs) | Prepares a task for the free pool and interprets the caller’s reply. | [`agiw/free_pool_lane.py`](../../agiw/free_pool_lane.py), [`agiw/orchestrator_mcp.py`](../../agiw/orchestrator_mcp.py) |
| [`free_pool_call.rs`](src/free_pool_call.rs) | Checks project rules and usage limits before making a model request. | [`agiw/free_pool_call.py`](../../agiw/free_pool_call.py) |
| [`secret_scan.rs`](src/secret_scan.rs) | Rejects text that looks like a secret or a raw log. | [`agiw/free_pool_lane.py`](../../agiw/free_pool_lane.py) |

### Machine setup and commands

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`__main__.rs`](src/__main__.rs) | Passes the arguments for `python -m agiw` to the command handler. | [`agiw/__main__.py`](../../agiw/__main__.py), [`agiw/cli.py`](../../agiw/cli.py) |
| [`cli.rs`](src/cli.rs) | Runs commands to pair machines and inspect their status. | [`agiw/cli.py`](../../agiw/cli.py), [`peer_link.py`](../../peer_link.py) |
| [`cli/parser.rs`](src/cli/parser.rs) | Defines the commands, options and help text. | [`agiw/cli.py`](../../agiw/cli.py) |
| [`cli/purge.rs`](src/cli/purge.rs) | Plans which files to remove during uninstall and checks confirmation. | [`agiw/cli.py`](../../agiw/cli.py) |
| [`contract.rs`](src/contract.rs) | Converts verified status reports into rows for the monitor. | [`agiw/contract.py`](../../agiw/contract.py), [`peer_link.py`](../../peer_link.py) |
| [`doctor.rs`](src/doctor.rs) | Checks the state directory, network ports and pairing setup. | [`agiw/doctor.py`](../../agiw/doctor.py) |
| [`machine_links.rs`](src/machine_links.rs) | Plans transfers between machines with a configured connection. | [`agiw/machine_links.py`](../../agiw/machine_links.py) |
| [`redact.rs`](src/redact.rs) | Hides private details in paths and command output. | [`agiw/redact.py`](../../agiw/redact.py) |
| [`service.rs`](src/service.rs) | Manages the service that starts `agiw serve` at login. | [`agiw/service.py`](../../agiw/service.py) |
| [`state_lock.rs`](src/state_lock.rs) | Prevents two processes from changing the same state directory at once. | [`agiw/state_lock.py`](../../agiw/state_lock.py) |

### Workers and job routing

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`fleet.rs`](src/fleet.rs) | Loads worker settings and checks which workers are ready. | [`agiw/fleet_router_client.py`](../../agiw/fleet_router_client.py), [`agiw/fleet_local_pilot.py`](../../agiw/fleet_local_pilot.py), [`agiw/windows_worker.py`](../../agiw/windows_worker.py) |
| [`fleet_state.rs`](src/fleet_state.rs) | Combines worker reports into a view of the available machines. | [`fleet_state.py`](../../fleet_state.py) |
| [`fleet_local_pilot.rs`](src/fleet_local_pilot.rs) | Runs a sample job through Nisi and a local model. | [`agiw/fleet_local_pilot.py`](../../agiw/fleet_local_pilot.py) |
| [`fleet_routing_plan.rs`](src/fleet_routing_plan.rs) | Selects eligible workers without sending them a job. | [`agiw/fleet_routing_plan.py`](../../agiw/fleet_routing_plan.py), [`agiw/fleet_local_pilot.py`](../../agiw/fleet_local_pilot.py) |
| [`fleet_repo_patch.rs`](src/fleet_repo_patch.rs) | Limits proposed edits to approved files and applies the edits. | [`agiw/fleet_repo_patch.py`](../../agiw/fleet_repo_patch.py) |
| [`fleet_jev.rs`](src/fleet_jev.rs) | Asks Jev to assess a proposed task and checks the reply. | [`agiw/fleet_jev.py`](../../agiw/fleet_jev.py) |
| [`fleet_jev_task.rs`](src/fleet_jev_task.rs) | Runs the Jev command to review a plan and its result. | [`agiw/fleet_jev_task.py`](../../agiw/fleet_jev_task.py) |
| [`fleet_windows_admission.rs`](src/fleet_windows_admission.rs) | Uses saved status to decide whether Windows can accept a job. | [`agiw/fleet_windows_admission.py`](../../agiw/fleet_windows_admission.py) |
| [`windows_worker.rs`](src/windows_worker.rs) | Checks incoming jobs and runs one job at a time. | [`agiw/windows_worker.py`](../../agiw/windows_worker.py) |
| [`windows_worker_receipt_check.rs`](src/windows_worker_receipt_check.rs) | Verifies a saved job result against the job and its source revision. | [`agiw/windows_worker_receipt_check.py`](../../agiw/windows_worker_receipt_check.py) |
| [`worker_service.rs`](src/worker_service.rs) | Prepares or installs the macOS login service for a worker. | [`agiw/worker_service.py`](../../agiw/worker_service.py), [`agiw/fleet_local_pilot.py`](../../agiw/fleet_local_pilot.py) |

### Monitor and status pages

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`agiw_status.rs`](src/agiw_status.rs) | Reads the local monitor’s summary for the Mac and PC. | [`agiw_status.py`](../../agiw_status.py) |
| [`server.rs`](src/server.rs) | Checks which observations are current enough to show in the monitor. | [`server.py`](../../server.py), [`online_code_repair.py`](../../online_code_repair.py) |
| [`server/cli.rs`](src/server/cli.rs) | Reads the monitor’s startup options and permission for local controls. | [`server.py`](../../server.py) |
| [`server/launch.rs`](src/server/launch.rs) | Starts the monitor and watches for its parent process to exit. | [`server.py`](../../server.py) |
| [`server/handler.rs`](src/server/handler.rs) | Serves pages, status updates and control requests. | [`server.py`](../../server.py) |
| [`server/control.rs`](src/server/control.rs) | Checks memory and model routing before allowing a control request. | [`server.py`](../../server.py), [`telemetry.py`](../../telemetry.py) |
| [`server/peer.rs`](src/server/peer.rs) | Starts and stops the optional connection to other machines. | [`server.py`](../../server.py) |
| [`server/sample.rs`](src/server/sample.rs) | Collects a new set of readings for the monitor. | [`server.py`](../../server.py) |
| [`server/store.rs`](src/server/store.rs) | Keeps the latest readings and wakes readers when they change. | [`server.py`](../../server.py) |
| [`live_feed.rs`](src/live_feed.rs) | Refreshes the affected readings when a source file changes. | [`live_feed.py`](../../live_feed.py) |
| [`machine_state.rs`](src/machine_state.rs) | Summarizes each machine and marks missing readings as unknown. | [`machine_state.py`](../../machine_state.py) |
| [`suite_monitor.rs`](src/suite_monitor.rs) | Combines and caches status reports from local and hosted tools. | [`suite_monitor.py`](../../suite_monitor.py) |
| [`suite_monitor/cli.rs`](src/suite_monitor/cli.rs) | Prints the combined report from the command line. | [`suite_monitor.py`](../../suite_monitor.py) |
| [`suite_lanes_frontier.rs`](src/suite_lanes_frontier.rs) | Reads local activity records for hosted models and tools. | [`suite_lanes_frontier.py`](../../suite_lanes_frontier.py) |
| [`suite_lanes_local.rs`](src/suite_lanes_local.rs) | Checks model servers running on this machine. | [`suite_lanes_local.py`](../../suite_lanes_local.py) |

### Activity and measurements

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`activity/mod.rs`](src/activity/mod.rs) | Checks whether task records describe the same run. | [`activity.py`](../../activity.py) |
| [`activity/active.rs`](src/activity/active.rs) | Identifies which tasks are still active. | [`activity.py`](../../activity.py) |
| [`activity/history.rs`](src/activity/history.rs) | Combines active tasks with a limited number of recent runs. | [`activity.py`](../../activity.py) |
| [`activity/projection.rs`](src/activity/projection.rs) | Turns archived runs and saved results into monitor rows. | [`activity.py`](../../activity.py) |
| [`activity/readers.rs`](src/activity/readers.rs) | Reads active tasks, archived runs and saved results from disk. | [`activity.py`](../../activity.py), [`telemetry_records.py`](../../telemetry_records.py) |
| [`telemetry.rs`](src/telemetry.rs) | Interprets model routes, listening processes and Windows updates. | [`telemetry.py`](../../telemetry.py) |
| [`telemetry_live.rs`](src/telemetry_live.rs) | Samples running processes and local files with time and size limits. | [`telemetry.py`](../../telemetry.py), [`telemetry_records.py`](../../telemetry_records.py) |
| [`telemetry_live/tests.rs`](src/telemetry_live/tests.rs) | Checks file changes, command output and time limits against Python. | [`telemetry.py`](../../telemetry.py), [`telemetry_records.py`](../../telemetry_records.py) |
| [`telemetry_records.rs`](src/telemetry_records.rs) | Validates individual readings and calculates their age. | [`telemetry_records.py`](../../telemetry_records.py) |
| [`telemetry_inventory.rs`](src/telemetry_inventory.rs) | Combines model lists from LM Studio and its command line. | [`telemetry_inventory.py`](../../telemetry_inventory.py) |
| [`telemetry_router_projection.rs`](src/telemetry_router_projection.rs) | Shows running and queued tasks for each model route. | [`telemetry_router_projection.py`](../../telemetry_router_projection.py) |
| [`telemetry_windows_evidence.rs`](src/telemetry_windows_evidence.rs) | Checks Windows status updates and job records for signs of activity. | [`telemetry_windows_evidence.py`](../../telemetry_windows_evidence.py), [`speculative_telemetry.py`](../../speculative_telemetry.py) |
| [`client_models.rs`](src/client_models.rs) | Identifies models used by local clients from saved metadata. | [`client_models.py`](../../client_models.py) |
| [`gpu_probe.rs`](src/gpu_probe.rs) | Reads graphics processor use and memory on the Mac. | [`gpu_probe.py`](../../gpu_probe.py) |
| [`inference_collect.rs`](src/inference_collect.rs) | Collects measurements from local model servers. | [`inference_collect.py`](../../inference_collect.py), [`remote_machines.py`](../../remote_machines.py) |
| [`inference_collect/transport.rs`](src/inference_collect/transport.rs) | Limits the size and duration of requests to those servers. | [`inference_collect.py`](../../inference_collect.py) |
| [`inference_stats.rs`](src/inference_stats.rs) | Organizes measurements by model, machine and calling program. | [`inference_stats.py`](../../inference_stats.py) |
| [`local_callers.rs`](src/local_callers.rs) | Identifies local processes connected to the Mac model server. | [`local_callers.py`](../../local_callers.py), [`telemetry.py`](../../telemetry.py) |
| [`pair_status.rs`](src/pair_status.rs) | Reads NVIDIA PAIR status from files on the Mac. | [`pair_status.py`](../../pair_status.py) |
| [`remote_machines.rs`](src/remote_machines.rs) | Checks configured machine and model identities through local addresses. | [`remote_machines.py`](../../remote_machines.py), [`speculative_config.py`](../../speculative_config.py) |
| [`pc_tunnel.rs`](src/pc_tunnel.rs) | Manages the secure connection that forwards local requests to the PC. | [`pc_tunnel.py`](../../pc_tunnel.py) |
| [`windows_probe.rs`](src/windows_probe.rs) | Checks whether a Windows worker can answer a model request. | [`windows_probe.py`](../../windows_probe.py) |

### Memory guard

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`mem_guard.rs`](src/mem_guard.rs) | Decides how to report memory pressure and whether a task may start. | [`mem_guard.py`](../../mem_guard.py) |
| [`mem_guard_main.rs`](src/mem_guard_main.rs) | Connects the `mem-guard` program to the Mac’s readings and notifications. | [`mem_guard.py`](../../mem_guard.py), [`mem_guard_events.py`](../../mem_guard_events.py), [`mem_guard_probes.py`](../../mem_guard_probes.py) |
| [`mem_guard_cli.rs`](src/mem_guard_cli.rs) | Parses and runs the memory guard commands. | [`mem_guard.py`](../../mem_guard.py), [`mem_guard_probes.py`](../../mem_guard_probes.py) |
| [`mem_guard_common.rs`](src/mem_guard_common.rs) | Checks numbers, text and permissions on private files. | [`mem_guard_common.py`](../../mem_guard_common.py), [`mem_guard.py`](../../mem_guard.py), [`mem_guard_policy.py`](../../mem_guard_policy.py) |
| [`mem_guard_consumers.rs`](src/mem_guard_consumers.rs) | Groups processes by memory use and suggests ways to free memory. | [`mem_guard_consumers.py`](../../mem_guard_consumers.py) |
| [`mem_guard_events.rs`](src/mem_guard_events.rs) | Records memory events and prepares desktop notifications. | [`mem_guard_events.py`](../../mem_guard_events.py) |
| [`mem_guard_hooks.rs`](src/mem_guard_hooks.rs) | Identifies shell commands that need a memory check. | [`mem_guard.py`](../../mem_guard.py) |
| [`mem_guard_policy.rs`](src/mem_guard_policy.rs) | Applies configured memory limits to requests for new work. | [`mem_guard_policy.py`](../../mem_guard_policy.py) |
| [`mem_guard_probes.rs`](src/mem_guard_probes.rs) | Reads memory use, disk space used as memory and process details on macOS. | [`mem_guard_probes.py`](../../mem_guard_probes.py), [`mem_guard.py`](../../mem_guard.py) |
| [`mem_guard_registry.rs`](src/mem_guard_registry.rs) | Tracks registered jobs and verifies process identities before sending signals. | [`mem_guard.py`](../../mem_guard.py) |
| [`mem_guard_watchdog.rs`](src/mem_guard_watchdog.rs) | Decides when to warn, pause registered jobs or resume them. | [`mem_guard.py`](../../mem_guard.py) |

### Loading and unloading models

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`model_control.rs`](src/model_control.rs) | Coordinates requests to load or unload a model in LM Studio. | [`model_control.py`](../../model_control.py), [`speculative_launch.py`](../../speculative_launch.py) |
| [`model_control/cli.rs`](src/model_control/cli.rs) | Finds the LM Studio command and runs it with a time limit. | [`model_control.py`](../../model_control.py) |
| [`model_control/inventory.rs`](src/model_control/inventory.rs) | Checks available memory and verifies which model actually loaded. | [`model_control.py`](../../model_control.py) |
| [`model_control/journal.rs`](src/model_control/journal.rs) | Records each requested change so interrupted operations can be checked later. | [`durable_model_journal.py`](../../durable_model_journal.py), [`model_control.py`](../../model_control.py) |
| [`durable_model_journal.rs`](src/durable_model_journal.rs) | Rejects duplicate fields and invalid numbers in the model journal. | [`durable_model_journal.py`](../../durable_model_journal.py) |
| [`auto_unload.rs`](src/auto_unload.rs) | Schedules automatic unloading of idle models when enabled. | [`auto_unload.py`](../../auto_unload.py) |
| [`auto_unload/files.rs`](src/auto_unload/files.rs) | Reads settings and records when models are unloaded. | [`auto_unload.py`](../../auto_unload.py) |
| [`auto_unload/gates.rs`](src/auto_unload/gates.rs) | Checks whether current activity or missing information should prevent an unload. | [`auto_unload.py`](../../auto_unload.py) |
| [`auto_unload/observe.rs`](src/auto_unload/observe.rs) | Tracks how long each loaded model has been idle. | [`auto_unload.py`](../../auto_unload.py) |
| [`speculative_config.rs`](src/speculative_config.rs) | Checks settings for using a second model to draft text. | [`speculative_config.py`](../../speculative_config.py) |
| [`speculative_launch.rs`](src/speculative_launch.rs) | Adds draft model options when starting or loading a model. | [`speculative_launch.py`](../../speculative_launch.py) |
| [`speculative_telemetry.rs`](src/speculative_telemetry.rs) | Reports how much draft text the main model accepted. | [`speculative_telemetry.py`](../../speculative_telemetry.py) |

### Pairing machines

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`peer_link.rs`](src/peer_link.rs) | Checks local network addresses and messages used to discover machines. | [`peer_link.py`](../../peer_link.py) |
| [`peer_link/cli.rs`](src/peer_link/cli.rs) | Runs pairing and status commands. | [`peer_link.py`](../../peer_link.py) |
| [`peer_link/client.rs`](src/peer_link/client.rs) | Requests status from another machine and verifies its reply. | [`peer_link.py`](../../peer_link.py) |
| [`peer_link/crypto.rs`](src/peer_link/crypto.rs) | Uses the pairing code to establish trust and authenticate messages. | [`peer_link.py`](../../peer_link.py) |
| [`peer_link/link.rs`](src/peer_link/link.rs) | Manages invitations, paired machines and periodic status requests. | [`peer_link.py`](../../peer_link.py) |
| [`peer_link/server.rs`](src/peer_link/server.rs) | Handles incoming pairing, status and control requests. | [`peer_link.py`](../../peer_link.py) |
| [`peer_link/status.rs`](src/peer_link/status.rs) | Selects the status fields a machine can share. | [`peer_link.py`](../../peer_link.py) |
| [`peer_link/storage.rs`](src/peer_link/storage.rs) | Protects saved pairing records and checks their file permissions. | [`peer_link.py`](../../peer_link.py) |
| [`peer_link/windows.rs`](src/peer_link/windows.rs) | Uses functions supplied by the caller to protect pairing records on Windows. | [`peer_link.py`](../../peer_link.py) |

### Sharing machine status

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`peer_feed.rs`](src/peer_feed.rs) | Defines how to read a machine report and describe a failed read. | [`peer_feed.py`](../../peer_feed.py), [`peer_link.py`](../../peer_link.py) |
| [`peer_feed/control.rs`](src/peer_feed/control.rs) | Requests reports from the local service that manages paired machines. | [`peer_feed.py`](../../peer_feed.py), [`peer_link.py`](../../peer_link.py) |
| [`peer_feed/control/transport.rs`](src/peer_feed/control/transport.rs) | Sends local HTTP requests and limits the size of each reply. | [`peer_link.py`](../../peer_link.py), `Lib/http/client.py` |
| [`peer_feed/files.rs`](src/peer_feed/files.rs) | Checks shared directories and writes machine reports safely. | [`peer_feed.py`](../../peer_feed.py) |
| [`peer_feed/presence.rs`](src/peer_feed/presence.rs) | Builds the Mac report that other machines can read. | [`peer_feed.py`](../../peer_feed.py) |
| [`peer_feed/presence/plist.rs`](src/peer_feed/presence/plist.rs) | Reads the Mac app version from its settings file. | [`peer_feed.py`](../../peer_feed.py), `Lib/plistlib.py` |
| [`peer_feed/publisher.rs`](src/peer_feed/publisher.rs) | Schedules updates to the shared machine report. | [`peer_feed.py`](../../peer_feed.py) |
| [`peer_feed/readers.rs`](src/peer_feed/readers.rs) | Reads reports from paired machines or a shared folder. | [`peer_feed.py`](../../peer_feed.py) |
| [`peer_feed/summary.rs`](src/peer_feed/summary.rs) | Checks report age and summarizes each machine’s status. | [`peer_feed.py`](../../peer_feed.py), [`peer_link.py`](../../peer_link.py) |

### Model comparisons

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`eci_fast_check.rs`](src/eci_fast_check.rs) | Builds a model comparison plan and validates the results. | [`eci_fast_check.py`](../../eci_fast_check.py) |
| [`eci_fast_check/assessment.rs`](src/eci_fast_check/assessment.rs) | Compares results with a reference model and estimates uncertainty. | [`eci_fast_check.py`](../../eci_fast_check.py) |
| [`eci_fast_check/runner.rs`](src/eci_fast_check/runner.rs) | Runs the plan and saves progress between questions. | [`eci_fast_check.py`](../../eci_fast_check.py) |
| [`eci_fast_check/values.rs`](src/eci_fast_check/values.rs) | Reads typed values from comparison records. | [`eci_fast_check.py`](../../eci_fast_check.py) |
| [`eci_fast_check_adapter.rs`](src/eci_fast_check_adapter.rs) | Connects a comparison plan to a selected model server. | [`eci_fast_check_adapter.py`](../../eci_fast_check_adapter.py) |
| [`eci_fast_check_adapter/scoring.rs`](src/eci_fast_check_adapter/scoring.rs) | Builds questions and extracts answers for scoring. | [`eci_fast_check_adapter.py`](../../eci_fast_check_adapter.py) |
| [`eci_fast_check_adapter/transport.rs`](src/eci_fast_check_adapter/transport.rs) | Sends requests to the model server and identifies errors worth retrying. | [`eci_fast_check_adapter.py`](../../eci_fast_check_adapter.py) |
| [`eci_job_host.rs`](src/eci_job_host.rs) | Builds the job runner from an explicit configuration file. | [`eci_job_host.py`](../../eci_job_host.py) |
| [`eci_job_host/registry.rs`](src/eci_job_host/registry.rs) | Reads the machines and models available for checks. | [`remote_machines.py`](../../remote_machines.py), [`speculative_config.py`](../../speculative_config.py) |
| [`eci_job_routes.rs`](src/eci_job_routes.rs) | Answers read-only HTTP requests about check jobs. | [`eci_job_routes.py`](../../eci_job_routes.py) |
| [`eci_jobs.rs`](src/eci_jobs.rs) | Validates job requests against allowed models and budgets. | [`eci_jobs.py`](../../eci_jobs.py) |
| [`eci_jobs/dataset.rs`](src/eci_jobs/dataset.rs) | Adds completed checks to a dataset. | [`eci_jobs.py`](../../eci_jobs.py) |
| [`eci_jobs/engine.rs`](src/eci_jobs/engine.rs) | Previews, queues, runs, resumes and cancels check jobs. | [`eci_jobs.py`](../../eci_jobs.py) |
| [`eci_jobs/journal.rs`](src/eci_jobs/journal.rs) | Rebuilds job status from saved events. | [`eci_jobs.py`](../../eci_jobs.py) |

### Choosing model settings

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`eci_tuning.rs`](src/eci_tuning.rs) | Defines the settings and measurements used to compare runs. | [`eci_tuning.py`](../../eci_tuning.py) |
| [`eci_tuning/cli.rs`](src/eci_tuning/cli.rs) | Handles commands for importing and comparing results. | [`eci_tuning.py`](../../eci_tuning.py) |
| [`eci_tuning/dataset.rs`](src/eci_tuning/dataset.rs) | Checks the source and contents of a saved dataset. | [`eci_tuning.py`](../../eci_tuning.py) |
| [`eci_tuning/ingest.rs`](src/eci_tuning/ingest.rs) | Imports accepted results and records why others were rejected. | [`eci_tuning.py`](../../eci_tuning.py) |
| [`eci_tuning/input.rs`](src/eci_tuning/input.rs) | Reads input files and decodes their fields. | [`eci_tuning.py`](../../eci_tuning.py) |
| [`eci_tuning/normalize.rs`](src/eci_tuning/normalize.rs) | Converts runs to a common format and checks their origin. | [`eci_tuning.py`](../../eci_tuning.py) |
| [`eci_tuning/policy.rs`](src/eci_tuning/policy.rs) | Selects a model route and previews or saves policy changes. | [`eci_tuning.py`](../../eci_tuning.py) |
| [`eci_tuning/ranking.rs`](src/eci_tuning/ranking.rs) | Ranks comparable runs and recommends model settings. | [`eci_tuning.py`](../../eci_tuning.py) |
| [`eci_tuning/unified_diff.rs`](src/eci_tuning/unified_diff.rs) | Shows the lines a proposed policy change would add or remove. | [`eci_tuning.py`](../../eci_tuning.py), `Lib/difflib.py` |

### Build inputs and Nisi

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`bundle_nisi.rs`](src/bundle_nisi.rs) | Verifies and copies the selected Nisi release for the app. | [`bundle_nisi.py`](../../bundle_nisi.py) |
| [`build_glue.rs`](src/build_glue.rs) | Ports the embedded Python for freezing inputs, replacing the app, writing the release manifest and configuring the login agent. | [`build.sh`](../../build.sh), [`package-release.sh`](../../package-release.sh), [`login-agent.sh`](../../login-agent.sh) |
| [`bundled_components.rs`](src/bundled_components.rs) | Inspects the bundled files and runs the requested offline check. | [`bundled_components.py`](../../bundled_components.py) |
| [`freeze_build_inputs.rs`](src/freeze_build_inputs.rs) | Copies checked build inputs without following symbolic links. | [`freeze_build_inputs.py`](../../freeze_build_inputs.py) |
| [`nisi_release_pin.rs`](src/nisi_release_pin.rs) | Compares the bundled Nisi version and file fingerprint with the upstream release. | [`nisi_release_pin.py`](../../nisi_release_pin.py) |
| [`nisi_v02.rs`](src/nisi_v02.rs) | Reports the installed Nisi model route and its latest saved result. Probes the bridge inventory when the repair tool requests it. | [`nisi_v02.py`](../../nisi_v02.py) |

### Online Code Mode checks and repairs

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`jev_connection.rs`](src/jev_connection.rs) | Tracks the result of an explicitly requested Jev connection check. | [`jev_connection.py`](../../jev_connection.py) |
| [`online_code_repair.rs`](src/online_code_repair.rs) | Diagnoses problems and manages requested repairs. | [`online_code_repair.py`](../../online_code_repair.py), [`telemetry.py`](../../telemetry.py) |
| [`online_code_repair/local.rs`](src/online_code_repair/local.rs) | Verifies local model servers and handles requests to restore them. | [`online_code_repair.py`](../../online_code_repair.py), [`telemetry.py`](../../telemetry.py) |
| [`online_code_repair/nisi.rs`](src/online_code_repair/nisi.rs) | Checks for active clients and loaded models before a Nisi repair. | [`online_code_repair.py`](../../online_code_repair.py) |
| [`online_code_repair/owner.rs`](src/online_code_repair/owner.rs) | Tracks child processes and prevents overlapping repairs. | [`online_code_repair.py`](../../online_code_repair.py), [`telemetry.py`](../../telemetry.py), [`telemetry_windows_evidence.py`](../../telemetry_windows_evidence.py) |
| [`online_code_repair/route.rs`](src/online_code_repair/route.rs) | Checks whether the selected model route is ready after a repair. | [`online_code_repair.py`](../../online_code_repair.py) |

### Offline monitor checks

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`invariant_dimensions.rs`](src/invariant_dimensions.rs) | Builds test cases for missing, stale and conflicting readings. | [`invariant_dimensions.py`](../../invariant_dimensions.py), [`telemetry_router_projection.py`](../../telemetry_router_projection.py), [`windows/agiw_win/probes_common.py`](../../windows/agiw_win/probes_common.py), [`windows/agiw_win/probes_workload.py`](../../windows/agiw_win/probes_workload.py), [`windows/agiw_win/collect.py`](../../windows/agiw_win/collect.py) |
| [`invariant_pipeline.rs`](src/invariant_pipeline.rs) | Feeds controlled inputs through the monitor’s data collection steps. | [`invariant_pipeline.py`](../../invariant_pipeline.py), [`telemetry.py`](../../telemetry.py), [`telemetry_inventory.py`](../../telemetry_inventory.py) |
| [`invariant_pipeline/fixtures.rs`](src/invariant_pipeline/fixtures.rs) | Builds sample activity, worker and routing records. | [`invariant_pipeline.py`](../../invariant_pipeline.py), [`telemetry_router_projection.py`](../../telemetry_router_projection.py) |
| [`invariant_pipeline/journal.rs`](src/invariant_pipeline/journal.rs) | Reconstructs job activity from sample records. | [`invariant_pipeline.py`](../../invariant_pipeline.py), [`telemetry_windows_evidence.py`](../../telemetry_windows_evidence.py), [`telemetry.py`](../../telemetry.py) |
| [`invariant_pipeline/publisher.rs`](src/invariant_pipeline/publisher.rs) | Builds the reports the monitor would publish from sample readings. | [`server.py`](../../server.py), [`peer_feed.py`](../../peer_feed.py) |
| [`invariant_two_sided.rs`](src/invariant_two_sided.rs) | Derives expected results for both healthy and uncertain readings. | [`invariant_two_sided.py`](../../invariant_two_sided.py) |

### Python text and data formats

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`argparse.rs`](src/argparse.rs) | Parses command options and formats help and error messages. | `Lib/argparse.py`, `Lib/shutil.py` |
| [`textwrap.rs`](src/textwrap.rs) | Wraps lines of help text to fit the available width. | `Lib/textwrap.py` |
| [`json.rs`](src/json.rs) | Reads and writes JSON with Python’s number and string rules. | `Lib/json/decoder.py`, `Lib/json/encoder.py`, [`durable_model_journal.py`](../../durable_model_journal.py) |
| [`json/text.rs`](src/json/text.rs) | Preserves Python characters that Rust strings cannot store directly. | `Objects/unicodeobject.c`, `Objects/exceptions.c` |
| [`json_bytes.rs`](src/json_bytes.rs) | Detects the text encoding of JSON bytes before parsing them. | `Lib/json/__init__.py` |
| [`python_str.rs`](src/python_str.rs) | Reproduces Python string operations and file name conversions. | `Objects/unicodeobject.c`, `Lib/os.py`, [`server.py`](../../server.py) |
| [`python_casefold.rs`](src/python_casefold.rs) | Converts text for case-insensitive comparisons. | `Objects/unicodeobject.c`, [`eci_fast_check.py`](../../eci_fast_check.py) |
| [`unicode_15_1.rs`](src/unicode_15_1.rs) | Supplies Python’s Unicode 15.1 tables for classifying characters. | `Modules/unicodedata.c`, `Objects/unicodectype.c` |

### Numbers and time

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`civil_time.rs`](src/civil_time.rs) | Converts elapsed time since 1970 into calendar dates and times. | `Lib/datetime.py` |
| [`fraction.rs`](src/fraction.rs) | Computes exact ratios of integers. | `Lib/fractions.py`, `Lib/numbers.py` |
| [`py_int.rs`](src/py_int.rs) | Performs arithmetic on integers larger than Rust’s fixed-size types. | `Objects/longobject.c`, [`telemetry.py`](../../telemetry.py) |
| [`python_datetime.rs`](src/python_datetime.rs) | Reads dates and times in Python’s supported ISO formats. | `Lib/_pydatetime.py`, [`eci_fast_check.py`](../../eci_fast_check.py) |
| [`python_decimal.rs`](src/python_decimal.rs) | Adjusts a score for chance using Python’s decimal rounding. | `Lib/_pydecimal.py`, [`eci_fast_check.py`](../../eci_fast_check.py) |
| [`python_sum.rs`](src/python_sum.rs) | Matches Python’s rounding when adding numbers. | `Python/bltinmodule.c`, `Modules/mathmodule.c` |

### Files, processes and networking

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`posix_path.rs`](src/posix_path.rs) | Joins and simplifies Unix paths and expands home directories. | `Lib/pathlib/_local.py`, `Lib/posixpath.py` |
| [`process.rs`](src/process.rs) | Runs child processes, captures output and enforces time limits. | `Lib/subprocess.py`, [`agiw/free_pool_lane.py`](../../agiw/free_pool_lane.py), [`mem_guard.py`](../../mem_guard.py) |
| [`urandom.rs`](src/urandom.rs) | Generates random bytes and creates private temporary directories. | `Lib/secrets.py`, `Lib/tempfile.py` |
| [`sha256.rs`](src/sha256.rs) | Computes a SHA-256 fingerprint of a sequence of bytes. | `Modules/sha2module.c` |
| [`http_client.rs`](src/http_client.rs) | Reads HTTP responses, including bodies sent in chunks. | `Lib/http/client.py`, `Lib/urllib/request.py`, [`telemetry.py`](../../telemetry.py) |
| [`ip_address.rs`](src/ip_address.rs) | Parses internet addresses and checks whether they point to this machine. | `Lib/ipaddress.py` |
| [`url_split.rs`](src/url_split.rs) | Separates a web address into its parts and validates the port. | `Lib/urllib/parse.py` |

<details>
<summary>Test modules declared in the source files</summary>

The `tests` modules check examples. The `verification` modules are optional Kani harnesses. CI does not run Kani, and this repository does not pin a Kani action. With Kani installed, those `#[cfg(kani)]` harnesses can be run separately with `cargo kani --lib` from `rust/agiw-orchestrator-mcp`. The first three rows link to test helpers stored under `tests/`.

| Module | What it does | Python source |
| --- | --- | --- |
| [`auto_unload::files::file_races`](tests/auto_unload_parity/file_races.rs) | Checks file replacements during automatic unload operations. | [`auto_unload.py`](../../auto_unload.py) |
| [`checkout::fixture`](tests/checkout/mod.rs) | Finds the checkout for library tests. | Rust test helper |
| [`mem_guard_main::checkout`](tests/checkout/mod.rs) | Finds the same checkout for memory guard tests. | Rust test helper |
| [`checkout::tests`](src/checkout.rs) | Checks that the nearest AGIW checkout wins and a missing checkout panics. | [`bundle_nisi.py`](../../bundle_nisi.py) |
| [`civil_time::tests`](src/civil_time.rs) | Checks known dates and transitions between days. | `Lib/datetime.py` |
| [`civil_time::verification`](src/civil_time.rs) | Optional Kani harness for converted date range; not run in CI. | `Lib/datetime.py` |
| [`eci_fast_check::runner::tests`](src/eci_fast_check/runner.rs) | Checks what happens when saving progress fails. | [`eci_fast_check.py`](../../eci_fast_check.py), [`test_eci_fast_check_run_check_golden.py`](../../test_eci_fast_check_run_check_golden.py) |
| [`free_pool_lane::tests`](src/free_pool_lane.rs) | Checks script replies, exit codes and the child process environment. | [`agiw/free_pool_lane.py`](../../agiw/free_pool_lane.py) |
| [`http::tests`](src/http.rs) | Checks request handling, time limits and local addresses. | [`agiw/orchestrator_mcp.py`](../../agiw/orchestrator_mcp.py), `Lib/http/server.py` |
| [`http::verification`](src/http.rs) | Optional Kani harness for digest comparison; not run in CI. | `Modules/_operator.c` |
| [`http_client::tests`](src/http_client.rs) | Checks response bodies and header values. | `Lib/http/client.py` |
| [`ip_address::tests`](src/ip_address.rs) | Checks which addresses Python accepts. | `Lib/ipaddress.py` |
| [`jev_connection::tests`](src/jev_connection.rs) | Checks time limits and simultaneous connection requests. | [`jev_connection.py`](../../jev_connection.py) |
| [`json::tests`](src/json.rs) | Checks parsing, number formatting and repeated field names. | `Lib/json/decoder.py`, `Lib/json/encoder.py` |
| [`json::verification`](src/json.rs) | Optional Kani harness for two ASCII bytes; not run in CI. | `Lib/json/__init__.py` |
| [`json_bytes::tests`](src/json_bytes.rs) | Checks the supported text encodings and escaped characters. | `Lib/json/__init__.py` |
| [`json_rpc::tests`](src/json_rpc.rs) | Checks request errors and session setup. | [`agiw/orchestrator_mcp.py`](../../agiw/orchestrator_mcp.py) |
| [`local_callers::tests`](src/local_callers.rs) | Checks program lookup and process output. | [`local_callers.py`](../../local_callers.py), [`telemetry.py`](../../telemetry.py) |
| [`mem_guard_main::tests`](src/mem_guard_main.rs) | Checks home directory handling and interruptible notifications. | [`mem_guard.py`](../../mem_guard.py), [`mem_guard_events.py`](../../mem_guard_events.py), `Lib/posixpath.py` |
| [`orchestrator::tests`](src/orchestrator.rs) | Checks task names, queue operations, status and refusals. | [`agiw/orchestrator_mcp.py`](../../agiw/orchestrator_mcp.py) |
| [`posix_path::tests`](src/posix_path.rs) | Checks how paths are joined, simplified and expanded. | `Lib/pathlib/_local.py`, `Lib/posixpath.py` |
| [`process::tests`](src/process.rs) | Checks output capture, time limits and failures to start. | `Lib/subprocess.py` |
| [`py_int::tests`](src/py_int.rs) | Checks integer addition and division. | `Objects/longobject.c` |
| [`python_str::tests`](src/python_str.rs) | Checks line breaks, numeric text and character types. | `Objects/unicodeobject.c` |
| [`python_str::verification`](src/python_str.rs) | Optional Kani harness for decimal digit values; not run in CI. | `Objects/unicodectype.c` |
| [`secret_scan::tests`](src/secret_scan.rs) | Checks rejection of secrets and raw log lines. | [`agiw/free_pool_lane.py`](../../agiw/free_pool_lane.py) |
| [`sha256::tests`](src/sha256.rs) | Checks fingerprints against published examples. | `Modules/sha2module.c` |
| [`stdio::tests`](src/stdio.rs) | Checks that requests get replies and notifications get none. | [`agiw/orchestrator_mcp.py`](../../agiw/orchestrator_mcp.py) |
| [`textwrap::tests`](src/textwrap.rs) | Checks where Python splits a line. | `Lib/textwrap.py` |
| [`urandom::tests`](src/urandom.rs) | Checks random string length and directory permissions. | `Lib/secrets.py`, `Lib/tempfile.py` |
| [`url_split::tests`](src/url_split.rs) | Checks how Python splits web addresses. | `Lib/urllib/parse.py` |

</details>

## Differences from the Python server

- `agiw-status` accepts Python 3.13’s aliases for UTF-8, UTF-8-SIG, UTF-16 and UTF-32 (including LE and BE), ASCII and Latin-1 in `PYTHONIOENCODING`. For other codecs, including Python’s `cp1252`, it exits with code 1, leaves stdout empty and reports `LookupError: unknown encoding: <name>` followed by CPython’s current thread and frame footer. The thread identifier comes from `pthread_self()`. Only the `namereplace` handler uses [Unicode 15.1 names](src/agiw_status_program/names.rs) from CPython’s `unicodedata` under the [Unicode license](UNICODE-LICENSE.txt).
- Expected refusals keep their wire codes, including `INBOX_FULL` and `FILENOTFOUNDERROR`. The monitor closes a failed request with HTTP 500 if a handler panics. A sampler panic invalidates the snapshot until a fresh sample is published.
- The HTTP server logs requests to standard error and identifies itself as `agiw-orchestrator Python/3.13.18`. The version in this header is fixed. Request parsing errors can include an HTML body.
- For a worker on the local network, Rust uses the authority from `urlsplit` for the `Host` header and extracts the connection host and port from it. Python’s `urllib.request` parses the address again.
- With no caller configured, the orchestrator first looks for an executable `free-pool-call` beside itself. It uses `python3` on `PATH` for a free-pool script or a `.py` command supplied with `--gh`.
- For `plan`, the free-pool child receives nonempty `CODEX_API_FREE_POOL_ENV` and `OPENAI_FREE_POOL_API_KEY` values when present. It never receives `OPENAI_API_KEY`. The budget check passes only `PATH`, `HOME` and `TMPDIR`.
- Temporary directory cleanup uses paths. If another process replaces a directory with a symbolic link during cleanup, Rust lacks the protection of Python’s open directory handles.
- The orchestrator wraps help text at `COLUMNS` or defaults to 80 columns. Python also checks the terminal width. Rust decodes Unix arguments with surrogateescape and reports an out-of-range HTTP port as an error.
- The JSON parser accepts up to 9,998 nested levels. Python character tests use Unicode 15.1 tables. Lowercase conversion uses Rust’s Unicode version.

## JSON strings

`json::PyStr` stores ordinary Rust text as UTF-8. It switches to Python code points when a lone surrogate is present. `Value::String` and object keys use this type. Use `Value::string` for Rust text or a `PyStr`, and `Value::as_pystr` to read either without loss. `as_str` returns `None` for text containing a surrogate. Lengths and slices use Python code points.

Use `json::loads` for Rust text, `json::loads_unicode` for Python text, and `json_bytes::loads` for encoded bytes. The parser combines adjacent escaped high and low surrogates. `json::dumps` writes ASCII escapes. `json::dumps_unicode` returns a `PyStr` with the original code points. Strict `json::text::utf8` returns `UNICODEENCODEERROR` for lone surrogates. Use `python_str::fsdecode` and `python_str::fsencode` for Unix file names with PEP 383 surrogateescape.
