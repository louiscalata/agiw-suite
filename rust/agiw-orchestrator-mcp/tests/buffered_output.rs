mod checkout;
mod checkout_bin;

use std::process::Command;

#[test]
// CPython 3.13, Python/pylifecycle.c: static int flush_std_files(void)
fn buffered_output_matches_python() {
    let programs = [
        "agiw-monitor",
        "bundle-nisi",
        "check-wrapper-archive",
        "eci-fast-check-adapter",
        "eci-fast-check",
        "export-build-inputs",
        "fleet-local-pilot",
        "fleet-router-client",
        "free-pool-call",
        "free-pool-lane",
        "freeze-build-inputs",
        "make-sha256sums",
        "mem-guard",
        "pc-tunnel",
        "suite-monitor",
        "worker-service",
    ]
    .map(checkout_bin::binary);
    compare(&programs, &[]);
}

#[test]
// agiw/worker_service.py: def install(worker_args, *, home=None, load=False, runner=subprocess.run, uid=None, **kw)
fn worker_install_after_caller_bytecode() {
    compare(&[checkout_bin::binary("worker-service")], &["--seed-cache"]);
}

// CPython 3.13, Python/pylifecycle.c: static int flush_std_files(void)
fn compare(programs: &[checkout_bin::Binary], options: &[&str]) {
    let result = Command::new("python3")
        .args(["-IB", "-c", include_str!("buffered_output.pyfragment")])
        .arg(checkout::root())
        .args(options)
        .args(programs.iter().map(checkout_bin::Binary::path))
        .output()
        .expect("run output oracle");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}
