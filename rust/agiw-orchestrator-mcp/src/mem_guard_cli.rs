use crate::json::{self, Value};
use crate::mem_guard_common::{clean_text, Error};
use crate::mem_guard_registry::Registry;
use crate::mem_guard_watchdog::job_summary;
use std::io::Write;

const DUMPS: json::Dumps = json::Dumps {
    sort_keys: false,
    ..json::DUMPS_DEFAULT_SORTED
};

pub struct Context<O: Write, E: Write> {
    pub state_root: std::path::PathBuf,
    pub clock: fn() -> f64,
    pub registry: Registry,
    pub stdout: O,
    pub stderr: E,
}

impl<O: Write, E: Write> Context<O, E> {
    // mem_guard.py: def out(self, text)
    pub fn out(&mut self, text: &str) {
        writeln!(self.stdout, "{text}").expect("stdout");
    }

    // mem_guard.py: def journal(self)
    pub fn journal(&self, event: &Value) -> Result<bool, Error> {
        crate::mem_guard_events::journal_write(
            &self.state_root.join("events.jsonl"),
            event,
            (self.clock)(),
            crate::mem_guard_events::JOURNAL_MAX,
        )
    }
}

// mem_guard.py: def _job_summary(job)
fn resume_event(why: &str, resumed: &[Value]) -> Value {
    Value::object(vec![
        ("type", Value::string("resume")),
        ("why", Value::string(why)),
        (
            "jobs",
            Value::Array(resumed.iter().map(job_summary).collect()),
        ),
    ])
}

// mem_guard.py: def _resume_overdue(ctx, *, strict=False)
pub fn resume_overdue<O: Write, E: Write>(
    ctx: &mut Context<O, E>,
    strict: bool,
) -> Result<Vec<Value>, Error> {
    let resumed = match ctx.registry.resume_overdue() {
        Ok(resumed) => resumed,
        Err(error) if strict => return Err(error),
        Err(_) => return Ok(Vec::new()),
    };
    if !resumed.is_empty() {
        ctx.journal(&resume_event("overdue", &resumed))?;
    }
    Ok(resumed)
}

// mem_guard.py: def _cmd_register(ctx, args)
pub fn cmd_register<O: Write, E: Write>(
    ctx: &mut Context<O, E>,
    pid: &Value,
    label: &Value,
    as_json: bool,
) -> i32 {
    let entry = match ctx.registry.register(pid, label) {
        Ok(entry) => entry,
        Err(error @ Error::ValueError(_)) => panic!("register raised {}", error.code()),
        Err(error) => {
            let text = error.text();
            writeln!(ctx.stderr, "mem-guard: register failed: {text}").expect("stderr");
            if as_json {
                let report = Value::object(vec![
                    ("ok", Value::Bool(false)),
                    (
                        "error",
                        Value::String(clean_text(Some(&Value::String(text)), 300)),
                    ),
                ]);
                ctx.out(&json::dumps(&report, DUMPS));
            }
            return 1;
        }
    };
    if as_json {
        let mut report = Value::object(vec![("ok", Value::Bool(true))]);
        for key in ["pid", "startTime", "comm", "label"] {
            report.set(key, entry.get(key).expect("registered entry").clone());
        }
        ctx.out(&json::dumps(&report, DUMPS));
    } else {
        let line = format!(
            "registered pid {} ({})",
            crate::mem_guard_common::py_str(entry.get("pid")),
            crate::mem_guard_common::py_str(entry.get("label"))
        );
        ctx.out(&line);
    }
    0
}

// mem_guard.py: def _cmd_unregister(ctx, args)
pub fn cmd_unregister<O: Write, E: Write>(ctx: &mut Context<O, E>, pid: &Value) -> i32 {
    let shown = crate::mem_guard_common::py_str(Some(pid));
    match ctx.registry.unregister(pid) {
        Err(error @ Error::ValueError(_)) => panic!("unregister raised {}", error.code()),
        Err(error) => {
            writeln!(ctx.stderr, "mem-guard: unregister failed: {}", error.text()).expect("stderr");
            1
        }
        Ok(true) => {
            ctx.out(&format!("unregistered pid {shown}"));
            0
        }
        Ok(false) => {
            ctx.out(&format!("pid {shown} was not registered"));
            0
        }
    }
}

// mem_guard.py: def _cmd_resume_all(ctx)
pub fn cmd_resume_all<O: Write, E: Write>(ctx: &mut Context<O, E>) -> Result<i32, Error> {
    let resumed = match ctx.registry.resume(None, 2.0) {
        Ok(resumed) => resumed,
        Err(error @ Error::ValueError(_)) => panic!("resume raised {}", error.code()),
        Err(error) => {
            writeln!(ctx.stderr, "mem-guard: resume failed: {}", error.text()).expect("stderr");
            return Ok(1);
        }
    };
    if !resumed.is_empty() {
        ctx.journal(&resume_event("manual", &resumed))?;
    }
    let count = resumed.len();
    ctx.out(&format!(
        "resumed {count} paused job{}",
        if count == 1 { "" } else { "s" }
    ));
    let stuck: Vec<String> = resumed
        .iter()
        .flat_map(|job| match job.get("failed") {
            Some(Value::Array(pids)) => pids.clone(),
            _ => Vec::new(),
        })
        .map(|pid| crate::mem_guard_common::py_str(Some(&pid)))
        .collect();
    if stuck.is_empty() {
        return Ok(0);
    }
    let shown: Vec<&str> = stuck.iter().take(10).map(String::as_str).collect();
    writeln!(
        ctx.stderr,
        "mem-guard: could not continue {} process{} ({}); they stay recorded, run resume-all again",
        stuck.len(),
        if stuck.len() == 1 { "" } else { "es" },
        shown.join(", ")
    )
    .expect("stderr");
    Ok(1)
}
