#![forbid(unsafe_code)]

#[cfg(not(unix))]
compile_error!("agiw-orchestrator-mcp targets Unix (macOS) hosts");

pub mod argparse;
pub mod civil_time;
pub mod eci_fast_check;
pub mod fleet;
pub mod fraction;
pub mod free_pool_lane;
pub mod http;
pub mod http_client;
pub mod ip_address;
pub mod json;
pub mod json_bytes;
pub mod json_rpc;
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
pub mod posix_path;
pub mod process;
pub mod py_int;
pub mod python_casefold;
pub mod python_datetime;
pub mod python_decimal;
pub mod python_str;
pub mod python_sum;
pub mod secret_scan;
pub mod sha256;
pub mod stdio;
pub mod telemetry;
pub mod telemetry_inventory;
pub mod telemetry_live;
pub mod telemetry_records;
pub mod textwrap;
pub mod unicode_15_1;
pub mod urandom;
pub mod url_split;
