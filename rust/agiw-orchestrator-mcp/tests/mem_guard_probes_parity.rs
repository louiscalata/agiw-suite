mod mem_guard_oracle;
mod python_version;

use agiw_orchestrator_mcp::json::{self, Parsed, Value, DUMPS_COMPACT_SORTED};
use agiw_orchestrator_mcp::mem_guard_common::{int_in, number};
use agiw_orchestrator_mcp::mem_guard_probes::{LevelFile, ProbeOptions, Probes};
use agiw_orchestrator_mcp::process::Outcome;
use mem_guard_oracle::Oracle;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

// mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
fn oracle(script: &str, arg: impl AsRef<std::ffi::OsStr>) -> Value {
    python_version::require_python();
    let child = Oracle(
        Command::new("python3")
            .args(["-I", "-B", "-c", script])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .arg(arg)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start Python oracle"),
    );
    let Parsed::Value(value) = json::loads(&child.output(), json::LOADS) else {
        panic!("oracle returned invalid JSON")
    };
    value
}

// mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
fn array(value: &Value) -> &[Value] {
    let Value::Array(items) = value else {
        panic!("expected array")
    };
    items
}

// mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or_else(|| panic!("missing {key}"))
}

#[test]
// mem_guard.py: def _run(runner, args, timeout, env=None)
fn default_runner_preserves_non_utf8_environment() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    if std::env::var_os("AGIW_PROBE_ENV_CHILD").is_none() {
        let mut child = Oracle(
            Command::new(std::env::current_exe().expect("test binary"))
                .args([
                    "--exact",
                    std::thread::current().name().expect("test name"),
                    "--nocapture",
                ])
                .env("AGIW_PROBE_ENV_CHILD", "1")
                .env("AGIW_BADENV", OsStr::from_bytes(b"\xff"))
                .env(OsStr::from_bytes(b"AGIW_KEY\xff"), "ok")
                .stdout(Stdio::null())
                .spawn()
                .expect("start runner test"),
        );
        assert!(child.0.wait().expect("wait for runner test").success());
        return;
    }
    let check = r"import os; print(os.environb.get(b'AGIW_BADENV', b'').hex(), os.environb.get(b'AGIW_KEY\xff', b'').hex())";
    let expected = oracle(
        r#"
import json, subprocess, sys
sys.path.insert(0, sys.argv[1])
import mem_guard as g
cmd = [sys.executable, '-I', '-B', '-c', sys.argv[2]]
print(json.dumps(dict(exe=sys.executable, inherited=g._run(subprocess.run, cmd, 5),
                      replaced=g._run(subprocess.run, cmd, 5, env={'LC_ALL':'C'}))))
"#,
        check,
    );
    let Value::String(exe) = field(&expected, "exe") else {
        panic!("Python executable")
    };
    assert_eq!(field(&expected, "inherited"), &Value::string("ff 6f6b\n"));
    let runner = ProbeOptions::default().runner;
    let replacement = [("LC_ALL", "C")];
    for (key, env) in [
        ("inherited", None),
        ("replaced", Some(replacement.as_slice())),
    ] {
        let Outcome::Exited {
            code: Some(0),
            stdout,
            ..
        } = runner(
            &[exe.as_str().unwrap(), "-I", "-B", "-c", check],
            std::time::Duration::from_secs(5),
            env,
        )
        else {
            panic!("child failed with {key} environment")
        };
        assert_eq!(&Value::string(stdout), field(&expected, key), "{key}");
    }
}

const SCRIPTED: &str = r#"
import json, struct, subprocess, sys
from types import SimpleNamespace
sys.path.insert(0, sys.argv[1])
import mem_guard as g

pressure = 'kern.memorystatus_vm_pressure_level'
avail = 'kern.memorystatus_level'
swap = 'vm.swapusage'
ram = 'hw.memsize'
page = 'hw.pagesize'
cli = '/usr/sbin/sysctl -n '
mp = '/usr/bin/memory_pressure -Q'
label = 'System-wide memory free percentage: '
vm = '/usr/bin/vm_stat'
ps = '/bin/ps -axo pid=,rss=,comm='
sim = '/usr/bin/xcrun simctl list devices booted -j'
head = 'Mach Virtual Memory Statistics: (page size of 16384 bytes)\n'
body = 'Pages occupied by compressor: 12.\nPages wired down: 75.\nSwapins: 3.\nSwapouts: 4.\n'
table = '3 1024 /CoreSimulator/usr/demo\n4 999 /bin/lms\n5 100 Safari\n6 384 /bin/lms\n'
devices = '{"devices":{"r":[{"state":"Booted","name":"  Phone   X "},{"state":"Shutdown","name":"Old"}]}}'
models = [{'id':'model','loaded':True,'sizeBytes':2**30}]
pack = lambda fmt, *args: list(struct.pack('=' + fmt, *args))
native = {pressure:pack('i',2), avail:pack('i',18), ram:pack('Q',2**36), page:pack('Q',4096),
          swap:pack('QQQIi',2**30,2**29,2**29,16384,1)}
commands = {vm:head+body, ps:table, sim:devices}
refused = {pressure:pack('i',3), avail:pack('i',-1), ram:pack('Q',2**25), swap:[42]}
text = {cli+pressure:' 4\n', cli+avail:'０\n', cli+ram:'8589934592', cli+page:'8192',
        cli+swap:'total = 4.50G used = 16.25M', vm:body, ps:'1 42 /bin/helper'}
disk = {'/': [37, 4096]}

def step(now, raw=None, run=None, fs=None, models=None, gpu=None):
    return dict(now=float(now),raw=raw or {},run=run or {},fs=fs or {},models=models,gpu=gpu)

def sysctl(name, size):
    calls.append(['sysctl',name,size])
    raw = frame['raw'].get(name)
    return bytes(raw) if raw is not None else None

def statvfs(path):
    calls.append(['statvfs',path])
    if path not in frame['fs']:
        raise OSError()
    blocks, unit = frame['fs'][path]
    return SimpleNamespace(f_bavail=blocks,f_frsize=unit)

def runner(args, **kw):
    cmd = ' '.join(args)
    calls.append([args,kw['timeout'],kw.get('env')])
    answer = frame['run'].get(cmd)
    if answer is None:
        raise OSError()
    if answer == 'timeout':
        raise subprocess.TimeoutExpired(args,kw['timeout'])
    if answer == 'oversize':
        answer = 'page size of 16384 bytes\n' + ' ' * (8<<20)
    if isinstance(answer,int):
        return SimpleNamespace(returncode=answer,stdout='1')
    return SimpleNamespace(returncode=0,stdout=answer)

cases = {
    'native': [
        step(10,native,commands,disk,models,2**34),
        step(14.99,native,{},gpu=2**34),
        step(15,native,{vm:body},models=[]),
        step(20,native,{vm:body,ps:table},{'/fixture':[9,16384]},gpu=-1),
        step(39.9,native,{vm:head+body,ps:table}),
        step(40,native,{sim:'{"devices":{}}'}),
        step(2,native,{vm:head+body,ps:'1 7 /bin/solo'},disk),
    ],
    'cli': [
        step(0,{pressure:[],avail:[1,2],swap:[0]*16+[1]+[0]*15},text,disk),
        step(5,{},text,disk),
        step(10,{},dict(text,**{cli+avail:'-1',cli+pressure:'bad',vm:'page size of 6000 bytes'})),
        step(11,{},text),
    ],
    'overflow': [
        step(0,{},dict(text,**{cli+swap:'total = '+'9'*297+'T used = 0M'}),disk),
        step(1,{},dict(text,**{cli+swap:'total = 1G used = '+'9'*309}),disk),
        step(2,{},dict(text,**{cli+swap:'total = '+'9'*296+'T used = 0M'}),disk),
        step(3,{},text,disk),
    ],
    'backoff': [
        step(100,{}, {cli+pressure:1,cli+avail:' '*4096+'2',mp:'garbage',vm:'timeout',ps:1}),
        step(101,{},dict(text,**{mp:label+'42%'}),disk),
        step(105,{ram:native[ram]}, {vm:body},disk),
        step(129.9,{},text),
        step(130,refused,{mp:label+'101%',cli+swap:'broken',vm:head+body}),
        step(131,refused,{mp:'prefix\n'+label+'０７%',cli+swap:text[cli+swap]}),
        step(132,{}, {cli+pressure:' '*4095+'1',cli+avail:'timeout',mp:label+'81%'}),
        step(133,{}, {cli+pressure:'0',mp:label+'0%'}),
    ],
    'failures': [
        step(0,{}, {vm:'oversize',ps:'timeout',mp:label+'77%'}),
        step(2,native,commands,disk),
        step(10,refused,{vm:'page size of 8193 bytes',ps:table,sim:'bad JSON'}),
        step(15,{}, {vm:body,cli+page:'100'}),
        step(20,native,commands,disk),
        step(40,native,commands,disk),
    ],
    'level': [step(0,{ram:native[ram]}, {mp:label+'31%',cli+swap:'total = '+'9'*297+'T used = 0M'}),
              step(1,native,commands)],
    'stale': [step(0,{}, {mp:label+'31%'})],
    'big-written': [step(0,{}, {mp:label+'31%'})],
}
out = {}
for name, steps in cases.items():
    level = None
    if name in ('level','stale'):
        level = g.LevelFile(sys.argv[2],clock=lambda:1001.25,max_age=1 if name=='stale' else 3)
    if name == 'big-written':
        level = g.LevelFile(sys.argv[2]+".big",clock=lambda:1001.25)
    probes = g.Probes(runner=runner,sysctl=sysctl,statvfs=statvfs,vm_path='/fixture',
                      clock=lambda:frame['now'],wall=lambda:10000.0+frame['now'],
                      level_file=level,memory_pressure=name in ('backoff','level','stale','big-written'))
    for frame in steps:
        calls = []
        state = probes.read(frame['gpu'])
        groups = probes.consumers(models=frame['models'],gpu_alloc_bytes=frame['gpu'])
        if name == 'overflow':
            try:
                frame['direct'] = probes.swap()
            except OverflowError as exc:
                frame['direct'] = type(exc).__name__.upper()
        frame['expected'] = [state,groups,calls]
    out[name] = steps
print(json.dumps(out))
"#;

#[test]
// mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
fn pre_epoch_sample() {
    use agiw_orchestrator_mcp::mem_guard_probes::wall_seconds;
    use std::time::{Duration, UNIX_EPOCH};
    let expected = oracle(include_str!("mem_guard_probe_io.pyfragment"), "clock");
    let probes = Probes::new(ProbeOptions {
        wall: Box::new(|| wall_seconds(UNIX_EPOCH - Duration::from_millis(1250))),
        runner: Box::new(|_, _, _| Outcome::Exited {
            code: Some(1),
            stdout: String::new(),
            stderr: String::new(),
        }),
        sysctl: Box::new(|_, _| None),
        statvfs: Box::new(|_| Ok(4096)),
        ..ProbeOptions::default()
    });
    assert_eq!(field(&probes.read(None), "sampledAt"), &expected);
}

#[test]
// mem_guard_probes.py: def read(self)
fn level_metadata_before_read() {
    use agiw_orchestrator_mcp::mem_guard_probes::LEVEL_FILE_MAX;
    use std::fs::{self, File, Permissions};
    use std::io::Seek;
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch(agiw_orchestrator_mcp::urandom::mkdtemp("level-").unwrap());
    let path = scratch.0.join("level.json");
    let uid = agiw_posix_sys::getuid();
    let expected = oracle(include_str!("mem_guard_probe_io.pyfragment"), "level");
    for case in array(&expected) {
        let size = int_in(case.get("size"), 0, LEVEL_FILE_MAX as i128 + 1).unwrap() as usize;
        let mode = int_in(case.get("mode"), 0, 0o777).unwrap() as u32;
        let expected_uid = if field(case, "own") == &Value::Bool(true) {
            uid
        } else {
            uid ^ 1
        };
        fs::write(&path, vec![b' '; size]).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        let mut file = File::open(&path).unwrap();
        let level = LevelFile::new(
            path.clone(),
            30.0,
            || unreachable!("invalid record"),
            expected_uid,
        );
        let result = level.read_from(file.try_clone().unwrap()).unwrap();
        assert_eq!(result.unwrap_or(Value::Null), *field(case, "result"));
        assert_eq!(
            Value::integer(file.stream_position().unwrap().into()),
            *field(case, "bytes"),
            "{case:?}"
        );
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    // CPython 3.13, Lib/tempfile.py: def cleanup(self)
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

struct Frame {
    inputs: Value,
    calls: Vec<Value>,
}

impl Frame {
    // mem_guard_probes.py: def _cached(self, key, every, fn)
    fn now(&self) -> f64 {
        number(self.inputs.get("now")).expect("fake clock")
    }

    // mem_guard_probes.py: def _raw(self, name, size)
    fn raw(&mut self, name: &str, size: usize) -> Option<Vec<u8>> {
        self.calls.push(Value::Array(vec![
            Value::string("sysctl"),
            Value::string(name),
            Value::integer(size as i128),
        ]));
        let bytes = field(&self.inputs, "raw").get(name)?;
        Some(
            array(bytes)
                .iter()
                .map(|v| int_in(Some(v), 0, 255).expect("byte") as u8)
                .collect(),
        )
    }

    // mem_guard_probes.py: def vm_free(self)
    fn statvfs(&mut self, path: &Path) -> std::io::Result<u128> {
        let path = path.to_str().expect("fixture path");
        self.calls.push(Value::Array(vec![
            Value::string("statvfs"),
            Value::string(path),
        ]));
        let pair = field(&self.inputs, "fs")
            .get(path)
            .ok_or(std::io::ErrorKind::NotFound)?;
        Ok(array(pair)
            .iter()
            .map(|n| int_in(Some(n), 0, i128::MAX).expect("block count or size") as u128)
            .product())
    }

    // mem_guard.py: def _run(runner, args, timeout, env=None)
    fn run(
        &mut self,
        args: &[&str],
        timeout: std::time::Duration,
        env: Option<&[(&str, &str)]>,
    ) -> Outcome {
        let command = args.join(" ");
        let environment = env.map_or(Value::Null, |pairs| {
            Value::object(
                pairs
                    .iter()
                    .map(|&(key, value)| (key, Value::string(value)))
                    .collect(),
            )
        });
        self.calls.push(Value::Array(vec![
            Value::Array(args.iter().map(|arg| Value::string(*arg)).collect()),
            Value::Float(timeout.as_secs_f64()),
            environment,
        ]));
        let (code, stdout) = match field(&self.inputs, "run").get(&command) {
            None => return Outcome::NotStarted(std::io::ErrorKind::NotFound),
            Some(Value::Integer(code)) => (code.parse().expect("exit code"), "1".into()),
            Some(Value::String(s)) if s == "timeout" => return Outcome::TimedOut,
            Some(Value::String(s)) if s == "oversize" => (
                0,
                format!("page size of 16384 bytes\n{}", " ".repeat(8 << 20)),
            ),
            Some(Value::String(s)) => (0, s.as_str().unwrap().to_owned()),
            _ => panic!("command fixture"),
        };
        Outcome::Exited {
            code: Some(code),
            stdout,
            stderr: String::new(),
        }
    }
}

#[test]
// mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
fn injected_probes_match_python_values_and_calls() {
    let scratch =
        Scratch(agiw_orchestrator_mcp::urandom::mkdtemp("agiw-probes-").expect("mkdtemp"));
    let path = scratch.0.join("level.json");
    let uid = agiw_posix_sys::getuid();
    let level = LevelFile::new(path.clone(), 3.0, || 1000.0, uid);
    assert_eq!(
        level.write(&Value::object(vec![
            ("levelSource", Value::string("sysctl")),
            ("pressure", Value::integer(4)),
            ("availablePercent", Value::integer(9)),
            ("ramBytes", Value::integer(1 << 32)),
            ("swapUsedBytes", Value::integer(1 << 30)),
            ("swapTotalBytes", Value::integer(1 << 34)),
        ])),
        Ok(true)
    );
    let big = scratch.0.join("level.json.big");
    std::fs::copy(&path, &big).expect("private level");
    std::fs::write(
        &big,
        format!(
            r#"{{"schemaVersion":1,"source":"sysctl","writtenAt":{}}}"#,
            "9".repeat(400)
        ),
    )
    .expect("overflowing level timestamp");
    let Value::Object(cases) = &mut oracle(SCRIPTED, &path) else {
        panic!("scripted cases")
    };
    for (name, steps) in cases.drain(..) {
        let name = name.into_string().unwrap();
        let frame = Arc::new(Mutex::new(Frame {
            inputs: Value::Null,
            calls: Vec::new(),
        }));
        let (raw, runner, fs, clock, wall) = (
            frame.clone(),
            frame.clone(),
            frame.clone(),
            frame.clone(),
            frame.clone(),
        );
        let level_file = match name.as_str() {
            "big-written" => Some(LevelFile::new(big.clone(), 3.0, || 1001.25, uid)),
            "level" | "stale" => Some(LevelFile::new(
                path.clone(),
                if name == "stale" { 1.0 } else { 3.0 },
                || 1001.25,
                uid,
            )),
            _ => None,
        };
        let probes = Probes::new(ProbeOptions {
            sysctl: Box::new(move |name, size| raw.lock().expect("raw").raw(name, size)),
            runner: Box::new(move |args, time, env| {
                runner.lock().expect("runner").run(args, time, env)
            }),
            statvfs: Box::new(move |path| fs.lock().expect("fs").statvfs(path)),
            clock: Box::new(move || clock.lock().expect("clock").now()),
            wall: Box::new(move || 10000.0 + wall.lock().expect("wall").now()),
            vm_path: "/fixture".into(),
            background: false,
            memory_pressure: matches!(name.as_str(), "backoff" | "level" | "stale" | "big-written"),
            level_file,
        });
        for (index, step) in array(&steps).iter().enumerate() {
            frame.lock().expect("frame").inputs = step.clone();
            let gpu = step.get("gpu").filter(|v| **v != Value::Null);
            let models = step.get("models").filter(|v| **v != Value::Null).map(array);
            let state = probes.read(gpu);
            let consumers = probes
                .consumers(models, gpu)
                .map_or(Value::Null, Value::Array);
            if let Some(expected) = step.get("direct") {
                let direct = match probes.swap() {
                    Ok(Some((total, used))) => {
                        Value::Array(vec![Value::integer(total), Value::integer(used)])
                    }
                    Ok(None) => Value::Null,
                    Err(code) => Value::string(code),
                };
                assert_eq!(&direct, expected, "{name} frame {index} direct swap");
            }
            let calls = std::mem::take(&mut frame.lock().expect("frame").calls);
            let actual = Value::Array(vec![state, consumers, Value::Array(calls)]);
            assert_eq!(
                json::dumps(&actual, DUMPS_COMPACT_SORTED),
                json::dumps(field(step, "expected"), DUMPS_COMPACT_SORTED),
                "{name} frame {index}"
            );
        }
    }
}

const BACKGROUND: &str = r#"
import json, struct, sys, threading
from types import SimpleNamespace
sys.path.insert(0, sys.argv[1])
import mem_guard as g
gate = threading.Event()
workers = []
def wait():
    workers.append(threading.current_thread().name)
    if not gate.wait(5):
        raise TimeoutError()
    return int(now)

def runner(args, **kw):
    tick = wait()
    if args[0] == '/usr/bin/vm_stat':
        text = 'page size of 4096 bytes\nSwapouts: %d.\n' % tick
        if tick == 134:
            return SimpleNamespace(returncode=1,stdout=text)
    elif args[0] == '/bin/ps':
        text = '1 %d /CoreSimulator/bin/demo\n' % tick
    elif args[0] == '/usr/bin/xcrun':
        text = json.dumps({'devices':{'r':[{'name':str(tick),'state':'Booted'}]}})
    else:
        raise AssertionError(args)
    return SimpleNamespace(returncode=0,stdout=text)

p = g.Probes(background=True,clock=lambda:now,wall=lambda:now+300.0,
             runner=runner,statvfs=lambda path:SimpleNamespace(f_bavail=wait(),f_frsize=4096),
             sysctl=lambda name,size:bytes(size) if name=='vm.swapusage' else struct.pack('=Q',2**34 if name=='hw.memsize' else 1))
def sample():
    return [p.read(),p.consumers()]

out = []
for start in (100,132,164):
    now = float(start)
    gate.clear()
    out.extend([sample(),sample(),p.settle(0.01)])
    now += 2.0
    gate.set()
    assert p.settle()
    out.append(sample())
    assert p.settle()
    out.append(sample())
out.append(sorted(workers))
print(json.dumps(out))
"#;

#[derive(Default)]
struct Gate {
    tick: Mutex<u64>,
    ready: std::sync::Condvar,
    workers: Mutex<Vec<String>>,
}

impl Gate {
    // mem_guard_probes.py: def _cached(self, key, every, fn)
    fn now(&self) -> f64 {
        *self.tick.lock().expect("tick") as f64
    }

    // mem_guard_probes.py: def _refresh(self, key, fn)
    fn wait(&self) -> u64 {
        self.workers.lock().expect("workers").push(
            std::thread::current()
                .name()
                .expect("worker name")
                .to_string(),
        );
        let (tick, timeout) = self
            .ready
            .wait_timeout_while(
                self.tick.lock().expect("tick"),
                std::time::Duration::from_secs(5),
                |tick| matches!(*tick, 100 | 132 | 164),
            )
            .expect("gate");
        assert!(
            !timeout.timed_out(),
            "a foreground read blocked on a refresh"
        );
        *tick
    }

    // mem_guard.py: def _run(runner, args, timeout, env=None)
    fn run(&self, command: &str) -> Outcome {
        let tick = self.wait();
        let stdout = match command {
            "/usr/bin/vm_stat" => format!("page size of 4096 bytes\nSwapouts: {tick}.\n"),
            "/bin/ps" => format!("1 {tick} /CoreSimulator/bin/demo\n"),
            "/usr/bin/xcrun" => {
                format!(r#"{{"devices":{{"r":[{{"name":"{tick}","state":"Booted"}}]}}}}"#)
            }
            _ => panic!("unexpected command"),
        };
        let failed = tick == 134 && command == "/usr/bin/vm_stat";
        Outcome::Exited {
            code: Some(i32::from(failed)),
            stdout,
            stderr: String::new(),
        }
    }
}

#[test]
// mem_guard_probes.py: def _refresh(self, key, fn)
fn background_refresh_returns_previous_sample_and_coalesces_calls() {
    let expected = oracle(BACKGROUND, Path::new("."));
    let gate = Arc::new(Gate::default());
    let (runner, fs, clock, wall) = (gate.clone(), gate.clone(), gate.clone(), gate.clone());
    let probes = Probes::new(ProbeOptions {
        background: true,
        clock: Box::new(move || clock.now()),
        wall: Box::new(move || wall.now() + 300.0),
        statvfs: Box::new(move |_| Ok(u128::from(fs.wait()) * 4096)),
        runner: Box::new(move |args, _, _| runner.run(args[0])),
        sysctl: Box::new(|name, size| {
            Some(match name {
                "vm.swapusage" => vec![0; size],
                "hw.memsize" => (1_u64 << 34).to_ne_bytes().to_vec(),
                _ => 1_u64.to_ne_bytes().to_vec(),
            })
        }),
        ..ProbeOptions::default()
    });
    let sample = || {
        Value::Array(vec![
            probes.read(None),
            probes
                .consumers(None, None)
                .map_or(Value::Null, Value::Array),
        ])
    };
    let mut out = Vec::new();
    for start in [100, 132, 164] {
        *gate.tick.lock().expect("tick") = start;
        out.extend([sample(), sample(), Value::Bool(probes.settle(0.01))]);
        *gate.tick.lock().expect("tick") = start + 2;
        gate.ready.notify_all();
        assert!(probes.settle(5.0));
        out.push(sample());
        assert!(probes.settle(5.0));
        out.push(sample());
    }
    let mut workers = gate.workers.lock().expect("workers");
    workers.sort();
    out.push(Value::Array(workers.iter().map(Value::string).collect()));
    assert_eq!(
        json::dumps(&Value::Array(out), DUMPS_COMPACT_SORTED),
        json::dumps(&expected, DUMPS_COMPACT_SORTED)
    );
}

#[cfg(target_os = "macos")]
#[test]
// mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
fn live_macos_probes_match_python_structure_and_units() {
    const LIVE: &str = r#"
import json, os, subprocess, sys
sys.path.insert(0, sys.argv[1])
import mem_guard as g
p = g.Probes(memory_pressure=True)
groups = p.consumers()
if groups is None:
    try:
        subprocess.run(['/bin/ps','-axo','pid=,rss=,comm='],env=g._PS_ENV,capture_output=True,timeout=2)
    except PermissionError:
        pass
    else:
        raise AssertionError('ps was permitted but consumers were unavailable')
else:
    assert groups and all(row['residentBytes'] % 1024 == 0 and row['processCount'] > 0 for row in groups)
sims = p.simulators()
if sims is not None:
    assert len(sims) <= 16 and all(0 < len(s) <= 60 for s in sims)
page = p.page_size()
unit = None
for path in (g.VM_PATH, '/'):
    try:
        unit = os.statvfs(path).f_frsize
        break
    except OSError:
        pass
state = p.read(2**28)
vm = p.vm_stat()
print(json.dumps(dict(state=state,vm=vm,page=page,unit=unit,ps=groups is not None,sim=sims is not None)))
"#;
    Command::new("/usr/bin/xcrun")
        .args(["simctl", "list", "devices", "booted", "-j"])
        .stdin(Stdio::null())
        .output()
        .expect("warm xcrun simctl");
    let wall = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs_f64()
    };
    let start = wall();
    let expected = oracle(LIVE, Path::new("."));
    let probes = Probes::new(ProbeOptions {
        memory_pressure: true,
        ..ProbeOptions::default()
    });
    let state = probes.read(Some(&Value::integer(1 << 28)));
    let vm = probes.vm_stat().expect("live vm_stat");
    let end = wall();
    let page = probes.page_size().expect("hw.pagesize");
    assert_eq!(field(&expected, "page"), &Value::integer(page));
    let python = field(&expected, "state");
    let python_vm = field(&expected, "vm");
    let shape = |object: &Value| {
        let Value::Object(entries) = object else {
            panic!("expected a live probe object")
        };
        assert!(!entries.is_empty(), "empty live probe object");
        let mut keys: Vec<_> = entries
            .iter()
            .map(|(key, value)| (key.clone(), std::mem::discriminant(value)))
            .collect();
        keys.sort_by(|a, b| a.0.cmp(&b.0));
        keys
    };
    assert_eq!(shape(&state), shape(python));
    assert_eq!(shape(&vm), shape(python_vm));
    for key in ["ramBytes", "levelSource", "gpuAllocBytes"] {
        assert_eq!(field(&state, key), field(python, key), "{key}");
    }
    let ram = int_in(python.get("ramBytes"), 1 << 28, 1 << 50).expect("Python hw.memsize");
    assert_eq!(probes.ram_bytes(), Some(ram));
    let unit = int_in(expected.get("unit"), 1, i128::MAX).expect("statvfs block size");
    let free = |sample: &Value| {
        let bytes = int_in(sample.get("vmFreeBytes"), 1, i128::MAX).expect("free disk bytes");
        assert_eq!(bytes % unit, 0);
        bytes
    };
    let rust_free = free(&state);
    let python_free = free(python);
    assert!(
        rust_free.abs_diff(python_free) < 64 << 20,
        "vmFreeBytes: Rust {rust_free}, Python {python_free}"
    );
    for (sample, stats) in [(&state, &vm), (python, python_vm)] {
        assert!((start..=end).contains(&number(sample.get("sampledAt")).expect("wall seconds")));
        if field(sample, "pressure") != &Value::Null {
            assert!(matches!(
                int_in(sample.get("pressure"), 1, 4),
                Some(1 | 2 | 4)
            ));
        }
        if field(sample, "availablePercent") != &Value::Null {
            assert!(int_in(sample.get("availablePercent"), 0, 100).is_some());
        }
        if let Some(total) = int_in(sample.get("swapTotalBytes"), 0, 1 << 50) {
            assert!(int_in(sample.get("swapUsedBytes"), 0, total).is_some());
        } else {
            assert_eq!(field(sample, "swapUsedBytes"), &Value::Null);
        }
        assert_eq!(field(stats, "pageSize"), &Value::integer(page));
        assert!(number(sample.get("vmStatSampledAt")).expect("monotonic seconds") >= 0.0);
        for key in [
            "wiredBytes",
            "compressedBytes",
            "swapInBytes",
            "swapOutBytes",
        ] {
            assert_eq!(field(stats, key), field(sample, key));
            let minimum = if key == "wiredBytes" { page } else { 0 };
            let bytes = int_in(stats.get(key), minimum, i128::MAX).expect(key);
            assert_eq!(bytes % page, 0, "{key}");
        }
    }
    let groups = probes.consumers(None, None);
    assert_eq!(field(&expected, "ps"), &Value::Bool(groups.is_some()));
    if let Some(groups) = groups {
        assert!(!groups.is_empty(), "ps returned no consumer groups");
        for row in groups {
            assert_eq!(
                int_in(row.get("residentBytes"), 0, i128::MAX).expect("resident bytes") % 1024,
                0
            );
            assert!(int_in(row.get("processCount"), 1, 20000).is_some());
        }
    }
    let sims = probes.simulators();
    assert_eq!(field(&expected, "sim"), &Value::Bool(sims.is_some()));
    if let Some(names) = sims {
        assert!(names.len() <= 16 && names.iter().all(|s| (1..=60).contains(&s.chars().count())));
    }
}

#[test]
fn panic_in_guard_refresh_exits_process() {
    if std::env::var_os("AGIW_TEST_REFRESH_PANIC").is_some() {
        let probes = Probes::new(ProbeOptions {
            background: true,
            statvfs: Box::new(|_| panic!("background probe")),
            ..ProbeOptions::default()
        });
        probes.vm_free();
        probes.settle(3.);
        return;
    }
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "panic_in_guard_refresh_exits_process"])
        .env("AGIW_TEST_REFRESH_PANIC", "1")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(1));
}
