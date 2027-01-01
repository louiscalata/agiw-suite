use crate::civil_time::{from_unix_seconds, Civil};
use crate::json::Value;
use crate::mem_guard_common::{
    clean_text, dumps, finite_number, int_in, number, schema_one, PID_MAX,
};
use crate::mem_guard_common::{filename, os_error, Error};
use crate::mem_guard_policy::MAX_PAUSE_SECONDS;
use crate::python_str::{decimal_value, int_from_str, isspace, lstrip, splitlines, strip};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MAX_ENTRIES: usize = 256;
type Entry = (String, Option<Value>, Option<u64>);
const PAUSED_MAX: usize = 256 << 10;
pub const MEMBERS_MAX: usize = 512;
pub type Tree = BTreeMap<i128, (i128, i128)>;

// mem_guard.py: def _start_epoch(text)
pub fn start_epoch(text: &str) -> Option<i128> {
    let mut parts = text.split(isspace).filter(|s| !s.is_empty());
    parts.next()?;
    let name = parts.next()?;
    let month = MONTHS.iter().position(|&s| s == name)?;
    let day = int_from_str(parts.next()?)?;
    let mut clock = parts.next()?.split(':');
    let hour = int_from_str(clock.next()?)?;
    let minute = int_from_str(clock.next()?)?;
    let second = int_from_str(clock.next()?)?;
    let year = int_from_str(parts.next()?)?;
    if parts.next().is_some() || clock.next().is_some() || !(1..=9999).contains(&year) {
        return None;
    }
    let prior = year - 1;
    let year_start = prior * 365 + prior / 4 - prior / 100 + prior / 400;
    let month_start = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334][month];
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days =
        (year_start + month_start + i128::from(leap && month >= 2) - 719_163).checked_add(day)?;
    let hours = days.checked_mul(24)?.checked_add(hour)?;
    let minutes = hours.checked_mul(60)?.checked_add(minute)?;
    minutes.checked_mul(60)?.checked_add(second)
}

// mem_guard.py: def _lstart_text(moment)
pub fn lstart_text(moment: Civil) -> String {
    format!(
        "{} {} {} {:02}:{:02}:{:02} {}",
        WEEKDAYS[moment.weekday as usize],
        MONTHS[moment.month as usize - 1],
        moment.day,
        moment.hour,
        moment.minute,
        moment.second,
        moment.year
    )
}

// mem_guard.py: def same_start(recorded, current)
pub fn same_start(recorded: &Value, current: &Value, utc_offset_seconds: i64) -> bool {
    let (Value::String(recorded), Value::String(current)) = (recorded, current) else {
        return false;
    };
    if recorded == current {
        return true;
    }
    let Some(seconds) = current
        .as_str()
        .and_then(start_epoch)
        .and_then(|t| i64::try_from(t).ok())
        .and_then(|t| t.checked_add(utc_offset_seconds))
    else {
        return false;
    };
    let local = from_unix_seconds(seconds);
    i32::try_from(local.year - 1900).is_ok() && *recorded == lstart_text(local)
}

// mem_guard.py: def _valid_pid(pid)
pub fn valid_pid(pid: &Value) -> Result<i128, Error> {
    int_in(Some(pid), 2, PID_MAX)
        .ok_or_else(|| Error::RegistryError("pid must be an integer greater than 1".into()))
}

// mem_guard.py: def _identities_ps(self, wanted)
fn column<'a>(rest: &mut &'a str) -> &'a str {
    let (field, tail) = rest.split_once(isspace).unwrap_or((rest, ""));
    *rest = lstrip(tail);
    field
}

// mem_guard.py: def _identities_ps(self, wanted)
fn digits(field: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&field.chars().count())
        && field.chars().all(|c| decimal_value(c).is_some())
}

// mem_guard.py: def tree(self)
fn ps_ids(line: &str) -> Option<(i128, i128, i128, &str)> {
    let mut rest = strip(line);
    let mut id = || {
        let field = column(&mut rest);
        if digits(field, 1, 10) {
            int_from_str(field)
        } else {
            None
        }
    };
    Some((id()?, id()?, id()?, rest))
}

// mem_guard.py: def _identities_ps(self, wanted)
fn ps_start(rest: &mut &str) -> Option<String> {
    let fields = [
        column(rest),
        column(rest),
        column(rest),
        column(rest),
        column(rest),
    ];
    let [weekday, month, day, clock, year] = fields;
    let word = |s: &str| matches!(s.as_bytes(), [b'A'..=b'Z', b'a'..=b'z', b'a'..=b'z']);
    let mut hms = clock.split(':');
    if !word(weekday)
        || !word(month)
        || !digits(day, 1, 2)
        || !digits(hms.next()?, 1, 2)
        || !digits(hms.next()?, 2, 2)
        || !digits(hms.next()?, 2, 2)
        || hms.next().is_some()
        || !digits(year, 4, 4)
    {
        return None;
    }
    Some(fields.join(" "))
}

// mem_guard.py: def _identities_ps(self, wanted)
fn identity(ppid: i128, uid: i128, start: String, comm: String, path: String) -> Value {
    Value::object(vec![
        ("ppid", Value::integer(ppid)),
        ("uid", Value::integer(uid)),
        ("startTime", Value::string(start)),
        ("comm", Value::string(comm)),
        ("path", Value::string(path)),
    ])
}

// mem_guard.py: def _identities_ps(self, wanted)
pub fn identities_ps(
    wanted: &[i128],
    stdout: &str,
    stderr: &str,
    returncode: i32,
) -> Option<BTreeMap<i128, Value>> {
    if returncode != 0 && (returncode != 1 || !strip(stderr).is_empty()) {
        return None;
    }
    let wanted: BTreeSet<i128> = wanted.iter().copied().collect();
    let mut found = BTreeMap::new();
    for line in splitlines(stdout).into_iter().take(4096) {
        let Some((pid, ppid, uid, mut rest)) = ps_ids(line) else {
            continue;
        };
        if !wanted.contains(&pid) {
            continue;
        }
        let Some(start) = ps_start(&mut rest) else {
            continue;
        };
        let path = clean_text(Some(&Value::string(rest)), 1024);
        let basename = path.rsplit('/').next().expect("basename");
        let mut comm = clean_text(Some(&Value::string(basename)), 255);
        if path.is_empty() {
            comm.push('?');
        } else if comm.is_empty() {
            comm = path
                .chars()
                .skip(path.chars().count().saturating_sub(255))
                .collect();
        }
        found.insert(pid, identity(ppid, uid, start, comm, path));
    }
    Some(found)
}

// mem_guard.py: def tree(self)
pub fn tree(stdout: &str, pid: i128) -> Option<Tree> {
    if stdout.chars().count() > 8 << 20 {
        return None;
    }
    let mut rows = Tree::new();
    for line in splitlines(stdout).into_iter().take(50_000) {
        if let Some((pid, ppid, uid, "")) = ps_ids(line) {
            rows.insert(pid, (ppid, uid));
        }
    }
    rows.contains_key(&pid).then_some(rows)
}

// mem_guard.py: def _protected(self, tree)
pub fn protected(tree: &Tree, pid: i128, own_parent: Option<i128>) -> BTreeSet<i128> {
    let mut protected = BTreeSet::from([0, 1, pid]);
    protected.extend(own_parent);
    let mut current = pid;
    for _ in 0..128 {
        let parent = tree.get(&current).map_or(0, |row| row.0);
        protected.insert(parent);
        if parent <= 1 || parent == current {
            break;
        }
        current = parent;
    }
    protected
}

// mem_guard.py: def _descends_from(tree, pid, anchor)
pub fn descends_from(tree: &Tree, pid: i128, anchor: i128) -> bool {
    let mut current = pid;
    for _ in 0..256 {
        if current == anchor {
            return true;
        }
        let parent = tree.get(&current).map_or(0, |row| row.0);
        if parent <= 1 || parent == current {
            return false;
        }
        current = parent;
    }
    false
}

// mem_guard.py: def _descendants(tree, root, limit=_MEMBERS_MAX - 1)
pub fn descendants(tree: &Tree, root: i128, limit: usize) -> Vec<i128> {
    let mut children = BTreeMap::<i128, Vec<i128>>::new();
    for (&pid, &(ppid, _)) in tree {
        children.entry(ppid).or_default().push(pid);
    }
    let mut found = Vec::new();
    let mut queue = VecDeque::from([root]);
    let mut seen = BTreeSet::from([root]);
    while found.len() < limit {
        let Some(parent) = queue.pop_front() else {
            break;
        };
        if let Some(group) = children.get(&parent) {
            for &child in group {
                if seen.insert(child) {
                    found.push(child);
                    queue.push_back(child);
                }
            }
        }
    }
    found
}

// mem_guard.py: def _valid_entry(obj)
fn valid_text(value: Option<&Value>, max: usize) -> Option<&Value> {
    value.filter(|v| matches!(v, Value::String(s) if !s.is_empty() && s.len() <= max))
}

// mem_guard.py: def _valid_entry(obj)
fn entry_label(label: Option<&Value>, pid: i128) -> String {
    let text = clean_text(label, 80);
    if text.is_empty() {
        format!("pid {pid}")
    } else {
        text
    }
}

// mem_guard.py: def _valid_entry(obj)
fn entry_fields(obj: &Value) -> Result<Option<Value>, Error> {
    let (Some(pid), Some(start), Some(comm)) = (
        obj.get("pid").and_then(|pid| valid_pid(pid).ok()),
        valid_text(obj.get("startTime"), 64),
        valid_text(obj.get("comm"), 255),
    ) else {
        return Ok(None);
    };
    let label = entry_label(obj.get("label"), pid);
    let registered = obj
        .get("registeredAt")
        .filter(|v| matches!(v, Value::Integer(_) | Value::Float(_)))
        .cloned()
        .unwrap_or(Value::Null);
    let mut entry = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("pid", Value::integer(pid)),
        ("startTime", start.clone()),
        ("comm", comm.clone()),
        ("label", Value::string(label)),
        ("registeredAt", registered),
    ]);
    if let Some(hold) = obj.get("noRepauseUntil") {
        if finite_number(Some(hold))?.is_some() {
            entry.set("noRepauseUntil", hold.clone());
        }
    }
    Ok(Some(entry))
}

// mem_guard.py: def _valid_entry(obj)
pub fn valid_entry(obj: &Value) -> Result<Option<Value>, Error> {
    if !schema_one(obj.get("schemaVersion")) {
        return Ok(None);
    }
    entry_fields(obj)
}

// mem_guard.py: def _valid_member(obj)
pub fn valid_member(obj: &Value) -> Option<Value> {
    let pid = valid_pid(obj.get("pid")?).ok()?;
    let start = valid_text(obj.get("startTime"), 64)?;
    let comm = match obj.get("comm") {
        Some(Value::String(s)) => crate::json::text::take(s, 255),
        _ => crate::json::PyStr::new(),
    };
    Some(Value::object(vec![
        ("pid", Value::integer(pid)),
        ("startTime", start.clone()),
        ("comm", Value::String(comm)),
    ]))
}

// mem_guard.py: def _read_paused(self)
fn valid_pauser(obj: &Value) -> Option<Value> {
    let pid = obj.get("pid").filter(|v| matches!(v, Value::Integer(_)))?;
    let start = valid_text(obj.get("startTime"), 64)?;
    Some(Value::object(vec![
        ("pid", pid.clone()),
        ("startTime", start.clone()),
    ]))
}

// mem_guard.py: def _read_paused(self)
fn paused_job(job: &Value) -> Result<Option<Value>, Error> {
    let (Some(entry), Some(Value::Array(members))) = (entry_fields(job)?, job.get("members"))
    else {
        return Ok(None);
    };
    let Some(paused_at) = finite_number(job.get("pausedAt"))? else {
        return Ok(None);
    };
    let members = members
        .iter()
        .take(MEMBERS_MAX)
        .filter_map(valid_member)
        .collect();
    let resume_by = finite_number(job.get("resumeBy"))?.unwrap_or(paused_at + MAX_PAUSE_SECONDS);
    let pauser = job
        .get("pauser")
        .and_then(valid_pauser)
        .unwrap_or(Value::Null);
    let mut clean = Value::object(Vec::new());
    for key in ["pid", "startTime", "comm", "label"] {
        clean.set(key, entry.get(key).expect("validated entry").clone());
    }
    clean.set("pausedAt", Value::Float(paused_at));
    clean.set("resumeBy", Value::Float(resume_by));
    clean.set("pauser", pauser);
    clean.set("members", Value::Array(members));
    Ok(Some(clean))
}

// mem_guard.py: def _read_paused(self)
pub fn read_paused(data: &Value) -> Result<Vec<Value>, Error> {
    if !schema_one(data.get("schemaVersion")) {
        return Ok(Vec::new());
    }
    let Some(Value::Array(jobs)) = data.get("jobs") else {
        return Ok(Vec::new());
    };
    jobs.iter()
        .take(MAX_ENTRIES)
        .filter_map(|job| paused_job(job).transpose())
        .collect()
}

// mem_guard.py: def register(self, pid, label)
pub fn registration(
    pid: &Value,
    label: &Value,
    tree: Option<&Tree>,
    guard_pid: i128,
    uid: i128,
    identity: Option<&Value>,
    now: f64,
) -> Result<Value, Error> {
    let number = valid_pid(pid)?;
    let guarded = tree.map_or_else(BTreeSet::new, |tree| protected(tree, guard_pid, None));
    let libproc = cfg!(target_os = "macos");
    registration_tree(number, guard_pid, tree, &guarded, libproc)?;
    let ids: BTreeMap<i128, Value> = identity
        .map(|found| (number, found.clone()))
        .into_iter()
        .collect();
    registration_entry(number, label, Some(&ids), uid, now, libproc)
}

// mem_guard.py: def _sources_failed(self)
fn sources_failed(libproc: bool) -> &'static str {
    if libproc {
        "libproc and ps both failed"
    } else {
        "ps failed"
    }
}

// mem_guard.py: def register(self, pid, label)
pub fn registration_tree(
    pid: i128,
    guard_pid: i128,
    tree: Option<&Tree>,
    guarded: &BTreeSet<i128>,
    libproc: bool,
) -> Result<(), Error> {
    let refuse = |text: String| Err(Error::RegistryError(text));
    if pid == guard_pid {
        return refuse("refusing to register mem-guard itself".into());
    }
    let Some(tree) = tree else {
        return refuse(format!(
            "cannot read the process table ({})",
            sources_failed(libproc)
        ));
    };
    let Some(&(parent, _)) = tree.get(&pid) else {
        return refuse(format!("no process {pid}"));
    };
    let caller = tree.get(&guard_pid).expect("tree includes guard").0;
    if caller <= 1 {
        return refuse("run `mem-guard register` from the job's own script".into());
    }
    if !descends_from(tree, pid, caller) {
        return refuse(format!("process {pid} was not started by the calling script; a job may register only itself ($$) or what it started ($!)"));
    }
    if pid != caller && guarded.contains(&pid) {
        return refuse("refusing to register mem-guard or one of its ancestors".into());
    }
    if parent <= 1 {
        return refuse(format!(
            "process {pid} was started by launchd (an app or a daemon); refusing"
        ));
    }
    Ok(())
}

// mem_guard.py: def register(self, pid, label)
pub fn registration_entry(
    pid: i128,
    label: &Value,
    ids: Option<&BTreeMap<i128, Value>>,
    uid: i128,
    now: f64,
    libproc: bool,
) -> Result<Value, Error> {
    let refuse = |text: String| Err(Error::RegistryError(text));
    let Some(ids) = ids else {
        return refuse(format!(
            "cannot read the process identity ({})",
            sources_failed(libproc)
        ));
    };
    let Some(identity) = ids.get(&pid) else {
        return refuse(format!("no process {pid}"));
    };
    if identity.get("uid") != Some(&Value::integer(uid)) {
        return refuse(format!("process {pid} belongs to another user"));
    }
    let Some(Value::String(path)) = identity.get("path") else {
        panic!("expected process path")
    };
    if path.contains(".app/Contents/MacOS/") {
        return refuse(format!(
            "process {pid} is an app ({}); refusing",
            crate::mem_guard_common::py_str(identity.get("comm"))
        ));
    }
    let at = format!("{now:.3}").parse().expect("rounded clock");
    Ok(Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("pid", Value::integer(pid)),
        (
            "startTime",
            identity.get("startTime").expect("process start").clone(),
        ),
        ("comm", identity.get("comm").expect("process name").clone()),
        ("label", Value::string(entry_label(Some(label), pid))),
        ("registeredAt", Value::Float(at)),
    ]))
}

// mem_guard.py: def register(self, pid, label)
pub fn registration_matches(existing: &Value, entry: &Value, utc_offset_seconds: i64) -> bool {
    same_start(
        existing.get("startTime").expect("validated entry"),
        entry.get("startTime").expect("process start"),
        utc_offset_seconds,
    ) && existing.get("comm").expect("validated entry") == entry.get("comm").expect("process name")
}

// mem_guard.py: def list_pausable(self)
fn matches_entry(entry: &Value, current: &Value, uid: i128, utc_offset_seconds: i64) -> bool {
    current.get("uid") == Some(&Value::integer(uid))
        && registration_matches(entry, current, utc_offset_seconds)
}

// mem_guard.py: def list_pausable(self)
pub fn list_pausable(
    entries: &[Value],
    ids: Option<&BTreeMap<i128, Value>>,
    uid: i128,
    utc_offset_seconds: i64,
) -> Vec<Value> {
    let Some(ids) = ids else {
        return Vec::new();
    };
    entries
        .iter()
        .filter(|entry| {
            int_in(entry.get("pid"), 2, PID_MAX)
                .and_then(|pid| ids.get(&pid))
                .is_some_and(|current| matches_entry(entry, current, uid, utc_offset_seconds))
        })
        .cloned()
        .collect()
}

// mem_guard.py: def paused(self)
pub fn paused(jobs: &[Value]) -> Vec<Value> {
    jobs.iter()
        .map(|job| {
            let Some(Value::Array(members)) = job.get("members") else {
                panic!("expected validated members")
            };
            let mut summary = Value::object(Vec::new());
            for key in ["pid", "label", "comm", "pausedAt"] {
                summary.set(key, job.get(key).expect("validated job").clone());
            }
            summary.set("members", Value::integer(members.len() as i128));
            summary
        })
        .collect()
}

// mem_guard.py: def pause_all(self, exclude=(), *, max_pause_seconds=None)
pub fn recovery_fits(record: &[Value], job: &Value) -> Result<bool, &'static str> {
    if record.len() >= MAX_ENTRIES {
        return Ok(false);
    }
    let mut jobs = record.to_vec();
    jobs.push(job.clone());
    let data = Value::object(vec![
        ("schemaVersion", Value::integer(1)),
        ("jobs", Value::Array(jobs)),
    ]);
    Ok(dumps(&data)?.len() <= PAUSED_MAX)
}

// mem_guard.py: def _stop_member(self, member, root_pid, tree)
pub fn can_stop_member(
    member: &Value,
    current: Option<&Value>,
    root_pid: i128,
    tree: &Tree,
    uid: i128,
    closing: bool,
    utc_offset_seconds: i64,
) -> bool {
    let Some(current) = current else {
        return false;
    };
    if closing || !matches_entry(member, current, uid, utc_offset_seconds) {
        return false;
    }
    let pid = valid_pid(member.get("pid").expect("validated member")).expect("valid pid");
    pid == root_pid
        || tree
            .get(&pid)
            .is_some_and(|&(parent, _)| current.get("ppid") == Some(&Value::integer(parent)))
}

// mem_guard.py: def _resume_locked(self, pids, ids, fetched)
pub fn can_resume_member(
    member: &Value,
    current: Option<&Value>,
    uid: i128,
    utc_offset_seconds: i64,
) -> bool {
    current.is_some_and(|now| {
        now.get("uid") == Some(&Value::integer(uid))
            && same_start(
                member.get("startTime").expect("validated member"),
                now.get("startTime").expect("process identity"),
                utc_offset_seconds,
            )
    })
}

// mem_guard.py: def resume_overdue(self)
pub fn resume_overdue(
    jobs: &[Value],
    now: f64,
    pid: i128,
    ids: Option<&BTreeMap<i128, Value>>,
    utc_offset_seconds: i64,
) -> BTreeSet<i128> {
    let mut due = BTreeSet::new();
    for job in jobs {
        let root = valid_pid(job.get("pid").expect("validated job")).expect("valid pid");
        if now >= number(job.get("resumeBy")).expect("validated deadline") {
            due.insert(root);
            continue;
        }
        let (Some(ids), Some(pauser)) = (ids, job.get("pauser").filter(|p| p.truthy())) else {
            continue;
        };
        let pauser_pid = int_in(pauser.get("pid"), i128::MIN, i128::MAX);
        if pauser_pid == Some(pid) {
            continue;
        }
        let current = pauser_pid.and_then(|id| ids.get(&id));
        if !current.is_some_and(|identity| {
            same_start(
                pauser.get("startTime").expect("validated pauser"),
                identity.get("startTime").expect("process identity"),
                utc_offset_seconds,
            )
        }) {
            due.insert(root);
        }
    }
    due
}

const ENTRY_MAX: usize = 4 << 10;
const PS_ENV: [(&str, &str); 3] = [
    ("LC_ALL", "C"),
    ("TZ", "UTC0"),
    ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
];

type ReadIdentities = fn(&[i128]) -> Option<BTreeMap<i128, Value>>;

struct Processes {
    tree: fn() -> Option<Tree>,
    identities: ReadIdentities,
    kill: fn(i32, i32) -> std::io::Result<()>,
}

pub struct Registry {
    pub root: std::path::PathBuf,
    uid: u32,
    pid: i128,
    clock: fn() -> f64,
    processes: Option<Processes>,
    closing: std::sync::atomic::AtomicBool,
    signal_lock: std::sync::Mutex<()>,
}

// mem_guard.py: def same_start(recorded, current)
fn same_start_here(recorded: &Value, current: &Value) -> bool {
    let offset = match current {
        Value::String(text) => text
            .as_str()
            .and_then(start_epoch)
            .and_then(|epoch| i64::try_from(epoch).ok())
            .and_then(agiw_posix_sys::utc_offset),
        _ => None,
    };
    match offset {
        Some(seconds) => same_start(recorded, current, seconds),
        None => matches!((recorded, current), (Value::String(a), Value::String(b)) if a == b),
    }
}

// Python 3.13, Python/bltinmodule.c: round(number, ndigits=None)
fn round3(value: f64) -> f64 {
    format!("{value:.3}").parse().expect("rounded clock")
}

// mem_guard.py: def _run(runner, args, timeout, env=None)
fn ps(args: &[&str]) -> crate::process::Outcome {
    let argv: Vec<String> = std::iter::once("/bin/ps")
        .chain(args.iter().copied())
        .map(str::to_string)
        .collect();
    let env: Vec<(String, String)> = PS_ENV
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    crate::process::run(&argv, None, &env, std::time::Duration::from_secs(2))
}

// mem_guard.py: _ENTRY_NAME = re.compile(r"^(\d{1,10})\.json$")
fn entry_pid(name: &str) -> Option<i128> {
    let digits = name.strip_suffix(".json")?;
    let count = digits.chars().count();
    ((1..=10).contains(&count) && digits.chars().all(|c| decimal_value(c).is_some()))
        .then(|| int_from_str(digits))
        .flatten()
}

// mem_guard.py: def _job_summary(job)
fn key(job: &Value) -> (Value, Value) {
    (
        job.get("pid").cloned().unwrap_or(Value::Null),
        job.get("startTime").cloned().unwrap_or(Value::Null),
    )
}

impl Registry {
    // mem_guard.py: def __init__(self, root=None, *, runner=None, kill=None, uid=None, pid=None, clock=None, procs=None)
    pub fn new(root: std::path::PathBuf, uid: u32, pid: i128, clock: fn() -> f64) -> Registry {
        Registry {
            root,
            uid,
            pid,
            clock,
            processes: None,
            closing: std::sync::atomic::AtomicBool::new(false),
            signal_lock: std::sync::Mutex::new(()),
        }
    }

    // mem_guard.py: def __init__(self, root=None, *, runner=None, kill=None, uid=None, pid=None, clock=None, procs=None)
    pub fn with_processes(
        mut self,
        tree: fn() -> Option<Tree>,
        identities: ReadIdentities,
        kill: fn(i32, i32) -> std::io::Result<()>,
    ) -> Self {
        self.processes = Some(Processes {
            tree,
            identities,
            kill,
        });
        self
    }

    // mem_guard.py: def __init__(self, root=None, *, runner=None, kill=None, uid=None, pid=None, clock=None, procs=None)
    fn pausable_dir(&self) -> std::path::PathBuf {
        self.root.join("pausable")
    }

    // mem_guard.py: def __init__(self, root=None, *, runner=None, kill=None, uid=None, pid=None, clock=None, procs=None)
    fn paused_path(&self) -> std::path::PathBuf {
        self.root.join("paused.json")
    }

    // mem_guard.py: def stop_pausing(self, timeout=2.0)
    pub fn stop_pausing(&self, timeout: f64) {
        self.closing
            .store(true, std::sync::atomic::Ordering::SeqCst);
        drop(self.signal_lock.lock().expect("signal lock"));
        if self.root.is_dir() {
            drop(self.lock(timeout));
        }
    }

    // mem_guard.py: def identities(self, pids), def default_procs()
    pub fn identities(
        &self,
        pids: impl IntoIterator<Item = i128>,
    ) -> Option<BTreeMap<i128, Value>> {
        let wanted: Vec<i128> = pids
            .into_iter()
            .filter(|pid| 1 < *pid && *pid <= PID_MAX)
            .collect::<BTreeSet<i128>>()
            .into_iter()
            .collect();
        if wanted.is_empty() {
            return Some(BTreeMap::new());
        }
        if let Some(processes) = &self.processes {
            return (processes.identities)(&wanted);
        }
        #[cfg(target_os = "macos")]
        if let Some(found) = self.identities_libproc(&wanted) {
            return Some(found);
        }
        let list: Vec<String> = wanted.iter().map(i128::to_string).collect();
        match ps(&["-o", "pid=,ppid=,uid=,lstart=,comm=", "-p", &list.join(",")]) {
            crate::process::Outcome::Exited {
                code,
                stdout,
                stderr,
            } => identities_ps(&wanted, &stdout, &stderr, code.unwrap_or(-1)),
            _ => None,
        }
    }

    #[cfg(target_os = "macos")]
    // mem_guard.py: def _identities_libproc(self, wanted), mem_guard_probes.py: def path(self, pid)
    fn identities_libproc(&self, wanted: &[i128]) -> Option<BTreeMap<i128, Value>> {
        use agiw_posix_sys::libproc;
        let mut found = BTreeMap::new();
        for &number in wanted {
            let pid = i32::try_from(number).expect("validated pid");
            let info = match libproc::bsd(pid) {
                Ok(None) => continue,
                Ok(Some(info)) => info,
                Err(_) => {
                    let Some(short) = libproc::short(pid).ok()? else {
                        continue;
                    };
                    if short.uid == self.uid {
                        return None;
                    }
                    found.insert(
                        number,
                        identity(
                            short.ppid.into(),
                            short.uid.into(),
                            String::new(),
                            "?".into(),
                            String::new(),
                        ),
                    );
                    continue;
                }
            };
            let moment = from_unix_seconds(i64::try_from(info.start_sec).ok()?);
            i32::try_from(moment.year - 1900).ok()?;
            let path = agiw_posix_sys::process_path(pid).unwrap_or_default();
            let path = clean_text(Some(&Value::string(&path.to_string_lossy())), 1024);
            let basename = path.rsplit('/').next().expect("basename");
            let mut comm = clean_text(Some(&Value::string(basename)), 255);
            if comm.is_empty() {
                let bytes = info
                    .comm
                    .split(|byte| *byte == 0)
                    .next()
                    .expect("kernel comm");
                comm = clean_text(Some(&Value::string(&String::from_utf8_lossy(bytes))), 255);
                if comm.is_empty() {
                    comm.push('?');
                }
            }
            found.insert(
                number,
                identity(
                    info.ppid.into(),
                    info.uid.into(),
                    lstart_text(moment),
                    comm,
                    path,
                ),
            );
        }
        Some(found)
    }

    #[cfg(target_os = "macos")]
    // mem_guard.py: def _tree_libproc(self)
    fn tree_libproc(&self) -> Option<Tree> {
        use agiw_posix_sys::libproc;
        let mut rows = Tree::new();
        for pid in libproc::pids()?.into_iter().take(50_000) {
            if let Ok(Some(info)) = libproc::short(pid) {
                rows.insert(pid.into(), (info.ppid.into(), info.uid.into()));
            }
        }
        rows.contains_key(&self.pid).then_some(rows)
    }

    // mem_guard.py: def tree(self), def default_procs()
    pub fn tree(&self) -> Option<Tree> {
        if let Some(processes) = &self.processes {
            return (processes.tree)();
        }
        #[cfg(target_os = "macos")]
        if let Some(rows) = self.tree_libproc() {
            return Some(rows);
        }
        match ps(&["-axo", "pid=,ppid=,uid="]) {
            crate::process::Outcome::Exited {
                code: Some(0),
                stdout,
                ..
            } => tree(&stdout, self.pid),
            _ => None,
        }
    }

    // mem_guard.py: def _protected(self, tree)
    fn protected(&self, tree: &Tree) -> BTreeSet<i128> {
        let own = self.pid == i128::from(std::process::id());
        protected(
            tree,
            self.pid,
            own.then(|| i128::from(agiw_posix_sys::getppid())),
        )
    }

    // mem_guard.py: def _lock(self, timeout=2.0)
    fn lock(&self, timeout: f64) -> Result<std::fs::File, Error> {
        use std::os::unix::fs::OpenOptionsExt;
        crate::mem_guard_common::ensure_private_dir(&self.root, self.uid)?;
        let path = self.root.join(".lock");
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(agiw_posix_sys::O_NOFOLLOW)
            .open(&path)
            .map_err(|error| os_error(&error, Some(filename(&path)), None))?;
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs_f64(timeout.max(0.0));
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(Error::RegistryError("mem-guard state is busy".into()));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(std::fs::TryLockError::Error(error)) => {
                    return Err(os_error(&error, None, None))
                }
            }
        }
    }

    // mem_guard.py: def _pausable_fd(self)
    fn pausable_ok(&self) -> bool {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        std::fs::File::options()
            .read(true)
            .custom_flags(agiw_posix_sys::O_DIRECTORY | agiw_posix_sys::O_NOFOLLOW)
            .open(self.pausable_dir())
            .and_then(|dir| dir.metadata())
            .is_ok_and(|info| info.is_dir() && info.uid() == self.uid)
    }

    // mem_guard.py: def _entries(self, fd)
    fn entries(&self) -> Result<Vec<Entry>, Error> {
        let Ok(listing) = std::fs::read_dir(self.pausable_dir()) else {
            return Ok(Vec::new());
        };
        let mut names: Vec<String> = listing
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect();
        names.sort();
        let mut found = Vec::new();
        for name in names {
            let Some(pid) = entry_pid(&name) else {
                continue;
            };
            let (data, inode) = crate::mem_guard_common::read_small_json_file(
                &self.pausable_dir().join(&name),
                ENTRY_MAX,
                self.uid,
            );
            let entry = data
                .as_ref()
                .map_or(Ok(None), valid_entry)?
                .filter(|entry| entry.get("pid") == Some(&Value::integer(pid)));
            found.push((name, entry, inode));
            if found.len() >= MAX_ENTRIES {
                break;
            }
        }
        Ok(found)
    }

    // mem_guard.py: def _unlink_if_same(fd, name, inode)
    fn unlink_if_same(&self, name: &str, inode: Option<u64>) {
        use std::os::unix::fs::MetadataExt;
        let path = self.pausable_dir().join(name);
        let same = match inode {
            None => true,
            Some(number) => std::fs::symlink_metadata(&path).is_ok_and(|info| info.ino() == number),
        };
        if same {
            drop(std::fs::remove_file(path));
        }
    }

    // mem_guard.py: def has_entries(self)
    pub fn has_entries(&self) -> bool {
        self.pausable_ok()
            && std::fs::read_dir(self.pausable_dir()).is_ok_and(|listing| {
                listing
                    .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                    .any(|name| entry_pid(&name).is_some())
            })
    }

    // mem_guard.py: def _read_paused(self)
    fn read_paused(&self) -> Result<Vec<Value>, Error> {
        let (data, _) = crate::mem_guard_common::read_small_json_file(
            &self.paused_path(),
            PAUSED_MAX,
            self.uid,
        );
        data.as_ref().map_or_else(|| Ok(Vec::new()), read_paused)
    }

    fn read_paused_for_pause(&self) -> Result<Option<Vec<Value>>, Error> {
        let (data, _) = crate::mem_guard_common::try_read_small_json_file(
            &self.paused_path(),
            PAUSED_MAX,
            self.uid,
            true,
        );
        match data {
            Ok(Some(data)) => read_paused(&data).map(Some),
            Ok(None) => Ok(Some(Vec::new())),
            Err(_) => Ok(None),
        }
    }

    // mem_guard.py: def _write_paused(self, jobs)
    fn write_paused(&self, jobs: Vec<Value>) -> Result<(), Error> {
        if jobs.is_empty() {
            return match std::fs::remove_file(self.paused_path()) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    Err(os_error(&error, Some(filename(&self.paused_path())), None))
                }
                _ => Ok(()),
            };
        }
        let record = Value::object(vec![
            ("schemaVersion", Value::integer(1)),
            ("jobs", Value::Array(jobs)),
        ]);
        crate::mem_guard_common::write_file(&self.root, "paused.json", &record, false)
    }

    // mem_guard.py: def _signal(self, pid, sig)
    fn signal(&self, pid: i128, sig: i32) -> &'static str {
        if pid <= 1 || pid == self.pid {
            return "failed";
        }
        let Ok(pid) = i32::try_from(pid) else {
            return "failed";
        };
        let result = match &self.processes {
            Some(processes) => (processes.kill)(pid, sig),
            None => agiw_posix_sys::kill(pid, sig),
        };
        match result {
            Ok(()) => "sent",
            Err(error) if error.raw_os_error() == Some(3) => "gone",
            Err(_) => "failed",
        }
    }

    // mem_guard.py: def register(self, pid, label)
    pub fn register(&self, pid: &Value, label: &Value) -> Result<Value, Error> {
        let number = valid_pid(pid)?;
        let tree = if number == self.pid {
            None
        } else {
            self.tree()
        };
        let guarded = tree
            .as_ref()
            .map_or_else(BTreeSet::new, |tree| self.protected(tree));
        let libproc = self.processes.is_none() && cfg!(target_os = "macos");
        registration_tree(number, self.pid, tree.as_ref(), &guarded, libproc)?;
        let ids = self.identities([number]);
        let entry = registration_entry(
            number,
            label,
            ids.as_ref(),
            i128::from(self.uid),
            (self.clock)(),
            libproc,
        )?;
        let _lock = self.lock(2.0)?;
        crate::mem_guard_common::ensure_private_dir(&self.pausable_dir(), self.uid)?;
        let name = format!("{number}.json");
        let path = self.pausable_dir().join(&name);
        if std::fs::symlink_metadata(&path).is_ok() {
            let (data, _) =
                crate::mem_guard_common::read_small_json_file(&path, ENTRY_MAX, self.uid);
            if let Some(existing) = data.as_ref().map_or(Ok(None), valid_entry)? {
                if same_start_here(
                    existing.get("startTime").expect("validated"),
                    entry.get("startTime").expect("identity"),
                ) && existing.get("comm") == entry.get("comm")
                {
                    return Ok(existing);
                }
            }
            std::fs::remove_file(&path)
                .map_err(|error| os_error(&error, Some(filename(&path)), None))?;
        }
        match crate::mem_guard_common::write_file(&self.pausable_dir(), &name, &entry, true) {
            Err(error) if error.code() == "FILEEXISTSERROR" => Err(Error::RegistryError(format!(
                "process {number} is already registered"
            ))),
            other => other.map(|()| entry),
        }
    }

    // mem_guard.py: def _has_entry(self, name)
    fn has_entry(&self, name: &str) -> bool {
        self.pausable_ok() && std::fs::symlink_metadata(self.pausable_dir().join(name)).is_ok()
    }

    // mem_guard.py: def unregister(self, pid)
    pub fn unregister(&self, pid: &Value) -> Result<bool, Error> {
        let number = valid_pid(pid)?;
        let name = format!("{number}.json");
        let mut removed = false;
        if self.has_entry(&name) {
            let _lock = self.lock(2.0)?;
            if self.pausable_ok() {
                match std::fs::remove_file(self.pausable_dir().join(&name)) {
                    Ok(()) => removed = true,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(os_error(&error, Some(crate::python_str::repr(&name)), None))
                    }
                }
            }
        }
        if self
            .read_paused()?
            .iter()
            .any(|job| job.get("pid") == Some(&Value::integer(number)))
        {
            self.resume(Some(&BTreeSet::from([number])), 2.0)?;
        }
        Ok(removed)
    }

    // mem_guard.py: def list_pausable(self)
    pub fn list_pausable(&self) -> Result<Vec<Value>, Error> {
        if !self.pausable_ok() {
            return Ok(Vec::new());
        }
        let entries = self.entries()?;
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let pids = entries
            .iter()
            .filter_map(|(_, entry, _)| int_in(entry.as_ref()?.get("pid"), 2, PID_MAX));
        let Some(ids) = self.identities(pids.collect::<Vec<i128>>()) else {
            return Ok(Vec::new());
        };
        let mut valid = Vec::new();
        for (name, entry, inode) in entries {
            let current = entry
                .as_ref()
                .and_then(|entry| int_in(entry.get("pid"), 2, PID_MAX))
                .and_then(|pid| ids.get(&pid));
            match (entry, current) {
                (Some(entry), Some(current))
                    if current.get("uid") == Some(&Value::integer(i128::from(self.uid)))
                        && same_start_here(
                            entry.get("startTime").expect("validated"),
                            current.get("startTime").expect("identity"),
                        )
                        && current.get("comm") == entry.get("comm") =>
                {
                    valid.push(entry);
                }
                _ => self.unlink_if_same(&name, inode),
            }
        }
        Ok(valid)
    }

    // mem_guard.py: def hold(self, keys, seconds)
    pub fn hold(&self, keys: &[(Value, Value)], seconds: f64) -> Result<(), Error> {
        if keys.is_empty() {
            return Ok(());
        }
        let until = round3((self.clock)() + seconds);
        let _lock = self.lock(2.0)?;
        crate::mem_guard_common::ensure_private_dir(&self.pausable_dir(), self.uid)?;
        let entries = if self.pausable_ok() {
            self.entries()?
        } else {
            Vec::new()
        };
        for (name, entry, _) in entries {
            if let Some(mut entry) = entry.filter(|entry| keys.contains(&key(entry))) {
                entry.set("noRepauseUntil", Value::Float(until));
                crate::mem_guard_common::write_file(&self.pausable_dir(), &name, &entry, false)?;
            }
        }
        Ok(())
    }

    // mem_guard.py: def paused(self)
    pub fn paused(&self) -> Result<Vec<Value>, Error> {
        Ok(paused(&self.read_paused()?))
    }

    // mem_guard.py: def paused_jobs(self)
    pub fn paused_jobs(&self) -> Result<Vec<Value>, Error> {
        self.read_paused()
    }

    // mem_guard.py: def pause_all(self, exclude=(), *, max_pause_seconds=None)
    pub fn pause_all(
        &self,
        exclude: &[(Value, Value)],
        max_pause_seconds: Option<f64>,
    ) -> Result<Vec<Value>, Error> {
        if self.closing.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(Vec::new());
        }
        let now = (self.clock)();
        let limit = max_pause_seconds.unwrap_or(MAX_PAUSE_SECONDS);
        let Some(record) = self.read_paused_for_pause()? else {
            return Ok(Vec::new());
        };
        let already: Vec<(Value, Value)> = record.iter().map(key).collect();
        let todo: Vec<Value> = self
            .list_pausable()?
            .into_iter()
            .filter(|entry| {
                !already.contains(&key(entry))
                    && !exclude.contains(&key(entry))
                    && number(entry.get("noRepauseUntil"))
                        .unwrap_or(0.0)
                        .partial_cmp(&now)
                        != Some(std::cmp::Ordering::Greater)
            })
            .collect();
        if todo.is_empty() {
            return Ok(Vec::new());
        }
        let Some(tree) = self.tree() else {
            return Ok(Vec::new());
        };
        let jobs = self.pause_plans(&todo, &tree, now, limit);
        if jobs.is_empty() {
            return Ok(Vec::new());
        }
        let _lock = self.lock(2.0)?;
        if self.closing.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(Vec::new());
        }
        let Some(mut record) = self.read_paused_for_pause()? else {
            return Ok(Vec::new());
        };
        let keys: Vec<(Value, Value)> = record.iter().map(key).collect();
        let mut added = Vec::new();
        for job in jobs {
            let pid = int_in(job.get("pid"), 2, PID_MAX).expect("planned job");
            if keys.contains(&key(&job))
                || record.len() >= MAX_ENTRIES
                || !self.has_entry(&format!("{pid}.json"))
                || !recovery_fits(&record, &job).map_err(Error::ValueError)?
            {
                continue;
            }
            record.push(job.clone());
            added.push(job);
        }
        if added.is_empty() {
            return Ok(Vec::new());
        }
        self.write_paused(record.clone())?;
        let mut pruned = false;
        for job in &mut added {
            let root = int_in(job.get("pid"), 2, PID_MAX).expect("planned job");
            let Some(Value::Array(members)) = job.get("members") else {
                panic!("expected planned members")
            };
            let stopped: Vec<Value> = members
                .iter()
                .filter(|member| self.stop_member(member, root, &tree))
                .cloned()
                .collect();
            pruned = pruned || stopped.len() != members.len();
            job.set("members", Value::Array(stopped));
        }
        if pruned {
            let kept: Vec<Value> = record
                .iter()
                .map(|job| {
                    added
                        .iter()
                        .find(|fresh| key(fresh) == key(job))
                        .unwrap_or(job)
                        .clone()
                })
                .filter(|job| matches!(job.get("members"), Some(Value::Array(m)) if !m.is_empty()))
                .collect();
            self.write_paused(kept)?;
        }
        Ok(added
            .into_iter()
            .filter(|job| matches!(job.get("members"), Some(Value::Array(m)) if !m.is_empty()))
            .collect())
    }

    // mem_guard.py: def pause_all(self, exclude=(), *, max_pause_seconds=None)
    fn pause_plans(&self, todo: &[Value], tree: &Tree, now: f64, limit: f64) -> Vec<Value> {
        let uid = i128::from(self.uid);
        let protected = self.protected(tree);
        let mut plans = Vec::new();
        for entry in todo {
            let root = int_in(entry.get("pid"), 2, PID_MAX).expect("validated entry");
            if protected.contains(&root) {
                continue;
            }
            let pids: Vec<i128> = std::iter::once(root)
                .chain(descendants(tree, root, MEMBERS_MAX - 1))
                .filter(|p| {
                    *p > 1
                        && !protected.contains(p)
                        && tree.get(p).map_or(-1, |&(_, owner)| owner) == uid
                })
                .collect();
            plans.push((entry, pids));
        }
        let wanted = std::iter::once(self.pid).chain(plans.iter().flat_map(|(_, p)| p.clone()));
        let Some(ids) = self.identities(wanted.collect::<Vec<i128>>()) else {
            return Vec::new();
        };
        let pauser = ids.get(&self.pid).map_or(Value::Null, |me| {
            Value::object(vec![
                ("pid", Value::integer(self.pid)),
                ("startTime", me.get("startTime").expect("identity").clone()),
            ])
        });
        let mut jobs = Vec::new();
        for (entry, pids) in plans {
            let root = int_in(entry.get("pid"), 2, PID_MAX).expect("validated entry");
            let fits = ids.get(&root).is_some_and(|current| {
                current.get("uid") == Some(&Value::integer(uid))
                    && same_start_here(
                        entry.get("startTime").expect("validated entry"),
                        current.get("startTime").expect("identity"),
                    )
                    && current.get("comm") == entry.get("comm")
            });
            if !fits {
                continue;
            }
            let members: Vec<Value> = pids
                .iter()
                .filter_map(|p| {
                    let ident = ids.get(p)?;
                    if ident.get("uid") != Some(&Value::integer(uid)) {
                        return None;
                    }
                    if *p != root && ident.get("ppid") != Some(&Value::integer(tree[p].0)) {
                        return None;
                    }
                    Some(Value::object(vec![
                        ("pid", Value::integer(*p)),
                        (
                            "startTime",
                            ident.get("startTime").expect("identity").clone(),
                        ),
                        ("comm", ident.get("comm").expect("identity").clone()),
                    ]))
                })
                .take(MEMBERS_MAX)
                .collect();
            jobs.push(Value::object(vec![
                ("pid", Value::integer(root)),
                (
                    "startTime",
                    entry.get("startTime").expect("validated").clone(),
                ),
                ("comm", entry.get("comm").expect("validated").clone()),
                ("label", entry.get("label").expect("validated").clone()),
                ("pausedAt", Value::Float(round3(now))),
                ("resumeBy", Value::Float(round3(now + limit))),
                ("pauser", pauser.clone()),
                ("members", Value::Array(members)),
            ]));
        }
        jobs
    }

    // mem_guard.py: def _stop_member(self, member, root_pid, tree)
    fn stop_member(&self, member: &Value, root: i128, tree: &Tree) -> bool {
        let _guard = self.signal_lock.lock().expect("signal lock");
        if self.closing.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        let pid = int_in(member.get("pid"), 2, PID_MAX).expect("planned member");
        let fresh = self.identities([pid]);
        let Some(current) = fresh.as_ref().and_then(|ids| ids.get(&pid)) else {
            return false;
        };
        if self.closing.load(std::sync::atomic::Ordering::SeqCst)
            || current.get("uid") != Some(&Value::integer(i128::from(self.uid)))
            || !same_start_here(
                member.get("startTime").expect("planned member"),
                current.get("startTime").expect("identity"),
            )
            || current.get("comm") != member.get("comm")
            || (pid != root && current.get("ppid") != Some(&Value::integer(tree[&pid].0)))
        {
            return false;
        }
        self.signal(pid, agiw_posix_sys::SIGSTOP) != "gone"
    }

    // mem_guard.py: def resume(self, pids=None, *, timeout=2.0)
    pub fn resume(&self, pids: Option<&BTreeSet<i128>>, timeout: f64) -> Result<Vec<Value>, Error> {
        let targets: Vec<Value> = self
            .read_paused()?
            .into_iter()
            .filter(|job| pids.is_none_or(|wanted| wanted.contains(&job_pid(job))))
            .collect();
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let fetched: BTreeSet<i128> = targets.iter().flat_map(member_pids).collect();
        let Some(ids) = self.identities(fetched.iter().copied()) else {
            return Ok(Vec::new());
        };
        let _lock = self.lock(timeout)?;
        self.resume_locked(pids, ids, &fetched)
    }

    // mem_guard.py: def _resume_locked(self, pids, ids, fetched)
    fn resume_locked(
        &self,
        pids: Option<&BTreeSet<i128>>,
        mut ids: BTreeMap<i128, Value>,
        fetched: &BTreeSet<i128>,
    ) -> Result<Vec<Value>, Error> {
        let jobs = self.read_paused()?;
        let targeted = |job: &Value| pids.is_none_or(|wanted| wanted.contains(&job_pid(job)));
        if !jobs.iter().any(targeted) {
            return Ok(Vec::new());
        }
        let missing: BTreeSet<i128> = jobs
            .iter()
            .filter(|job| targeted(job))
            .flat_map(member_pids)
            .filter(|pid| !fetched.contains(pid))
            .collect();
        if !missing.is_empty() {
            let Some(more) = self.identities(missing) else {
                return Ok(Vec::new());
            };
            ids.extend(more);
        }
        let uid = Value::integer(i128::from(self.uid));
        let mut resumed = Vec::new();
        let mut keep = Vec::new();
        for job in jobs {
            if !targeted(&job) {
                keep.push(job);
                continue;
            }
            let Some(Value::Array(members)) = job.get("members") else {
                panic!("expected validated members")
            };
            let mut sent = Vec::new();
            let mut left = Vec::new();
            for member in members.iter().rev() {
                let pid = int_in(member.get("pid"), 2, PID_MAX).expect("validated member");
                let alive = ids.get(&pid).is_some_and(|now| {
                    now.get("uid") == Some(&uid)
                        && same_start_here(
                            member.get("startTime").expect("validated member"),
                            now.get("startTime").expect("identity"),
                        )
                });
                if !alive {
                    continue;
                }
                match self.signal(pid, agiw_posix_sys::SIGCONT) {
                    "sent" => sent.push(Value::integer(pid)),
                    "failed" => left.push(member.clone()),
                    _ => {}
                }
            }
            let kept: Vec<Value> = members
                .iter()
                .filter(|m| left.contains(m))
                .cloned()
                .collect();
            let mut report = job.clone();
            report.set("resumed", Value::Array(sent));
            report.set(
                "failed",
                Value::Array(
                    left.iter()
                        .map(|m| m.get("pid").expect("member").clone())
                        .collect(),
                ),
            );
            resumed.push(report);
            if !kept.is_empty() {
                let mut held = job.clone();
                held.set("members", Value::Array(kept));
                keep.push(held);
            }
        }
        self.write_paused(keep)?;
        Ok(resumed)
    }

    // mem_guard.py: def resume_overdue(self)
    pub fn resume_overdue(&self) -> Result<Vec<Value>, Error> {
        let jobs = self.read_paused()?;
        if jobs.is_empty() {
            return Ok(Vec::new());
        }
        let now = (self.clock)();
        let pausers: BTreeSet<i128> = jobs
            .iter()
            .filter_map(|job| int_in(job.get("pauser")?.get("pid"), i128::MIN, i128::MAX))
            .collect();
        let ids = if pausers.is_empty() {
            Some(BTreeMap::new())
        } else {
            self.identities(pausers)
        };
        let mut due = BTreeSet::new();
        for job in &jobs {
            let pauser = job.get("pauser").filter(|p| p.truthy());
            if now >= number(job.get("resumeBy")).expect("validated deadline") {
                due.insert(job_pid(job));
                continue;
            }
            let (Some(pauser), Some(ids)) = (pauser, ids.as_ref()) else {
                continue;
            };
            let pauser_pid = int_in(pauser.get("pid"), i128::MIN, i128::MAX);
            if pauser_pid == Some(self.pid) {
                continue;
            }
            let same = pauser_pid
                .and_then(|pid| ids.get(&pid))
                .is_some_and(|current| {
                    same_start_here(
                        pauser.get("startTime").expect("validated pauser"),
                        current.get("startTime").expect("identity"),
                    )
                });
            if !same {
                due.insert(job_pid(job));
            }
        }
        if due.is_empty() {
            return Ok(Vec::new());
        }
        self.resume(Some(&due), 2.0)
    }
}

// mem_guard.py: def _resume_locked(self, pids, ids, fetched)
fn job_pid(job: &Value) -> i128 {
    int_in(job.get("pid"), 2, PID_MAX).expect("validated job")
}

// mem_guard.py: def resume(self, pids=None, *, timeout=2.0)
fn member_pids(job: &Value) -> Vec<i128> {
    let Some(Value::Array(members)) = job.get("members") else {
        panic!("expected validated members")
    };
    members
        .iter()
        .map(|member| int_in(member.get("pid"), 2, PID_MAX).expect("validated member"))
        .collect()
}
