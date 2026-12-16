#![forbid(unsafe_code)]

#[cfg(not(unix))]
compile_error!("agiw-orchestrator-mcp targets Unix (macOS) hosts");

pub mod argparse;
pub mod civil_time;
pub mod client_models;
pub mod fleet;
pub mod fleet_state;
pub mod free_pool_lane;
pub mod gpu_probe;
pub mod http;
pub mod http_client;
pub mod inference_stats;
pub mod ip_address;
pub mod jev_connection;
pub mod json;
pub mod json_bytes;
pub mod json_rpc;
pub mod local_callers;
pub mod machine_state;
pub mod mem_guard;
pub mod mem_guard_cli;
pub mod mem_guard_common;
pub mod mem_guard_consumers;
pub mod mem_guard_events;
pub mod mem_guard_hooks;
pub mod mem_guard_policy;
pub mod mem_guard_probes;
pub mod mem_guard_registry;
pub mod mem_guard_watchdog;
pub mod orchestrator;
pub mod pc_tunnel;
pub mod posix_path;
pub mod process;
pub mod py_int;
pub mod python_str;
pub mod secret_scan;
pub mod sha256;
pub mod stdio;
pub mod telemetry;
pub mod telemetry_inventory;
pub mod telemetry_records;
pub mod textwrap;
pub mod unicode_15_1;
pub mod urandom;
pub mod url_split;
