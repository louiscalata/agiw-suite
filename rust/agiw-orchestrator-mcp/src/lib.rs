#![forbid(unsafe_code)]

#[cfg(test)]
extern crate self as agiw_orchestrator_mcp;

#[cfg(not(unix))]
compile_error!("agiw-orchestrator-mcp targets Unix (macOS) hosts");

// Callers must discard incomplete results and release any reservations.
#[expect(
    clippy::disallowed_methods,
    reason = "isolate monitor requests and workers"
)]
pub(crate) fn catch_panic<T>(run: impl FnOnce() -> T) -> std::thread::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
}

pub mod __main__;
pub mod activity;
pub mod agiw_monitor;
pub mod agiw_program;
pub mod agiw_status;
pub mod agiw_status_program;
pub mod argparse;
pub mod auto_unload;
pub mod build_glue;
pub mod build_icons;
pub mod build_icons_program;
pub mod bundle_nisi;
pub mod bundled_components;
pub mod check_wrapper_archive;
pub mod checkout;
pub mod civil_time;
pub mod cli;
pub mod cli_live;
pub mod client_models;
pub mod contract;
pub mod doctor;
pub mod durable_model_journal;
pub mod eci_fast_check;
pub mod eci_fast_check_adapter;
pub mod eci_job_host;
pub mod eci_job_routes;
pub mod eci_jobs;
pub mod eci_tuning;
pub mod export_build_inputs;
pub mod fleet;
pub mod fleet_jev;
pub mod fleet_jev_task;
pub mod fleet_local_pilot;
pub mod fleet_repo_patch;
pub mod fleet_repo_patch_live;
pub mod fleet_router_client;
pub mod fleet_router_client_live;
pub mod fleet_routing_plan;
pub mod fleet_state;
pub mod fleet_windows_admission;
pub mod fleet_worker_live;
pub mod fraction;
pub mod free_pool_call;
pub mod free_pool_lane;
pub mod free_pool_lane_live;
pub mod freeze_build_inputs;
pub mod gpu_probe;
pub mod http;
pub mod http_client;
pub mod https_curl;
pub mod inference_collect;
pub mod inference_stats;
pub mod inflate;
pub mod invariant_dimensions;
pub mod invariant_pipeline;
pub mod invariant_two_sided;
pub mod ip_address;
pub mod jev_connection;
pub mod json;
pub mod json_bytes;
pub mod json_rpc;
pub mod live_feed;
pub mod live_feed_sources;
pub mod local_callers;
pub mod machine_links;
pub mod machine_state;
pub mod make_sha256sums;
pub mod mem_guard;
pub mod mem_guard_cli;
pub mod mem_guard_common;
pub mod mem_guard_consumers;
pub mod mem_guard_embed;
pub mod mem_guard_events;
pub mod mem_guard_hooks;
pub mod mem_guard_notify;
pub mod mem_guard_policy;
pub mod mem_guard_probes;
pub mod mem_guard_registry;
pub mod mem_guard_watchdog;
pub mod model_control;
pub mod nisi_release_pin;
pub mod nisi_v02;
pub mod once_common;
pub mod online_code_repair;
pub mod orchestrator;
pub mod orchestrator_bundle;
pub mod orchestrator_http;
pub mod orchestrator_launch;
pub mod pair_status;
pub mod pc_tunnel;
pub mod pc_tunnel_spawn;
pub mod peer_feed;
pub mod peer_link;
pub mod posix_path;
pub mod process;
pub mod py_int;
pub mod python_casefold;
pub mod python_datetime;
pub mod python_decimal;
pub mod python_str;
pub mod python_sum;
pub mod redact;
pub mod release_manifest;
pub mod remote_machines;
pub mod secret_scan;
pub mod server;
pub mod server_peer_live;
pub mod server_repair_live;
pub mod server_runtime_live;
pub mod service;
pub mod service_live;
pub mod service_python;
pub mod sha256;
pub mod speculative_config;
pub mod speculative_launch;
pub mod speculative_telemetry;
pub mod state_lock;
pub mod stdio;
pub mod suite_lanes_frontier;
pub mod suite_lanes_local;
pub mod suite_monitor;
pub mod telemetry;
pub mod telemetry_canary;
pub mod telemetry_collect;
pub mod telemetry_inventory;
pub mod telemetry_inventory_collect;
pub mod telemetry_jev;
pub mod telemetry_live;
pub mod telemetry_online_code_mode;
pub mod telemetry_pair;
pub mod telemetry_pipeline;
pub mod telemetry_records;
pub mod telemetry_route_components;
pub mod telemetry_router_install;
pub mod telemetry_router_listed;
pub mod telemetry_router_locks;
pub mod telemetry_router_observation;
pub mod telemetry_router_owners;
pub mod telemetry_router_projection;
pub mod telemetry_router_rows;
pub mod telemetry_router_run_counts;
pub mod telemetry_windows_evidence;
pub mod telemetry_windows_headless;
pub mod telemetry_windows_jobs;
pub mod telemetry_windows_probe;
pub mod telemetry_windows_worker;
pub mod telemetry_windows_worker_live;
pub mod textwrap;
pub mod tool_programs;
pub mod tool_services;
pub mod unicode_15_1;
pub mod urandom;
pub mod url_split;
pub mod vendor_sync;
pub mod vendor_sync_program;
pub mod windows_probe;
pub mod windows_worker;
pub mod windows_worker_receipt_check;
pub mod worker_service;

#[cfg(test)]
#[path = "../tests/monitoring/mod.rs"]
mod monitoring;

#[cfg(test)]
#[path = "../tests/release_scripts/private.rs"]
mod release_script_tests;
