use crate::fleet_local_pilot as pilot;
use crate::fleet_state::{text, FleetError};
use crate::json::{self, Value as V};
use crate::python_str::{isspace, splitlines, strip, universal_newlines as lf};
use crate::sha256::hexdigest;
use crate::{free_pool_lane, posix_path, process, python_casefold, urandom, url_split};
use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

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
    value.get(key).unwrap_or(&V::Null)
}

// fleet_repo_patch.py: def _is_git_repo(path)
fn is_git_repo(path: &Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    let tmp = Checkout(urandom::mkdtemp("repo-check-"));
    let args = [
        "git",
        "-C",
        path.to_str().expect("repo path"),
        "rev-parse",
        "--git-dir",
    ]
    .map(String::from);
    matches!(
        process::run(&args, None, &git_env(&tmp.0), Duration::from_secs(30)),
        process::Outcome::Exited { code: Some(0), .. }
    )
}

// fleet_repo_patch.py: def _normalize_repo(repo, allow_local_source=False)
pub fn normalize_repo(repo: &V, allow_local_source: bool) -> Result<String, &'static str> {
    let refused = "REPO_REFUSED";
    let repo = text(repo).filter(|s| !s.is_empty()).ok_or(refused)?;
    if allow_local_source && Path::new(repo).is_absolute() {
        let path = Path::new(repo);
        if !is_git_repo(path) {
            return Err(refused);
        }
        return path
            .canonicalize()
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|_| refused);
    }
    let mut s = strip(repo);
    if let Some((before, after)) = s.strip_suffix(')').and_then(|r| r.rsplit_once('(')) {
        if !after.contains(')') && before.ends_with(isspace) {
            s = before.trim_end_matches(isspace);
        }
    }
    let s = s.strip_suffix(".git").unwrap_or(s);
    let url = if s.starts_with("github.com/") {
        format!("https://{s}")
    } else {
        s.to_owned()
    };
    let u = url_split::urlsplit(&url)?;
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
        return Err(refused);
    }
    Ok(format!("https://github.com/{}/{}", parts[0], parts[1]))
}

// fleet_repo_patch.py: def _validate_allowlist(items)
fn relative(path: &str) -> bool {
    !path.starts_with('/')
        && !path.split('/').any(|part| {
            part == ".." || python_casefold::casefold(part).trim_end_matches([' ', '.']) == ".git"
        })
}

// fleet_repo_patch.py: def _validate_allowlist(items)
pub fn validate_allowlist(items: &V) -> Result<Vec<String>, &'static str> {
    let refused = "ALLOWLIST_REFUSED";
    let V::Array(values) = items else {
        return Err(refused);
    };
    if !(1..=32).contains(&values.len()) {
        return Err(refused);
    }
    let mut out = Vec::new();
    for v in values {
        let item = text(v).ok_or(refused)?;
        if item.is_empty()
            || item.contains(['\0', '\\'])
            || item.starts_with('-')
            || !relative(item)
        {
            return Err(refused);
        }
        let path = posix_path::pure(item);
        if !out.contains(&path) {
            out.push(path);
        }
    }
    Ok(out)
}

// fleet_repo_patch.py: def validate_spec(payload, allow_local_source=False)
pub fn validate_spec_detailed(payload: &V, allow_local_source: bool) -> Result<V, FleetError> {
    validate_spec(payload, allow_local_source).map_err(refusal)
}

// fleet_repo_patch.py: def _ref(code)
pub fn refusal(message: &str) -> FleetError {
    if message == "VALUEERROR" {
        FleetError {
            code: "VALUEERROR",
            message: "Invalid IPv6 URL".to_owned(),
        }
    } else {
        FleetError {
            code: "REFUSED",
            message: message.to_owned(),
        }
    }
}

// fleet_repo_patch.py: def validate_spec(payload, allow_local_source=False)
pub(crate) fn validate_spec(payload: &V, allow_local_source: bool) -> Result<V, &'static str> {
    let repo = normalize_repo(field(payload, "repo"), allow_local_source)?;
    let commit = text(field(payload, "commit"))
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("COMMIT_REFUSED")?;
    let allow = validate_allowlist(
        payload
            .get("allowlist")
            .unwrap_or_else(|| field(payload, "bounded_scope")),
    )?;
    let task = text(field(payload, "task"))
        .filter(|s| (1..=8000).contains(&s.chars().count()))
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
    let jev = payload.get("jev_analysis").unwrap_or(&V::Bool(true));
    if !matches!(jev, V::Bool(_)) {
        return Err("JEV_ANALYSIS_REFUSED");
    }
    Ok(V::object(vec![
        ("repo", V::String(repo)),
        ("commit", V::String(commit.to_ascii_lowercase())),
        (
            "allowlist",
            V::Array(allow.into_iter().map(V::String).collect()),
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
        ("reason", V::String(reason)),
    ])
}

// fleet_repo_patch.py: def _bound_plan(plan)
pub fn bound_plan(plan: &str) -> String {
    let marker = "\n[truncated]";
    if plan.chars().count() > 4000 {
        plan.chars().take(4000 - marker.len()).collect::<String>() + marker
    } else {
        plan.to_owned()
    }
}

pub type Analyzer<'a, T = str> = dyn FnMut(&T) -> Result<V, &'static str> + 'a;

// fleet_repo_patch.py: def _analyze(analyzer, text, phase, field)
pub fn analyze(mut analyzer: Option<&mut Analyzer<'_>>, input: &str, phase: &str, key: &str) -> V {
    let enabled = analyzer.is_some();
    let mut invoke = |points: &[u32]| {
        let value: String = points
            .iter()
            .map(|&c| char::from_u32(c).expect("UTF-8"))
            .collect();
        analyzer.as_deref_mut().expect("analyzer")(&value)
    };
    analyze_bytes(enabled.then_some(&mut invoke), input.as_bytes(), phase, key)
}

// fleet_repo_patch.py: def _analyze(analyzer, text, phase, field)
fn analyze_bytes(
    analyzer: Option<&mut Analyzer<'_, [u32]>>,
    input: &[u8],
    phase: &str,
    key: &str,
) -> V {
    let mut points = Vec::with_capacity(input.len());
    for chunk in input.utf8_chunks() {
        points.extend(chunk.valid().chars().map(u32::from));
        points.extend(chunk.invalid().iter().map(|&b| 0xdc00 + u32::from(b)));
    }
    let size = points.len();
    let out = V::object(vec![
        ("truncated", V::Bool(size > 12000)),
        ("inputChars", number(size)),
        ("inputSha256", V::String(hexdigest(input))),
    ]);
    let unavailable = |code: &str, stage: &str| {
        let mut result = V::object(vec![
            ("status", V::string("unavailable")),
            ("stage", V::string(stage)),
            ("errorCode", V::string(code)),
        ]);
        extend(&mut result, &out);
        result
    };
    let Some(analyzer) = analyzer else {
        return unavailable("JEV_UNAVAILABLE", "no_analyzer");
    };
    if size > 12000 {
        points.drain(6000..size - 6000);
    }
    let result = match analyzer(&points) {
        Ok(v) => v,
        Err("TIMEOUTERROR" | "TIMEOUTEXPIRED") => return unavailable("JEV_TIMEOUT", phase),
        Err(_) => return unavailable("JEV_ANALYZER_ERROR", phase),
    };
    let value = |name| {
        text(field(&result, name))
            .map(strip)
            .filter(|s| !s.is_empty())
    };
    let status = text(field(&result, "status"));
    if status == Some("unavailable") {
        return unavailable(
            value("errorCode").unwrap_or("JEV_UNAVAILABLE"),
            value("stage").unwrap_or(phase),
        );
    }
    if status != Some("ok") || value(key).is_none() {
        return unavailable("JEV_INVALID_OUTPUT", phase);
    }
    let result_value = if key == "plan" {
        bound_plan(text(field(&result, key)).expect("plan"))
    } else {
        let verdict: String = value(key).expect("verdict").chars().take(64).collect();
        if !verdict
            .bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphanumeric() || i > 0 && b"_.-".contains(&b))
        {
            return unavailable("JEV_INVALID_OUTPUT", phase);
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
}

// fleet_repo_patch.py: def _clean_edit_text(text)
pub fn clean_edit_text(input: &V) -> Result<String, EditRefused> {
    let rest = lf(text(input)
        .filter(|s| !strip(s).is_empty())
        .ok_or(EditRefused::invalid("NO_EDITS"))?);
    let mut cleaned = String::new();
    let mut line_offset = 0;
    let lower = rest.to_ascii_lowercase();
    while let Some(at) = lower[line_offset..].find("<think") {
        let start = line_offset + at;
        let Some(end) = lower[start..].find('>') else {
            break;
        };
        cleaned.push_str(&rest[line_offset..start]);
        let after = start + end + 1;
        let Some(close) = lower[after..]
            .find("</think")
            .and_then(|j| lower[after + j..].find('>').map(|k| after + j + k + 1))
        else {
            line_offset = rest.len();
            break;
        };
        cleaned.push(' ');
        line_offset = close;
    }
    cleaned.push_str(&rest[line_offset..]);
    let mut lines: Vec<_> = cleaned.split('\n').collect();
    if let Some(first) = lines
        .iter()
        .position(|line| !strip(line).is_empty())
        .filter(|i| strip(lines[*i]).starts_with("```"))
    {
        lines.remove(first);
        if let Some(last) = lines
            .iter()
            .rposition(|line| !strip(line).is_empty())
            .filter(|i| strip(lines[*i]).starts_with("```"))
        {
            lines.remove(last);
        }
    }
    Ok(lines.join("\n"))
}

// fleet_repo_patch.py: def _legacy_json_files(text)
pub fn legacy_json_files(input: &V) -> Result<Option<V>, EditRefused> {
    legacy_files(input, &[])
}

// fleet_repo_patch.py: def _legacy_json_files(text)
fn legacy_files(input: &V, surrogate_bytes: &[char]) -> Result<Option<V>, EditRefused> {
    let clean = clean_edit_text(input)?;
    let Ok(data) = json::decode_surrogateescape(&clean, surrogate_bytes) else {
        return Ok(None);
    };
    if let Some(files @ V::Object(_)) = data.get("files") {
        Ok(Some(files.clone()))
    } else {
        Err(EditRefused::invalid("INVALID_JSON"))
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
        if matches!(strip(head).to_ascii_lowercase().as_str(), "file" | "path") {
            path = tail.trim_start_matches(isspace);
        }
    }
    path = strip(path.trim_matches(['`', '*']));
    (!path.is_empty()).then_some(path)
}

// fleet_repo_patch.py: def _next_mark(lines, start, pattern)
fn mark(line: &str) -> Option<char> {
    let symbol = line.chars().next()?;
    let label = match symbol {
        '<' => "SEARCH",
        '=' => "",
        '>' => "REPLACE",
        _ => return None,
    };
    let rest = line.trim_start_matches(symbol);
    let word = strip(rest);
    ((5..=9).contains(&(line.len() - rest.len()))
        && (word.is_empty() || word.eq_ignore_ascii_case(label)))
    .then_some(symbol)
}

// fleet_repo_patch.py: def _path_before(lines, index)
fn path_before<'a>(lines: &[&'a str]) -> Option<&'a str> {
    let line = *lines
        .iter()
        .rev()
        .find(|line| !strip(line).is_empty() && !strip(line).starts_with("```"))?;
    if mark(line).is_some() {
        None
    } else {
        edit_path(line)
    }
}

// fleet_repo_patch.py: def _next_mark(lines, start, pattern)
fn next_mark(lines: &[&str], start: usize, pattern: char) -> Result<usize, EditRefused> {
    for (i, line) in lines.iter().enumerate().skip(start) {
        match mark(line) {
            Some(c) if c == pattern => return Ok(i),
            Some('<') => break,
            _ => {}
        }
    }
    Err(EditRefused::invalid("MALFORMED_BLOCK"))
}

pub type Edit = (String, String, String);

// fleet_repo_patch.py: def parse_edits(text, allowlist=None)
pub fn parse_edits(input: &V, allowlist: &[String]) -> Result<Vec<Edit>, EditRefused> {
    let cleaned = clean_edit_text(input)?;
    let lines: Vec<_> = cleaned.split('\n').collect();
    let mut paths = allowlist.iter().filter(|s| !s.is_empty());
    let sole = paths
        .next()
        .filter(|_| paths.next().is_none())
        .map(String::as_str);
    let mut position = 0;
    let mut edits = Vec::new();
    while position < lines.len() {
        if mark(lines[position]) != Some('<') {
            position += 1;
            continue;
        }
        let divider = next_mark(&lines, position + 1, '=')?;
        let end = next_mark(&lines, divider + 1, '>')?;
        let path = path_before(&lines[..position])
            .or(sole)
            .ok_or(EditRefused::invalid("MALFORMED_BLOCK"))?;
        edits.push((
            path.to_owned(),
            lines[position + 1..divider].join("\n"),
            lines[divider + 1..end].join("\n"),
        ));
        position = end + 1;
    }
    if edits.is_empty() {
        return Err(EditRefused::invalid("NO_EDITS"));
    }
    Ok(edits)
}

// fleet_repo_patch.py: def _trimmed_lines(lines)
fn without_blank_edges<'a, 'b>(lines: &'a [&'b str]) -> &'a [&'b str] {
    let Some(start) = lines.iter().position(|l| !l.is_empty()) else {
        return &[];
    };
    &lines[start..=lines.iter().rposition(|l| !l.is_empty()).expect("nonempty")]
}

// fleet_repo_patch.py: def _line_hits(haystack, needle)
fn unique_hit(haystack: &[&str], needle: &[&str]) -> Result<Option<usize>, EditRefused> {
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
fn replace_lines<'a>(mut lines: Vec<&'a str>, at: usize, count: usize, replace: &'a str) -> String {
    lines.splice(
        at..at + count,
        replace.split('\n').filter(|_| !replace.is_empty()),
    );
    lines.join("\n")
}

// fleet_repo_patch.py: def _replace_once(content, search, replace)
pub fn replace_once(content: &str, search: &str, replace: &str) -> Result<String, EditRefused> {
    let lines: Vec<_> = content.split('\n').collect();
    let exact: Vec<_> = search.split('\n').collect();
    if let Some(at) = unique_hit(&lines, &exact)? {
        return Ok(replace_lines(lines, at, exact.len(), replace));
    }
    let trimmed: Vec<_> = lines.iter().map(|s| strip(s)).collect();
    let stripped: Vec<_> = exact.iter().map(|s| strip(s)).collect();
    let needle = without_blank_edges(&stripped);
    if let Some(at) = unique_hit(&trimmed, needle)? {
        return Ok(replace_lines(lines, at, needle.len(), replace));
    }
    if !strip(search).is_empty() {
        let mut hits = content.match_indices(search);
        if let Some((first, _)) = hits.next() {
            if hits.next().is_some() {
                return Err(EditRefused::invalid("SEARCH_NOT_UNIQUE"));
            }
            return Ok(format!(
                "{}{}{}",
                &content[..first],
                replace,
                &content[first + search.len()..]
            ));
        }
    }
    Err(EditRefused::invalid("SEARCH_NOT_FOUND"))
}

// fleet_repo_patch.py: def apply_edits(files, edits, allowlist)
pub fn apply_edits(files: &V, edits: &[Edit], allowlist: &[String]) -> Result<V, EditRefused> {
    if edits.is_empty() {
        return Err(EditRefused::invalid("NO_EDITS"));
    }
    let mut current = V::Object(vec![]);
    if let V::Object(items) = files {
        for (path, content) in items {
            current.set(
                path,
                V::String(lf(
                    text(content).ok_or(EditRefused::invalid("INVALID_JSON"))?
                )),
            );
        }
    }
    let mut out = V::Object(vec![]);
    for (path, search, replace) in edits {
        if !allowlist.contains(path) {
            return Err(EditRefused {
                code: "ALLOWLIST_VIOLATION",
                reason: None,
            });
        }
        let existing = text(field(&current, path));
        let updated = if search.is_empty() {
            if existing.is_some() {
                return Err(EditRefused::invalid("EMPTY_SEARCH_EXISTING_FILE"));
            }
            lf(replace)
        } else {
            replace_once(
                existing.ok_or(EditRefused::invalid("SEARCH_NOT_FOUND"))?,
                &lf(search),
                &lf(replace),
            )?
        };
        current.set(path, V::string(&updated));
        out.set(
            path,
            match_line_endings(field(files, path), &V::String(updated)),
        );
    }
    Ok(out)
}

// fleet_repo_patch.py: def _normalize_edit_text(text)
pub fn normalize_edit_text(input: &str) -> String {
    let normalized = lf(input);
    let lines: Vec<_> = normalized
        .split('\n')
        .map(|s| s.trim_end_matches(isspace))
        .collect();
    without_blank_edges(&lines).join("\n")
}

// fleet_repo_patch.py: def _noop_file_count(files, out)
pub fn noop_file_count(files: &V, out: &V) -> usize {
    let V::Object(items) = out else {
        panic!("files")
    };
    items
        .iter()
        .filter(|(path, value)| {
            text(field(files, path))
                .zip(text(value))
                .is_some_and(|(a, b)| lf(a) == lf(b))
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
        .filter(|(_, a, b)| normalize_edit_text(a) == normalize_edit_text(b))
        .count()
}

// fleet_repo_patch.py: def _match_line_endings(original, new)
pub fn match_line_endings(original: &V, new: &V) -> V {
    match (text(original), text(new)) {
        (Some(a), Some(b)) if a.contains("\r\n") && !b.contains('\r') => {
            V::String(b.replace('\n', "\r\n"))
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
pub fn retry_note(reason: &str, paths: &[String], noop: &[String]) -> String {
    let note=match reason{
        "NOOP_EDITS"=>{
            let quoted=noop.iter().take(3).map(|s|s.chars().take(600).collect::<String>()).collect::<Vec<_>>().join("\n---\n");
            format!("Your previous reply changed nothing: its REPLACE text was identical to this SEARCH text:\n{quoted}\nThe REPLACE must differ from that SEARCH. If the shown text needs no change for one part of the task, edit another part it supports.")
        }
        "EXAMPLE_COPY"=>"Your previous reply copied the format example instead of editing the files. Never output the example itself.".to_owned(),
        "OFF_ALLOWLIST"=>"Your previous reply edited paths that are not allowed.".to_owned(),
        _=>"Your previous reply contained no SEARCH/REPLACE blocks.".to_owned()
    };
    let paths = paths.join(", ");
    format!("{note} The file contents are in the message above. Make the best minimal edit for the task now. To add text, SEARCH an existing line near where it belongs and REPLACE it with that line plus the new text. The REPLACE text must differ from the SEARCH text. Allowed paths: {paths}. {RESPOND_ONLY}")
}

// fleet_repo_patch.py: def _misdirected(edits, allowlist)
fn placeholder(value: &str) -> bool {
    value.split('<').skip(1).any(|s| {
        s.split_once('>').is_some_and(|(body, _)| {
            let body = body.to_ascii_lowercase();
            !body.contains('\n')
                && ["path", "lines", "exact", "change", "allowlist"]
                    .iter()
                    .any(|word| body.contains(word))
        })
    })
}

// fleet_repo_patch.py: def _misdirected(edits, allowlist)
pub fn misdirected(edits: &[Edit], allowlist: &[String]) -> Option<&'static str> {
    if edits.is_empty() || edits.iter().any(|(path, _, _)| allowlist.contains(path)) {
        return None;
    }
    let copied = edits.iter().any(|(path, a, b)| {
        matches!(
            path.to_ascii_lowercase().as_str(),
            "path/to/file.md" | "greeting.txt" | "notes.md" | "path/from/allowlist"
        ) || placeholder(path)
            || placeholder(a)
            || placeholder(b)
    });
    Some(if copied {
        "EXAMPLE_COPY"
    } else {
        "OFF_ALLOWLIST"
    })
}

// fleet_repo_patch.py: def _task_keywords(task)
pub fn task_keywords(task: &str) -> BTreeSet<String> {
    let mut words = BTreeSet::new();
    let stop: BTreeSet<_> = EXCERPT_STOPWORDS.split_whitespace().collect();
    let keep = |word: &str| word.len() >= 3 && !stop.contains(word);
    for token in task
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
fn window_text(lines: &[&str], (start, end): Window) -> String {
    lines[start - 1..end].join("\n")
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
pub fn line_index(lines: &[&str]) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
    let mut prefix = vec![0];
    let mut levels = vec![0];
    let mut above = vec![0];
    let mut nearest = 0;
    for (i, line) in lines.iter().enumerate() {
        prefix.push(prefix[i] + line.chars().count() + 1);
        above.push(nearest);
        let heading = line.trim_start_matches(' ');
        let tail = heading.trim_start_matches('#');
        let level = heading.len() - tail.len();
        if line.len() - heading.len() <= 3
            && (1..=6).contains(&level)
            && (tail.is_empty() || tail.starts_with(isspace))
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
pub fn keyword_scores(lines: &[&str], task: &str) -> Vec<f64> {
    let mut scores = vec![0.0; lines.len() + 1];
    let lowered: Vec<_> = lines.iter().map(|l| l.to_lowercase()).collect();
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
pub fn select_windows(content: &str, task: &str) -> Vec<Window> {
    let lines = splitlines(content);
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
pub fn fence_for(value: &str) -> String {
    let longest = value
        .split(|c| c != '\x60')
        .map(str::len)
        .max()
        .unwrap_or(0);
    "\x60".repeat((longest + 1).max(3))
}

// fleet_repo_patch.py: def _file_excerpt(content, task)
pub fn file_excerpt<'a>(content: &'a str, task: &str) -> Option<(Vec<&'a str>, Vec<Window>)> {
    (content.chars().count() > BUDGET).then(|| (splitlines(content), select_windows(content, task)))
}

// fleet_repo_patch.py: def _estimate_max_tokens(task, visible_file_chars)
pub fn estimate_max_tokens(task: &str, visible_file_chars: usize) -> usize {
    (512 + task.chars().count() / 4 + visible_file_chars / 6).clamp(1024, pilot::MAX_MAX_TOKENS)
}

pub struct Prompt {
    pub user: String,
    pub excerpts: V,
    pub file_chars: V,
    pub visible: usize,
}

// fleet_repo_patch.py: def _user_prompt(files, task, allowlist, analysis, excerpts=None, *, file_chars=None)
pub fn user_prompt(files: &V, task: &str, allowlist: &[String], analysis: Option<&str>) -> Prompt {
    let V::Object(items) = files else {
        panic!("files must be an object")
    };
    let allowed = if allowlist.is_empty() {
        items
            .iter()
            .map(|(p, _)| p.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        allowlist.join(", ")
    };
    let mut parts = vec![
        NO_TOOLS.to_owned(),
        EDIT_GUIDANCE.to_owned(),
        FORMAT_BLOCK.to_owned(),
        format!("Allowed paths: {allowed}"),
    ];
    let mut excerpts = V::Object(vec![]);
    let mut file_chars = V::Object(vec![]);
    let mut visible = 0;
    for (path, content) in items {
        let mut count = 0;
        if let V::String(body) = content {
            if let Some((lines, windows)) = file_excerpt(body, task) {
                let mut blocks=vec![format!("### {path} (excerpt of {} lines; copy SEARCH lines exactly from these excerpts)",lines.len())];
                let mut ranges = vec![];
                for (start, end) in windows {
                    ranges.push(V::Array(vec![number(start), number(end)]));
                    let value = window_text(&lines, (start, end));
                    count += value.chars().count();
                    let fence = fence_for(&value);
                    blocks.push(format!("[lines {start}-{end}]\n{fence}\n{value}\n{fence}"));
                }
                excerpts.set(path, V::Array(ranges));
                parts.push(blocks.join("\n\n"));
            } else {
                let fence = fence_for(body);
                let nl = if body.ends_with('\n') { "" } else { "\n" };
                parts.push(format!("### {path}\n{fence}\n{body}{nl}{fence}"));
                count = body.chars().count();
            }
        }
        file_chars.set(path, number(count));
        visible += count;
    }
    let missing = allowlist
        .iter()
        .filter(|p| !files.contains_key(p))
        .map(|p| format!("- {p}"))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        parts.push(format!(
            "### Paths that do not exist yet (create them with an empty SEARCH)\n{}",
            missing.join("\n")
        ));
    }
    parts.push(format!("### Task\n{task}"));
    if let Some(plan) = analysis.filter(|s| !s.is_empty()) {
        parts.push(format!("Jev pre-plan (advisory):\n{}", bound_plan(plan)));
    }
    parts.push(format!("Allowed paths: {allowed}. {NEVER_EXAMPLE}"));
    parts.push(FORMAT_BLOCK.to_owned());
    Prompt {
        user: parts.join("\n\n"),
        excerpts,
        file_chars,
        visible,
    }
}

pub struct PatchRequest<'a> {
    pub files: &'a [(String, Vec<u8>)],
    pub task: &'a str,
    pub workdir: &'a Path,
    pub analysis: Option<&'a str>,
    pub allowlist: &'a [String],
}

#[derive(Default)]
pub struct Diagnostics {
    pub last: Option<V>,
    pub last_output_excerpt: Option<V>,
}

#[derive(Debug)]
pub enum PatchError {
    Refused(&'static str),
    Exception,
}

pub type FileChanges = Vec<(String, V)>;
pub type Patcher<'a> =
    dyn FnMut(PatchRequest<'_>, &mut Diagnostics) -> Result<FileChanges, PatchError> + 'a;

pub enum ChatError {
    Http(usize),
    Timeout,
    Transport,
}
pub type Opener<'a> = dyn FnMut(&str, &[u8], usize) -> Result<Vec<u8>, ChatError> + 'a;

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
    request: &PatchRequest<'_>,
) -> Result<(String, V, Surrogates), &'static str> {
    let body = json::dumps(
        prompt,
        json::Dumps {
            separators: json::DEFAULT,
            indent: None,
            sort_keys: false,
        },
    );
    let raw = match (chat.opener)(chat.endpoint, body.as_bytes(), chat.timeout) {
        Ok(raw) => raw,
        Err(error) => {
            match error {
                ChatError::Http(status) => last.set("httpStatus", number(status)),
                ChatError::Timeout => last.set("timeout", V::Bool(true)),
                ChatError::Transport => {}
            }
            last.set("error", V::string("HTTP_ERROR"));
            return Err("PATCH_OUTPUT_INVALID");
        }
    };
    let decode = |markers: &[char]| {
        if raw.len() > 1024 * 1024 {
            return None;
        }
        let envelope =
            json::decode_surrogateescape(std::str::from_utf8(&raw).ok()?, markers).ok()?;
        let V::Array(choices) = envelope.get("choices")? else {
            return None;
        };
        let choice = choices.first()?;
        let content = text(choice.get("message")?.get("content")?)?;
        let finish = text(field(choice, "finish_reason")).map_or(V::Null, V::string);
        Some((content.to_owned(), finish))
    };
    let (content, finish) = decode(&[]).ok_or_else(|| {
        last.set("error", V::string("BAD_ENVELOPE"));
        "PATCH_OUTPUT_INVALID"
    })?;
    let escapes = Surrogates::for_chat(request, &content);
    let content = if content.contains(char::REPLACEMENT_CHARACTER) {
        decode(&escapes.0).expect("valid envelope").0
    } else {
        content
    };
    Ok((content, finish, escapes))
}

// fleet_repo_patch.py: def attempt(messages)
fn attempt(
    request: &PatchRequest<'_>,
    content: &V,
    escapes: &Surrogates,
    last: &mut V,
    noop: &mut Vec<String>,
) -> Result<V, EditRefused> {
    let allowlist = request.allowlist;
    let files = &escapes.files(request.files);
    let legacy = legacy_files(content, &escapes.0)?;
    if let Some(V::Object(items)) = legacy {
        let mut out = V::Object(vec![]);
        for (path, value) in &items {
            out.set(path, match_line_endings(field(files, path), value));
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
        });
    }
    let out = apply_edits(files, &edits, allowlist)?;
    let count = noop_edit_count(files, &edits, &out);
    for (_, search, replace) in &edits {
        if normalize_edit_text(search) == normalize_edit_text(replace) {
            noop.push(search.clone());
        }
    }
    if noop.is_empty() && count != 0 {
        noop.extend(edits.iter().map(|(_, s, _)| s.clone()));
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
    request: &PatchRequest<'_>,
) -> Result<(String, V, Surrogates), &'static str> {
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
    chat_reply(chat, &prompt, last, request)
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
            patch_chat(&mut chat, request, diagnostics).map_err(PatchError::Refused)
        },
    )
}

// fleet_repo_patch.py: def patcher(files, task, workdir, *, analysis=None, allowlist=None)
fn patch_chat(
    chat: &mut Chat<'_>,
    request: PatchRequest<'_>,
    diagnostics: &mut Diagnostics,
) -> Result<FileChanges, &'static str> {
    let escapes = Surrogates::for_chat(&request, "");
    let files = escapes.files(request.files);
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
            number(SYSTEM_PROMPT.chars().count() + prompt.user.chars().count()),
        ),
        ("fileChars", prompt.file_chars),
    ]));
    diagnostics.last_output_excerpt = None;
    if prompt.excerpts.truthy() {
        last.set("excerpts", prompt.excerpts);
    }
    let message =
        |role: &str, content: V| V::object(vec![("role", V::string(role)), ("content", content)]);
    let mut messages = vec![
        message("system", V::string(SYSTEM_PROMPT)),
        message("user", escapes.restore(prompt.user)),
    ];
    for retry in [false, true] {
        let (content, finish, escapes) = ask(chat, &messages, tokens, last, &request)?;
        let excerpt = pilot::sanitize_text(&content, 2048).map(|value| escapes.restore(value));
        diagnostics.last_output_excerpt = excerpt.clone();
        let chars = number(content.chars().count());
        last.set("finishReason", finish.clone());
        last.set("outputChars", chars.clone());
        last.set("outputExcerpt", V::Null);
        last.set("noopEdits", number(0));
        let mut noop = vec![];
        let result = attempt(&request, &V::String(content), &escapes, last, &mut noop);
        let excerpt = excerpt.unwrap_or(V::Null);
        let waste = match &result {
            Err(error) => {
                last.set("error", error.reason.map_or(V::Null, V::string));
                last.set("outputExcerpt", excerpt.clone());
                error
                    .reason
                    .filter(|r| matches!(*r, "NO_EDITS" | "EXAMPLE_COPY" | "OFF_ALLOWLIST"))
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
            messages.push(message(
                "user",
                escapes.restore(retry_note(waste, &paths, &noop)),
            ));
            continue;
        }
        let V::Object(mut items) = result.map_err(|e| e.code)? else {
            return Err("PATCH_OUTPUT_INVALID");
        };
        for (_, value) in &mut items {
            if let V::String(body) = value {
                *value = escapes.restore(std::mem::take(body));
            }
        }
        return Ok(items);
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
pub fn env(tmp: &Path, windows: bool, environ: &[(String, String)]) -> Vec<(String, String)> {
    let home = tmp.join("home").to_string_lossy().into_owned();
    let get = |name: &str| {
        environ
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let mut pairs = vec![
        ("PATH", get("PATH").unwrap_or("")),
        ("HOME", home.as_str()),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_OPTIONAL_LOCKS", "0"),
    ];
    let askpass;
    if windows {
        let root = get("SYSTEMROOT")
            .filter(|v| !v.is_empty())
            .unwrap_or(r"C:\Windows");
        let windir = get("WINDIR").filter(|v| !v.is_empty()).unwrap_or(root);
        pairs.extend([
            ("SYSTEMROOT", root),
            ("WINDIR", windir),
            ("TEMP", &home),
            ("TMP", &home),
            ("USERPROFILE", &home),
        ]);
        for key in ["COMSPEC", "PATHEXT"] {
            if let Some(v) = get(key) {
                pairs.push((key, v));
            }
        }
    } else {
        askpass = free_pool_lane::which("false", std::env::var("PATH").ok().as_deref())
            .unwrap_or_else(|| "false".to_owned());
        pairs.push(("GIT_ASKPASS", &askpass));
    }
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

// fleet_repo_patch.py: def _env(tmp, name=os.name, environ=os.environ)
fn git_env(tmp: &Path) -> Vec<(String, String)> {
    env(
        tmp,
        false,
        &[("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())],
    )
}

pub struct GitRequest<'a> {
    pub argv: Vec<String>,
    pub cwd: &'a Path,
    pub environment: Vec<(String, String)>,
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
    pub jev_pre: Option<&'a mut Analyzer<'a, [u32]>>,
    pub jev_post: Option<&'a mut Analyzer<'a, [u32]>>,
}

#[derive(Debug)]
pub struct DiffRefused {
    pub code: &'static str,
    pub diff_bytes: usize,
    pub changed_lines: usize,
    pub excerpt: Option<V>,
}

impl DiffRefused {
    pub const WIRE_CODE: &'static str = "_DIFFREFUSED";
}

#[derive(Debug)]
enum Failure {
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

// fleet_repo_patch.py: def _git_out(args, cwd, tmp, timeout)
fn git_out(
    git: &mut Git<'_>,
    args: &[&str],
    cwd: &Path,
    tmp: &Path,
    timeout: usize,
) -> Result<Vec<u8>, Failure> {
    let argv = std::iter::once("git")
        .chain(GIT_FLAGS)
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect();
    git(GitRequest {
        argv,
        cwd,
        environment: git_env(tmp),
        timeout,
    })
    .map_err(|e| match e {
        GitError::Exit(stderr) => Failure::Git(
            if args.contains(&"checkout") {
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
    args: &[&str],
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
fn safe_target(workdir: &Path, rel: &str) -> Result<PathBuf, Failure> {
    if !relative(rel) {
        return Err(Failure::Refused("PATH_ESCAPE"));
    }
    let mut path = workdir.to_owned();
    let mut parts = rel
        .split('/')
        .filter(|part| !matches!(*part, "" | "."))
        .peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        if path.is_symlink() {
            return Err(Failure::Refused("PATH_ESCAPE"));
        }
        if parts.peek().is_some() {
            if !path.exists() {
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
fn read_files(workdir: &Path, allowlist: &[String]) -> Result<Vec<(String, Vec<u8>)>, Failure> {
    let mut total = 0;
    let mut files = vec![];
    for rel in allowlist {
        let mut path = workdir.to_owned();
        let mut meta = None;
        for part in rel.split('/').filter(|p| !matches!(*p, "" | ".")) {
            path.push(part);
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

// fleet_repo_patch.py: def _read_files(workdir, allowlist)
pub fn surrogateescape(bytes: Vec<u8>) -> V {
    String::from_utf8(bytes).map_or_else(|error| V::SurrogateEscape(error.into_bytes()), V::String)
}

struct Surrogates(Vec<char>);

impl Surrogates {
    // fleet_repo_patch.py: def _read_files(workdir, allowlist)
    fn new<'a>(inputs: impl Iterator<Item = &'a [u8]>) -> Self {
        let mut occupied = BTreeSet::new();
        let mut invalid = false;
        for chunk in inputs.flat_map(<[u8]>::utf8_chunks) {
            invalid |=
                !chunk.invalid().is_empty() || chunk.valid().contains(char::REPLACEMENT_CHARACTER);
            occupied.extend(chunk.valid().chars().filter(|&c| c >= '\u{40000}'));
        }
        if !invalid {
            return Self(Vec::new());
        }
        Self(
            ('\u{40000}'..='\u{dffff}')
                .filter(|c| !occupied.contains(c))
                .take(128)
                .collect(),
        )
    }

    // fleet_repo_patch.py: def patcher(files, task, workdir, *, analysis=None, allowlist=None)
    fn for_chat(request: &PatchRequest<'_>, content: &str) -> Self {
        let legacy = if content.contains(r"\u") {
            legacy_json_files(&V::string(content)).ok().flatten()
        } else {
            None
        };
        let mut inputs = vec![
            content.as_bytes(),
            request.task.as_bytes(),
            request.analysis.unwrap_or("").as_bytes(),
        ];
        inputs.extend(request.allowlist.iter().map(String::as_bytes));
        for (path, data) in request.files {
            inputs.extend([path.as_bytes(), data.as_slice()]);
        }
        if let Some(V::Object(items)) = &legacy {
            for (path, value) in items {
                inputs.extend([path.as_bytes(), text(value).unwrap_or("").as_bytes()]);
            }
        }
        Self::new(inputs.into_iter())
    }

    // fleet_repo_patch.py: def _read_files(workdir, allowlist)
    fn project(&self, bytes: &[u8]) -> String {
        let mut value = String::with_capacity(bytes.len());
        for chunk in bytes.utf8_chunks() {
            value.push_str(chunk.valid());
            value.extend(
                chunk
                    .invalid()
                    .iter()
                    .map(|&byte| self.0[usize::from(byte - 128)]),
            );
        }
        value
    }

    // fleet_repo_patch.py: def _user_prompt(files, task, allowlist, analysis, excerpts=None, *, file_chars=None)
    fn files(&self, files: &[(String, Vec<u8>)]) -> V {
        V::Object(
            files
                .iter()
                .map(|(path, bytes)| (path.clone(), V::String(self.project(bytes))))
                .collect(),
        )
    }

    // fleet_repo_patch.py: def _apply(workdir, allowlist, out)
    fn restore(&self, value: String) -> V {
        if self.0.is_empty() {
            return V::String(value);
        }
        let mut bytes = Vec::with_capacity(value.len());
        for c in value.chars() {
            if let Ok(index) = self.0.binary_search(&c) {
                bytes.push(128 + index as u8);
            } else {
                bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            }
        }
        surrogateescape(bytes)
    }
}

// fleet_repo_patch.py: def _apply(workdir, allowlist, out)
fn apply(workdir: &Path, allowlist: &[String], out: &FileChanges) -> Result<(), Failure> {
    for (rel, content) in out {
        if !allowlist.contains(rel) {
            return Err(Failure::Refused("ALLOWLIST_VIOLATION"));
        }
        let body = match content {
            V::Null => None,
            V::String(text) => Some(text.as_bytes()),
            V::SurrogateEscape(bytes) => Some(bytes.as_slice()),
            _ => return Err(Failure::Refused("PATCH_OUTPUT_INVALID")),
        };
        let target = safe_target(workdir, rel)?;
        if let Some(body) = body {
            fs::write(target, body)?;
        } else if target.exists() || target.is_symlink() {
            fs::remove_file(target)?;
        }
    }
    Ok(())
}

// fleet_repo_patch.py: def _clone(spec, tmp)
fn clone_repo(spec: &V, tmp: &Path, runner: &mut Git<'_>) -> Result<PathBuf, Failure> {
    let t = integer(field(spec, "timeout_seconds")).expect("timeout");
    let repo = text(field(spec, "repo")).expect("repo");
    let commit = text(field(spec, "commit")).expect("commit");
    let workdir = tmp.join("repo");
    git(
        runner,
        &[
            "clone",
            "--quiet",
            "--no-checkout",
            "--filter=blob:none",
            repo,
            workdir.to_str().expect("workdir"),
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
    if !strip(std::str::from_utf8(&actual).expect("commit hash")).eq_ignore_ascii_case(commit) {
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
        &["config", "core.hooksPath", hooks.to_str().expect("hooks")],
        &workdir,
        tmp,
        t,
    )?;
    Ok(workdir)
}

// fleet_repo_patch.py: def _changed_line_count(diff_text)
pub fn changed_line_count(diff: &str) -> usize {
    let mut in_hunk = false;
    let mut count = 0;
    for line in splitlines(diff) {
        if line.starts_with("diff --git ") {
            in_hunk = false;
        } else if line.starts_with("@@") {
            in_hunk = true;
        } else if line.starts_with(['+', '-'])
            && (in_hunk || !(line.starts_with("+++") || line.starts_with("---")))
        {
            count += 1;
        }
    }
    count
}

// fleet_repo_patch.py: def _diff_excerpt(diff_text)
fn diff_excerpt(diff: &[u8]) -> Option<V> {
    let head = &diff[..diff.len().min(4096 * 4)];
    let escapes = Surrogates::new(std::iter::once(head));
    let excerpt = escapes.project(head).chars().take(4096).collect::<String>();
    pilot::sanitize_text(&excerpt, 2048).map(|s| escapes.restore(s))
}

// fleet_repo_patch.py: def _parse_diff_limits(diff_text, max_changed_lines, diff_bytes=None)
pub fn parse_diff_limits(
    diff: impl AsRef<[u8]>,
    max_changed_lines: Option<usize>,
    diff_bytes: Option<usize>,
) -> Result<(), DiffRefused> {
    if let Some(max) = max_changed_lines {
        let diff = diff.as_ref();
        let changed_lines = changed_line_count(&String::from_utf8_lossy(diff));
        if changed_lines > max {
            return Err(DiffRefused {
                code: "DIFF_TOO_MANY_LINES",
                diff_bytes: diff_bytes.unwrap_or(diff.len()),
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
    allowlist: &[String],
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
        let Some(path) = allowlist.iter().find(|item| item.as_bytes() == path) else {
            return Err(Failure::Refused("ALLOWLIST_VIOLATION"));
        };
        files.push(V::String(path.clone()));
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
    if diff.len() > integer(field(spec, "max_diff_bytes")).expect("max_diff_bytes") {
        return Err(Failure::Diff(DiffRefused {
            code: "DIFF_TOO_LARGE",
            diff_bytes: diff.len(),
            changed_lines: changed_line_count(&String::from_utf8_lossy(&diff)),
            excerpt: diff_excerpt(&diff),
        }));
    }
    parse_diff_limits(
        &diff,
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
    let mut cleaned = pilot::sanitize_text(&scrubbed, 2048)?;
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
fn blocked(spec: &V, failure: Failure, analysis: &V, diagnostics: Diagnostics) -> V {
    let mut patch = diagnostics.last;
    let mut stderr = None;
    let code = match failure {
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
            details.set("diffExcerpt", diff.excerpt.unwrap_or(V::Null));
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
        ("diffSha256", V::String(hexdigest(&[]))),
        ("diffBytes", number(0)),
    ]);
    extend(&mut result, analysis);
    if let Some(stderr) = stderr {
        result.set("git_stderr", V::String(stderr));
    }
    if let Some(patch @ V::Object(_)) = patch {
        result.set("patch", patch);
    }
    result
}

// fleet_repo_patch.py: def _patch_field(patcher, *, no_change=False)
fn patch_field(diagnostics: &Diagnostics, no_change: bool) -> Option<V> {
    let mut patch = diagnostics
        .last
        .as_ref()
        .filter(|v| v.truthy() && matches!(v, V::Object(_)))?
        .clone();
    if no_change {
        patch.set(
            "outputExcerpt",
            diagnostics.last_output_excerpt.clone().unwrap_or(V::Null),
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
        .map(|v| text(v).expect("validated path").to_owned())
        .collect::<Vec<_>>();
    let files = read_files(&workdir, &allowlist)?;
    let task = text(field(spec, "task")).expect("task");
    let enabled = field(spec, "jev_analysis").truthy();
    if enabled {
        let mut input = task.as_bytes().to_vec();
        for (path, content) in &files {
            write!(input, "\n\n--- {} ---\n", path.replace("\r\n", "\n")).expect("file heading");
            for (i, &byte) in content.iter().enumerate() {
                if byte != b'\r' || content.get(i + 1) != Some(&b'\n') {
                    input.push(byte);
                }
            }
        }
        let pre = analyze_bytes(execution.jev_pre.as_deref_mut(), &input, "pre", "plan");
        analysis.set("jevPre", pre);
    }
    let request = PatchRequest {
        files: &files,
        task,
        workdir: &workdir,
        analysis: text(field(field(analysis, "jevPre"), "plan")),
        allowlist: &allowlist,
    };
    let out = patcher(request, diagnostics).map_err(|error| match error {
        PatchError::Refused(code) => Failure::Refused(code),
        PatchError::Exception => Failure::Refused("PATCH_FAILED"),
    })?;
    apply(&workdir, &allowlist, &out)?;
    let (changed, diff) = staged_diff(spec, &allowlist, &workdir, tmp, execution.git)?;
    if enabled {
        let post = analyze_bytes(execution.jev_post.as_deref_mut(), &diff, "post", "verdict");
        analysis.set("jevPost", post);
    }
    let (outcome, code) = if diff.is_empty() {
        ("FAILED", V::string("NO_CHANGE"))
    } else {
        ("COMPLETED", V::Null)
    };
    let diff_sha = hexdigest(&diff);
    let diff_len = diff.len();
    let mut result = V::object(vec![
        ("outcome", V::string(outcome)),
        ("code", code),
        ("repo", field(spec, "repo").clone()),
        ("commit", field(spec, "commit").clone()),
        ("changedFiles", changed),
        ("diff", surrogateescape(diff)),
        ("diffSha256", V::String(diff_sha)),
        ("diffBytes", number(diff_len)),
    ]);
    extend(&mut result, analysis);
    if let Some(patch) = patch_field(diagnostics, diff_len == 0) {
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
    let mut dirs = DirBuilder::new();
    dirs.mode(0o700)
        .recursive(true)
        .create(execution.tmp_root)
        .expect("temporary root");
    let tmp = execution
        .tmp_root
        .join(format!("tmp{}", urandom::token_hex(12)));
    dirs.recursive(false)
        .create(&tmp)
        .expect("temporary checkout");
    let tmp = Checkout(tmp.canonicalize().expect("temporary checkout"));
    Ok(run_checkout(
        &spec,
        patcher,
        execution,
        &tmp.0,
        &mut analysis,
        &mut diagnostics,
    )
    .unwrap_or_else(|failure| blocked(&spec, failure, &analysis, diagnostics)))
}

// fleet_repo_patch.py: def execute_job(payload, *, model_endpoint, model, **kwargs)
fn run_id() -> String {
    let mut bytes = urandom::bytes(16);
    bytes[6] = (bytes[6] & 15) | 0x40;
    bytes[8] = (bytes[8] & 63) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

// fleet_repo_patch.py: def execute_job(payload, *, model_endpoint, model, **kwargs)
fn store_report(store: &Path, run_id: &str, data: &[u8]) -> io::Result<PathBuf> {
    let temporary = store.join(format!("repo-patch-{}.json", urandom::token_hex(12)));
    let final_path = store.join(format!("repo-patch-{run_id}.json"));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temporary)?;
    let persist = || -> io::Result<()> {
        file.write_all(data)?;
        file.sync_all()?;
        file.set_permissions(Permissions::from_mode(0o600))?;
        drop(file);
        fs::rename(&temporary, &final_path)
    };
    if let Err(error) = persist() {
        drop(fs::remove_file(&temporary));
        return Err(error);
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
            chat.timeout = integer(field(&spec, "timeout_seconds")).expect("timeout");
            run(payload, &mut chat_patcher(chat)?, execution)?
        }
    };
    let id = run_id();
    let store = pilot::report_store_dir(report_store);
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
    let path = store_report(&store, &id, data.as_bytes()).expect("store patch report");
    let summary = V::object(vec![
        ("outcome", get("outcome")),
        ("code", get("code")),
        ("reportStored", V::Bool(true)),
        ("runId", V::String(id)),
        ("storedReportSha256", V::String(hexdigest(data.as_bytes()))),
        ("jevPre", get("jevPre")),
        ("jevPost", get("jevPost")),
    ]);
    let mut reply = V::object(vec![
        ("report", summary),
        ("jevPre", get("jevPre")),
        ("jevPost", get("jevPost")),
        ("reportStored", V::Bool(true)),
        ("reportPath", V::string(path.to_str().expect("report path"))),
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
