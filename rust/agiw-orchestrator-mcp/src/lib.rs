#![forbid(unsafe_code)]

#[cfg(not(unix))]
compile_error!("agiw-orchestrator-mcp targets Unix (macOS) hosts");

pub mod civil_time;
pub mod fleet;
pub mod free_pool_lane;
pub mod http;
pub mod http_client;
pub mod json;
pub mod json_bytes;
pub mod json_rpc;
pub mod orchestrator;
pub mod posix_path;
pub mod process;
pub mod python_str;
pub mod secret_scan;
pub mod sha256;
pub mod stdio;
pub mod unicode_15_1;
pub mod urandom;
pub mod url_split;
