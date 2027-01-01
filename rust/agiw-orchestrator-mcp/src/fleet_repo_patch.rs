use crate::fleet_local_pilot as pilot;
use crate::fleet_state::{text, FleetError};
use crate::json::{self, text::take, PyStr, Value as V};
use crate::python_str::{fs_text, fsdecode, fsencode, fsencode_with_message, isspace, strip};
use crate::sha256::hexdigest;
use crate::tool_programs::io_error as job_error;
use crate::{free_pool_lane, posix_path, process, python_casefold, urandom, url_split};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

mod diagnostics;

pub const PROGRAM: &str = "repo-patch";

// fleet_repo_patch.py: def validate_spec(payload, allow_local_source=False)
fn integer(v: &V) -> Option<usize> {
    if let V::Integer(n) = v {
        n.parse().ok()
    } else {
        None
    }
}

// fleet_repo_patch.py: def validate_spec(payload, allow_local_source=False)
fn number(n: usize) -> V {
    V::integer(n as i128)
}

// fleet_repo_patch.py: def validate_spec(payload, allow_local_source=False)
fn field<'a>(value: &'a V, key: &str) -> &'a V {
    value.get(key).unwrap_or(const { &V::Null })
}

// fleet_repo_patch.py: def _is_git_repo(path)
fn is_git_repo(path: &Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    let Ok(tmp) = urandom::mkdtemp("repo-check-") else {
        return false;
    };
    let tmp = Checkout(tmp);
    let args = [
        "git".into(),
        "-C".into(),
        path.as_os_str().to_owned(),
        "rev-parse".into(),
        "--git-dir".into(),
    ];
    let env = git_env(&tmp.0)
        .into_iter()
        .map(|(k, v)| (k.into(), fsencode(&v).expect("filesystem environment")))
        .collect::<Vec<_>>();
    matches!(
        process::run_os(&args, None, &env, Duration::from_secs(30)),
        process::Outcome::Exited { code: Some(0), .. }
    )
}

// fleet_repo_patch.py: def _normalize_repo(repo, allow_local_source=False)
pub fn normalize_repo(repo: &V, allow_local_source: bool) -> Result<PyStr, FleetError> {
    normalize_repo_with(repo, allow_local_source, is_git_repo)
}

// fleet_repo_patch.py: def _normalize_repo(repo, allow_local_source=False)
pub fn normalize_repo_with(
    repo: &V,
    allow_local_source: bool,
    check: impl FnOnce(&Path) -> bool,
) -> Result<PyStr, FleetError> {
    let refused = || refusal("REPO_REFUSED");
    let repo = repo
        .as_pystr()
        .filter(|s| !s.is_empty())
        .ok_or_else(refused)?;
    if allow_local_source && repo.starts_with("/") {
        let name = fsencode(repo).map_err(|_| refused())?;
        let path = Path::new(&name);
        if !path.exists() || !check(path) {
            return Err(refused());
        }
        return path
            .canonicalize()
            .map(|p| fsdecode(p.as_os_str()))
            .map_err(|_| refused());
    }
    let mut cleaned = repo.strip();
    if cleaned.ends_with(")") {
        let count = cleaned
            .codepoints()
            .rev()
            .skip(1)
            .take_while(|&c| !matches!(c, 40 | 41))
            .count();
        let end = cleaned.len().saturating_sub(count + 2);
        if cleaned.slice(end, end + 1) == "("
            && cleaned
                .codepoints()
                .nth(end.saturating_sub(1))
                .and_then(char::from_u32)
                .is_some_and(isspace)
        {
            cleaned = cleaned.slice(0, end).strip();
        }
    }
    if cleaned.ends_with(".git") {
        cleaned = cleaned.slice(0, cleaned.len() - 4);
    }
    if cleaned.starts_with("github.com/") {
        cleaned = PyStr::from("https://") + &cleaned;
    }
    let u = url_split::urlsplit_text(&cleaned).map_err(|code| FleetError {
        code,
        message: repo_url_error(&cleaned),
    })?;
    let parts: Vec<_> = u.path.trim_matches('/').split('/').collect();
    if u.scheme != "https"
        || u.hostname().as_deref() != Some("github.com")
        || u.username().is_some_and(|p| !p.is_empty())
        || u.password().is_some_and(|p| !p.is_empty())
        || !u.query.is_empty()
        || !u.fragment.is_empty()
        || parts.len() != 2
        || parts.iter().any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    {
        return Err(refused());
    }
    Ok(format!("https://github.com/{}/{}", parts[0], parts[1]).into())
}

// fleet_repo_patch.py: def _normalize_repo(repo, allow_local_source=False)
fn repo_url_error(url: &PyStr) -> String {
    let normalized: PyStr = url
        .codepoints()
        .filter(|c| !matches!(c, 9 | 10 | 13))
        .collect();
    let host = normalized.split_once("//").and_then(|(_, rest)| {
        let netloc: PyStr = rest
            .codepoints()
            .take_while(|c| !matches!(c, 47 | 63 | 35))
            .collect();
        let address = netloc.split('@').next_back()?;
        let (prefix, rest) = address.split_once("[")?;
        let (host, tail) = rest.split_once("]")?;
        (prefix.is_empty() && (tail.is_empty() || tail.starts_with(":"))).then_some(host)
    });
    let Some(host) = host else {
        return "Invalid IPv6 URL".into();
    };
    if host.starts_with("v") || host.starts_with("V") {
        return "IPvFuture address is invalid".into();
    }
    if host
        .as_str()
        .and_then(crate::ip_address::ipv4_from_string)
        .is_some()
    {
        return "An IPv4 address cannot be in brackets".into();
    }
    format!(
        "{} does not appear to be an IPv4 or IPv6 address",
        crate::python_str::repr(&host)
    )
}

// fleet_repo_patch.py: def _validate_allowlist(items)
fn relative(path: &PyStr) -> bool {
    !path.starts_with("/")
        && !path.split('/').any(|part| {
            part == ".."
                || part.as_str().is_some_and(|s| {
                    python_casefold::casefold(s).trim_end_matches([' ', '.']) == ".git"
                })
        })
}

// fleet_repo_patch.py: def _validate_allowlist(items)
pub fn validate_allowlist(items: &V) -> Result<Vec<PyStr>, &'static str> {
    let refused = "ALLOWLIST_REFUSED";
    let V::Array(values) = items else {
        return Err(refused);
    };
    if !(1..=32).contains(&values.len()) {
        return Err(refused);
    }
    let mut out = Vec::new();
    for v in values {
        let item = v.as_pystr().ok_or(refused)?;
        if item.is_empty()
            || item.contains("\0")
            || item.contains("\\")
            || item.starts_with("-")
            || !relative(item)
        {
            return Err(refused);
        }
        let path = posix_path::pure_text(item);
        if !out.contains(&path) {
            out.push(path);
        }
    }
    Ok(out)
}

// fleet_repo_patch.py: def validate_spec(payload, allow_local_source=False)
pub fn validate_spec_detailed(payload: &V, allow_local_source: bool) -> Result<V, FleetError> {
    let repo = normalize_repo(field(payload, "repo"), allow_local_source)?;
    validate_spec(payload, repo).map_err(refusal)
}

// fleet_repo_patch.py: def _ref(code)
pub fn refusal(message: &str) -> FleetError {
    FleetError {
        code: "REFUSED",
        message: message.to_owned(),
    }
}

// fleet_repo_patch.py: def validate_spec(payload, allow_local_source=False)
fn validate_spec(payload: &V, repo: PyStr) -> Result<V, &'static str> {
    let commit = text(field(payload, "commit"))
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("COMMIT_REFUSED")?;
    let allow = validate_allowlist(
        payload
            .get("allowlist")
            .unwrap_or_else(|| field(payload, "bounded_scope")),
    )?;
    let task = field(payload, "task")
        .as_pystr()
        .filter(|s| (1..=8000).contains(&s.len()))
        .ok_or("TASK_REFUSED")?;
    let bytes = integer(field(payload, "max_diff_bytes"))
        .filter(|n| (1..=262144).contains(n))
        .ok_or("MAX_DIFF_REFUSED")?;
    let lines = field(payload, "max_changed_lines");
    if !matches!(lines, V::Null) && !integer(lines).is_some_and(|n| (1..=10000).contains(&n)) {
        return Err("MAX_CHANGED_LINES_REFUSED");
    }
    let timeout = payload
        .get("timeout_seconds")
        .map_or(Some(600), integer)
        .filter(|n| (1..=900).contains(n))
        .ok_or("TIMEOUT_REFUSED")?;
    let jev = payload
        .get("jev_analysis")
        .unwrap_or(const { &V::Bool(true) });
    if !matches!(jev, V::Bool(_)) {
        return Err("JEV_ANALYSIS_REFUSED");
    }
    Ok(V::object(vec![
        ("repo", V::string(repo)),
        ("commit", V::string(commit.to_ascii_lowercase())),
        (
            "allowlist",
            V::Array(allow.into_iter().map(V::string).collect()),
        ),
        ("task", V::string(task)),
        ("max_diff_bytes", number(bytes)),
        ("max_changed_lines", lines.clone()),
        ("timeout_seconds", number(timeout)),
        ("jev_analysis", jev.clone()),
    ]))
}

// fleet_repo_patch.py: def _pending_analysis(enabled, phase)
pub fn pending_analysis(enabled: bool, phase: &str) -> V {
    let (status, reason) = if enabled {
        ("not_run", format!("job blocked before {phase}-analysis"))
    } else {
        ("skipped", "jev_analysis=false".to_string())
    };
    V::object(vec![
        ("status", V::string(status)),
        ("reason", V::string(reason)),
    ])
}

// fleet_repo_patch.py: def _bound_plan(plan)
pub fn bound_plan(plan: &PyStr) -> PyStr {
    let marker = "\n[truncated]";
    if plan.len() > 4000 {
        take(plan, 4000 - marker.len()) + marker
    } else {
        plan.to_owned()
    }
}

pub type Analyzer<'a> = dyn FnMut(&PyStr) -> Result<V, &'static str> + 'a;

// fleet_repo_patch.py: def _analyze(analyzer, text, phase, field)
pub fn analyze(analyzer: Option<&mut Analyzer<'_>>, input: &PyStr, phase: &str, key: &str) -> V {
    let Ok(bytes) = fsencode(input) else {
        return V::object(vec![
            ("status", V::string("unavailable")),
            ("stage", V::string(phase)),
            ("errorCode", V::string("JEV_ANALYZER_ERROR")),
        ]);
    };
    analyze_encoded(analyzer, input, phase, key, bytes.as_bytes())
}

// fleet_repo_patch.py: def _analyze(analyzer, text, phase, field)
fn analyze_encoded(
    analyzer: Option<&mut Analyzer<'_>>,
    input: &PyStr,
    phase: &str,
    key: &str,
    bytes: &[u8],
) -> V {
    let size = input.len();
    let out = V::object(vec![
        ("truncated", V::Bool(size > 12000)),
        ("inputChars", number(size)),
        ("inputSha256", V::string(hexdigest(bytes))),
    ]);
    let unavailable = |code: PyStr, stage: PyStr| {
        let mut result = V::object(vec![
            ("status", V::string("unavailable")),
            ("stage", V::string(stage)),
            ("errorCode", V::string(code)),
        ]);
        extend(&mut result, &out);
        result
    };
    let Some(analyzer) = analyzer else {
        return unavailable("JEV_UNAVAILABLE".into(), "no_analyzer".into());
    };
    let clipped;
    let input = if size > 12000 {
        clipped = take(input, 6000) + &input.slice(size - 6000, size);
        &clipped
    } else {
        input
    };
    let result = match analyzer(input) {
        Ok(v) => v,
        Err("TIMEOUTERROR" | "TIMEOUTEXPIRED") => {
            return unavailable("JEV_TIMEOUT".into(), phase.into())
        }
        Err(_) => return unavailable("JEV_ANALYZER_ERROR".into(), phase.into()),
    };
    let value = |name| {
        field(&result, name)
            .as_pystr()
            .map(PyStr::strip)
            .filter(|s| !s.is_empty())
    };
    let status = text(field(&result, "status"));
    if status == Some("unavailable") {
        return unavailable(
            value("errorCode").unwrap_or_else(|| "JEV_UNAVAILABLE".into()),
            value("stage").unwrap_or_else(|| phase.into()),
        );
    }
    let Some(answer) = field(&result, key)
        .as_pystr()
        .filter(|s| status == Some("ok") && !s.strip().is_empty())
    else {
        return unavailable("JEV_INVALID_OUTPUT".into(), phase.into());
    };
    let result_value = if key == "plan" {
        bound_plan(answer)
    } else {
        let verdict = take(&answer.strip(), 64);
        if !verdict.as_str().is_some_and(|s| {
            s.bytes()
                .enumerate()
                .all(|(i, b)| b.is_ascii_alphanumeric() || i > 0 && b"_.-".contains(&b))
        }) {
            return unavailable("JEV_INVALID_OUTPUT".into(), phase.into());
        }
        verdict
    };
    let mut record = V::object(vec![
        ("status", V::string("ok")),
        (key, V::String(result_value)),
    ]);
    extend(&mut record, &out);
    record
}

// fleet_repo_patch.py: def _blocked(spec, code, analysis, stderr=None, patch=None)
fn extend(target: &mut V, values: &V) {
    let V::Object(items) = values else {
        panic!("dict required")
    };
    for (key, value) in items {
        target.set(key, value.clone());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditRefused {
    pub code: &'static str,
    pub reason: Option<&'static str>,
}

impl EditRefused {
    // fleet_repo_patch.py: def _refused(code, reason)
    pub fn wire_code(&self) -> &'static str {
        if self.reason.is_some() {
            "_EDITREFUSED"
        } else {
            "REFUSED"
        }
    }

    // fleet_repo_patch.py: def _refused(code, reason)
    fn invalid(reason: &'static str) -> Self {
        Self {
            code: "PATCH_OUTPUT_INVALID",
            reason: Some(reason),
        }
    }

    // Only the retry prompt distinguishes the limit from a matching longer SEARCH.
    fn reported(self) -> Self {
        if self.reason == Some("DIVIDER_LIMIT") {
            Self::invalid("AMBIGUOUS_DIVIDER")
        } else {
            self
        }
    }
}

// fleet_repo_patch.py: def parse_edits(text, allowlist=None)
fn edit_fold(c: char) -> char {
    match c {
        'İ' | 'ı' => 'i',
        'ſ' => 's',
        'K' => 'k',
        _ => c.to_ascii_lowercase(),
    }
}

// fleet_repo_patch.py: def _clean_edit_text(text), def _first_non_blank(lines, start=0), def _last_non_blank(lines, stop=None)
pub fn clean_edit_text(input: &V) -> Result<PyStr, EditRefused> {
    let rest = input
        .as_pystr()
        .filter(|s| !s.strip().is_empty())
        .ok_or(EditRefused::invalid("NO_EDITS"))?
        .universal_newlines();
    let points: Vec<_> = rest.codepoints().collect();
    let tag = |from: usize, word: &str| {
        let start = from
            + points[from..].windows(word.len()).position(|part| {
                part.iter().zip(word.bytes()).all(|(&point, b)| {
                    char::from_u32(point).is_some_and(|c| edit_fold(c) == char::from(b))
                })
            })?;
        let end = start + points[start..].iter().position(|&c| c == u32::from('>'))? + 1;
        Some((start, end))
    };
    let mut cleaned = PyStr::new();
    let mut offset = 0;
    while let Some((start, after)) = tag(offset, "<think") {
        cleaned.extend(points[offset..start].iter().copied());
        let Some((_, close)) = tag(after, "</think") else {
            offset = points.len();
            break;
        };
        cleaned.push(' ');
        offset = close;
    }
    cleaned.extend(points[offset..].iter().copied());
    let mut lines: Vec<_> = cleaned.split('\n').collect();
    let is_fence = |line: &PyStr| line.strip().starts_with("```");
    if let Some(first) = lines
        .iter()
        .position(|line| !line.strip().is_empty())
        .filter(|i| is_fence(&lines[*i]))
    {
        lines.remove(first);
        if let Some(last) = lines
            .iter()
            .rposition(|line| !line.strip().is_empty())
            .filter(|i| is_fence(&lines[*i]))
        {
            lines.remove(last);
        }
    }
    Ok(PyStr::join(&lines, "\n"))
}

#[derive(Debug)]
pub enum ReplyError {
    Refused(EditRefused),
    Exception(FleetError),
}

impl From<EditRefused> for ReplyError {
    // fleet_repo_patch.py: def attempt(messages)
    fn from(error: EditRefused) -> Self {
        Self::Refused(error)
    }
}

// fleet_repo_patch.py: def _legacy_json_files(text)
pub fn legacy_json_files(input: &V) -> Result<Option<V>, ReplyError> {
    let clean = clean_edit_text(input)?;
    let data = match json::decode_with_message(&clean, json::LOADS, false) {
        Ok(data) => data,
        Err(("JSONDECODEERROR" | "VALUEERROR", _)) => return Ok(None),
        Err((code, message)) => return Err(ReplyError::Exception(FleetError { code, message })),
    };
    if let Some(files @ V::Object(_)) = data.get("files") {
        Ok(Some(files.clone()))
    } else {
        Err(EditRefused::invalid("INVALID_JSON").into())
    }
}

// fleet_repo_patch.py: def _edit_path(line)
pub fn edit_path(line: &str) -> Option<&str> {
    let mut path = strip(strip(line).trim_matches('`'));
    if path.len() > 4 && path.starts_with("**") && path.ends_with("**") {
        path = strip(&path[2..path.len() - 2]);
    }
    path = strip(path.trim_start_matches('#'));
    if let Some((head, tail)) = path.split_once(':') {
        let prefix: String = strip(head).chars().map(edit_fold).collect();
        if matches!(prefix.as_str(), "file" | "path") {
            path = tail.trim_start_matches(isspace);
        }
    }
    path = strip(path.trim_matches(['`', '*']));
    (!path.is_empty()).then_some(path)
}

// fleet_repo_patch.py: def _next_mark(lines, start, pattern)
fn mark(line: &PyStr) -> Option<char> {
    let line = line.as_str()?;
    let symbol = line.chars().next()?;
    let label = match symbol {
        '<' => "search",
        '=' => "",
        '>' => "replace",
        _ => return None,
    };
    let rest = line.trim_start_matches(symbol);
    let word = strip(rest);
    ((5..=9).contains(&(line.len() - rest.len()))
        && (word.is_empty() || word.chars().map(edit_fold).eq(label.chars())))
    .then_some(symbol)
}

// fleet_repo_patch.py: def _path_before(lines, index)
fn path_before(lines: &[PyStr]) -> Option<PyStr> {
    let line = lines.iter().rev().find(|line| {
        let word = line.strip();
        !word.is_empty() && !word.starts_with("```")
    })?;
    if mark(line).is_some() {
        return None;
    }
    if let Some(valid) = line.as_str() {
        return edit_path(valid).map(PyStr::from);
    }
    let view = fs_text(line, Some(char::REPLACEMENT_CHARACTER));
    let path = edit_path(&view)?;
    let start = view[..view.rfind(path)?].chars().count();
    Some(line.slice(start, start + path.chars().count()))
}

// fleet_repo_patch.py: def _next_mark(lines, start, pattern)
fn next_mark(lines: &[PyStr], start: usize, pattern: char) -> Result<usize, EditRefused> {
    for (i, line) in lines.iter().enumerate().skip(start) {
        match mark(line) {
            Some(c) if c == pattern => return Ok(i),
            Some('<') => break,
            _ => {}
        }
    }
    Err(EditRefused::invalid("MALFORMED_BLOCK"))
}

#[derive(Clone, Debug, Eq)]
pub struct Edit {
    pub path: PyStr,
    pub search: PyStr,
    pub replace: PyStr,
    divider: Option<PyStr>,
}

// Like Python's parsed tuple, the divider is only metadata for matching.
impl PartialEq for Edit {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.search == other.search && self.replace == other.replace
    }
}

impl Edit {
    pub fn new(path: PyStr, search: PyStr, replace: PyStr) -> Self {
        Self {
            path,
            search,
            replace,
            divider: None,
        }
    }
}

// fleet_repo_patch.py: def parse_edits(text, allowlist=None)
pub fn parse_edits(input: &V, allowlist: &[PyStr]) -> Result<Vec<Edit>, EditRefused> {
    let cleaned = clean_edit_text(input)?;
    let lines: Vec<_> = cleaned.split('\n').collect();
    let mut paths = allowlist.iter().filter(|s| !s.is_empty());
    let sole = paths.next().filter(|_| paths.next().is_none());
    let mut position = 0;
    let mut edits = Vec::new();
    while position < lines.len() {
        if mark(&lines[position]) != Some('<') {
            position += 1;
            continue;
        }
        let divider = next_mark(&lines, position + 1, '=')?;
        let end = next_mark(&lines, divider + 1, '>')?;
        let path = path_before(&lines[..position])
            .or_else(|| sole.cloned())
            .ok_or(EditRefused::invalid("MALFORMED_BLOCK"))?;
        edits.push(Edit {
            path,
            search: PyStr::join(&lines[position + 1..divider], "\n"),
            replace: PyStr::join(&lines[divider + 1..end], "\n"),
            divider: Some(lines[divider].clone()),
        });
        position = end + 1;
    }
    if edits.is_empty() {
        return Err(EditRefused::invalid("NO_EDITS"));
    }
    Ok(edits)
}

// fleet_repo_patch.py: def _trimmed_lines(lines)
fn without_blank_edges(lines: &[PyStr]) -> &[PyStr] {
    let Some(start) = lines.iter().position(|l| !l.is_empty()) else {
        return &[];
    };
    &lines[start..=lines.iter().rposition(|l| !l.is_empty()).expect("nonempty")]
}

// fleet_repo_patch.py: def _line_hits(haystack, needle)
fn unique_hit(haystack: &[PyStr], needle: &[PyStr]) -> Result<Option<usize>, EditRefused> {
    if needle.is_empty() {
        return Ok(None);
    }
    let mut hits = haystack
        .windows(needle.len())
        .enumerate()
        .filter_map(|(i, w)| (w == needle).then_some(i));
    let first = hits.next();
    if hits.next().is_some() {
        return Err(EditRefused::invalid("SEARCH_NOT_UNIQUE"));
    }
    Ok(first)
}

// fleet_repo_patch.py: def _replace_lines(lines, at, count, replace)
fn replace_lines(mut lines: Vec<PyStr>, at: usize, count: usize, replace: &PyStr) -> PyStr {
    lines.splice(
        at..at + count,
        replace.split('\n').filter(|_| !replace.is_empty()),
    );
    PyStr::join(&lines, "\n")
}

// fleet_repo_patch.py: def _replace_once(content, search, replace)
pub fn replace_once(
    content: impl Into<PyStr>,
    search: impl Into<PyStr>,
    replace: impl Into<PyStr>,
) -> Result<PyStr, EditRefused> {
    replace_once_unicode(&content.into(), &search.into(), &replace.into())
}

// fleet_repo_patch.py: def _replace_once(content, search, replace)
pub fn replace_once_unicode(
    content: &PyStr,
    search: &PyStr,
    replace: &PyStr,
) -> Result<PyStr, EditRefused> {
    let lines: Vec<_> = content.split('\n').collect();
    let exact: Vec<_> = search.split('\n').collect();
    if let Some(at) = unique_hit(&lines, &exact)? {
        return Ok(replace_lines(lines, at, exact.len(), replace));
    }
    let trimmed: Vec<_> = lines.iter().map(PyStr::strip).collect();
    let stripped: Vec<_> = exact.iter().map(PyStr::strip).collect();
    let needle = without_blank_edges(&stripped);
    if let Some(at) = unique_hit(&trimmed, needle)? {
        return Ok(replace_lines(lines, at, needle.len(), replace));
    }
    if !search.strip().is_empty() {
        let body: Vec<_> = content.codepoints().collect();
        let target: Vec<_> = search.codepoints().collect();
        let mut hits = body.windows(target.len());
        if let Some(first) = hits.position(|window| window == target) {
            let end = first + target.len();
            if hits.any(|window| window == target) {
                return Err(EditRefused::invalid("SEARCH_NOT_UNIQUE"));
            }
            return Ok(body[..first]
                .iter()
                .copied()
                .chain(replace.codepoints())
                .chain(body[end..].iter().copied())
                .collect());
        }
    }
    Err(EditRefused::invalid("SEARCH_NOT_FOUND"))
}

// fleet_repo_patch.py: def _check_divider(content, search, replace, divider)
fn check_divider(
    content: &PyStr,
    search: &PyStr,
    replace: &PyStr,
    divider: &PyStr,
) -> Result<(), EditRefused> {
    const MAX_CHECKS: usize = 16;
    let mut lines = vec![search.clone(), divider.clone()];
    lines.extend(replace.split('\n'));
    let mut candidates = Vec::new();
    for (index, line) in lines.iter().enumerate().skip(2) {
        if mark(line) == Some('=') {
            if candidates.len() == MAX_CHECKS {
                return Err(EditRefused::invalid("DIVIDER_LIMIT"));
            }
            candidates.push(index);
        }
    }

    for index in candidates {
        let longer_search = PyStr::join(&lines[..index], "\n");
        if !matches!(
            replace_once_unicode(content, &longer_search, &PyStr::default()),
            Err(error) if error.reason == Some("SEARCH_NOT_FOUND")
        ) {
            return Err(EditRefused::invalid("AMBIGUOUS_DIVIDER"));
        }
    }
    Ok(())
}

// fleet_repo_patch.py: def apply_edits(files, edits, allowlist)
pub fn apply_edits(files: &V, edits: &[Edit], allowlist: &[PyStr]) -> Result<V, EditRefused> {
    apply_edits_detailed(files, edits, allowlist).map_err(EditRefused::reported)
}

fn apply_edits_detailed(files: &V, edits: &[Edit], allowlist: &[PyStr]) -> Result<V, EditRefused> {
    if edits.is_empty() {
        return Err(EditRefused::invalid("NO_EDITS"));
    }
    let mut current = V::Object(vec![]);
    if let V::Object(items) = files {
        for (path, content) in items {
            current.set(
                path,
                V::String(
                    content
                        .as_pystr()
                        .ok_or(EditRefused::invalid("INVALID_JSON"))?
                        .universal_newlines(),
                ),
            );
        }
    }
    let mut out = V::Object(vec![]);
    for Edit {
        path,
        search,
        replace,
        divider,
    } in edits
    {
        if !allowlist.contains(path) {
            return Err(EditRefused {
                code: "ALLOWLIST_VIOLATION",
                reason: None,
            });
        }
        let existing = current.get(path).and_then(V::as_pystr);
        let replace = replace.universal_newlines();
        let updated = if search.is_empty() {
            if existing.is_some() {
                return Err(EditRefused::invalid("EMPTY_SEARCH_EXISTING_FILE"));
            }
            replace
        } else {
            let existing = existing.ok_or(EditRefused::invalid("SEARCH_NOT_FOUND"))?;
            let search = search.universal_newlines();
            if let Some(divider) = divider {
                check_divider(existing, &search, &replace, divider)?;
            }
            replace_once_unicode(existing, &search, &replace)?
        };
        current.set(path, V::string(&updated));
        out.set(
            path,
            match_line_endings(files.get(path).unwrap_or(&V::Null), &V::String(updated)),
        );
    }
    Ok(out)
}

// fleet_repo_patch.py: def _normalize_edit_text(text)
pub fn normalize_edit_text(input: &PyStr) -> PyStr {
    let normalized = input.universal_newlines();
    let lines: Vec<_> = normalized
        .split('\n')
        .map(|s| {
            let trim = s
                .codepoints()
                .rev()
                .take_while(|&c| char::from_u32(c).is_some_and(isspace))
                .count();
            take(&s, s.len() - trim)
        })
        .collect();
    PyStr::join(without_blank_edges(&lines), "\n")
}

// fleet_repo_patch.py: def _noop_file_count(files, out)
pub fn noop_file_count(files: &V, out: &V) -> usize {
    let V::Object(items) = out else {
        panic!("files")
    };
    items
        .iter()
        .filter(|(path, value)| {
            files
                .get(path)
                .and_then(V::as_pystr)
                .zip(value.as_pystr())
                .is_some_and(|(a, b)| a.universal_newlines() == b.universal_newlines())
        })
        .count()
}

// fleet_repo_patch.py: def _noop_edit_count(files, edits, out)
pub fn noop_edit_count(files: &V, edits: &[Edit], out: &V) -> usize {
    if matches!(out,V::Object(items) if items.len()==noop_file_count(files,out)) {
        return edits.len();
    }
    edits
        .iter()
        .filter(|edit| normalize_edit_text(&edit.search) == normalize_edit_text(&edit.replace))
        .count()
}

// fleet_repo_patch.py: def _match_line_endings(original, new)
pub fn match_line_endings(original: &V, new: &V) -> V {
    match (original.as_pystr(), new.as_pystr()) {
        (Some(a), Some(b)) if a.contains("\r\n") && !b.contains("\r") => {
            V::String(PyStr::join(&b.split('\n').collect::<Vec<_>>(), "\r\n"))
        }
        _ => new.clone(),
    }
}
const NO_TOOLS: &str = r#"You have no tools. You cannot run commands, browse, or open other files. The current contents of each file are included in the user message under its ### <path> heading (as excerpts for large files)."#;
const EDIT_GUIDANCE: &str = r#"Always return at least one SEARCH/REPLACE block. Do the parts of the task the shown text supports and skip parts that need outside information.
To ADD new text, SEARCH one or two existing lines next to where the text belongs and REPLACE them with those same lines plus the new lines."#;
const RESPOND_ONLY: &str = r#"Respond only with SEARCH/REPLACE blocks, no explanation."#;
const FORMAT_BLOCK: &str = r#"Format, repeated once per edit, for one or several files (angle brackets mark placeholders):

<path/from/allowlist>
<<<<<<< SEARCH
<exact existing lines copied from that file>
=======
<those lines with your change applied>
>>>>>>> REPLACE

Respond only with SEARCH/REPLACE blocks, no explanation."#;
const NEVER_EXAMPLE: &str = r#"Never output the example itself. Use only the allowed paths and lines copied from the files shown."#;
const SYSTEM_PROMPT: &str = r#"You edit files by returning SEARCH/REPLACE blocks.

You have no tools. You cannot run commands, browse, or open other files. The current contents of each file are included in the user message under its ### <path> heading (as excerpts for large files).

Always return at least one SEARCH/REPLACE block. Do the parts of the task the shown text supports and skip parts that need outside information.
To ADD new text, SEARCH one or two existing lines next to where the text belongs and REPLACE them with those same lines plus the new lines.

Format, repeated once per edit, for one or several files (angle brackets mark placeholders):

<path/from/allowlist>
<<<<<<< SEARCH
<exact existing lines copied from that file>
=======
<those lines with your change applied>
>>>>>>> REPLACE

Respond only with SEARCH/REPLACE blocks, no explanation.

Rules:
- Make the smallest edits that complete the task. Never rewrite a whole file.
- Copy every SEARCH line exactly from the file, keeping the same whitespace.
- Keep each SEARCH short but unique: a few lines that appear once in the file.
- Put the file path on its own line directly above <<<<<<< SEARCH.
- To insert text, SEARCH <one existing line near the spot> and REPLACE it with <that same line>
  followed by <the new lines>.
- To create a missing file, leave SEARCH empty and put the new content in REPLACE.
- The REPLACE text must differ from the SEARCH text.
- Output only the blocks. No commentary, no JSON, no whole-file rewrites.
- Never output the example itself. Use only the allowed paths and lines copied from the files shown."#;
const EXCERPT_STOPWORDS: &str = r#"about against all also and any are but check class correct could doc docs docs-only each edit edits exactly file files finding first for from have into its just made make match must not one only pass per same should stale task than that the their then there they this two use used via what when where which while will with would"#;

// fleet_repo_patch.py: def _retry_note(reason, paths, noop_searches=())
pub fn retry_note(reason: &str, paths: &[PyStr], noop: &[PyStr]) -> PyStr {
    let note = match reason {
        "NOOP_EDITS" => {
            let quotes = noop.iter().take(3).map(|s| take(s, 600)).collect::<Vec<_>>();
            let quoted = PyStr::join(&quotes, "\n---\n");
            PyStr::from("Your previous reply changed nothing: its REPLACE text was identical to this SEARCH text:\n") + &quoted + "\nThe REPLACE must differ from that SEARCH. If the shown text needs no change for one part of the task, edit another part it supports."
        }
        "EXAMPLE_COPY" => "Your previous reply copied the format example instead of editing the files. Never output the example itself.".into(),
        "OFF_ALLOWLIST" => "Your previous reply edited paths that are not allowed.".into(),
        "AMBIGUOUS_DIVIDER" => "Use a narrower SEARCH that excludes the line of equals signs.".into(),
        "DIVIDER_LIMIT" => "Split the replacement into smaller edits with fewer lines of equals signs per edit.".into(),
        _ => "Your previous reply contained no SEARCH/REPLACE blocks.".into()
    };
    let paths = PyStr::join(paths, ", ");
    note + " The file contents are in the message above. Make the best minimal edit for the task now. To add text, SEARCH an existing line near where it belongs and REPLACE it with that line plus the new text. The REPLACE text must differ from the SEARCH text. Allowed paths: " + &paths + ". " + RESPOND_ONLY
}

// fleet_repo_patch.py: def _misdirected(edits, allowlist)
fn placeholder(value: &PyStr) -> bool {
    fs_text(value, Some(char::REPLACEMENT_CHARACTER))
        .split('<')
        .skip(1)
        .any(|s| {
            s.split_once('>').is_some_and(|(body, _)| {
                let body: String = body.chars().map(edit_fold).collect();
                !body.contains('\n')
                    && ["path", "lines", "exact", "change", "allowlist"]
                        .iter()
                        .any(|word| body.contains(word))
            })
        })
}

// fleet_repo_patch.py: def _misdirected(edits, allowlist)
pub fn misdirected(edits: &[Edit], allowlist: &[PyStr]) -> Option<&'static str> {
    if edits.is_empty() || edits.iter().any(|edit| allowlist.contains(&edit.path)) {
        return None;
    }
    let copied = edits.iter().any(|edit| {
        let lower = edit.path.to_lowercase();
        [
            "path/to/file.md",
            "greeting.txt",
            "notes.md",
            "path/from/allowlist",
        ]
        .iter()
        .any(|sample| lower == *sample)
            || placeholder(&edit.path)
            || placeholder(&edit.search)
            || placeholder(&edit.replace)
    });
    Some(if copied {
        "EXAMPLE_COPY"
    } else {
        "OFF_ALLOWLIST"
    })
}

// fleet_repo_patch.py: def _task_keywords(task)
pub fn task_keywords(task: &PyStr) -> BTreeSet<String> {
    let mut words = BTreeSet::new();
    let stop: BTreeSet<_> = EXCERPT_STOPWORDS.split_whitespace().collect();
    let keep = |word: &str| word.len() >= 3 && !stop.contains(word);
    for token in fs_text(task, Some(char::REPLACEMENT_CHARACTER))
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && !"_./-".contains(c))
    {
        let token = token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        if !keep(token) {
            continue;
        }
        let basename = token.rsplit('/').next().expect("basename");
        let stem = basename.rsplit_once('.').map_or(basename, |(stem, _)| stem);
        for word in [token, basename, stem] {
            if keep(word) {
                words.insert(word.to_owned());
            }
        }
    }
    for word in words.clone() {
        let mut base = word.as_str();
        if word.len() >= 5 && word.bytes().all(|b| b.is_ascii_alphabetic()) {
            if let Some(stem) = word.strip_suffix('s') {
                base = stem;
                if keep(base) {
                    words.insert(base.to_owned());
                }
            } else {
                let plural = format!("{word}s");
                if keep(&plural) {
                    words.insert(plural);
                }
            }
        }
        let alternate = match base {
            "licence" => "license",
            "license" => "licence",
            "colour" => "color",
            "color" => "colour",
            "behaviour" => "behavior",
            "behavior" => "behaviour",
            _ => continue,
        };
        words.insert(alternate.to_owned());
        words.insert(format!("{alternate}s"));
    }
    words
}

pub type Window = (usize, usize);

// fleet_repo_patch.py: def _merge_ranges(ranges)
pub fn merge_ranges(mut ranges: Vec<Window>) -> Vec<Window> {
    ranges.sort_unstable();
    let mut merged: Vec<Window> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged
            .last_mut()
            .filter(|last| start <= last.1.saturating_add(1))
        {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

// fleet_repo_patch.py: def _window_text(lines, window)
fn window_text(lines: &[PyStr], (start, end): Window) -> PyStr {
    PyStr::join(&lines[start - 1..end], "\n")
}

// fleet_repo_patch.py: def _window_cost(lines, window, prefix=None)
fn window_cost(prefix: &[usize], (start, end): Window) -> usize {
    prefix[end] - prefix[start - 1] + format!("[lines {start}-{end}]").len() + 1
}

// fleet_repo_patch.py: def _windows_cost(lines, windows, prefix=None)
fn windows_cost(prefix: &[usize], windows: &[Window]) -> usize {
    windows.iter().map(|w| window_cost(prefix, *w)).sum()
}

// fleet_repo_patch.py: def _line_index(lines)
pub fn line_index(lines: &[PyStr]) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
    let mut prefix = vec![0];
    let mut levels = vec![0];
    let mut above = vec![0];
    let mut nearest = 0;
    for (i, line) in lines.iter().enumerate() {
        prefix.push(prefix[i] + line.len() + 1);
        above.push(nearest);
        let mut points = line.codepoints().peekable();
        let mut leading = 0;
        while points.next_if_eq(&u32::from(' ')).is_some() {
            leading += 1;
        }
        let mut level = 0;
        while points.next_if_eq(&u32::from('#')).is_some() {
            level += 1;
        }
        if leading <= 3
            && (1..=6).contains(&level)
            && points
                .next()
                .is_none_or(|c| char::from_u32(c).is_some_and(isspace))
        {
            nearest = i + 1;
            levels.push(level);
        } else {
            levels.push(0);
        }
    }
    (prefix, levels, above)
}

// fleet_repo_patch.py: def _keyword_scores(lines, task)
pub fn keyword_scores(lines: &[PyStr], task: &PyStr) -> Vec<f64> {
    let mut scores = vec![0.0; lines.len() + 1];
    let lowered: Vec<_> = lines
        .iter()
        .map(|l| fs_text(l, Some(char::REPLACEMENT_CHARACTER)).to_lowercase())
        .collect();
    for word in task_keywords(task) {
        let mut hits = Vec::new();
        for (i, line) in lowered.iter().enumerate() {
            let mut start = 0;
            while let Some(offset) = line[start..].find(&word) {
                let at = start + offset;
                if !(at > 0 && line.as_bytes()[at - 1].is_ascii_alphanumeric()
                    || line
                        .as_bytes()
                        .get(at + word.len())
                        .is_some_and(u8::is_ascii_alphanumeric))
                {
                    hits.push(i + 1);
                    break;
                }
                start = at + 1;
            }
        }
        for &n in &hits {
            scores[n] += 1.0 / hits.len() as f64;
        }
    }
    scores
}

// fleet_repo_patch.py: def _section(levels, number, count)
fn section(levels: &[usize], number: usize, count: usize) -> Window {
    let end = (number + 39).min(count);
    let next = (number + 1..=end).find(|&i| levels[i] > 0 && levels[i] <= levels[number]);
    (number, next.map_or(end, |i| i - 1))
}

const BUDGET: usize = 16000;

// fleet_repo_patch.py: def _select_windows(content, task)
pub fn select_windows(content: &PyStr, task: &PyStr) -> Vec<Window> {
    let lines = content.splitlines();
    let count = lines.len();
    if count == 0 {
        return vec![];
    }
    let (prefix, levels, above) = line_index(&lines);
    let scores = keyword_scores(&lines, task);
    let mut windows = vec![(1, count.min(10))];
    let add = |windows: &mut Vec<Window>, candidate: Window, force: bool| {
        let mut merged = windows.clone();
        merged.push(candidate);
        let merged = merge_ranges(merged);
        if force || windows_cost(&prefix, &merged) <= BUDGET {
            *windows = merged;
        }
    };
    let mut ranked: Vec<_> = (1..=count).filter(|&i| scores[i] > 0.0).collect();
    let weight = |i: usize| scores[i] * if levels[i] > 0 { 2.0 } else { 1.0 };
    ranked.sort_by(|&a, &b| weight(b).total_cmp(&weight(a)));
    if ranked.is_empty() {
        while windows[0].1 < count {
            let end = windows[0].1;
            add(&mut windows, (1, end + 1), false);
            if windows[0].1 == end {
                break;
            }
        }
    }
    for n in ranked {
        if levels[n] > 0 {
            add(&mut windows, section(&levels, n, count), false);
        }
        if prefix[n] - prefix[n - 1] - 1 > BUDGET {
            add(&mut windows, (n, n), true);
        } else {
            add(
                &mut windows,
                (n.saturating_sub(4).max(1), (n + 4).min(count)),
                false,
            );
        }
        if above[n] > 0 {
            add(&mut windows, (above[n], above[n]), false);
        }
    }
    windows
}

// fleet_repo_patch.py: def _fence_for(text)
pub fn fence_for(value: &PyStr) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in value.codepoints() {
        run = if c == u32::from('`') { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    "`".repeat((longest + 1).max(3))
}

// fleet_repo_patch.py: def _file_excerpt(content, task)
pub fn file_excerpt(content: &PyStr, task: &PyStr) -> Option<(Vec<PyStr>, Vec<Window>)> {
    (content.len() > BUDGET).then(|| (content.splitlines(), select_windows(content, task)))
}

// fleet_repo_patch.py: def _estimate_max_tokens(task, visible_file_chars)
pub fn estimate_max_tokens(task: &PyStr, visible_file_chars: usize) -> usize {
    (512 + task.len() / 4 + visible_file_chars / 6).clamp(1024, pilot::MAX_MAX_TOKENS)
}

pub struct Prompt {
    pub user: PyStr,
    pub excerpts: V,
    pub file_chars: V,
    pub visible: usize,
}

// fleet_repo_patch.py: def _user_prompt(files, task, allowlist, analysis, excerpts=None, *, file_chars=None)
pub fn user_prompt(
    files: &V,
    task: &PyStr,
    allowlist: &[PyStr],
    analysis: Option<&PyStr>,
) -> Prompt {
    let V::Object(items) = files else {
        panic!("files must be an object")
    };
    let allowed = if allowlist.is_empty() {
        PyStr::join(
            &items.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>(),
            ", ",
        )
    } else {
        PyStr::join(allowlist, ", ")
    };
    let mut parts = vec![
        NO_TOOLS.into(),
        EDIT_GUIDANCE.into(),
        FORMAT_BLOCK.into(),
        PyStr::from("Allowed paths: ") + &allowed,
    ];
    let mut excerpts = V::Object(vec![]);
    let mut file_chars = V::Object(vec![]);
    let mut visible = 0;
    for (path, content) in items {
        let mut count = 0;
        if let V::String(body) = content {
            if let Some((lines, windows)) = file_excerpt(body, task) {
                let mut blocks = vec![
                    PyStr::from("### ")
                        + path
                        + format!(
                            " (excerpt of {} lines; copy SEARCH lines exactly from these excerpts)",
                            lines.len()
                        )
                        .as_str(),
                ];
                let mut ranges = vec![];
                for (start, end) in windows {
                    ranges.push(V::Array(vec![number(start), number(end)]));
                    let value = window_text(&lines, (start, end));
                    count += value.len();
                    let fence = fence_for(&value);
                    blocks.push(
                        PyStr::from(format!("[lines {start}-{end}]\n{fence}\n"))
                            + &value
                            + "\n"
                            + fence.as_str(),
                    );
                }
                excerpts.set(path, V::Array(ranges));
                parts.push(PyStr::join(&blocks, "\n\n"));
            } else {
                let fence = fence_for(body);
                let nl = if body.ends_with("\n") { "" } else { "\n" };
                parts.push(
                    PyStr::from("### ")
                        + path
                        + "\n"
                        + fence.as_str()
                        + "\n"
                        + body
                        + nl
                        + fence.as_str(),
                );
                count = body.len();
            }
        }
        file_chars.set(path, number(count));
        visible += count;
    }
    let missing = allowlist
        .iter()
        .filter(|p| !files.contains_key(*p))
        .map(|p| PyStr::from("- ") + p)
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        parts.push(
            PyStr::from("### Paths that do not exist yet (create them with an empty SEARCH)\n")
                + &PyStr::join(&missing, "\n"),
        );
    }
    parts.push(PyStr::from("### Task\n") + task);
    if let Some(plan) = analysis.filter(|s| !s.is_empty()) {
        parts.push(PyStr::from("Jev pre-plan (advisory):\n") + &bound_plan(plan));
    }
    parts.push(PyStr::from("Allowed paths: ") + &allowed + ". " + NEVER_EXAMPLE);
    parts.push(FORMAT_BLOCK.into());
    Prompt {
        user: PyStr::join(&parts, "\n\n"),
        excerpts,
        file_chars,
        visible,
    }
}

pub struct PatchRequest<'a> {
    pub files: &'a [(PyStr, Vec<u8>)],
    pub task: &'a PyStr,
    pub workdir: &'a Path,
    pub analysis: Option<&'a PyStr>,
    pub allowlist: &'a [PyStr],
}

#[derive(Default)]
pub struct Diagnostics {
    pub last: Option<V>,
    pub last_output_excerpt: Option<PyStr>,
}

#[derive(Debug)]
pub enum PatchError {
    Refused(&'static str),
    Exception,
    Python(FleetError),
}

pub type FileChanges = Vec<(PyStr, V)>;
pub type Patcher<'a> =
    dyn FnMut(PatchRequest<'_>, &mut Diagnostics) -> Result<FileChanges, PatchError> + 'a;

pub enum ChatError {
    Http(usize),
    Timeout,
    Transport,
    Protocol,
}
pub type Opener<'a> = dyn FnMut(&str, &[u8], Instant) -> Result<Vec<u8>, ChatError> + 'a;

pub struct Chat<'a> {
    pub endpoint: &'a str,
    pub model: &'a str,
    pub timeout: usize,
    pub max_tokens: Option<isize>,
    pub disable_thinking: bool,
    pub opener: &'a mut Opener<'a>,
}

// fleet_repo_patch.py: def _chat_reply(opener, endpoint, prompt, timeout, last)
fn chat_reply(
    chat: &mut Chat<'_>,
    prompt: &V,
    last: &mut V,
    deadline: Instant,
) -> Result<(PyStr, V), PatchError> {
    let body = json::dumps(
        prompt,
        json::Dumps {
            separators: json::DEFAULT,
            indent: None,
            sort_keys: false,
        },
    );
    let response = if Instant::now() >= deadline {
        Err(ChatError::Timeout)
    } else {
        (chat.opener)(chat.endpoint, body.as_bytes(), deadline).and_then(|raw| {
            if Instant::now() >= deadline {
                Err(ChatError::Timeout)
            } else {
                Ok(raw)
            }
        })
    };
    let raw = match response {
        Ok(raw) => raw,
        Err(error) => {
            match error {
                ChatError::Http(status) => last.set("httpStatus", number(status)),
                ChatError::Timeout => last.set("timeout", V::Bool(true)),
                ChatError::Transport => {}
                ChatError::Protocol => return Err(PatchError::Refused("PATCH_FAILED")),
            }
            last.set("error", V::string("HTTP_ERROR"));
            return Err(PatchError::Refused("PATCH_OUTPUT_INVALID"));
        }
    };
    let mut bad_envelope = || {
        last.set("error", V::string("BAD_ENVELOPE"));
        PatchError::Refused("PATCH_OUTPUT_INVALID")
    };
    if raw.len() > 1024 * 1024 {
        return Err(bad_envelope());
    }
    let text = std::str::from_utf8(&raw).map_err(|_| bad_envelope())?;
    let envelope = match json::decode_with_message(text, json::LOADS, false) {
        Ok(value) => value,
        Err((code @ "RECURSIONERROR", message)) => {
            return Err(PatchError::Python(FleetError { code, message }));
        }
        Err(_) => return Err(bad_envelope()),
    };
    let decode = || {
        let V::Array(choices) = envelope.get("choices")? else {
            return None;
        };
        let choice = choices.first()?;
        let content = choice.get("message")?.get("content")?.as_pystr()?;
        let finish = field(choice, "finish_reason")
            .as_pystr()
            .map_or(V::Null, V::string);
        Some((content.to_owned(), finish))
    };
    decode().ok_or_else(bad_envelope)
}

// fleet_repo_patch.py: def attempt(messages)
fn attempt(
    files: &V,
    allowlist: &[PyStr],
    content: &V,
    last: &mut V,
    noop: &mut Vec<PyStr>,
) -> Result<V, ReplyError> {
    if let Some(V::Object(items)) = &legacy_json_files(content)? {
        let mut out = V::Object(vec![]);
        for (path, value) in items {
            out.set(
                path,
                match_line_endings(files.get(path).unwrap_or(const { &V::Null }), value),
            );
        }
        last.set("format", V::string("json-files"));
        last.set("edits", number(items.len()));
        last.set("noopEdits", number(noop_file_count(files, &out)));
        return Ok(out);
    }
    last.set("format", V::string("search-replace"));
    let edits = parse_edits(content, allowlist)?;
    if let Some(reason) = misdirected(&edits, allowlist) {
        return Err(EditRefused {
            code: "ALLOWLIST_VIOLATION",
            reason: Some(reason),
        }
        .into());
    }
    let out = apply_edits_detailed(files, &edits, allowlist)?;
    let count = noop_edit_count(files, &edits, &out);
    for Edit {
        search, replace, ..
    } in &edits
    {
        if normalize_edit_text(search) == normalize_edit_text(replace) {
            noop.push(search.clone());
        }
    }
    if noop.is_empty() && count != 0 {
        noop.extend(edits.iter().map(|edit| edit.search.clone()));
    }
    last.set("edits", number(edits.len()));
    last.set("noopEdits", number(count));
    Ok(out)
}

// fleet_repo_patch.py: def ask(messages)
fn ask(
    chat: &mut Chat<'_>,
    messages: &[V],
    tokens: usize,
    last: &mut V,
    deadline: Instant,
) -> Result<(PyStr, V), PatchError> {
    let mut prompt = V::object(vec![
        ("model", V::string(chat.model)),
        ("temperature", number(0)),
        ("max_tokens", number(tokens)),
        ("messages", V::Array(messages.to_vec())),
    ]);
    if chat.disable_thinking {
        prompt.set(
            "chat_template_kwargs",
            V::object(vec![("enable_thinking", V::Bool(false))]),
        );
        prompt.set("reasoning_format", V::string("none"));
        prompt.set("reasoning_effort", V::string("none"));
    }
    chat_reply(chat, &prompt, last, deadline)
}

// fleet_repo_patch.py: def chat_patcher(model_endpoint, model, timeout, *, max_tokens=None, disable_thinking=False)
pub fn chat_patcher<'a>(
    mut chat: Chat<'a>,
) -> Result<
    impl FnMut(PatchRequest<'_>, &mut Diagnostics) -> Result<FileChanges, PatchError> + 'a,
    FleetError,
> {
    pilot::endpoint(chat.endpoint)?;
    Ok(
        move |request: PatchRequest<'_>, diagnostics: &mut Diagnostics| {
            patch_chat(&mut chat, request, diagnostics)
        },
    )
}

// fleet_repo_patch.py: def patcher(files, task, workdir, *, analysis=None, allowlist=None)
fn patch_chat(
    chat: &mut Chat<'_>,
    request: PatchRequest<'_>,
    diagnostics: &mut Diagnostics,
) -> Result<FileChanges, PatchError> {
    let files = V::Object(
        request
            .files
            .iter()
            .map(|(path, data)| (path.clone(), V::String(fsdecode(OsStr::from_bytes(data)))))
            .collect(),
    );
    let prompt = user_prompt(&files, request.task, request.allowlist, request.analysis);
    let tokens = chat.max_tokens.map_or_else(
        || estimate_max_tokens(request.task, prompt.visible),
        |n| {
            n.clamp(
                pilot::MIN_MAX_TOKENS as isize,
                pilot::MAX_MAX_TOKENS as isize,
            ) as usize
        },
    );
    let last = diagnostics.last.insert(V::object(vec![
        ("format", V::Null),
        ("edits", number(0)),
        ("noopEdits", number(0)),
        ("maxTokens", number(tokens)),
        ("finishReason", V::Null),
        ("error", V::Null),
        ("outputChars", number(0)),
        ("outputExcerpt", V::Null),
        ("retries", number(0)),
        (
            "promptChars",
            number(SYSTEM_PROMPT.chars().count() + prompt.user.len()),
        ),
        ("fileChars", prompt.file_chars),
    ]));
    diagnostics.last_output_excerpt = None;
    if prompt.excerpts.truthy() {
        last.set("excerpts", prompt.excerpts);
    }
    let message = |role: &str, content: &PyStr| {
        V::object(vec![
            ("role", V::string(role)),
            ("content", V::string(content)),
        ])
    };
    let mut messages = vec![
        message("system", &SYSTEM_PROMPT.into()),
        message("user", &prompt.user),
    ];
    let deadline = Instant::now() + Duration::from_secs(chat.timeout as u64);
    for retry in [false, true] {
        let (content, finish) = ask(chat, &messages, tokens, last, deadline)?;
        let excerpt = pilot::sanitize_text(&content, 2048);
        diagnostics.last_output_excerpt = excerpt.clone();
        let chars = number(content.len());
        last.set("finishReason", finish.clone());
        last.set("outputChars", chars.clone());
        last.set("outputExcerpt", V::Null);
        last.set("noopEdits", number(0));
        let mut noop = vec![];
        let result = match attempt(
            &files,
            request.allowlist,
            &V::String(content),
            last,
            &mut noop,
        ) {
            Ok(out) => Ok(out),
            Err(ReplyError::Refused(error)) => Err(error),
            Err(ReplyError::Exception(error)) => return Err(PatchError::Python(error)),
        };
        let excerpt = excerpt.map_or(V::Null, V::String);
        let waste = match &result {
            Err(error) => {
                let error = error.reported();
                last.set("error", error.reason.map_or(V::Null, V::string));
                last.set("outputExcerpt", excerpt.clone());
                error.reason.filter(|r| {
                    matches!(
                        *r,
                        "NO_EDITS" | "EXAMPLE_COPY" | "OFF_ALLOWLIST" | "AMBIGUOUS_DIVIDER"
                    )
                })
            }
            Ok(_) => {
                last.set("error", V::Null);
                (field(last, "edits").truthy() && field(last, "edits") == field(last, "noopEdits"))
                    .then_some("NOOP_EDITS")
            }
        };
        if let Some(waste) =
            waste.filter(|_| !retry && matches!(text(&finish), Some("length" | "stop")))
        {
            last.set("retries", number(1));
            last.set(
                "firstAttempt",
                V::object(vec![
                    ("error", V::string(waste)),
                    ("finishReason", finish),
                    ("outputChars", chars),
                    ("outputExcerpt", excerpt),
                ]),
            );
            let mut paths = request.allowlist.to_vec();
            if paths.is_empty() {
                paths.extend(request.files.iter().map(|(p, _)| p.clone()));
            }
            let retry_reason = result
                .as_ref()
                .err()
                .and_then(|e| e.reason)
                .unwrap_or(waste);
            messages.push(message("user", &retry_note(retry_reason, &paths, &noop)));
            continue;
        }
        let V::Object(items) = &mut result.map_err(|e| PatchError::Refused(e.code))? else {
            return Err(PatchError::Refused("PATCH_OUTPUT_INVALID"));
        };
        return Ok(std::mem::take(items));
    }
    unreachable!()
}

const GIT_FLAGS: [&str; 10] = [
    "-c",
    "gc.auto=0",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.untrackedCache=false",
    "-c",
    "maintenance.auto=false",
    "-c",
    "credential.helper=",
];

// fleet_repo_patch.py: def _env(tmp, name=os.name, environ=os.environ)
pub fn env(tmp: &Path, windows: bool, environ: &[(String, PyStr)]) -> Vec<(String, PyStr)> {
    let home = fsdecode(tmp.join("home").as_os_str());
    let get = |name: &str| {
        environ
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    let mut pairs = vec![
        ("PATH", get("PATH").unwrap_or_default()),
        ("HOME", home.clone()),
        ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ("GIT_CONFIG_GLOBAL", "/dev/null".into()),
        ("GIT_TERMINAL_PROMPT", "0".into()),
        ("GIT_OPTIONAL_LOCKS", "0".into()),
    ];
    if windows {
        let root = get("SYSTEMROOT")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| r"C:\Windows".into());
        let windir = get("WINDIR")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| root.clone());
        pairs.extend([
            ("SYSTEMROOT", root),
            ("WINDIR", windir),
            ("TEMP", home.clone()),
            ("TMP", home.clone()),
            ("USERPROFILE", home),
        ]);
        for key in ["COMSPEC", "PATHEXT"] {
            if let Some(v) = get(key) {
                pairs.push((key, v));
            }
        }
    } else {
        let path = std::env::var_os("PATH")
            .as_deref()
            .map(fsdecode)
            .unwrap_or_else(|| free_pool_lane::CS_PATH.into());
        let askpass = free_pool_lane::which_text("false", &path).unwrap_or_else(|| "false".into());
        pairs.push(("GIT_ASKPASS", askpass));
    }
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

// fleet_repo_patch.py: def _env(tmp, name=os.name, environ=os.environ)
fn git_env(tmp: &Path) -> Vec<(String, PyStr)> {
    let path = std::env::var_os("PATH")
        .as_deref()
        .map(fsdecode)
        .unwrap_or_default();
    env(tmp, false, &[("PATH".into(), path)])
}

pub struct GitRequest<'a> {
    pub argv: Vec<PyStr>,
    pub cwd: &'a Path,
    pub environment: Vec<(String, PyStr)>,
    pub timeout: usize,
}

pub enum GitError {
    Exit(Vec<u8>),
    Timeout(Vec<u8>),
    Io,
}
pub type Git<'a> = dyn FnMut(GitRequest<'_>) -> Result<Vec<u8>, GitError> + 'a;

pub struct Execution<'a> {
    pub git: &'a mut Git<'a>,
    pub tmp_root: &'a Path,
    pub allow_local_source: bool,
    pub jev_pre: Option<&'a mut Analyzer<'a>>,
    pub jev_post: Option<&'a mut Analyzer<'a>>,
}

#[derive(Debug)]
// fleet_repo_patch.py: class _DiffRefused(Refused), def __init__(self, code, diff_bytes, changed_lines, excerpt)
pub struct DiffRefused {
    pub code: &'static str,
    pub diff_bytes: usize,
    pub changed_lines: usize,
    pub excerpt: Option<PyStr>,
}

impl DiffRefused {
    pub const WIRE_CODE: &'static str = "_DIFFREFUSED";
}

#[derive(Debug)]
enum Failure {
    Raised(FleetError),
    Refused(&'static str),
    Git(&'static str, Vec<u8>),
    Io,
    Diff(DiffRefused),
}

impl From<io::Error> for Failure {
    // fleet_repo_patch.py: def run(spec, patcher, *, allow_local_source=False, tmp_root=None, jev_pre=None, jev_post=None)
    fn from(_: io::Error) -> Self {
        Self::Io
    }
}

impl From<(&'static str, String)> for Failure {
    // fleet_repo_patch.py: def run(spec, patcher, **kwargs)
    fn from((code, message): (&'static str, String)) -> Self {
        Self::Raised(FleetError { code, message })
    }
}

// fleet_repo_patch.py: def _git_out(args, cwd, tmp, timeout)
fn git_out(
    git: &mut Git<'_>,
    args: &[impl Clone + Into<PyStr>],
    cwd: &Path,
    tmp: &Path,
    timeout: usize,
) -> Result<Vec<u8>, Failure> {
    let argv = std::iter::once("git")
        .chain(GIT_FLAGS)
        .map(PyStr::from)
        .chain(args.iter().cloned().map(Into::into))
        .collect::<Vec<_>>();
    let checkout = argv.iter().any(|s| s == "checkout");
    git(GitRequest {
        argv,
        cwd,
        environment: git_env(tmp),
        timeout,
    })
    .map_err(|e| match e {
        GitError::Exit(stderr) => Failure::Git(
            if checkout {
                "COMMIT_NOT_FOUND"
            } else {
                "GIT_FAILED"
            },
            stderr,
        ),
        GitError::Timeout(stderr) => Failure::Git("GIT_TIMEOUT", stderr),
        GitError::Io => Failure::Io,
    })
}

// fleet_repo_patch.py: def _git(args, cwd, tmp, timeout)
fn git(
    git: &mut Git<'_>,
    args: &[impl Clone + Into<PyStr>],
    cwd: &Path,
    tmp: &Path,
    timeout: usize,
) -> Result<(), Failure> {
    git_out(git, args, cwd, tmp, timeout).map(drop)
}

struct Checkout(PathBuf);

impl Drop for Checkout {
    // fleet_repo_patch.py: def _rmtree(path)
    fn drop(&mut self) {
        rmtree(&self.0);
    }
}

// fleet_repo_patch.py: def _chmod_writable(path)
fn chmod_writable(path: &Path) -> bool {
    let Ok(st) = path.symlink_metadata() else {
        return false;
    };
    if st.is_symlink() {
        return false;
    }
    let mut mode = st.permissions().mode() | 0o200;
    if st.is_dir() {
        mode |= 0o500;
    }
    if fs::set_permissions(path, Permissions::from_mode(mode)).is_err() {
        drop(fs::set_permissions(path, Permissions::from_mode(0o200)));
    }
    st.is_dir()
}

// fleet_repo_patch.py: def _chmod_tree_writable(path)
fn chmod_tree_writable(path: &Path) {
    if !chmod_writable(path) {
        return;
    }
    if let Ok(entries) = path.read_dir() {
        for entry in entries.flatten() {
            chmod_tree_writable(&entry.path());
        }
    }
}

// fleet_repo_patch.py: def _clear_readonly_and_retry(func, path, _exc)
fn clear_readonly_and_retry(path: &Path) {
    if chmod_writable(path) {
        drop(fs::remove_dir(path));
    } else {
        drop(fs::remove_file(path));
    }
}

// fleet_repo_patch.py: def _rmtree(path)
fn rmtree(path: &Path) {
    for delay in [0, 50, 150, 400] {
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        if path.symlink_metadata().is_err() {
            return;
        }
        chmod_tree_writable(path);
        if fs::remove_dir_all(path).is_ok() {
            return;
        }
        clear_readonly_and_retry(path);
    }
    drop(fs::remove_dir_all(path));
}

// fleet_repo_patch.py: def _inside(root, path)
fn inside(root: &Path, path: &Path) -> bool {
    let Ok(root) = root.canonicalize() else {
        return false;
    };
    match path.canonicalize() {
        Ok(p) => p.starts_with(root),
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => path
            .parent()
            .and_then(|p| p.canonicalize().ok())
            .is_some_and(|p| p.starts_with(root)),
        _ => false,
    }
}

// fleet_repo_patch.py: def _safe_target(workdir, rel)
fn safe_target(workdir: &Path, rel: &PyStr) -> Result<PathBuf, Failure> {
    if !relative(rel) {
        return Err(Failure::Refused("PATH_ESCAPE"));
    }
    let mut path = workdir.to_owned();
    let mut parts = rel
        .split('/')
        .filter(|part| !part.is_empty() && part != ".")
        .peekable();
    while let Some(part) = parts.next() {
        path.push(fsencode_with_message(&part)?);
        let exists = posix_path::path_metadata(&path)?.is_some();
        if path.is_symlink() {
            return Err(Failure::Refused("PATH_ESCAPE"));
        }
        if parts.peek().is_some() {
            if !exists {
                if let Err(e) = fs::create_dir(&path) {
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        return Err(e.into());
                    }
                }
            }
            if path.is_symlink() || !path.is_dir() {
                return Err(Failure::Refused("PATH_ESCAPE"));
            }
        }
    }
    if !inside(workdir, &path) {
        return Err(Failure::Refused("PATH_ESCAPE"));
    }
    Ok(path)
}

// fleet_repo_patch.py: def _read_files(workdir, allowlist)
fn read_files(workdir: &Path, allowlist: &[PyStr]) -> Result<Vec<(PyStr, Vec<u8>)>, Failure> {
    let mut total = 0;
    let mut files = vec![];
    for rel in allowlist {
        let mut path = workdir.to_owned();
        let mut meta = None;
        for part in rel.split('/').filter(|p| !p.is_empty() && p != ".") {
            path.push(fsencode_with_message(&part)?);
            meta = match path.symlink_metadata() {
                Ok(st) if st.is_symlink() => return Err(Failure::Refused("PATH_ESCAPE")),
                Ok(st) => Some(st),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    meta = None;
                    break;
                }
                Err(error) => return Err(error.into()),
            };
        }
        let Some(st) = meta else {
            continue;
        };
        if !st.is_file() || st.len() > 65536 {
            return Err(Failure::Refused("FILE_REFUSED"));
        }
        if !inside(workdir, &path) {
            return Err(Failure::Refused("PATH_ESCAPE"));
        }
        total += st.len();
        if total > 262144 {
            return Err(Failure::Refused("FILE_REFUSED"));
        }
        files.push((rel.clone(), fs::read(&path)?));
    }
    Ok(files)
}

// fleet_repo_patch.py: def _apply(workdir, allowlist, out)
fn apply(workdir: &Path, allowlist: &[PyStr], out: &FileChanges) -> Result<(), Failure> {
    for (rel, content) in out {
        if !allowlist.contains(rel) {
            return Err(Failure::Refused("ALLOWLIST_VIOLATION"));
        }
        let body = match content {
            V::Null => None,
            V::String(text) => Some(text),
            _ => return Err(Failure::Refused("PATCH_OUTPUT_INVALID")),
        };
        let target = safe_target(workdir, rel)?;
        if let Some(body) = body {
            fs::write(target, fsencode_with_message(body)?.as_bytes())?;
        } else if target.exists() || target.is_symlink() {
            fs::remove_file(target)?;
        }
    }
    Ok(())
}

// fleet_repo_patch.py: def _clone(spec, tmp)
fn clone_repo(spec: &V, tmp: &Path, runner: &mut Git<'_>) -> Result<PathBuf, Failure> {
    let t = integer(field(spec, "timeout_seconds")).expect("timeout");
    let repo = field(spec, "repo").as_pystr().expect("repo");
    let commit = text(field(spec, "commit")).expect("commit");
    let workdir = tmp.join("repo");
    git(
        runner,
        &[
            "clone".into(),
            "--quiet".into(),
            "--no-checkout".into(),
            "--filter=blob:none".into(),
            repo.clone(),
            fsdecode(workdir.as_os_str()),
        ],
        tmp,
        tmp,
        t,
    )?;
    if workdir.is_symlink() || !inside(tmp, &workdir) {
        return Err(Failure::Refused("PATH_ESCAPE"));
    }
    git(
        runner,
        &[
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "--quiet",
            "--detach",
            commit,
        ],
        &workdir,
        tmp,
        t,
    )?;
    let actual = git_out(runner, &["rev-parse", "HEAD"], &workdir, tmp, t)?;
    let actual = crate::python_str::utf8_decode(&actual)
        .map_err(|message| ("UNICODEDECODEERROR", message))?;
    if !strip(&actual).eq_ignore_ascii_case(commit) {
        return Err(Failure::Refused("COMMIT_NOT_FOUND"));
    }
    for (name, value) in [
        ("gc.auto", "0"),
        ("core.fsmonitor", "false"),
        ("maintenance.auto", "false"),
        ("protocol.allow", "never"),
    ] {
        git(runner, &["config", name, value], &workdir, tmp, t)?;
    }
    git(
        runner,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            "no-push://disabled",
        ],
        &workdir,
        tmp,
        t,
    )?;
    let hooks = workdir.join(".git/hooks");
    if workdir.join(".git").is_symlink() || hooks.is_symlink() {
        return Err(Failure::Refused("PATH_ESCAPE"));
    }
    if !hooks.is_dir() {
        fs::create_dir(&hooks)?;
    }
    let pre_push = hooks.join("pre-push");
    if pre_push.is_symlink() {
        return Err(Failure::Refused("PATH_ESCAPE"));
    }
    fs::write(&pre_push, "#!/bin/sh\nexit 1\n")?;
    fs::set_permissions(&pre_push, Permissions::from_mode(0o755))?;
    git(
        runner,
        &[
            "config".into(),
            "core.hooksPath".into(),
            fsdecode(hooks.as_os_str()),
        ],
        &workdir,
        tmp,
        t,
    )?;
    Ok(workdir)
}

// fleet_repo_patch.py: def _changed_line_count(diff_text)
pub fn changed_line_count(diff: &PyStr) -> usize {
    let mut in_hunk = false;
    let mut count = 0;
    for line in diff.splitlines() {
        if line.starts_with("diff --git ") {
            in_hunk = false;
        } else if line.starts_with("@@") {
            in_hunk = true;
        } else if (line.starts_with("+") || line.starts_with("-"))
            && (in_hunk || !(line.starts_with("+++") || line.starts_with("---")))
        {
            count += 1;
        }
    }
    count
}

// fleet_repo_patch.py: def _diff_excerpt(diff_text)
fn diff_excerpt(diff: &PyStr) -> Option<PyStr> {
    pilot::sanitize_text(take(diff, 4096), 2048)
}

// fleet_repo_patch.py: def _parse_diff_limits(diff_text, max_changed_lines, diff_bytes=None)
pub fn parse_diff_limits(
    diff: &PyStr,
    max_changed_lines: Option<usize>,
    diff_bytes: Option<usize>,
) -> Result<(), DiffRefused> {
    if let Some(max) = max_changed_lines {
        let changed_lines = changed_line_count(diff);
        if changed_lines > max {
            return Err(DiffRefused {
                code: "DIFF_TOO_MANY_LINES",
                diff_bytes: diff_bytes.unwrap_or_else(|| {
                    diff.codepoints()
                        .map(|point| char::from_u32(point).map_or(1, char::len_utf8))
                        .sum()
                }),
                changed_lines,
                excerpt: diff_excerpt(diff),
            });
        }
    }
    Ok(())
}

// fleet_repo_patch.py: def _staged_diff(spec, workdir, tmp)
fn staged_diff(
    spec: &V,
    allowlist: &[PyStr],
    workdir: &Path,
    tmp: &Path,
    runner: &mut Git<'_>,
) -> Result<(V, Vec<u8>), Failure> {
    let t = integer(field(spec, "timeout_seconds")).expect("timeout");
    git(runner, &["add", "-A"], workdir, tmp, t)?;
    let changed = git_out(
        runner,
        &["diff", "--cached", "--name-only", "-z"],
        workdir,
        tmp,
        t,
    )?;
    let mut files = vec![];
    for path in changed.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let path = fsdecode(OsStr::from_bytes(path));
        if !allowlist.contains(&path) {
            return Err(Failure::Refused("ALLOWLIST_VIOLATION"));
        };
        files.push(V::string(path));
    }
    let diff = git_out(
        runner,
        &[
            "diff",
            "--cached",
            "--binary",
            "--no-color",
            "--no-ext-diff",
        ],
        workdir,
        tmp,
        t,
    )?;
    let decoded = fsdecode(OsStr::from_bytes(&diff));
    if diff.len() > integer(field(spec, "max_diff_bytes")).expect("max_diff_bytes") {
        return Err(Failure::Diff(DiffRefused {
            code: "DIFF_TOO_LARGE",
            diff_bytes: diff.len(),
            changed_lines: changed_line_count(&decoded),
            excerpt: diff_excerpt(&decoded),
        }));
    }
    parse_diff_limits(
        &decoded,
        integer(field(spec, "max_changed_lines")),
        Some(diff.len()),
    )
    .map_err(Failure::Diff)?;
    Ok((V::Array(files), diff))
}

// fleet_repo_patch.py: def _blocked(spec, code, analysis, stderr=None, patch=None)
fn git_stderr(stderr: &[u8]) -> Option<String> {
    let raw = String::from_utf8_lossy(stderr);
    let mut rest = raw.as_ref();
    let mut scrubbed = String::new();
    while let Some((before, after)) = rest.split_once("://") {
        scrubbed.push_str(before);
        scrubbed.push_str("://");
        let end = after
            .find(|c| isspace(c) || matches!(c, '/' | '?' | '#'))
            .unwrap_or(after.len());
        if let Some(at) = after[..end].rfind('@') {
            scrubbed.push_str("[redacted]@");
            rest = &after[at + 1..];
        } else {
            rest = after;
        }
    }
    scrubbed.push_str(rest);
    let mut cleaned = pilot::sanitize_text(scrubbed, 2048)?.into_string().ok()?;
    if cleaned.len() > 2048 {
        let mut at = 2048;
        while !cleaned.is_char_boundary(at) {
            at -= 1;
        }
        cleaned.truncate(at);
    }
    Some(cleaned)
}

// fleet_repo_patch.py: def _blocked(spec, code, analysis, stderr=None, patch=None)
fn blocked(
    spec: &V,
    failure: Failure,
    analysis: &V,
    diagnostics: Diagnostics,
) -> Result<V, FleetError> {
    let mut patch = diagnostics.last_patch().cloned();
    let mut stderr = None;
    let code = match failure {
        Failure::Raised(error) => return Err(error),
        Failure::Io => {
            patch = None;
            "IO_FAILED"
        }
        Failure::Git(code, raw) => {
            patch = None;
            stderr = git_stderr(&raw);
            code
        }
        Failure::Diff(diff) => {
            let details = patch.get_or_insert_with(|| V::Object(vec![]));
            details.set("error", V::string(diff.code));
            details.set("diffBytes", number(diff.diff_bytes));
            details.set("maxDiffBytes", field(spec, "max_diff_bytes").clone());
            details.set("changedLines", number(diff.changed_lines));
            details.set("diffExcerpt", diff.excerpt.map_or(V::Null, V::String));
            diff.code
        }
        Failure::Refused(code) => code,
    };
    let mut result = V::object(vec![
        ("outcome", V::string("BLOCKED")),
        ("code", V::string(code)),
        ("repo", field(spec, "repo").clone()),
        ("commit", field(spec, "commit").clone()),
        ("changedFiles", V::Array(vec![])),
        ("diff", V::string("")),
        ("diffSha256", V::string(hexdigest(&[]))),
        ("diffBytes", number(0)),
    ]);
    extend(&mut result, analysis);
    if let Some(stderr) = stderr {
        result.set("git_stderr", V::string(stderr));
    }
    if let Some(patch) = patch {
        result.set("patch", patch);
    }
    Ok(result)
}

// fleet_repo_patch.py: def _patch_field(patcher, *, no_change=False)
fn patch_field(diagnostics: &Diagnostics, no_change: bool) -> Option<V> {
    let mut patch = diagnostics.last_patch().filter(|v| v.truthy())?.clone();
    if no_change {
        patch.set(
            "outputExcerpt",
            diagnostics
                .last_output_excerpt
                .clone()
                .map_or(V::Null, V::String),
        );
    }
    Some(patch)
}

// fleet_repo_patch.py: def run(spec, patcher, *, allow_local_source=False, tmp_root=None, jev_pre=None, jev_post=None)
fn run_checkout(
    spec: &V,
    patcher: &mut Patcher<'_>,
    execution: &mut Execution<'_>,
    tmp: &Path,
    analysis: &mut V,
    diagnostics: &mut Diagnostics,
) -> Result<V, Failure> {
    fs::create_dir(tmp.join("home"))?;
    let workdir = clone_repo(spec, tmp, execution.git)?;
    let V::Array(paths) = field(spec, "allowlist") else {
        unreachable!()
    };
    let allowlist = paths
        .iter()
        .map(|v| v.as_pystr().expect("validated path").clone())
        .collect::<Vec<_>>();
    let files = read_files(&workdir, &allowlist)?;
    let task = field(spec, "task").as_pystr().expect("task");
    let enabled = field(spec, "jev_analysis").truthy();
    if enabled {
        let mut input = task.clone();
        for (path, content) in &files {
            let body = fsdecode(OsStr::from_bytes(content));
            input.push_str("\n\n--- ");
            input.append(&path.map_utf8(|s| s.replace("\r\n", "\n")));
            input.push_str(" ---\n");
            input.append(&body.map_utf8(|s| s.replace("\r\n", "\n")));
        }
        let bytes = fsencode_with_message(&input)?;
        let pre = analyze_encoded(
            execution.jev_pre.as_deref_mut(),
            &input,
            "pre",
            "plan",
            bytes.as_bytes(),
        );
        analysis.set("jevPre", pre);
    }
    let request = PatchRequest {
        files: &files,
        task,
        workdir: &workdir,
        analysis: field(field(analysis, "jevPre"), "plan").as_pystr(),
        allowlist: &allowlist,
    };
    let out = patcher(request, diagnostics).map_err(|error| match error {
        PatchError::Refused(code) => Failure::Refused(code),
        PatchError::Exception | PatchError::Python(_) => Failure::Refused("PATCH_FAILED"),
    })?;
    apply(&workdir, &allowlist, &out)?;
    let (changed, diff) = staged_diff(spec, &allowlist, &workdir, tmp, execution.git)?;
    let decoded = fsdecode(OsStr::from_bytes(&diff));
    if enabled {
        let post = analyze(
            execution.jev_post.as_deref_mut(),
            &decoded,
            "post",
            "verdict",
        );
        analysis.set("jevPost", post);
    }
    let (outcome, code) = if diff.is_empty() {
        ("FAILED", V::string("NO_CHANGE"))
    } else {
        ("COMPLETED", V::Null)
    };
    let mut result = V::object(vec![
        ("outcome", V::string(outcome)),
        ("code", code),
        ("repo", field(spec, "repo").clone()),
        ("commit", field(spec, "commit").clone()),
        ("changedFiles", changed),
        ("diff", V::String(decoded)),
        ("diffSha256", V::string(hexdigest(&diff))),
        ("diffBytes", number(diff.len())),
    ]);
    extend(&mut result, analysis);
    if let Some(patch) = patch_field(diagnostics, diff.is_empty()) {
        result.set("patch", patch);
    }
    Ok(result)
}

// fleet_repo_patch.py: def run(spec, patcher, *, allow_local_source=False, tmp_root=None, jev_pre=None, jev_post=None)
pub fn run(
    payload: &V,
    patcher: &mut Patcher<'_>,
    execution: &mut Execution<'_>,
) -> Result<V, FleetError> {
    let spec = validate_spec_detailed(payload, execution.allow_local_source)?;
    let enabled = field(&spec, "jev_analysis").truthy();
    let mut analysis = V::object(vec![
        ("jevPre", pending_analysis(enabled, "pre")),
        ("jevPost", pending_analysis(enabled, "post")),
    ]);
    let mut diagnostics = Diagnostics::default();
    let temp_error = |error: io::Error, path: Option<&Path>| FleetError {
        code: crate::fleet::io_error_code(error.kind()).unwrap_or("OSERROR"),
        message: match error.raw_os_error() {
            Some(_) => crate::mem_guard_common::os_error(
                &error,
                path.map(crate::mem_guard_common::filename),
                None,
            )
            .text(),
            None if error.kind() == io::ErrorKind::AlreadyExists => format!("[Errno 17] {error}"),
            None => error.to_string(),
        },
    };
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(execution.tmp_root)
        .map_err(|error| temp_error(error, Some(execution.tmp_root)))?;
    let tmp = urandom::mkdtemp_in("tmp", execution.tmp_root)
        .map_err(|(error, path)| temp_error(error, path.as_deref()))?;
    let tmp = Checkout(tmp);
    let path = tmp
        .0
        .canonicalize()
        .map_err(|error| temp_error(error, Some(&tmp.0)))?;
    match run_checkout(
        &spec,
        patcher,
        execution,
        &path,
        &mut analysis,
        &mut diagnostics,
    ) {
        Ok(result) => Ok(result),
        Err(failure) => blocked(&spec, failure, &analysis, diagnostics),
    }
}

// fleet_repo_patch.py: def execute_job(payload, *, model_endpoint, model, **kwargs)
fn run_id() -> io::Result<String> {
    let mut bytes = [0; 16];
    agiw_posix_sys::entropy::fill(&mut bytes)?;
    bytes[6] = (bytes[6] & 15) | 0x40;
    bytes[8] = (bytes[8] & 63) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

// fleet_repo_patch.py: def execute_job(payload, *, model_endpoint, model, **kwargs)
fn store_report(store: &Path, run_id: &str, data: &[u8]) -> Result<PathBuf, FleetError> {
    let (name, mut file) = urandom::temporary(store, "repo-patch-", 238_328, |name| {
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(name.with_extension("json"))
    })
    .map_err(|error| match error {
        urandom::TempError::Entropy(e) => job_error(e, None),
        urandom::TempError::Create(name, e) => job_error(e, Some(&name.with_extension("json"))),
        urandom::TempError::Exhausted => {
            job_error(io::ErrorKind::AlreadyExists.into(), Some(store))
        }
    })?;
    let temporary = name.with_extension("json");
    let final_path = store.join(format!("repo-patch-{run_id}.json"));
    let persist = || -> io::Result<()> {
        file.write_all(data)?;
        file.sync_all()?;
        file.set_permissions(Permissions::from_mode(0o600))?;
        drop(file);
        fs::rename(&temporary, &final_path)
    };
    if let Err(error) = persist() {
        drop(fs::remove_file(&temporary));
        return Err(job_error(error, None));
    }
    Ok(final_path)
}

pub enum PatchSource<'a> {
    Custom(&'a mut Patcher<'a>),
    Chat(Chat<'a>),
}

// fleet_repo_patch.py: def execute_job(payload, *, model_endpoint, model, **kwargs)
pub fn execute_job(
    payload: &V,
    source: PatchSource<'_>,
    execution: &mut Execution<'_>,
    report_store: &Path,
) -> Result<V, FleetError> {
    let result = match source {
        PatchSource::Custom(patcher) => run(payload, patcher, execution)?,
        PatchSource::Chat(mut chat) => {
            let spec = validate_spec_detailed(payload, execution.allow_local_source)?;
            if chat.timeout == 0 {
                chat.timeout = integer(field(&spec, "timeout_seconds")).expect("timeout");
            } else if chat.timeout > pilot::MAX_MODEL_TIMEOUT_S as usize {
                return Err(refusal("TIMEOUT_REFUSED"));
            }
            run(payload, &mut chat_patcher(chat)?, execution)?
        }
    };
    let id = run_id().map_err(|e| job_error(e, None))?;
    let store = pilot::create_store(report_store)?;
    let get = |key: &str| field(&result, key).clone();
    let mut report = V::object(vec![("runId", V::string(&id))]);
    for key in [
        "outcome",
        "code",
        "repo",
        "commit",
        "changedFiles",
        "diffSha256",
        "diff",
        "jevPre",
        "jevPost",
        "git_stderr",
        "patch",
    ] {
        if result.contains_key(key) {
            report.set(key, get(key));
        }
    }
    let data = json::dumps(&report, json::DUMPS_DEFAULT_SORTED) + "\n";
    let path = store_report(&store, &id, data.as_bytes())?;
    let summary = V::object(vec![
        ("outcome", get("outcome")),
        ("code", get("code")),
        ("reportStored", V::Bool(true)),
        ("runId", V::string(id)),
        ("storedReportSha256", V::string(hexdigest(data.as_bytes()))),
        ("jevPre", get("jevPre")),
        ("jevPost", get("jevPost")),
    ]);
    let mut reply = V::object(vec![
        ("report", summary),
        ("jevPre", get("jevPre")),
        ("jevPost", get("jevPost")),
        ("reportStored", V::Bool(true)),
        ("reportPath", V::string(fsdecode(path.as_os_str()))),
    ]);
    for key in ["git_stderr", "patch"] {
        if result.contains_key(key) {
            reply.set(key, get(key));
        }
    }
    reply.set(
        "artifact",
        V::object(vec![
            ("name", V::string("patch.diff")),
            ("mediaType", V::string("text/x-diff")),
            ("encoding", V::string("utf-8")),
            ("sha256", get("diffSha256")),
            ("bytes", get("diffBytes")),
            ("changedFiles", get("changedFiles")),
            ("content", get("diff")),
        ]),
    );
    Ok(reply)
}
