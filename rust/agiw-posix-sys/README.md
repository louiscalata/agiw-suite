# agiw-posix-sys

The only AGIW Rust crate that may use `unsafe`. It declares the few libc functions that Rust's standard library does not expose. Each declaration cites its POSIX prototype. Each wrapper holds exactly one `unsafe` call (`clippy::multiple_unsafe_ops_per_block`).

| Function | Used for |
| --- | --- |
| `getuid` | owner checks on private directories and files (mem_guard) |
| `kill` | pausing and resuming process trees (mem_guard), signal delivery in tests |
| `exit_zero_on_sigint` | Ctrl-C in the orchestrator's HTTP mode exits 0, as Python does after `KeyboardInterrupt`. The handler only calls `_exit(0)`, which is async-signal-safe. |

Signal numbers are per platform (macOS and Linux). `cargo test` checks `getuid` against the owner of a new file and delivers real signals to a child process.
