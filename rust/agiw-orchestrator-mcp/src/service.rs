use crate::json::{self, PyStr, Value};
use crate::mem_guard_common::{filename, os_error};
use crate::posix_path;
use crate::python_str::{fsdecode, isspace, strip};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const LAUNCHD_LABEL: &str = "io.github.louiscalata.agiw.peer-link";
pub const WINDOWS_TASK: &str = r"\AGIW\PeerLink";
type Outcome<T> = Result<T, ServiceError>;

#[derive(Debug, Clone, Default)]
pub struct CompletedProcess {
    pub returncode: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceError {
    pub code: &'static str,
    pub message: String,
}

// agiw/service.py: def _stop_and_query(self, stop, query, guidance)
pub(crate) fn os_error_class(code: &str) -> Option<&'static str> {
    Some(match code {
        "OSERROR" => "OSError",
        "UNSUPPORTEDOPERATION" => "UnsupportedOperation",
        "FILENOTFOUNDERROR" => "FileNotFoundError",
        "PERMISSIONERROR" => "PermissionError",
        "ISADIRECTORYERROR" => "IsADirectoryError",
        "NOTADIRECTORYERROR" => "NotADirectoryError",
        "FILEEXISTSERROR" => "FileExistsError",
        "INTERRUPTEDERROR" => "InterruptedError",
        "BLOCKINGIOERROR" => "BlockingIOError",
        "TIMEOUTERROR" => "TimeoutError",
        "BROKENPIPEERROR" => "BrokenPipeError",
        "CHILDPROCESSERROR" => "ChildProcessError",
        "PROCESSLOOKUPERROR" => "ProcessLookupError",
        "CONNECTIONERROR" => "ConnectionError",
        "CONNECTIONREFUSEDERROR" => "ConnectionRefusedError",
        "CONNECTIONABORTEDERROR" => "ConnectionAbortedError",
        "CONNECTIONRESETERROR" => "ConnectionResetError",
        "GAIERROR" => "gaierror",
        "HERROR" => "herror",
        "REMOTEDISCONNECTED" => "RemoteDisconnected",
        _ => return None,
    })
}

impl ServiceError {
    // agiw/service.py: def _stop_and_query(self, stop, query, guidance)
    fn is_runner_error(&self) -> bool {
        os_error_class(self.code).is_some()
            || matches!(
                self.code,
                "SUBPROCESSERROR" | "CALLEDPROCESSERROR" | "TIMEOUTEXPIRED"
            )
    }

    // agiw/service.py: def install(self)
    fn is_service_failure(&self) -> bool {
        self.code == "SERVICEERROR" || self.is_runner_error()
    }

    // agiw/service.py: def _run(self, argv, check=True)
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            code: "SERVICEERROR",
            message: message.into(),
        }
    }
    // agiw/service.py: def install(self)
    pub fn from_io(e: &std::io::Error, path: &Path) -> Self {
        if e.raw_os_error().is_none() {
            return Self {
                code: crate::http::socket_code(e),
                message: e.to_string(),
            };
        }
        let error = os_error(e, Some(filename(path)), None);
        Self {
            code: error.code(),
            message: error.text(),
        }
    }
}

pub trait ServiceIo {
    // agiw/service.py: def real_runner(argv)
    fn run(&mut self, argv: &[String]) -> Outcome<CompletedProcess>;
    // agiw/service.py: def _write_definition(self)
    fn write_definition(&mut self, path: &Path, data: &[u8], atomic: bool) -> Outcome<()>;
    // agiw/service.py: def uninstall(self)
    fn remove_definition(&mut self, path: &Path) -> Outcome<bool>;
    // agiw/service.py: def install(self)
    fn mkdir(&mut self, path: &Path) -> Outcome<()>;
    // agiw/service.py: def _confirm_windows_running(self, task)
    fn sleep(&mut self, seconds: f64) {
        std::thread::sleep(Duration::from_secs_f64(seconds));
    }
}

// agiw/service.py: def real_runner(argv)
pub fn real_runner(
    argv: &[String],
    capture: impl FnOnce(&[String], Duration) -> Outcome<(i32, Vec<u8>, Vec<u8>)>,
) -> Outcome<CompletedProcess> {
    real_runner_with_decoder(argv, capture, |bytes| {
        String::from_utf8_lossy(bytes).into_owned()
    })
}

// agiw/service.py: def real_runner(argv)
pub fn real_runner_with_decoder(
    argv: &[String],
    capture: impl FnOnce(&[String], Duration) -> Outcome<(i32, Vec<u8>, Vec<u8>)>,
    decode: impl Fn(&[u8]) -> String,
) -> Outcome<CompletedProcess> {
    let (returncode, out, err) = capture(argv, Duration::from_secs(60))?;
    Ok(CompletedProcess {
        returncode,
        stdout: decode(&out),
        stderr: decode(&err),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceObservation {
    Unknown,
    Missing,
    LoadedUnknown,
    LoadedNotRunning,
    Running,
}

// agiw/service.py: def _derive_service_observation(kind, result)
pub fn derive_service_observation(kind: &str, result: &CompletedProcess) -> ServiceObservation {
    use ServiceObservation::*;
    if kind == "mac" {
        if result.returncode == 0 {
            return if result
                .stdout
                .split('\n')
                .any(|line| strip(line) == "state = running")
            {
                Running
            } else {
                LoadedNotRunning
            };
        }
        let text = format!("{}{}", result.stderr, result.stdout);
        if result.returncode == 113
            || text
                .replace(['İ', 'ı'], "i")
                .replace('ſ', "s")
                .to_ascii_lowercase()
                .contains("could not find service")
        {
            return Missing;
        }
        return Unknown;
    }
    match result.stdout.as_str() {
        "missing" => Missing,
        "Unknown" => LoadedUnknown,
        "Disabled" | "Queued" | "Ready" => LoadedNotRunning,
        "Running" => Running,
        _ => Unknown,
    }
}

// agiw/service.py: def _transition_service_observation(out, state)
pub fn transition_service_observation(mut out: Value, state: ServiceObservation) -> Value {
    use ServiceObservation::*;
    let (loaded, running) = match state {
        Unknown => (Value::Null, Value::Null),
        Missing => (Value::Bool(false), Value::Bool(false)),
        LoadedUnknown => (Value::Bool(true), Value::Null),
        LoadedNotRunning => (Value::Bool(true), Value::Bool(false)),
        Running => (Value::Bool(true), Value::Bool(true)),
    };
    out.set("loaded", loaded);
    out.set("running", running);
    out
}

// agiw/service.py: def _windows_quote(arg)
pub fn windows_quote(arg: impl Into<PyStr>) -> PyStr {
    let arg = arg.into();
    if !arg.is_empty()
        && !arg
            .codepoints()
            .any(|c| c == u32::from('"') || char::from_u32(c).is_some_and(isspace))
    {
        return arg;
    }
    let mut out = PyStr::from("\"");
    let mut slashes = 0;
    for c in arg.codepoints() {
        if c == u32::from('\\') {
            slashes += 1;
            continue;
        }
        out.push_str(&"\\".repeat(if c == u32::from('"') {
            2 * slashes + 1
        } else {
            slashes
        }));
        out.push_codepoint(c);
        slashes = 0;
    }
    out.push_str(&"\\".repeat(2 * slashes));
    out.push('"');
    out
}

// CPython 3.13, Lib/xml/sax/saxutils.py: def escape(data, entities={})
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

// CPython 3.13, Lib/plistlib.py: def simple_element(self, element, value=None)
pub(crate) fn plist_element(text: impl Into<PyStr>) -> Outcome<String> {
    let text = text.into();
    if text
        .codepoints()
        .any(|c| c < 32 && !matches!(c, 9 | 10 | 13))
    {
        return Err(ServiceError {
            code: "VALUEERROR",
            message: "strings can't contain control characters; use bytes instead".into(),
        });
    }
    let escaped = text.universal_newlines().map_utf8(escape);
    let line = PyStr::from("<string>") + &escaped + "</string>";
    json::text::utf8_with_message(&line)
        .map(str::to_owned)
        .map_err(|(code, message)| ServiceError { code, message })
}

// CPython 3.13, Lib/plistlib.py: def simple_element(self, element, value=None)
pub(crate) fn plist_path_text(path: &Path) -> Outcome<&str> {
    path.to_str()
        .ok_or_else(|| plist_element(fsdecode(path.as_os_str())).expect_err("non-UTF-8 path"))
}

// agiw/service.py: def _render_launchd(self)
pub(crate) fn launchd_plist(
    label: &str,
    args: &[impl Clone + Into<PyStr>],
    log: impl Into<PyStr>,
    variables: &[(&str, &str)],
    cwd: Option<&str>,
) -> Outcome<Vec<u8>> {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>EnvironmentVariables</key>\n\t<dict>\n");
    for (key, value) in variables {
        out.push_str(&format!(
            "\t\t<key>{key}</key>\n\t\t{}\n",
            plist_element(value)?
        ));
    }
    out.push_str("\t</dict>\n\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n");
    out.push_str(&format!(
        "\t<key>Label</key>\n\t{}\n",
        plist_element(label)?
    ));
    out.push_str("\t<key>ProcessType</key>\n\t<string>Background</string>\n\t<key>ProgramArguments</key>\n\t<array>\n");
    for arg in args {
        out.push_str(&format!("\t\t{}\n", plist_element(arg.clone())?));
    }
    out.push_str("\t</array>\n\t<key>RunAtLoad</key>\n\t<true/>\n");
    let log = plist_element(log)?;
    for key in ["StandardErrorPath", "StandardOutPath"] {
        out.push_str(&format!("\t<key>{key}</key>\n\t{log}\n"));
    }
    out.push_str("\t<key>ThrottleInterval</key>\n\t<integer>60</integer>\n");
    if let Some(cwd) = cwd {
        out.push_str(&format!(
            "\t<key>WorkingDirectory</key>\n\t{}\n",
            plist_element(cwd)?
        ));
    }
    out.push_str("</dict>\n</plist>\n");
    Ok(out.into_bytes())
}

// agiw/service.py: def windows_task(self)
fn parse_sid(text: &str) -> Option<String> {
    let mut chars = text.chars().peekable();
    let mut sid = None;
    while chars.peek().is_some() {
        let mut field = String::new();
        if chars.next_if_eq(&'"').is_some() {
            loop {
                match chars.next()? {
                    '"' if chars.next_if_eq(&'"').is_some() => field.push('"'),
                    '"' => break,
                    c => field.push(c),
                }
            }
            if !matches!(chars.peek(), None | Some(',' | '\n' | '\r')) {
                return None;
            }
        } else {
            while let Some(c) = chars.next_if(|c| !matches!(c, ',' | '\n' | '\r')) {
                field.push(c);
            }
        }
        if field.chars().count() > 131072 {
            return None;
        }
        if sid.is_none()
            && field.strip_prefix("S-1-").is_some_and(|s| {
                s.contains('-')
                    && s.split('-')
                        .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
        {
            sid = Some(field);
        }
        match chars.next() {
            Some(',') => continue,
            Some('\r') => {
                while chars.next_if_eq(&'\r').is_some() {}
                if !matches!(chars.next(), None | Some('\n')) {
                    return None;
                }
            }
            _ => {}
        }
        if sid.is_some() {
            return sid;
        }
    }
    sid
}

pub struct ServiceManager {
    pub kind: String,
    pub serve_args: Vec<PyStr>,
    pub serve_options: Vec<PyStr>,
    pub home: PathBuf,
    pub python: String,
    pub env: BTreeMap<String, String>,
    pub uid: Option<u32>,
    pub system_dir: Option<String>,
    task: Option<String>,
}

impl ServiceManager {
    // agiw/service.py: def __init__(self, kind, serve_args=(), serve_options=(), *, home=None, python=None, runner=None, env=None, uid=None, system_dir=None)
    pub fn new(
        kind: &str,
        serve_args: Vec<PyStr>,
        serve_options: Vec<PyStr>,
        home: &Path,
        python: &str,
        env: BTreeMap<String, String>,
    ) -> Outcome<Self> {
        if !matches!(kind, "mac" | "windows") {
            return Err(ServiceError {
                code: "VALUEERROR",
                message: "kind must be mac or windows".into(),
            });
        }
        Ok(Self {
            kind: kind.into(),
            serve_args,
            serve_options,
            home: crate::bundle_nisi::pure_path(home),
            python: python.into(),
            env,
            uid: None,
            system_dir: None,
            task: None,
        })
    }

    // agiw/service.py: def _default_python(self)
    pub fn default_python(kind: &str, exe: &Path, base_exec_prefix: &Path) -> PyStr {
        if kind == "windows" {
            for p in [
                exe.with_file_name("pythonw.exe"),
                base_exec_prefix.join("pythonw.exe"),
            ] {
                if p.is_file() {
                    return fsdecode(p.as_os_str());
                }
            }
        }
        fsdecode(exe.as_os_str())
    }

    // agiw/service.py: def command(self)
    pub fn command(&self) -> Vec<PyStr> {
        let mut cmd = vec![PyStr::from(&self.python), "-m".into(), "agiw".into()];
        cmd.extend_from_slice(&self.serve_args);
        cmd.extend(["serve".into(), "--service".into()]);
        cmd.extend_from_slice(&self.serve_options);
        cmd
    }

    // agiw/service.py: def _local_appdata(self)
    fn local_appdata(&self) -> PathBuf {
        self.env
            .get("LOCALAPPDATA")
            .filter(|p| Path::new(p).is_absolute())
            .map(|p| PathBuf::from(posix_path::pure(p)))
            .unwrap_or_else(|| self.home.join("AppData/Local"))
    }

    // agiw/service.py: def definition_path(self)
    pub fn definition_path(&self) -> PathBuf {
        if self.kind == "mac" {
            self.home
                .join(format!("Library/LaunchAgents/{LAUNCHD_LABEL}.plist"))
        } else {
            self.local_appdata().join("AGIW/service/agiw-peer-link.xml")
        }
    }

    // agiw/service.py: def log_path(self)
    pub fn log_path(&self) -> Option<PathBuf> {
        (self.kind == "mac").then(|| self.home.join("Library/Logs/agiw/peer-link.log"))
    }

    // agiw/service.py: def render(self)
    pub fn render(&self) -> Outcome<Vec<u8>> {
        if self.kind == "mac" {
            self.render_launchd()
        } else {
            self.render_task()
        }
    }

    // agiw/service.py: def _render_launchd(self)
    fn render_launchd(&self) -> Outcome<Vec<u8>> {
        let log = self.log_path().expect("mac");
        launchd_plist(
            LAUNCHD_LABEL,
            &self.command(),
            fsdecode(log.as_os_str()),
            &[("PYTHONDONTWRITEBYTECODE", "1")],
            None,
        )
    }

    // agiw/service.py: def windows_user(self)
    pub fn windows_user(&self) -> String {
        let user = self
            .env
            .get("USERNAME")
            .filter(|s| !s.is_empty())
            .map_or("user", String::as_str);
        match self.env.get("USERDOMAIN").filter(|s| !s.is_empty()) {
            Some(domain) => format!("{domain}\\{user}"),
            None => user.into(),
        }
    }

    // agiw/service.py: def _render_task(self)
    fn render_task(&self) -> Outcome<Vec<u8>> {
        let cmd = self.command();
        let command = escape(&self.python);
        let user = escape(&self.windows_user());
        let arguments = PyStr::join(&cmd[1..].iter().map(windows_quote).collect::<Vec<_>>(), " ")
            .map_utf8(escape);
        let xml = PyStr::from(format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>AGIW peer link (agiw-peer/2): LAN discovery, PIN pairing and signed read-only status</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Enabled>true</Enabled>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>3</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
      <Arguments>"#
        )) + &arguments
            + r#"</Arguments>
    </Exec>
  </Actions>
</Task>
"#;
        let mut data = vec![0xff, 0xfe];
        for (index, point) in xml.codepoints().enumerate() {
            let character = char::from_u32(point).ok_or_else(|| ServiceError {
                code: "UNICODEENCODEERROR",
                message: format!("'utf-16' codec can't encode character '\\u{point:04x}' in position {index}: surrogates not allowed"),
            })?;
            for unit in character.encode_utf16(&mut [0; 2]) {
                data.extend(unit.to_le_bytes());
            }
        }
        Ok(data)
    }

    // agiw/service.py: def _uid_value(self)
    fn uid_value(&self) -> u32 {
        self.uid.unwrap_or_else(agiw_posix_sys::getuid)
    }

    // agiw/service.py: def _launchctl(self)
    fn launchctl(&self) -> String {
        "/bin/launchctl".into()
    }

    // agiw/service.py: def _schtasks(self)
    fn system_directory(&self) -> &str {
        self.system_dir
            .as_deref()
            .unwrap_or(r"C:\Windows\System32")
            .trim_end_matches('\\')
    }

    // agiw/service.py: def _schtasks(self)
    fn schtasks(&self) -> String {
        format!(r"{}\schtasks.exe", self.system_directory())
    }

    // agiw/service.py: def windows_task(self)
    pub fn windows_task(&mut self, io: &mut impl ServiceIo) -> Outcome<String> {
        if let Some(task) = &self.task {
            return Ok(task.clone());
        }
        let whoami = format!(r"{}\whoami.exe", self.system_directory());
        let result = io.run(&[
            whoami,
            "/user".into(),
            "/fo".into(),
            "csv".into(),
            "/nh".into(),
        ]);
        let sid = match result {
            Ok(r) if r.returncode == 0 => parse_sid(&r.stdout),
            Ok(_) => None,
            Err(e) if e.is_runner_error() || e.code == "ERROR" => None,
            Err(e) => match e.code {
                "VALUEERROR" | "UNICODEDECODEERROR" | "SERVICEERROR" | "KEYBOARDINTERRUPT"
                | "CLIERROR" | "CONTROLUNREACHABLE" => return Err(e),
                code => panic!("unexpected runner exception {code}: {}", e.message),
            },
        }
        .ok_or_else(|| {
            ServiceError::new("cannot read this account's Windows SID; no task was changed")
        })?;
        let task = format!("{WINDOWS_TASK}-{sid}");
        self.task = Some(task.clone());
        Ok(task)
    }

    // agiw/service.py: def _run(self, argv, check=True)
    fn run(io: &mut impl ServiceIo, argv: &[String]) -> Outcome<CompletedProcess> {
        let result = io.run(argv)?;
        if result.returncode != 0 {
            let tool = argv[0].rsplit(['\\', '/']).next().expect("tool");
            let reason = strip(if result.stderr.is_empty() {
                &result.stdout
            } else {
                &result.stderr
            });
            let mut message = format!("{tool} {} failed (exit {})", argv[1], result.returncode);
            if !reason.is_empty() {
                message.push_str(": ");
                message.push_str(reason);
            }
            return Err(ServiceError::new(message));
        }
        Ok(result)
    }

    // agiw/service.py: def _write_definition(self)
    fn write_definition(&self, io: &mut impl ServiceIo) -> Outcome<PathBuf> {
        let path = self.definition_path();
        io.mkdir(path.parent().expect("definition folder"))?;
        io.write_definition(&path, &self.render()?, true)?;
        Ok(path)
    }

    // agiw/service.py: def _stop_and_query(self, stop, query, guidance)
    fn stop(io: &mut impl ServiceIo, command: &[String]) -> Outcome<Option<CompletedProcess>> {
        match io.run(command) {
            Ok(result) => Ok(Some(result)),
            Err(e) if e.is_runner_error() => Ok(None),
            Err(e) => Err(e),
        }
    }

    // agiw/service.py: def _stop_and_query(self, stop, query, guidance)
    fn stop_and_query(
        io: &mut impl ServiceIo,
        stop: &[String],
        query: &[String],
        guidance: &str,
    ) -> Outcome<(Option<CompletedProcess>, CompletedProcess)> {
        let stopped = Self::stop(io, stop)?;
        let queried = io.run(query).map_err(|e| {
            if !e.is_runner_error() {
                return e;
            }
            ServiceError::new(format!(
                "service definition was kept; {guidance}; state query failed: {}",
                e.message
            ))
        })?;
        Ok((stopped, queried))
    }

    // agiw/service.py: def _windows_state_command(self)
    fn windows_state_command(&mut self, io: &mut impl ServiceIo) -> Outcome<Vec<String>> {
        let task = self.windows_task(io)?;
        let name = task.strip_prefix("\\AGIW\\").unwrap_or("");
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
            return Err(ServiceError::new(
                "invalid Windows task name; no task was changed",
            ));
        }
        let script = format!(
            "try {{ (Get-ScheduledTask -TaskPath '\\AGIW\\' -TaskName '{name}' -ErrorAction Stop).State; exit 0 }} \
             catch {{ if ($_.CategoryInfo.Category -eq [System.Management.Automation.ErrorCategory]::ObjectNotFound \
             -and $_.FullyQualifiedErrorId -like 'CmdletizationQuery_NotFound*,Get-ScheduledTask') \
             {{ exit 3 }}; [Console]::Error.WriteLine($_.Exception.Message); exit 1 }}"
        );
        let powershell = format!(
            r"{}\WindowsPowerShell\v1.0\powershell.exe",
            self.system_directory()
        );
        Ok(vec![
            powershell,
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            script,
        ])
    }

    // agiw/service.py: def _windows_state(self, command)
    fn windows_state(io: &mut impl ServiceIo, command: &[String]) -> Outcome<String> {
        let result = io.run(command).map_err(|e| {
            if !e.is_runner_error() {
                return e;
            }
            ServiceError::new(format!("scheduled task state query failed: {}", e.message))
        })?;
        let state = strip(&result.stdout);
        if result.returncode == 0
            && matches!(
                state,
                "Unknown" | "Disabled" | "Queued" | "Ready" | "Running"
            )
        {
            return Ok(state.into());
        }
        if result.returncode == 3 && state.is_empty() {
            return Ok("missing".into());
        }
        let reason = strip(if !result.stderr.is_empty() {
            &result.stderr
        } else if !result.stdout.is_empty() {
            &result.stdout
        } else {
            "no State returned"
        });
        Err(ServiceError::new(format!(
            "scheduled task state query failed (exit {}): {reason}",
            result.returncode
        )))
    }

    // agiw/service.py: def _confirm_windows_running(self, task)
    fn wait_for_state(
        io: &mut impl ServiceIo,
        command: &[String],
        expected: &[&str],
        failure: impl FnOnce(String) -> ServiceError,
    ) -> Outcome<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        for attempt in 0..6 {
            let reason = match Self::windows_state(io, command) {
                Ok(state) if expected.contains(&state.as_str()) => return Ok(()),
                Ok(state) => format!("task State is {state}"),
                Err(e) if e.code == "SERVICEERROR" => e.message,
                Err(e) => return Err(e),
            };
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .as_secs_f64();
            if attempt == 5 || remaining <= 0.0 {
                return Err(failure(reason));
            }
            io.sleep(remaining.min(1.0));
        }
        unreachable!()
    }

    // agiw/service.py: def _confirm_windows_running(self, task)
    fn confirm_windows_running(&mut self, io: &mut impl ServiceIo, task: &str) -> Outcome<()> {
        let command = self.windows_state_command(io)?;
        Self::wait_for_state(io, &command, &["Running"], |reason| {
            ServiceError::new(format!(
                "task {task} is installed but not confirmed running: {reason}"
            ))
        })
    }

    // agiw/service.py: def _end_previous_windows_instance(self, task)
    fn end_previous_windows_instance(
        &mut self,
        io: &mut impl ServiceIo,
        task: &str,
    ) -> Outcome<bool> {
        let command = self.windows_state_command(io)?;
        let guidance = format!("stop it with `schtasks /End /TN {task}` and retry");
        let prefix = format!(
            "task {task} is installed but agiw cannot tell whether a previous instance is running"
        );
        let state = Self::windows_state(io, &command).map_err(|e| {
            if e.code != "SERVICEERROR" {
                return e;
            }
            ServiceError::new(format!(
                "{prefix}, so it was not started; {guidance}: {}",
                e.message
            ))
        })?;
        if state == "Unknown" {
            return Err(ServiceError::new(format!(
                "{prefix} (task State is Unknown), so it was not started; {guidance}"
            )));
        }
        if !matches!(state.as_str(), "Running" | "Queued") {
            return Ok(false);
        }
        Self::stop(
            io,
            &[self.schtasks(), "/End".into(), "/TN".into(), task.into()],
        )?;
        Self::wait_for_state(io, &command, &["Ready", "Disabled", "missing"], |reason| {
            ServiceError::new(format!(
                "task {task} is installed with the new definition but the previous instance \
                 did not stop, so it is still running the old code; {guidance}: {reason}"
            ))
        })?;
        Ok(true)
    }

    // agiw/service.py: def _bootstrap_with_retry(self, bootstrap, stopped)
    fn bootstrap_with_retry(
        io: &mut impl ServiceIo,
        bootstrap: &[String],
        stopped: &CompletedProcess,
    ) -> Outcome<()> {
        if io.run(bootstrap)?.returncode != 0 {
            if stopped.returncode == 0 {
                io.sleep(2.0);
            }
            Self::run(io, bootstrap)?;
        }
        Ok(())
    }

    // agiw/service.py: def install(self)
    pub fn install(&mut self, io: &mut impl ServiceIo) -> Outcome<Vec<String>> {
        let mut steps = Vec::new();
        if self.kind == "mac" {
            let path = self.definition_path();
            let previous = if posix_path::predicate_stat(&path)
                .map_err(|e| ServiceError::from_io(&e, &path))?
                .is_some()
            {
                Some(std::fs::read(&path).map_err(|e| ServiceError::from_io(&e, &path))?)
            } else {
                None
            };
            io.mkdir(
                self.log_path()
                    .expect("mac log")
                    .parent()
                    .expect("log folder"),
            )?;
            let domain = format!("gui/{}", self.uid_value());
            let target = format!("{domain}/{LAUNCHD_LABEL}");
            let path = self.write_definition(io)?;
            let bootstrap = [
                self.launchctl(),
                "bootstrap".into(),
                domain.clone(),
                plist_path_text(&path)?.to_owned(),
            ];
            let bootout = [self.launchctl(), "bootout".into(), target.clone()];
            steps.push(format!("wrote {}", path.display()));
            let start = |io: &mut _| {
                let stopped = ServiceIo::run(io, &bootout)?;
                Self::bootstrap_with_retry(io, &bootstrap, &stopped)
            };
            if let Err(error) = start(io) {
                if !error.is_service_failure() {
                    return Err(error);
                }
                let Some(previous) = previous else {
                    return Err(ServiceError::new(format!(
                        "LaunchAgent installed but did not start: {}",
                        error.message
                    )));
                };
                let mut restored = false;
                let rollback = (|| {
                    io.write_definition(&path, &previous, false)?;
                    restored = true;
                    start(io)?;
                    let loaded = io.run(&[self.launchctl(), "print".into(), target])?;
                    if loaded.returncode != 0 {
                        return Err(ServiceError::new("the restored LaunchAgent is not loaded"));
                    }
                    Ok(())
                })();
                let prefix = format!("LaunchAgent replacement failed: {}", error.message);
                if let Err(e) = rollback {
                    if !e.is_service_failure() {
                        return Err(e);
                    }
                    let state = if restored {
                        "previous definition restored; loading is unconfirmed"
                    } else {
                        "definition restoration incomplete; current definition could not be verified"
                    };
                    return Err(ServiceError::new(format!(
                        "{prefix}; rollback failed: {}; {state}",
                        e.message
                    )));
                }
                return Err(ServiceError::new(format!(
                    "{prefix}; rolled back to the previous loaded definition"
                )));
            }
            steps.push(format!(
                "loaded {LAUNCHD_LABEL} for this user (launchctl bootstrap {domain})"
            ));
        } else {
            let task = self.windows_task(io)?;
            let path = self.write_definition(io)?;
            steps.push(format!("wrote {}", path.display()));
            Self::run(
                io,
                &[
                    self.schtasks(),
                    "/Create".into(),
                    "/TN".into(),
                    task.clone(),
                    "/XML".into(),
                    plist_path_text(&path)?.to_owned(),
                    "/F".into(),
                ],
            )?;
            if self.end_previous_windows_instance(io, &task)? {
                steps.push(format!(
                    "stopped the running task {task} so it restarted with the new definition"
                ));
            }
            Self::run(
                io,
                &[self.schtasks(), "/Run".into(), "/TN".into(), task.clone()],
            )
            .map_err(|e| {
                if !e.is_service_failure() {
                    return e;
                }
                ServiceError::new(format!(
                    "task {task} is installed but did not start: {}",
                    e.message
                ))
            })?;
            self.confirm_windows_running(io, &task)?;
            steps.push(format!(
                "registered the logon task {task} for {}; confirmed running",
                self.windows_user()
            ));
        }
        Ok(steps)
    }

    // agiw/service.py: def uninstall(self)
    pub fn uninstall(&mut self, io: &mut impl ServiceIo) -> Outcome<Vec<String>> {
        let mut steps = Vec::new();
        let path = self.definition_path();
        if self.kind == "mac" {
            let target = format!("gui/{}/{LAUNCHD_LABEL}", self.uid_value());
            let guidance = format!("stop it with `launchctl bootout {target}` and retry");
            let (stopped, query) = Self::stop_and_query(
                io,
                &[self.launchctl(), "bootout".into(), target.clone()],
                &[self.launchctl(), "print".into(), target],
                &guidance,
            )?;
            if derive_service_observation("mac", &query) != ServiceObservation::Missing {
                return Err(ServiceError::new(format!(
                    "service definition was kept; {guidance}"
                )));
            }
            if stopped.is_some_and(|p| p.returncode == 0) {
                steps.push(format!("stopped {LAUNCHD_LABEL}"));
            }
        } else {
            let task = self.windows_task(io)?;
            let query = self.windows_state_command(io)?;
            let guidance = format!("stop task {task} with `schtasks /End /TN {task}` and retry");
            (|| {
                if Self::windows_state(io, &query)? != "missing" {
                    Self::stop(
                        io,
                        &[self.schtasks(), "/End".into(), "/TN".into(), task.clone()],
                    )?;
                    let state = Self::windows_state(io, &query)?;
                    if !matches!(state.as_str(), "missing" | "Ready" | "Disabled") {
                        return Err(ServiceError::new(format!("task State is {state}")));
                    }
                    if state != "missing" {
                        Self::run(
                            io,
                            &[
                                self.schtasks(),
                                "/Delete".into(),
                                "/TN".into(),
                                task.clone(),
                                "/F".into(),
                            ],
                        )?;
                    }
                    steps.push(format!("removed the logon task {task}"));
                }
                Ok(())
            })()
            .map_err(|e| {
                if !e.is_service_failure() {
                    return e;
                }
                ServiceError::new(format!(
                    "service definition was kept; {guidance}; {}",
                    e.message
                ))
            })?;
        }
        if io.remove_definition(&path)? {
            steps.push(format!("removed {}", path.display()));
        }
        if steps.is_empty() {
            steps.push("no agiw service was installed".into());
        }
        Ok(steps)
    }

    // agiw/service.py: def status(self)
    pub fn status(&mut self, io: &mut impl ServiceIo) -> Outcome<Value> {
        let path = self.definition_path();
        let out = Value::object(vec![
            ("kind", Value::string(&self.kind)),
            ("definition", Value::String(fsdecode(path.as_os_str()))),
            (
                "installed",
                Value::Bool(
                    posix_path::predicate_stat(&path)
                        .map_err(|e| ServiceError::from_io(&e, &path))?
                        .is_some(),
                ),
            ),
        ]);
        let result = if self.kind == "mac" {
            io.run(&[
                self.launchctl(),
                "print".into(),
                format!("gui/{}/{LAUNCHD_LABEL}", self.uid_value()),
            ])
        } else {
            let state = match self
                .windows_state_command(io)
                .and_then(|cmd| Self::windows_state(io, &cmd))
            {
                Ok(state) => state,
                Err(e) if e.code == "SERVICEERROR" => String::new(),
                Err(e) => return Err(e),
            };
            Ok(CompletedProcess {
                stdout: state,
                ..Default::default()
            })
        };
        let observation = match result {
            Ok(result) => derive_service_observation(&self.kind, &result),
            Err(e) if e.code == "TIMEOUTEXPIRED" => ServiceObservation::Unknown,
            Err(e) => return Err(e),
        };
        Ok(transition_service_observation(out, observation))
    }
}

// agiw/service.py: def _write_definition(self)
pub fn write_definition(path: &Path, data: &[u8], atomic: bool) -> Outcome<()> {
    use std::os::unix::fs::PermissionsExt;
    if !atomic {
        return std::fs::write(path, data).map_err(|e| ServiceError::from_io(&e, path));
    }
    let mut name = path.as_os_str().to_owned();
    name.push(".tmp");
    let tmp = Path::new(&name);
    std::fs::write(tmp, data)
        .and_then(|()| std::fs::set_permissions(tmp, std::fs::Permissions::from_mode(0o644)))
        .map_err(|e| ServiceError::from_io(&e, tmp))?;
    std::fs::rename(tmp, path).map_err(|e| {
        let error = os_error(&e, Some(filename(tmp)), Some(filename(path)));
        ServiceError {
            code: error.code(),
            message: error.text(),
        }
    })
}
