use crate::civil_time::{from_unix_seconds, Civil};
use crate::json::Value;
use crate::mem_guard_common::{clean_text, dumps, int_in, number, schema_one, PID_MAX};
use crate::mem_guard_policy::MAX_PAUSE_SECONDS;
use crate::python_str::{decimal_value, int_from_str, isspace, lstrip, splitlines, strip};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MAX_ENTRIES: usize = 256;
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
    let Some(seconds) = start_epoch(current)
        .and_then(|t| i64::try_from(t).ok())
        .and_then(|t| t.checked_add(utc_offset_seconds))
    else {
        return false;
    };
    let local = from_unix_seconds(seconds);
    i32::try_from(local.year - 1900).is_ok() && *recorded == lstart_text(local)
}

// mem_guard.py: def _valid_pid(pid)
pub fn valid_pid(pid: &Value) -> Result<i128, &'static str> {
    int_in(Some(pid), 2, PID_MAX).ok_or("REGISTRYERROR")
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
        found.insert(
            pid,
            Value::object(vec![
                ("ppid", Value::integer(ppid)),
                ("uid", Value::integer(uid)),
                ("startTime", Value::String(start)),
                ("comm", Value::String(comm)),
                ("path", Value::String(path)),
            ]),
        );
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
    value.filter(|v| matches!(v, Value::String(s) if !s.is_empty() && s.chars().count() <= max))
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
fn entry_fields(obj: &Value) -> Option<Value> {
    let pid = valid_pid(obj.get("pid")?).ok()?;
    let start = valid_text(obj.get("startTime"), 64)?;
    let comm = valid_text(obj.get("comm"), 255)?;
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
        ("label", Value::String(label)),
        ("registeredAt", registered),
    ]);
    if let Some(hold) = obj
        .get("noRepauseUntil")
        .filter(|v| number(Some(v)).is_some_and(f64::is_finite))
    {
        entry.set("noRepauseUntil", hold.clone());
    }
    Some(entry)
}

// mem_guard.py: def _valid_entry(obj)
pub fn valid_entry(obj: &Value) -> Option<Value> {
    if !schema_one(obj.get("schemaVersion")) {
        return None;
    }
    entry_fields(obj)
}

// mem_guard.py: def _valid_member(obj)
pub fn valid_member(obj: &Value) -> Option<Value> {
    let pid = valid_pid(obj.get("pid")?).ok()?;
    let start = valid_text(obj.get("startTime"), 64)?;
    let comm = match obj.get("comm") {
        Some(Value::String(s)) => s.chars().take(255).collect(),
        _ => String::new(),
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
fn paused_job(job: &Value) -> Option<Value> {
    let entry = entry_fields(job)?;
    let Value::Array(members) = job.get("members")? else {
        return None;
    };
    let paused_at = number(job.get("pausedAt")).filter(|v| v.is_finite())?;
    let resume_by = number(job.get("resumeBy"))
        .filter(|v| v.is_finite())
        .unwrap_or(paused_at + MAX_PAUSE_SECONDS);
    let pauser = job
        .get("pauser")
        .and_then(valid_pauser)
        .unwrap_or(Value::Null);
    let members = members
        .iter()
        .take(MEMBERS_MAX)
        .filter_map(valid_member)
        .collect();
    let mut clean = Value::object(Vec::new());
    for key in ["pid", "startTime", "comm", "label"] {
        clean.set(key, entry.get(key).expect("validated entry").clone());
    }
    clean.set("pausedAt", Value::Float(paused_at));
    clean.set("resumeBy", Value::Float(resume_by));
    clean.set("pauser", pauser);
    clean.set("members", Value::Array(members));
    Some(clean)
}

// mem_guard.py: def _read_paused(self)
pub fn read_paused(data: &Value) -> Vec<Value> {
    if !schema_one(data.get("schemaVersion")) {
        return Vec::new();
    }
    let Some(Value::Array(jobs)) = data.get("jobs") else {
        return Vec::new();
    };
    jobs.iter()
        .take(MAX_ENTRIES)
        .filter_map(paused_job)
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
) -> Result<Value, &'static str> {
    let pid = valid_pid(pid)?;
    if pid == guard_pid {
        return Err("REGISTRYERROR");
    }
    let tree = tree.ok_or("REGISTRYERROR")?;
    let parent = tree.get(&pid).ok_or("REGISTRYERROR")?.0;
    let caller = tree.get(&guard_pid).expect("tree includes guard").0;
    if caller <= 1
        || !descends_from(tree, pid, caller)
        || (pid != caller && protected(tree, guard_pid, None).contains(&pid))
        || parent <= 1
    {
        return Err("REGISTRYERROR");
    }
    let identity = identity.ok_or("REGISTRYERROR")?;
    if identity.get("uid") != Some(&Value::integer(uid)) {
        return Err("REGISTRYERROR");
    }
    let Some(Value::String(path)) = identity.get("path") else {
        panic!("expected process path")
    };
    if path.contains(".app/Contents/MacOS/") {
        return Err("REGISTRYERROR");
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
        ("label", Value::String(entry_label(Some(label), pid))),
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
