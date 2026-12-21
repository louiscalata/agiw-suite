# agiw-posix-sys

This crate gives [agiw-orchestrator-mcp](../agiw-orchestrator-mcp/README.md) access to Unix functions that the Rust standard library does not expose directly. POSIX is the standard that defines many of these functions. The crate also uses calls specific to macOS and Linux.

Only this crate may use `unsafe` Rust. That means the programmer must check conditions that the compiler cannot verify. Clippy enforces one unsafe operation per `unsafe` block. The other crate calls these functions through safe Rust wrappers.

## Modules

The Python column names the code that needs each Unix operation. Links point to this checkout. `Lib/posixpath.py` belongs to CPython.

### Processes and system information

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`lib.rs`](src/lib.rs) | Wraps Unix calls for child processes, signals, files, time and terminal size. | [`mem_guard.py`](../../mem_guard.py), [`telemetry.py`](../../telemetry.py), [`agiw/orchestrator_mcp.py`](../../agiw/orchestrator_mcp.py), [`eci_tuning.py`](../../eci_tuning.py), [`eci_fast_check_adapter.py`](../../eci_fast_check_adapter.py) |
| [`lib.rs`](src/lib.rs) | `pthread_self()` supplies the current thread identifier for fatal standard stream diagnostics. | [`agiw_status.py`](../../agiw_status.py) startup, CPython 3.13 `PyThread_get_thread_ident()` in `Python/thread_pthread.h` and `_Py_DumpTracebackThreads()` in `Python/traceback.c` |
| [`libproc.rs`](src/libproc.rs) | Reads process identifiers and details on macOS. | [`mem_guard_probes.py`](../../mem_guard_probes.py) |
| [`passwd.rs`](src/passwd.rs) | Looks up a user’s home directory when expanding a path. | `Lib/posixpath.py`, [`agiw/fleet_jev_task.py`](../../agiw/fleet_jev_task.py) |
| [`status_stdio.rs`](src/status_stdio.rs) | Records which standard descriptors were closed at launch, before Rust can reopen them. | [`agiw_status.py`](../../agiw_status.py), [`server.py`](../../server.py) |

Only `agiw-status` and `agiw-monitor` need this initializer. On macOS the static
is public so Rust emits it in the same archive member as `was_closed`. Both
programs pull in that member by calling `was_closed` from generic functions
instantiated in each executable. Keep those calls out of shared object files.
The crate’s codegen settings keep the initializer separate from the other
programs’ dependencies. Marking the static `#[used]` on macOS also pulls it
into unrelated programs.

Never reference the macOS initializer slot by address. The linker can replace
the eight-byte `__mod_init_func` pointer with a four-byte `__init_offsets`
entry relative to the image base. Linux keeps its `.init_array` registration.
The [link test](../agiw-orchestrator-mcp/tests/agiw_status_link.rs) checks both
Mach-O layouts and the ELF registration across the crate’s binaries. On Apple
silicon it also builds the three Mac app programs from frozen sources using
both scripts’ shared release settings and compares closed-descriptor behavior
in `agiw-status` and `agiw-monitor` with Python.

### Files and network connections

| File under `src/` | What it does | Python source |
| --- | --- | --- |
| [`at.rs`](src/at.rs) | Works from open directories and creates sockets for peer communication. | [`peer_feed.py`](../../peer_feed.py), [`peer_link.py`](../../peer_link.py) |
| [`pair_status.rs`](src/pair_status.rs) | Opens directory paths relative to a parent descriptor and identifies final symlinks. | [`pair_status.py`](../../pair_status.py) |
| [`listdir.rs`](src/listdir.rs) | Lists build inputs through a directory that is already open. | [`freeze_build_inputs.py`](../../freeze_build_inputs.py) |
| [`online_code_repair.rs`](src/online_code_repair.rs) | Opens private repair files, lists recovery files and checks local ports. | [`online_code_repair.py`](../../online_code_repair.py) |
| [`peer_feed.rs`](src/peer_feed.rs) | Checks permissions and creates files for shared machine reports. | [`peer_feed.py`](../../peer_feed.py) |
| [`peer_socket.rs`](src/peer_socket.rs) | Gets the machine name and opens the socket for peer discovery. | [`peer_link.py`](../../peer_link.py) |
| [`server.rs`](src/server.rs) | Reads the effective user ID, handles shutdown signals and sets the connection queue size. | [`server.py`](../../server.py) |

### Modules defined inside `lib.rs`

| Module | What it does | Python source |
| --- | --- | --- |
| [`darwin`](src/lib.rs) | Declares macOS calls for process paths, system settings and directory entries. | [`telemetry.py`](../../telemetry.py), [`mem_guard.py`](../../mem_guard.py) |
| [`ffi`](src/lib.rs) | Declares the Unix calls used by the Rust wrappers. | [`telemetry.py`](../../telemetry.py), [`eci_tuning.py`](../../eci_tuning.py), [`mem_guard.py`](../../mem_guard.py) |
| [`tests`](src/lib.rs) | Checks interrupt handling, long search paths and closing inherited files. | [`mem_guard.py`](../../mem_guard.py), [`telemetry.py`](../../telemetry.py) |

## Checkout root

This crate is a library. It never calls `current_exe` or reads `CARGO_MANIFEST_DIR`. Its callers supply paths or open files.

The [orchestrator](../agiw-orchestrator-mcp/README.md#checkout-root) resolves the checkout once when it needs worker defaults. It looks for the `agiw` project and `bundle_nisi.py` together. `mem-guard` needs no checkout.

## Tests

[`tests/posix_sys.rs`](tests/posix_sys.rs) checks the wrappers against CPython 3.13.18. For example, it checks which open files a child process inherits. These checks start `python3` by name.

A parity test compares Rust and Python on the same inputs. The oracle is the Python process that supplies expected results. Follow the [oracle rule](../agiw-orchestrator-mcp/README.md#parity-tests) for new tests.

The shared [`tests/oracle_io`](../agiw-orchestrator-mcp/tests/oracle_io/mod.rs) helper uses an absolute interpreter path and a separate process group. If a read or write fails, it reports the child’s exit status and standard error (`stderr`). Some children started by bare name received `SIGKILL` intermittently. That signal ends the process immediately. The sender is unknown.

## Run the checks

Run these commands from `rust/agiw-posix-sys`. Put CPython 3.13.18 first on `PATH`. This example uses the directory where `uv` installs it on an Apple silicon Mac. Adjust the first directory for other installations.

```sh
export PATH="$HOME/.local/share/uv/python/cpython-3.13.18-macos-aarch64-none/bin:$HOME/.cargo/bin:$PATH"
python3 --version
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --release --locked
```

The version must be `Python 3.13.18`. The checks cover formatting, warnings and release tests. Run `cargo test --release --locked --doc` for documentation tests alone.

The [phase 4 NOT_RUN list](../agiw-orchestrator-mcp/README.md#not_run) applies to both crates. It lists the unavailable reviews and Windows checks.
