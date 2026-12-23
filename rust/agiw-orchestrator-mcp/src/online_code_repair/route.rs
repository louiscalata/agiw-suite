use super::*;
use crate::activity::hex64;
use crate::fleet_state::equal;
use crate::telemetry_records::{finite_number, integer, metadata_label};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::time::Instant;

const STAGES: &[&str] = &[
    "preflight",
    "prepare",
    "intake",
    "backend",
    "macReturn",
    "finalValidation",
];
pub(super) const NISI_V02_HOST_FILES: &[&str] = &[
    "nisi_auto_preflight.mjs",
    "nisi_bridge.mjs",
    "nisi_local.ts",
    "nisi_validate.mjs",
    "pipeline_integrations.py",
];
const ROUTER_INSTALL_TRANSITIONS: &[&str] =
    &["ROUTER_INSTALL_IN_PROGRESS", "ROUTER_INSTALL_CHANGED"];
const PROBE_CODES: &[&str] = &[
    "OWNER_BUSY",
    "OWNER_UNSAFE",
    "PENDING_EXISTS",
    "PUBLICATION_UNCERTAIN",
    "PUBLICATION_INVALID",
    "RESULT_INVALID",
    "TIMEOUT",
    "PENDING_INVALID",
    "INVALID_TIMEOUT",
    "OWNER_UNAVAILABLE",
    "WORKER_NOT_READY",
    "PROBE_FAILED",
    "TRANSPORT_ERROR",
    "LANE_BUSY",
    "LANE_UNKNOWN",
    "LANE_UNAVAILABLE",
    "LANE_UNSAFE",
    "PUBLICATION_INTERRUPTED",
    "PUBLICATION_BINDING_FAILED",
    "PUBLICATION_BUDGET_EXHAUSTED",
    "OWNER_LOCK_REPLACED",
    "PENDING_CHANGED",
    "ROUTER_INSTALL_IN_PROGRESS",
    "ROUTER_INSTALL_ROLLED_BACK",
    "ROUTER_INSTALL_FENCE_INVALID",
    "ROUTER_INSTALL_GENERATION_MISMATCH",
    "ROUTER_INSTALL_CHANGED",
    "ROUTER_INSTALL_FENCE_MISSING",
];

// online_code_repair.py: def _route_status_refusal(code, value)
pub fn route_status_refusal(code: i32, value: &Value) -> Option<(&'static str, String)> {
    if code != 3 {
        return None;
    }
    let refusal = text(field(value, "code"))?;
    if let Some(suffix) = refusal.strip_prefix("ROUTER_INSTALL_") {
        if !(1..=40).contains(&suffix.len())
            || !suffix.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
        {
            return None;
        }
        if ROUTER_INSTALL_TRANSITIONS.contains(&refusal) {
            return Some((
                "install-in-progress",
                "Router install in progress: the router refuses every command until its \
                install or rollback finishes. Nothing was repaired; press the button \
                again afterwards."
                    .into(),
            ));
        }
        return Some((
            "install-refusing",
            format!(
                "The router refuses every command ({refusal}): its install fence is \
                missing, invalid, rolled back or names another code generation. Nothing \
                was repaired; its owner must finish the router install (re-run it with \
                the same staging) or roll it back."
            ),
        ));
    }
    let (step, message) = match refusal {
        "ROUTER_OWNER_BUSY" => (
            "busy",
            "The router owner is busy. Try again after its current work finishes.",
        ),
        "ROUTER_MULTIPLE_UNRESOLVED_RUNS" => (
            "multiple-unresolved",
            "More than one router run needs owner review.",
        ),
        "ROUTER_OWNER_LOCK_MISSING" => (
            "owner-action",
            "The router owner lock is missing, so the router admits no run. Its owner \
            must prove with lsof that nothing holds the old lock, then re-run the \
            router install with the same staging.",
        ),
        "ROUTER_OWNER_LOCK_REPLACED" => (
            "owner-action",
            "The router owner lock was replaced, so the router admits no run. Its \
            owner must prove with lsof that nothing holds the old lock, then re-run \
            the router install with the same staging.",
        ),
        "ROUTER_POLICY_BUSY" => (
            "owner-action",
            "The router's concurrency policy is being changed while runs hold \
            admission. Try again when they finish.",
        ),
        "ROUTER_BEGIN_UNCERTAIN" => (
            "owner-action",
            "A router run's start record could not be completed or undone; its owner \
            must settle it with an exact reconcile gate.",
        ),
        _ => return None,
    };
    Some((step, message.to_owned()))
}

// online_code_repair.py: def _new_readiness_receipt(path, started_at)
fn read_receipt(path: &Path) -> Option<Value> {
    let dir = super::nisi::private_dir_fd(path.parent()?).ok()?;
    let mut file = agiw_posix_sys::openat_read(&dir, path.file_name()?, false).ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file()
        || info.uid() != agiw_posix_sys::getuid()
        || info.mode() & 0o077 != 0
        || info.nlink() != 1
        || info.len() > 4096
    {
        return None;
    }
    let mut raw = [0; 4097];
    let count = file.read(&mut raw).ok()?;
    if count > 4096 {
        return None;
    }
    decode(&raw[..count]).ok()
}

// online_code_repair.py: def _new_readiness_receipt(path, started_at)
pub fn new_readiness_receipt(path: &Path, started_at: f64) -> bool {
    let Some(receipt) = read_receipt(path) else {
        return false;
    };
    matches!(&receipt, Value::Object(pairs) if pairs.len() == 6)
        && field(&receipt, "schemaVersion") == &Value::integer(1)
        && text(field(&receipt, "status")) == Some("PREFLIGHT_COMPLETED")
        && text(field(&receipt, "source")) == Some("online-code-mode")
        && receipt.get("client") == Some(&Value::Null)
        && receipt.get("chatId") == Some(&Value::Null)
        && finite_number(field(&receipt, "observedAtUnix"), f64::MIN, f64::MAX)
            .is_some_and(|stamp| started_at <= stamp && stamp <= wall_time() + 1.0)
}

// online_code_repair.py: def _preflight_identity(active)
pub fn preflight_identity(active: &Value) -> Option<(&str, &str)> {
    let run_id = text(field(active, "runId")).filter(|id| valid_run_id(id, 80))?;
    let hash = field(active, "inputSha256");
    let digest = text(hash)?;
    let checkpoint = field(active, "checkpoint");
    if field(active, "schemaVersion") != &Value::integer(1)
        || !hex64(hash)
        || [active, checkpoint].iter().any(|row| {
            text(field(row, "stage")) != Some("incomplete")
                || field(row, "sequence") != &Value::integer(2)
        })
        || text(field(checkpoint, "runId")) != Some(run_id)
        || field(checkpoint, "inputSha256") != hash
    {
        return None;
    }
    let evidence = field(checkpoint, "evidence");
    let stages = field(evidence, "stages");
    let not_run = Value::object(vec![("status", Value::string("NOT_RUN"))]);
    if text(field(evidence, "kind")) != Some("codemode.router.v1")
        || text(field(evidence, "status")) != Some("NOT_RUN")
        || text(field(evidence, "code")) != Some("NISI_RECOVERY_REQUIRED")
        || text(field(evidence, "runId")) != Some(run_id)
        || field(evidence, "requestSha256") != hash
        || field(evidence, "recoveryRequired") != &Value::Bool(true)
        || field(evidence, "candidate") != &Value::Null
        || field(evidence, "selectedHost") != &Value::Null
        || !matches!(stages, Value::Object(pairs) if pairs.len() == STAGES.len())
        || STAGES.iter().any(|stage| field(stages, stage) != &not_run)
    {
        return None;
    }
    Some((run_id, digest))
}

// online_code_repair.py: def _windows_status(self, *, timeout=15)
pub(super) fn valid_job_id(id: &str) -> bool {
    id.strip_prefix("mac-").is_some_and(|s| {
        (12..=80).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

// online_code_repair.py: def _nisi_v02_bridge(self)
pub(super) fn set_member<'a>(v: &'a Value, allowed: &[&str]) -> Result<Option<&'a str>> {
    Ok(hashable_text(v)?.filter(|s| allowed.contains(s)))
}

// online_code_repair.py: def dispatch_status(self)
pub(super) fn hashable_text(v: &Value) -> Result<Option<&str>> {
    if matches!(v, Value::Array(_) | Value::Object(_)) {
        return Err(Error::new(
            "TYPEERROR",
            format!(
                "unhashable type: '{}'",
                crate::inference_stats::type_name(v)
            ),
        ));
    }
    Ok(text(v))
}

// online_code_repair.py: def _nisi_v02_bridge(self)
fn drifted_files(evidence: &Value) -> Option<Vec<&str>> {
    let mut files = Vec::new();
    if let Some(value) = evidence.get("driftedHostFiles") {
        let Value::Array(rows) = value else {
            return None;
        };
        if rows.len() > NISI_V02_HOST_FILES.len() {
            return None;
        }
        for row in rows {
            let name = text(row)?;
            if !NISI_V02_HOST_FILES.contains(&name) || files.contains(&name) {
                return None;
            }
            files.push(name);
        }
    }
    Some(files)
}

impl OnlineCodeRepair {
    // online_code_repair.py: def _route_status(self)
    fn route_status(&self) -> Result<Value> {
        let (code, value) = self.call(ROUTE_STATUS, None, 12.0)?;
        if let Some((step, message)) = route_status_refusal(code, &value) {
            self.step("router-status", step, &[]);
            return Err(Error::stop("needs-action", message));
        }
        if code != 0
            || field(&value, "schemaVersion") != &Value::integer(1)
            || !matches!(value.get("active"), Some(Value::Null | Value::Object(_)))
        {
            self.step("router-status", "unavailable", &[]);
            return Err(Error::stop(
                "error",
                "Router status is unavailable or invalid; no repair was attempted.",
            ));
        }
        Ok(field(&value, "active").clone())
    }

    // online_code_repair.py: def _nisi_clear(self)
    fn nisi_clear(&self) -> Result<()> {
        let (code, value) = self.call(NISI_STATUS, None, 12.0)?;
        let recovery = field(field(&value, "nisi"), "recoveryRequired");
        if code != 0
            || text(field(&value, "kind")) != Some("codemode.integrations.v1")
            || !matches!(recovery, Value::Bool(_))
        {
            self.step("nisi-status", "unavailable", &[]);
            return Err(Error::stop(
                "error",
                "Nisi owner status is unavailable; no recovery was attempted.",
            ));
        }
        if recovery == &Value::Bool(true)
            || self.options.nisi_pending_path.symlink_metadata().is_ok()
        {
            self.step("nisi-status", "pending", &[]);
            return Err(Error::stop(
                "needs-action",
                "Nisi recovery remains pending. This control does not acknowledge it.",
            ));
        }
        self.step("nisi-status", "clear", &[]);
        Ok(())
    }

    // online_code_repair.py: def _nisi_v02_bridge(self)
    fn nisi_v02_bridge(&self) -> Result<()> {
        let evidence = (self.options.bridge_probe)(wall_time())?;
        let get = |name: &str| field(&evidence, name);
        let invalid = || {
            self.step("nisi-v02-bridge", "invalid", &[]);
            Error::stop(
                "error",
                "Private Nisi Inference bridge returned invalid status; no model inference \
                was run.",
            )
        };
        if !equal(get("schemaVersion"), &Value::integer(1))
            || text(get("kind")) != Some("agiw.nisi-v02.bridge-check.v1")
            || text(get("modelInference")) != Some("NOT_RUN")
            || text(get("workflowAcceptance")) != Some("NOT_RUN")
            || text(get("releaseAcceptance")) != Some("NOT_ESTABLISHED")
        {
            return Err(invalid());
        }
        let status = set_member(
            get("status"),
            &["RETURNED", "REFUSED", "UNAVAILABLE", "TIMED_OUT"],
        )?
        .ok_or_else(invalid)?;
        let inventory = set_member(
            get("inventoryStatus"),
            &[
                "LISTED",
                "PARTIAL",
                "UNAVAILABLE",
                "NOT_CONFIGURED",
                "UNKNOWN",
            ],
        )?
        .ok_or_else(invalid)?;
        let binding = set_member(
            get("activationHostBinding"),
            &["VERIFIED", "DRIFT", "UNKNOWN"],
        )?
        .ok_or_else(invalid)?;
        let recovery = match get("recoveryRequired") {
            Value::Bool(true) => "yes",
            Value::Bool(false) => "no",
            Value::Null => "unknown",
            _ => return Err(invalid()),
        };
        let missing = || Error::new("KEYERROR", "'recoveryRequired'");
        if status == "RETURNED"
            && inventory == "LISTED"
            && !evidence.contains_key("recoveryRequired")
        {
            return Err(missing());
        }
        let listed = status == "RETURNED"
            && inventory == "LISTED"
            && recovery == "no"
            && integer(evidence.get("runtimeCount"), 1, 8).is_some()
            && matches!(get("modelCount"), Value::Integer(n) if n != "0" && !n.starts_with('-'));
        let Some(drifted) = drifted_files(&evidence) else {
            self.step("nisi-v02-bridge", "invalid", &[]);
            return Err(Error::stop(
                "error",
                "Private Nisi Inference bridge returned invalid host-file evidence; no \
                model inference was run.",
            ));
        };
        if !evidence.contains_key("recoveryRequired") {
            return Err(missing());
        }
        let names = if !drifted.is_empty() {
            drifted.join(",")
        } else if binding == "DRIFT" {
            "unknown".to_owned()
        } else {
            "none".to_owned()
        };
        let details = format!(
            "status={status}; inventory={inventory}; recovery={recovery}; \
            activationPin={binding}; drifted={names}"
        );
        self.step(
            "nisi-v02-bridge",
            if listed && binding == "VERIFIED" {
                "inventory-verified"
            } else {
                "needs-action"
            },
            &[("evidence", &details)],
        );
        if !listed {
            return Err(Error::stop(
                "needs-action",
                "Private Nisi Inference bridge inventory is unavailable or recovery is \
                pending. No model inference was run.",
            ));
        }
        if binding == "DRIFT" {
            let files = if drifted.is_empty() {
                "an unidentified host file".to_owned()
            } else {
                drifted.join(", ")
            };
            return Err(Error::stop(
                "needs-action",
                format!(
                    "Private Nisi Inference inventory is listed, but the activation pin \
                    changed for {files}. Review the changed file against the activation \
                    receipt and reverify through the Nisi activation owner. The Monitor did \
                    not replace the trusted pin. No model inference was run."
                ),
            ));
        }
        if binding == "UNKNOWN" {
            return Err(Error::stop(
                "needs-action",
                "Private Nisi Inference bridge inventory is listed, but its activation \
                host binding could not be verified. Inspect the activation receipt and \
                host files, then reverify with the Nisi activation owner. No model \
                inference was run.",
            ));
        }
        Ok(())
    }

    // online_code_repair.py: def _windows_status(self, *, timeout=15)
    fn windows_status(&self, timeout: f64) -> Result<(Option<Value>, bool)> {
        let (code, value) = self.call(WINDOWS_STATUS, None, timeout)?;
        let pending = field(&value, "pending");
        let inventory = field(&value, "inventory");
        let inventory_ok = field(inventory, "ok");
        let reason = field(inventory, "reason");
        let known_reason = set_member(reason, PC_STATE_REASONS)?.or_else(|| {
            text(reason).filter(|s| {
                matches!(
                    *s,
                    "trusted SharedChami mount unavailable"
                        | "queue I/O unavailable or timed out"
                        | "queue parent is missing, linked or not a directory"
                )
            })
        });
        *self.last_windows_reason.lock().expect("windows reason") = known_reason.map(str::to_owned);
        let owner = text(field(&value, "code")).filter(|s| {
            matches!(
                *s,
                "WINDOWS_EXACT_LANES_UNAVAILABLE" | "WINDOWS_UNRESOLVED_JOB"
            )
        });
        let valid_kind = text(field(&value, "kind")) == Some("codemode.windows.status.v1");
        let valid_pending = matches!(pending, Value::Null | Value::Object(_));
        let ready_for_work = field(&value, "readyForWork");
        let unavailable = || {
            let exit = match code {
                0 => "0",
                3 => "3",
                _ => "other",
            };
            let validity = |ok| if ok { "valid" } else { "invalid" };
            let boolean = |v: &Value, unknown: &'static str| match v {
                Value::Bool(true) => "true",
                Value::Bool(false) => "false",
                _ => unknown,
            };
            let evidence = format!(
                "exit={exit}; kind={}; pending={}; ready={}; inventory={}; reason={}; code={}",
                validity(valid_kind),
                validity(valid_pending),
                boolean(ready_for_work, "invalid"),
                boolean(inventory_ok, "unknown"),
                known_reason.unwrap_or("none-or-other"),
                owner.unwrap_or("none-or-other")
            );
            self.step("windows-status", "unavailable", &[("evidence", &evidence)]);
        };
        if !matches!(code, 0 | 3)
            || !valid_kind
            || !valid_pending
            || !matches!(ready_for_work, Value::Bool(_))
        {
            unavailable();
            return Err(Error::stop(
                "error",
                "Windows owner status is unavailable; no job was reconciled.",
            ));
        }
        let ready = ready_for_work == &Value::Bool(true)
            && inventory_ok == &Value::Bool(true)
            && value.get("pending") == Some(&Value::Null)
            && code == 0
            && !value.contains_key("code")
            && reason == &Value::Null;
        if pending != &Value::Null {
            let Some(id) = text(field(pending, "id")).filter(|s| valid_job_id(s)) else {
                self.step("windows-status", "invalid", &[]);
                return Err(Error::stop(
                    "error",
                    "Windows pending identity is invalid; no job was reconciled.",
                ));
            };
            self.step("windows-status", "pending", &[("jobId", id)]);
            return Ok((Some(pending.clone()), false));
        }
        if ready {
            self.step("windows-status", "clear", &[]);
        } else {
            unavailable();
        }
        Ok((None, ready))
    }

    // online_code_repair.py: def _windows_heartbeat_grace(self)
    fn windows_heartbeat_grace(&self) -> Result<bool> {
        let deadline = Instant::now() + Duration::from_secs(8);
        for _ in 0..2 {
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .as_secs_f64();
            if remaining <= 0.0 {
                break;
            }
            self.pause(remaining.min(2.0))?;
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .as_secs_f64();
            if remaining <= 0.0 {
                break;
            }
            match self.windows_status(remaining.min(2.0)) {
                Err(e) if e.code == "TIMEOUTEXPIRED" => {
                    self.step("windows-status", "unavailable", &[])
                }
                Err(e) => return Err(e),
                Ok((Some(_), _)) => return Err(Error::stop(
                    "needs-action",
                    "A Windows job appeared during the heartbeat recheck; no job was reconciled.",
                )),
                Ok((None, true)) => return Ok(true),
                Ok((None, false)) => (),
            }
        }
        Ok(false)
    }

    // online_code_repair.py: def _reconcile_preflight(self, run_id, digest)
    fn reconcile_preflight(&self, run_id: &str, digest: &str) -> Result<()> {
        let data = json::dumps(
            &Value::object(vec![
                ("runId", Value::string(run_id)),
                ("inputSha256", Value::string(digest)),
                ("confirmPreflightOnly", Value::Bool(true)),
            ]),
            json::DUMPS_COMPACT,
        );
        let (code, value) = self.call(ROUTE_PREFLIGHT, Some(data.as_bytes()), 20.0)?;
        if code != 3
            || text(field(&value, "kind")) != Some("codemode.router.v1")
            || text(field(&value, "status")) != Some("NOT_RUN")
            || text(field(&value, "code")) != Some("NISI_RECOVERY_REQUIRED")
            || text(field(&value, "runId")) != Some(run_id)
            || text(field(&value, "requestSha256")) != Some(digest)
            || field(&value, "recoveryRequired") != &Value::Bool(false)
            || text(field(field(&value, "reconciliation"), "kind"))
                != Some("codemode.router.preflight-reconcile.v1")
        {
            self.step("preflight-reconcile", "not-settled", &[("runId", run_id)]);
            return Err(Error::stop(
                "needs-action",
                "The exact preflight refusal was not archived; router recovery remains \
                unresolved.",
            ));
        }
        self.step("preflight-reconcile", "archived", &[("runId", run_id)]);
        Ok(())
    }

    // online_code_repair.py: def _reconcile_windows(self, job_id)
    fn reconcile_windows(&self, job_id: &str) -> Result<bool> {
        let data = json::dumps(
            &Value::object(vec![("expectedJobId", Value::string(job_id))]),
            json::DUMPS_COMPACT,
        );
        let (code, value) = self.call(WINDOWS_RECONCILE, Some(data.as_bytes()), 20.0)?;
        let step = |result: &str| self.step("windows-reconcile", result, &[("jobId", job_id)]);
        let status = text(field(&value, "status"));
        let matches_job = text(field(&value, "id")) == Some(job_id);
        if code == 3 && text(field(&value, "code")) == Some("EXPECTED_JOB_ID_MISMATCH") {
            step("job-changed");
            return Err(Error::stop(
                "needs-action",
                "The pending Windows job changed before reconciliation; no job was polled \
                by this check.",
            ));
        }
        if code == 3 && status == Some("pending") && matches_job {
            step("still-pending");
            return Err(Error::stop(
                "needs-action",
                "The exact Windows job is still pending; no request was resent.",
            ));
        }
        if code != 0
            || !equal(field(&value, "schema_version"), &Value::integer(1))
            || !matches_job
            || !matches!(status, Some("success" | "error"))
        {
            step("not-settled");
            return Err(Error::stop(
                "needs-action",
                "The Windows reconcile result did not match the retained job; inspect its \
                owner state.",
            ));
        }
        let terminal_error = status == Some("error");
        step(if terminal_error {
            "terminal-error"
        } else {
            "terminal-success"
        });
        Ok(terminal_error)
    }

    // online_code_repair.py: def _recover_share(self)
    fn recover_share(&self) -> Result<()> {
        self.require_l2()?;
        let Some(share) = &self.options.share else {
            return Ok(());
        };
        if !share.configuration_ready() {
            self.step(
                "share",
                "unhealthy",
                &[("evidence", "configuration-required")],
            );
            return Err(Error::stop(
                "needs-action",
                "SharedChami recovery needs valid AGIW_SHARE_HOSTS and AGIW_SHARE_USERNAME \
                settings. The share was not probed or changed.",
            ));
        }
        let mut mounted = share.mounted();
        let stuck = share.stuck_readers();
        let stuck_text = stuck.map_or_else(|| "unknown".into(), |n| n.to_string());
        for attempt in 0..=2 {
            if attempt != 0 {
                share.settle(1.5)?;
                mounted = share.mounted();
            }
            if mounted != Some(true) {
                break;
            }
            if !SHARE_IO_FAULTS.contains(&share.dispatch_status()?.as_str()) {
                crate::telemetry_windows_worker_live::set_windows_worker_tolerance(stuck);
                self.step(
                    "share",
                    "healthy",
                    &[("evidence", &format!("stuck-readers={stuck_text}"))],
                );
                return Ok(());
            }
        }
        let evidence = match mounted {
            Some(false) => "unmounted".into(),
            None => "unknown".into(),
            Some(true) => format!("io-failed; stuck-readers={stuck_text}"),
        };
        self.step("share", "unhealthy", &[("evidence", &evidence)]);
        if mounted.is_none() {
            return Err(Error::stop(
                "needs-action",
                "The SharedChami mount table could not be read, or a different SMB account \
                or host owns this mount. The share was not changed. Check the settings \
                and eject an existing Guest mount in Finder before pressing Fix again.",
            ));
        }
        self.step("share-recovery", "manual-only", &[]);
        Err(Error::stop(
            "needs-action",
            "SharedChami needs manual recovery. Nothing was unmounted or remounted. \
            Review active route tasks and Windows jobs, then eject SharedChami in \
            Finder and reconnect it (Go > Connect to Server) before retrying. This \
            observation does not establish the physical cause.",
        ))
    }

    // online_code_repair.py: def _prove_windows_inference(self)
    fn prove_windows_inference(&self) -> Result<Option<String>> {
        self.require_l2()?;
        let Some(probe) = &self.options.inference_probe else {
            return Ok(None);
        };
        let evidence = {
            let (free, router) = if let Some(share) = &self.options.share {
                let jobs = share.open_jobs()?;
                if jobs != Some(0) {
                    let count = jobs.map_or_else(|| "unknown".to_owned(), |n| n.to_string());
                    self.step(
                        "windows-inference",
                        "deferred",
                        &[("evidence", &format!("openJobs={count}"))],
                    );
                    return Err(Error::stop(
                        "needs-action",
                        "Route checks passed, but a Windows job is already open, so no probe was \
                        sent. Its result will appear on the map when it settles.",
                    ));
                }
                share.hold_router()
            } else {
                (true, None)
            };
            let result = if free {
                self.begin_inference().and_then(|()| probe())
            } else {
                self.step(
                    "windows-inference",
                    "deferred",
                    &[("evidence", "router=busy")],
                );
                Err(Error::stop(
                    "needs-action",
                    "Route checks passed, but a route task started, so no probe was sent. \
                    Press Fix again when it finishes.",
                ))
            };
            if let Some(router) = router {
                router.release()?;
            }
            result?
        };
        let status = text(field(&evidence, "status"));
        let job = text(field(&evidence, "jobId")).filter(|id| valid_job_id(id));
        let model = metadata_label(evidence.get("model"), 96);
        let elapsed = finite_number(field(&evidence, "elapsedSeconds"), 0.0, 3600.0);
        let code = text(field(&evidence, "code")).filter(|code| PROBE_CODES.contains(code));
        let step = |result: &str, details: Option<&str>| {
            let mut ids = Vec::new();
            if let Some(details) = details {
                ids.push(("evidence", details));
            }
            if let Some(job) = job {
                ids.push(("jobId", job));
            }
            self.step("windows-inference", result, &ids);
        };
        if status == Some("success") {
            if let (Some(_), Some(model), Some(elapsed), Value::Bool(answered), false) = (
                job,
                model.as_deref(),
                elapsed,
                field(&evidence, "answered"),
                evidence.contains_key("code"),
            ) {
                let answer = if *answered { "expected" } else { "unexpected" };
                step(
                    if *answered { "verified" } else { "returned" },
                    Some(&format!(
                        "model={model}; elapsed={elapsed:.1}s; answer={answer}"
                    )),
                );
                if !answered {
                    return Err(Error::stop(
                        "needs-action",
                        format!(
                        "Route checks passed and {model} returned in {elapsed:.1} s, but its reply \
                        to the probe was not the expected READY. Check the model on the PC."
                    ),
                    ));
                }
                return Ok(Some(format!(
                    "Windows inference verified end to end: {model} answered in {elapsed:.1} s."
                )));
            }
            step("unverified", None);
            return Err(Error::stop(
                "needs-action",
                "The Windows probe returned inconsistent evidence. Its inference result is \
                unverified; inspect Windows owner state before retrying.",
            ));
        }
        if let (Some("error"), Some(_), Some(model), false) =
            (status, job, model, evidence.contains_key("code"))
        {
            step("worker-error", Some(&format!("model={model}")));
            return Err(Error::stop(
                "needs-action",
                "Route checks passed, but the Windows worker returned an error for the \
                probe. Check the model runtime on the PC.",
            ));
        }
        let prepublication = status == Some("not-run")
            && code.is_some_and(|c| {
                matches!(
                    c,
                    "INVALID_TIMEOUT" | "OWNER_UNAVAILABLE" | "WORKER_NOT_READY"
                ) || c.starts_with("ROUTER_INSTALL_")
            })
            && field(&evidence, "jobId") == &Value::Null
            && !evidence.contains_key("model")
            && !evidence.contains_key("answered");
        if !prepublication {
            let reason = code.unwrap_or(if status == Some("timeout") {
                "outer-timeout"
            } else {
                "unknown"
            });
            step("unresolved", Some(&format!("code={reason}")));
            return Err(Error::stop(
                "needs-action",
                "The Windows probe did not return conclusive evidence. Publication and \
                inference are uncertain. It was not resent; if the owner recorded it as \
                pending, the next Fix reconciles it.",
            ));
        }
        let code = code.expect("prepublication requires a known code");
        step("not-run", Some(&format!("code={code}")));
        if ROUTER_INSTALL_TRANSITIONS.contains(&code) {
            return Err(Error::stop(
                "needs-action",
                "Route checks passed, but the Windows inference probe was not sent: router \
                install in progress. No job was published.",
            ));
        }
        if code.starts_with("ROUTER_INSTALL_") {
            return Err(Error::stop(
                "needs-action",
                format!(
                    "Route checks passed, but the Windows inference probe was not sent: the \
                    router transport refused to load ({code}); its owner must finish or roll \
                    back the router install. No job was published."
                ),
            ));
        }
        Err(Error::stop(
            "needs-action",
            format!(
                "Route checks passed, but the Windows inference probe was not sent \
                ({code}). No job was published."
            ),
        ))
    }

    // online_code_repair.py: def _check_and_repair(self, started_at, *, fix=False)
    pub(super) fn check_and_repair(&self, started_at: f64, fix: bool) -> Outcome {
        let _hold = self.hold_windows_worker_probe(fix && self.options.share.is_some());
        self.check_and_repair_held(started_at, fix)
    }

    // online_code_repair.py: def _check_and_repair_held(self, started_at, *, fix)
    fn require_idle_router(&self, message: &str) -> Result<()> {
        if self.route_status()? != Value::Null {
            self.step("router-status", "unresolved", &[]);
            return Err(Error::stop("needs-action", message));
        }
        self.step("router-status", "idle", &[]);
        Ok(())
    }

    // online_code_repair.py: def _check_and_repair_held(self, started_at, *, fix)
    fn check_and_repair_held(&self, started_at: f64, fix: bool) -> Outcome {
        let active = self.route_status()?;
        let mut terminal_windows_error = false;
        if active != Value::Null {
            let Some((run_id, digest)) = preflight_identity(&active) else {
                self.step("router-status", "unresolved", &[]);
                return Err(Error::stop(
                    "needs-action",
                    "An unresolved router run needs owner review; this control cannot clear it.",
                ));
            };
            self.step("router-status", "preflight-only", &[("runId", run_id)]);
            self.nisi_clear()?;
            if self.windows_status(15.0)?.0.is_some() {
                return Err(Error::stop(
                    "needs-action",
                    "A Windows job remains pending; the router preflight refusal was preserved.",
                ));
            }
            self.reconcile_preflight(run_id, digest)?;
            self.require_idle_router(
                "Router state remains unresolved after preflight reconciliation.",
            )?;
        } else {
            self.step("router-status", "idle", &[]);
        }
        if fix {
            self.recover_share()?;
        }
        if let Some(pending) = self.windows_status(15.0)?.0 {
            terminal_windows_error =
                self.reconcile_windows(text(field(&pending, "id")).expect("validated job id"))?;
            if self.windows_status(15.0)?.0.is_some() {
                return Err(Error::stop(
                    "needs-action",
                    "The Windows job remains pending after one exact reconciliation.",
                ));
            }
        }
        self.nisi_clear()?;
        let (code, _) = self.call(READINESS, None, 75.0)?;
        if !matches!(code, 0 | 3) {
            self.step("readiness", "unavailable", &[]);
            return Err(Error::stop(
                "error",
                "Capability inventory failed; no task or model request was run.",
            ));
        }
        let verified = code == 0 && new_readiness_receipt(&self.options.readiness_path, started_at);
        self.step(
            "readiness",
            if verified {
                "receipt-verified"
            } else {
                "degraded"
            },
            &[],
        );
        self.nisi_clear()?;
        let (pending, ready) = self.windows_status(15.0)?;
        if pending.is_some() {
            return Err(Error::stop(
                "needs-action",
                "A Windows job remains pending after the capability inventory.",
            ));
        }
        self.require_idle_router(
            "A router run remains unresolved after the capability inventory.",
        )?;
        if code != 0 {
            return Ok((
                "needs-action",
                "Capability inventory is degraded; no task or model request was run.".into(),
            ));
        }
        if !verified {
            return Ok((
                "needs-action",
                "Capability inventory exited, but this check produced no verified \
                readiness receipt."
                    .into(),
            ));
        }
        if terminal_windows_error {
            return Ok((
                "needs-action",
                "The retained Windows job ended in an error. Capability inventory \
                completed; no request was resent."
                    .into(),
            ));
        }
        if !ready {
            if !self.windows_heartbeat_grace()? {
                let hint = match self
                    .last_windows_reason
                    .lock()
                    .expect("windows reason")
                    .as_deref()
                {
                    Some("worker status degraded") => {
                        ": the PC worker is running, but none of its model servers answer. Check \
                        the PC worker's configured lanes and start their model servers, then \
                        press Fix again."
                    }
                    Some("worker is not running") => {
                        ": the PC worker reports it has stopped. Start the worker on the PC, then \
                        press Fix again."
                    }
                    Some("heartbeat stale or future-dated") => {
                        ": the PC worker heartbeat is stale. Check that the PC is awake and its \
                        worker task is running, then press Fix again."
                    }
                    _ => ".",
                };
                return Ok((
                    "needs-action",
                    format!(
                        "Mac capability inventory completed, but the Windows route is \
                        unavailable{hint} No model inference was run."
                    ),
                ));
            }
            self.nisi_clear()?;
            self.require_idle_router(
                "A router run appeared during the Windows heartbeat recheck.",
            )?;
        }
        let proof = if fix {
            self.prove_windows_inference()?
        } else {
            None
        };
        if let Err(mut error) = self.nisi_v02_bridge() {
            if let (Some(proof), Some(_)) = (&proof, error.status) {
                error.message = format!(
                    "{proof} {}",
                    error.message.replace(" No model inference was run.", "")
                );
            }
            return Err(error);
        }
        if let Some(proof) = proof {
            return Ok((
                "ready",
                format!(
                    "{proof} Router idle, capability inventory complete and Nisi Inference \
                    inventory listed."
                ),
            ));
        }
        Ok((
            "ready",
            "Capability inventory completed; router idle and no pending host job \
            observed. No model inference was run."
                .into(),
        ))
    }

    // online_code_repair.py: def _check_entry(self, started_at)
    pub(super) fn check_entry(&self, started_at: f64) -> Outcome {
        let (code, value) = self.call(ENTRY_READINESS, None, 100.0)?;
        let status = text(field(&value, "status"));
        let evidence = text(field(&value, "evidence"));
        if !matches!(&value, Value::Object(rows) if rows.len() == 4)
            || field(&value, "schemaVersion") != &Value::integer(1)
            || text(field(&value, "operation")) != Some("readiness")
            || status.is_none()
            || evidence.is_none()
        {
            self.step("universal-entry", "invalid", &[]);
            return Err(Error::stop(
                "error",
                "The computer-wide entry returned an invalid readiness result.",
            ));
        }
        match (status, code, evidence) {
            (Some("ready"), 0, Some("fresh-launcher-receipt")) => {
                if !new_readiness_receipt(&self.options.readiness_path, started_at) {
                    self.step("universal-entry", "receipt-unverified", &[]);
                    return Ok((
                        "needs-action",
                        "The entry reported ready, but this click produced no verified private \
                        receipt."
                            .into(),
                    ));
                }
                self.step("universal-entry", "receipt-verified", &[]);
                Ok((
                    "ready",
                    "Computer-wide Online Code Mode readiness verified. No task or model \
                    inference was run."
                        .into(),
                ))
            }
            (Some("degraded"), 3, Some("launcher-preflight-exit")) => {
                self.step("universal-entry", "degraded", &[]);
                Ok((
                    "needs-action",
                    "Computer-wide capability inventory is degraded. No task or model \
                    inference was run."
                        .into(),
                ))
            }
            (
                Some("unavailable"),
                3,
                Some("launcher-timeout" | "launcher-error" | "readiness-unverified"),
            ) => {
                self.step("universal-entry", "unavailable", &[]);
                Ok((
                    "error",
                    "Computer-wide readiness is unavailable. No task or model inference was run."
                        .into(),
                ))
            }
            _ => {
                self.step("universal-entry", "invalid", &[]);
                Err(Error::stop(
                    "error",
                    "The computer-wide entry returned an inconsistent readiness result.",
                ))
            }
        }
    }
}
