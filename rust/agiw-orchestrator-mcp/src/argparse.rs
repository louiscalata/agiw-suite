use crate::py_int::PyInt;
use crate::python_str::{decimal_value, int_digits, int_from_str, repr};

const PROG: &str = "agiw-orchestrator";
const HELP: &str = "show this help message and exit";

#[derive(Clone, Copy, PartialEq)]
enum Dest {
    Help,
    Stdio,
    Host,
    Port,
    TokenFile,
    NoAuth,
    AllowOrigins,
    Root,
    FreePoolCall,
    FleetConfig,
    Gh,
    Repos,
}

struct Action {
    option_strings: &'static [&'static str],
    dest: Dest,
    takes_value: bool,
    metavar: &'static str,
}

const ACTIONS: [Action; 12] = [
    Action {
        option_strings: &["-h", "--help"],
        dest: Dest::Help,
        takes_value: false,
        metavar: "",
    },
    Action {
        option_strings: &["--stdio"],
        dest: Dest::Stdio,
        takes_value: false,
        metavar: "",
    },
    Action {
        option_strings: &["--host"],
        dest: Dest::Host,
        takes_value: true,
        metavar: "HOST",
    },
    Action {
        option_strings: &["--port"],
        dest: Dest::Port,
        takes_value: true,
        metavar: "PORT",
    },
    Action {
        option_strings: &["--token-file"],
        dest: Dest::TokenFile,
        takes_value: true,
        metavar: "TOKEN_FILE",
    },
    Action {
        option_strings: &["--no-auth"],
        dest: Dest::NoAuth,
        takes_value: false,
        metavar: "",
    },
    Action {
        option_strings: &["--allow-origin"],
        dest: Dest::AllowOrigins,
        takes_value: true,
        metavar: "ALLOW_ORIGINS",
    },
    Action {
        option_strings: &["--root"],
        dest: Dest::Root,
        takes_value: true,
        metavar: "ROOT",
    },
    Action {
        option_strings: &["--free-pool-call"],
        dest: Dest::FreePoolCall,
        takes_value: true,
        metavar: "FREE_POOL_CALL",
    },
    Action {
        option_strings: &["--fleet-config"],
        dest: Dest::FleetConfig,
        takes_value: true,
        metavar: "FLEET_CONFIG",
    },
    Action {
        option_strings: &["--gh"],
        dest: Dest::Gh,
        takes_value: true,
        metavar: "GH",
    },
    Action {
        option_strings: &["--repo"],
        dest: Dest::Repos,
        takes_value: true,
        metavar: "REPOS",
    },
];

#[derive(Debug, PartialEq)]
pub struct Arguments {
    pub stdio: bool,
    pub host: String,
    pub port: PyInt,
    pub token_file: String,
    pub no_auth: bool,
    pub allow_origins: Option<Vec<String>>,
    pub root: String,
    pub free_pool_call: Option<String>,
    pub fleet_config: Vec<String>,
    pub gh: String,
    pub repos: Option<Vec<String>>,
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Namespace(Arguments),
    Exit {
        code: u8,
        stdout: String,
        stderr: String,
    },
}

type ActionTuples = Vec<(&'static Action, Option<String>)>;

#[derive(Clone)]
struct OptionTuple {
    action: Option<&'static Action>,
    option_string: String,
    sep: Option<String>,
    explicit_arg: Option<String>,
}

// CPython 3.13, Lib/argparse.py: def _get_action_name(argument)
fn action_name(action: &Action) -> String {
    action.option_strings.join("/")
}

// CPython 3.13, Lib/argparse.py: def _format_action_invocation(self, action)
fn invocation(action: &Action) -> String {
    let names = action.option_strings.join(", ");
    if action.takes_value {
        format!("{names} {}", action.metavar)
    } else {
        names
    }
}

// CPython 3.13, Lib/shutil.py: def get_terminal_size(fallback=(80, 24))
pub fn terminal_columns(columns: Option<&str>) -> i128 {
    match columns.and_then(int_from_str) {
        Some(value) if value > 0 => value.min(1 << 64),
        _ => 80,
    }
}

// CPython 3.13, Lib/textwrap.py: def wrap(text, width=70, **kwargs)
fn wrap(text: &str, width: i128) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        if line.is_empty() {
            line = word.to_string();
        } else if (line.chars().count() + 1 + word.chars().count()) as i128 <= width {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(std::mem::replace(&mut line, word.to_string()));
        }
    }
    lines.push(line);
    lines
}

// CPython 3.13, Lib/argparse.py: def _format_usage(self, usage, actions, groups, prefix)
fn format_usage(width: i128) -> String {
    let prefix = "usage: ";
    let parts: Vec<String> = ACTIONS
        .iter()
        .map(|action| {
            let names = action.option_strings[0];
            if action.takes_value {
                format!("[{names} {}]", action.metavar)
            } else {
                format!("[{names}]")
            }
        })
        .collect();
    let usage = format!("{PROG} {}", parts.join(" "));
    let text_width = width;
    if ((prefix.len() + usage.len()) as i128) <= text_width {
        return format!("{prefix}{usage}\n\n");
    }
    let get_lines = |parts: &[String], indent: &str, prefix: Option<&str>| -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        let mut line: Vec<&str> = Vec::new();
        let indent_length = indent.len() as i128;
        let mut line_len = prefix.map_or(indent_length - 1, |text| text.len() as i128 - 1);
        for part in parts {
            if line_len + 1 + part.len() as i128 > text_width && !line.is_empty() {
                lines.push(format!("{indent}{}", line.join(" ")));
                line.clear();
                line_len = indent_length - 1;
            }
            line.push(part);
            line_len += part.len() as i128 + 1;
        }
        if !line.is_empty() {
            lines.push(format!("{indent}{}", line.join(" ")));
        }
        if prefix.is_some() {
            lines[0] = lines[0][indent.len()..].to_string();
        }
        lines
    };
    let lines = if 4 * (prefix.len() + PROG.len()) as i128 <= 3 * text_width {
        let indent = " ".repeat(prefix.len() + PROG.len() + 1);
        let mut with_prog = vec![PROG.to_string()];
        with_prog.extend(parts);
        get_lines(&with_prog, &indent, Some(prefix))
    } else {
        let indent = " ".repeat(prefix.len());
        let mut lines = vec![PROG.to_string()];
        lines.extend(get_lines(&parts, &indent, None));
        lines
    };
    format!("{prefix}{}\n\n", lines.join("\n"))
}

// CPython 3.13, Lib/argparse.py: def _format_action(self, action)
fn format_action(
    action: &Action,
    width: i128,
    max_help_position: i128,
    action_max_length: i128,
) -> String {
    let current_indent = 2;
    let help_position = (action_max_length + 2).min(max_help_position);
    let help_width = (width - help_position).max(11);
    let action_width = help_position - current_indent - 2;
    let header = invocation(action);
    if action.dest != Dest::Help {
        return format!("  {header}\n");
    }
    let lines = wrap(HELP, help_width);
    let indent = " ".repeat(usize::try_from(help_position).expect("help position"));
    let mut out = if header.len() as i128 <= action_width {
        let pad = usize::try_from(action_width).expect("action width");
        format!("  {header:<pad$}  {}\n", lines[0])
    } else {
        format!("  {header}\n{indent}{}\n", lines[0])
    };
    for line in &lines[1..] {
        out.push_str(&format!("{indent}{line}\n"));
    }
    out
}

// CPython 3.13, Lib/argparse.py: def format_help(self)
pub fn format_help(columns: i128) -> String {
    let width = columns - 2;
    let max_help_position = 24.min((width - 20).max(4));
    let action_max_length = ACTIONS
        .iter()
        .map(|action| invocation(action).len() as i128 + 2)
        .max()
        .expect("actions");
    let mut text = format_usage(width);
    text.push_str("options:\n");
    for action in &ACTIONS {
        text.push_str(&format_action(
            action,
            width,
            max_help_position,
            action_max_length,
        ));
    }
    text
}

// CPython 3.13, Lib/argparse.py: def format_usage(self)
pub fn usage(columns: i128) -> String {
    let text = format_usage(columns - 2);
    text.trim_end_matches('\n').to_string() + "\n"
}

// CPython 3.13, Lib/argparse.py: def _get_option_tuples(self, option_string)
fn option_tuples(arg: &str) -> Vec<OptionTuple> {
    let chars: Vec<char> = arg.chars().collect();
    let (option_prefix, sep, explicit_arg) = match arg.split_once('=') {
        Some((prefix, rest)) => (prefix, Some("=".to_string()), Some(rest.to_string())),
        None => (arg, None, None),
    };
    let mut result = Vec::new();
    for action in &ACTIONS {
        for option_string in action.option_strings {
            if chars[1] != '-' && option_string.chars().eq(chars[..2].iter().copied()) {
                result.push(OptionTuple {
                    action: Some(action),
                    option_string: option_string.to_string(),
                    sep: Some(String::new()),
                    explicit_arg: Some(chars[2..].iter().collect()),
                });
            } else if option_string.starts_with(option_prefix) {
                result.push(OptionTuple {
                    action: Some(action),
                    option_string: option_string.to_string(),
                    sep: sep.clone(),
                    explicit_arg: explicit_arg.clone(),
                });
            }
        }
    }
    result
}

// CPython 3.13, Lib/argparse.py: self._negative_number_matcher = _re.compile(r'^-\d+$|^-\d*\.\d+$')
fn looks_like_negative_number(arg: &str) -> bool {
    let Some(body) = arg.strip_prefix('-') else {
        return false;
    };
    let body = body.strip_suffix('\n').unwrap_or(body);
    let digits = |text: &str| text.chars().all(|c| decimal_value(c).is_some());
    match body.split_once('.') {
        None => !body.is_empty() && digits(body),
        Some((whole, fraction)) => !fraction.is_empty() && digits(whole) && digits(fraction),
    }
}

// CPython 3.13, Lib/argparse.py: def _parse_optional(self, arg_string)
fn parse_optional(arg: &str) -> Option<Vec<OptionTuple>> {
    if !arg.starts_with('-') {
        return None;
    }
    let exact = |name: &str| {
        ACTIONS
            .iter()
            .find(|action| action.option_strings.contains(&name))
    };
    if let Some(action) = exact(arg) {
        return Some(vec![OptionTuple {
            action: Some(action),
            option_string: arg.to_string(),
            sep: None,
            explicit_arg: None,
        }]);
    }
    if arg.chars().count() == 1 {
        return None;
    }
    if let Some((option_string, explicit_arg)) = arg.split_once('=') {
        if let Some(action) = exact(option_string) {
            return Some(vec![OptionTuple {
                action: Some(action),
                option_string: option_string.to_string(),
                sep: Some("=".to_string()),
                explicit_arg: Some(explicit_arg.to_string()),
            }]);
        }
    }
    let tuples = option_tuples(arg);
    if !tuples.is_empty() {
        return Some(tuples);
    }
    if looks_like_negative_number(arg) || arg.contains(' ') {
        return None;
    }
    Some(vec![OptionTuple {
        action: None,
        option_string: arg.to_string(),
        sep: None,
        explicit_arg: None,
    }])
}

// CPython 3.13, Lib/argparse.py: def _get_value(self, action, arg_string)
fn store(arguments: &mut Arguments, dest: Dest, value: Option<String>) -> Result<(), String> {
    let text = || value.clone().expect("takes a value");
    match dest {
        Dest::Help => {}
        Dest::Stdio => arguments.stdio = true,
        Dest::NoAuth => arguments.no_auth = true,
        Dest::Host => arguments.host = text(),
        Dest::Port => {
            let Some((negative, digits)) = int_digits(&text()) else {
                return Err(format!(
                    "argument --port: invalid int value: {}",
                    repr(&text())
                ));
            };
            arguments.port = PyInt::from_digits(negative, &digits);
        }
        Dest::TokenFile => arguments.token_file = text(),
        Dest::AllowOrigins => arguments
            .allow_origins
            .get_or_insert_with(Vec::new)
            .push(text()),
        Dest::Root => arguments.root = text(),
        Dest::FreePoolCall => arguments.free_pool_call = Some(text()),
        Dest::FleetConfig => arguments.fleet_config.push(text()),
        Dest::Gh => arguments.gh = text(),
        Dest::Repos => arguments.repos.get_or_insert_with(Vec::new).push(text()),
    }
    Ok(())
}

// CPython 3.13, Lib/argparse.py: def consume_optional(start_index)
fn consume_optional(
    arg_strings: &[String],
    pattern: &[u8],
    start_index: usize,
    tuples: &[OptionTuple],
    extras: &mut Vec<String>,
) -> Result<(usize, ActionTuples), String> {
    if tuples.len() > 1 {
        let matches: Vec<&str> = tuples.iter().map(|t| t.option_string.as_str()).collect();
        return Err(format!(
            "ambiguous option: {} could match {}",
            arg_strings[start_index],
            matches.join(", ")
        ));
    }
    let OptionTuple {
        action,
        mut option_string,
        mut sep,
        mut explicit_arg,
    } = tuples[0].clone();
    let Some(mut action) = action else {
        extras.push(arg_strings[start_index].clone());
        return Ok((start_index + 1, Vec::new()));
    };
    let mut action_tuples = Vec::new();
    loop {
        match explicit_arg.take() {
            Some(explicit) => {
                let second = option_string.chars().nth(1).expect("option string");
                if !action.takes_value && second != '-' && !explicit.is_empty() {
                    if sep.as_deref().is_some_and(|s| !s.is_empty()) || explicit.starts_with('-') {
                        return Err(format!(
                            "argument {}: ignored explicit argument {}",
                            action_name(action),
                            repr(&explicit)
                        ));
                    }
                    action_tuples.push((action, None));
                    let first = explicit.chars().next().expect("explicit argument");
                    option_string = format!("-{first}");
                    let rest = &explicit[first.len_utf8()..];
                    match ACTIONS.iter().find(|candidate| {
                        candidate.option_strings.contains(&option_string.as_str())
                    }) {
                        Some(next) => {
                            action = next;
                            if rest.is_empty() {
                                sep = None;
                                explicit_arg = None;
                            } else if let Some(after) = rest.strip_prefix('=') {
                                sep = Some("=".to_string());
                                explicit_arg = Some(after.to_string());
                            } else {
                                sep = Some(String::new());
                                explicit_arg = Some(rest.to_string());
                            }
                        }
                        None => {
                            extras.push(format!("-{explicit}"));
                            return Ok((start_index + 1, action_tuples));
                        }
                    }
                } else if action.takes_value {
                    action_tuples.push((action, Some(explicit)));
                    return Ok((start_index + 1, action_tuples));
                } else {
                    return Err(format!(
                        "argument {}: ignored explicit argument {}",
                        action_name(action),
                        repr(&explicit)
                    ));
                }
            }
            None => {
                let start = start_index + 1;
                if !action.takes_value {
                    action_tuples.push((action, None));
                    return Ok((start, action_tuples));
                }
                if pattern.get(start) != Some(&b'A') {
                    return Err(format!(
                        "argument {}: expected one argument",
                        action_name(action)
                    ));
                }
                action_tuples.push((action, Some(arg_strings[start].clone())));
                return Ok((start + 1, action_tuples));
            }
        }
    }
}

// CPython 3.13, Lib/argparse.py: def parse_args(self, args=None, namespace=None)
pub fn parse_args(arg_strings: &[String], home: &str, columns: Option<&str>) -> Parsed {
    let columns = terminal_columns(columns);
    let error = |message: String| Parsed::Exit {
        code: 2,
        stdout: String::new(),
        stderr: format!("{}{PROG}: error: {message}\n", usage(columns)),
    };
    let mut arguments = Arguments {
        stdio: false,
        host: "127.0.0.1".to_string(),
        port: PyInt::from_i128(18795),
        token_file: format!("{home}/.config/agiw/orchestrator-mcp.token"),
        no_auth: false,
        allow_origins: None,
        root: format!("{home}/pending-review/dot-orchestrator"),
        free_pool_call: None,
        fleet_config: Vec::new(),
        gh: "gh".to_string(),
        repos: None,
    };
    let mut option_string_indices: Vec<Option<Vec<OptionTuple>>> = Vec::new();
    let mut pattern: Vec<u8> = Vec::new();
    let mut separated = false;
    for arg in arg_strings {
        if separated {
            pattern.push(b'A');
            option_string_indices.push(None);
        } else if arg == "--" {
            separated = true;
            pattern.push(b'-');
            option_string_indices.push(None);
        } else {
            let tuples = parse_optional(arg);
            pattern.push(if tuples.is_some() { b'O' } else { b'A' });
            option_string_indices.push(tuples);
        }
    }
    let mut extras: Vec<String> = Vec::new();
    let mut start_index = 0;
    let max_option_string_index = option_string_indices.iter().rposition(Option::is_some);
    while max_option_string_index.is_some_and(|max| start_index <= max) {
        let next = (start_index..arg_strings.len())
            .find(|index| option_string_indices[*index].is_some())
            .expect("an option remains");
        extras.extend_from_slice(&arg_strings[start_index..next]);
        let tuples = option_string_indices[next].clone().expect("option");
        let (stop, action_tuples) =
            match consume_optional(arg_strings, &pattern, next, &tuples, &mut extras) {
                Ok(consumed) => consumed,
                Err(message) => return error(message),
            };
        for (action, value) in action_tuples {
            if action.dest == Dest::Help {
                return Parsed::Exit {
                    code: 0,
                    stdout: format_help(columns),
                    stderr: String::new(),
                };
            }
            if let Err(message) = store(&mut arguments, action.dest, value) {
                return error(message);
            }
        }
        start_index = stop;
    }
    extras.extend_from_slice(&arg_strings[start_index..]);
    if !extras.is_empty() {
        return error(format!("unrecognized arguments: {}", extras.join(" ")));
    }
    Parsed::Namespace(arguments)
}
