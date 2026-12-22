use crate::json::PyStr;
use crate::py_int::PyInt;
use crate::python_str::{
    decimal_value, float_from_str, fs_repr as repr, fs_text, int_digits, int_from_str, strip,
};
use crate::textwrap;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    None,
    Bool(bool),
    Str(PyStr),
    Int(PyInt),
    Float(f64),
    List(Vec<Value>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Help,
    Version(&'static str),
    StoreTrue,
    Store,
    ZeroOrMore,
    OneOrMore,
    Append,
    Parsers,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Type {
    Str,
    Port,
    Int,
    Float,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Help {
    Absent,
    Text(String),
    Suppress,
}

#[derive(Clone, Debug)]
pub struct Action {
    pub option_strings: Vec<String>,
    pub dest: String,
    pub metavar: Option<String>,
    pub exclusive_group: Option<&'static str>,
    pub kind: Kind,
    pub type_func: Type,
    pub choices: Option<Vec<String>>,
    pub required: bool,
    pub help: Help,
    pub default: Option<Value>,
}

#[derive(Clone, Debug)]
pub struct Command {
    pub name: String,
    pub help: Option<String>,
    pub parser: ArgumentParser,
}

#[derive(Clone, Debug)]
pub struct ArgumentParser {
    pub prog: String,
    pub description: Option<String>,
    pub actions: Vec<Action>,
    pub commands: Vec<Command>,
}

pub type Namespace = BTreeMap<String, Value>;

type ActionTuples = Vec<(usize, Vec<PyStr>)>;

impl Value {
    // CPython 3.13, Lib/argparse.py: class Namespace(_AttributeHolder) attribute of bool
    pub fn as_bool(&self) -> bool {
        match self {
            Value::Bool(value) => *value,
            other => panic!("expected bool, got {other:?}"),
        }
    }

    // CPython 3.13, Lib/argparse.py: class Namespace(_AttributeHolder) attribute of str or None
    pub fn as_str(&self) -> Option<&str> {
        self.as_pystr().and_then(PyStr::as_str)
    }

    // CPython 3.13, Lib/argparse.py: class Namespace(_AttributeHolder) attribute of str or None
    pub fn as_pystr(&self) -> Option<&PyStr> {
        match self {
            Value::None => None,
            Value::Str(value) => Some(value),
            other => panic!("expected str, got {other:?}"),
        }
    }

    // CPython 3.13, Lib/argparse.py: class Namespace(_AttributeHolder) attribute of int
    pub fn as_int(&self) -> &PyInt {
        match self {
            Value::Int(value) => value,
            other => panic!("expected int, got {other:?}"),
        }
    }

    // CPython 3.13, Lib/argparse.py: class Namespace(_AttributeHolder) attribute of float
    pub fn as_float(&self) -> f64 {
        match self {
            Value::Float(value) => *value,
            other => panic!("expected float, got {other:?}"),
        }
    }

    // CPython 3.13, Lib/argparse.py: class Namespace(_AttributeHolder) attribute of list[str] or None
    pub fn as_strings(&self) -> Option<Vec<PyStr>> {
        match self {
            Value::None => None,
            Value::List(items) => Some(
                items
                    .iter()
                    .map(|item| item.as_pystr().expect("str item").clone())
                    .collect(),
            ),
            other => panic!("expected list, got {other:?}"),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Namespace(Namespace),
    Exit {
        code: u8,
        stdout: String,
        stderr: String,
    },
}

struct ParseState<'a> {
    namespace: &'a mut Namespace,
    unrecognized: Vec<PyStr>,
    seen: Vec<usize>,
    positionals: Vec<usize>,
    columns: i128,
}

enum Failure {
    Argument(String),
    Exit(Parsed),
}

#[derive(Clone)]
struct OptionTuple {
    action: Option<usize>,
    option_string: String,
    sep: Option<String>,
    explicit_arg: Option<PyStr>,
}

// CPython 3.13, Lib/argparse.py: def _get_action_name(argument)
fn action_name(action: &Action) -> String {
    if action.option_strings.is_empty() {
        action
            .metavar
            .clone()
            .unwrap_or_else(|| action.dest.clone())
    } else {
        action.option_strings.join("/")
    }
}

// CPython 3.13, Lib/shutil.py: def get_terminal_size(fallback=(80, 24))
pub fn terminal_columns(columns: Option<&str>) -> i128 {
    match columns.and_then(int_from_str) {
        Some(value) if value > 0 => value.min(1 << 64),
        _ => 80,
    }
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

// CPython 3.13, Lib/argparse.py: help = self._long_break_matcher.sub('\n\n', help)
fn collapse_long_breaks(text: &str) -> String {
    let mut out = String::new();
    let mut run = 0;
    for c in text.chars() {
        if c == '\n' {
            run += 1;
            if run <= 2 {
                out.push(c);
            }
        } else {
            run = 0;
            out.push(c);
        }
    }
    out
}

// CPython 3.13, Lib/argparse.py: self._whitespace_matcher = _re.compile(r'\s+', _re.ASCII)
fn collapse_whitespace(text: &str) -> String {
    let mut out = String::new();
    let mut in_space = false;
    for c in text.chars() {
        if matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}') {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(c);
            in_space = false;
        }
    }
    out
}

// CPython 3.13, Lib/argparse.py: def _split_lines(self, text, width)
fn wrap_help(text: &PyStr, width: i128) -> Vec<PyStr> {
    let normalized = text.map_utf8(collapse_whitespace).strip();
    let shape = fs_text(&normalized, Some(char::REPLACEMENT_CHARACTER));
    let mut offset = 0;
    let mut rest = shape.as_str();
    textwrap::wrap(&shape, width, "", "")
        .into_iter()
        .map(|line| {
            let width = line.chars().count();
            if let Some((skipped, tail)) = rest.split_once(line.as_str()) {
                offset += skipped.chars().count();
                rest = tail;
            }
            let part = normalized.slice(offset, offset + width);
            offset += width;
            part
        })
        .collect()
}

impl Action {
    // CPython 3.13, Lib/argparse.py: def _get_optional_kwargs(self, *args, **kwargs)
    fn optional(option_strings: &[&str], kind: Kind) -> Action {
        let long = option_strings
            .iter()
            .find(|option| option.starts_with("--"))
            .unwrap_or(&option_strings[0]);
        Action {
            option_strings: option_strings.iter().map(|s| s.to_string()).collect(),
            dest: long.trim_start_matches('-').replace('-', "_"),
            metavar: None,
            exclusive_group: None,
            kind,
            type_func: Type::Str,
            choices: None,
            required: false,
            help: Help::Absent,
            default: match kind {
                Kind::Help | Kind::Version(_) => None,
                Kind::StoreTrue => Some(Value::Bool(false)),
                _ => Some(Value::None),
            },
        }
    }

    // CPython 3.13, Lib/argparse.py: Action.nargs as 0 for _HelpAction and _StoreTrueAction
    fn takes_value(&self) -> bool {
        matches!(self.kind, Kind::Store | Kind::Append | Kind::OneOrMore)
    }
}

impl ArgumentParser {
    // CPython 3.13, Lib/argparse.py: ArgumentParser.__init__(self, prog=None, usage=None, description=None, ...)
    pub fn new(prog: &str, description: Option<&str>) -> ArgumentParser {
        let mut help = Action::optional(&["-h", "--help"], Kind::Help);
        help.help = Help::Text("show this help message and exit".to_string());
        ArgumentParser {
            prog: prog.to_string(),
            description: description.map(str::to_string),
            actions: vec![help],
            commands: Vec::new(),
        }
    }

    // CPython 3.13, Lib/argparse.py: def add_argument(self, *args, **kwargs)
    pub fn add_argument(&mut self, option_strings: &[&str], kind: Kind) -> &mut Action {
        assert!(kind != Kind::Parsers && kind != Kind::Help);
        let mut action = Action::optional(option_strings, kind);
        if kind == Kind::ZeroOrMore {
            assert_eq!(option_strings.len(), 1);
            action.option_strings.clear();
            action.default = Some(Value::List(Vec::new()));
        } else if kind == Kind::Store
            && option_strings.len() == 1
            && !option_strings[0].starts_with('-')
        {
            action.option_strings.clear();
            action.dest = option_strings[0].to_owned();
            action.required = true;
        }
        self.actions.push(action);
        self.actions.last_mut().expect("action")
    }

    // CPython 3.13, Lib/argparse.py: def add_subparsers(self, **kwargs)
    pub fn add_subparsers(&mut self, dest: &str, required: bool) {
        assert!(self
            .actions
            .iter()
            .all(|action| action.kind != Kind::Parsers));
        self.actions.push(Action {
            option_strings: Vec::new(),
            dest: dest.to_string(),
            metavar: None,
            exclusive_group: None,
            kind: Kind::Parsers,
            type_func: Type::Str,
            choices: None,
            required,
            help: Help::Absent,
            default: Some(Value::None),
        });
    }

    // CPython 3.13, Lib/argparse.py: def add_parser(self, name, *, deprecated=False, **kwargs)
    pub fn add_parser(&mut self, name: &str, help: Option<&str>) -> &mut ArgumentParser {
        assert!(self
            .actions
            .iter()
            .any(|action| action.kind == Kind::Parsers));
        assert!(self.commands.iter().all(|command| command.name != name));
        let prog = format!("{} {name}", self.prog);
        self.commands.push(Command {
            name: name.to_string(),
            help: help.map(str::to_string),
            parser: ArgumentParser::new(&prog, None),
        });
        &mut self.commands.last_mut().expect("command").parser
    }

    // CPython 3.13, Lib/argparse.py: def _metavar_formatter(self, action, default_metavar)
    fn metavar(&self, action: &Action) -> String {
        if let Some(text) = &action.metavar {
            return text.clone();
        }
        if action.kind == Kind::Parsers {
            let names: Vec<&str> = self.commands.iter().map(|c| c.name.as_str()).collect();
            return format!("{{{}}}", names.join(","));
        }
        match &action.choices {
            Some(choices) => format!("{{{}}}", choices.join(",")),
            None if action.option_strings.is_empty() => action.dest.clone(),
            None => action.dest.to_uppercase(),
        }
    }

    // CPython 3.13, Lib/argparse.py: def _format_args(self, action, default_metavar)
    fn format_args(&self, action: &Action) -> String {
        if action.kind == Kind::Parsers {
            format!("{} ...", self.metavar(action))
        } else if action.kind == Kind::ZeroOrMore {
            format!("[{} ...]", self.metavar(action))
        } else if action.kind == Kind::OneOrMore {
            let name = self.metavar(action);
            format!("{name} [{name} ...]")
        } else if action.option_strings.is_empty() && !action.required {
            format!("[{}]", self.metavar(action))
        } else {
            self.metavar(action)
        }
    }

    // CPython 3.13, Lib/argparse.py: def _format_action_invocation(self, action)
    fn invocation(&self, action: &Action) -> String {
        if action.option_strings.is_empty() {
            self.metavar(action)
        } else if action.takes_value() {
            format!(
                "{} {}",
                action.option_strings.join(", "),
                self.format_args(action)
            )
        } else {
            action.option_strings.join(", ")
        }
    }

    // CPython 3.13, Lib/argparse.py: def _get_actions_usage_parts_with_split(self, actions, groups, opt_count=None)
    fn usage_part(&self, action: &Action) -> Option<String> {
        if action.help == Help::Suppress {
            return None;
        }
        if action.option_strings.is_empty() {
            return Some(self.format_args(action));
        }
        let part = if action.takes_value() {
            format!("{} {}", action.option_strings[0], self.format_args(action))
        } else {
            action.option_strings[0].clone()
        };
        Some(if let Some(group) = action.exclusive_group {
            let mut members = self
                .actions
                .iter()
                .filter(|a| a.exclusive_group == Some(group) && a.help != Help::Suppress);
            let first = members.next().expect("exclusive option");
            let last = members.next_back().unwrap_or(first);
            let open = if first.dest == action.dest { "[" } else { "" };
            let close = if last.dest == action.dest { "]" } else { " |" };
            format!("{open}{part}{close}")
        } else if action.required {
            part
        } else {
            format!("[{part}]")
        })
    }

    // CPython 3.13, Lib/argparse.py: def _format_usage(self, usage, actions, groups, prefix)
    fn format_usage_text(&self, width: i128) -> String {
        let prefix = "usage: ";
        let prog = self.prog.as_str();
        let length = |text: &str| text.chars().count() as i128;
        let opt_parts: Vec<String> = self
            .actions
            .iter()
            .filter(|action| !action.option_strings.is_empty())
            .filter_map(|action| self.usage_part(action))
            .collect();
        let pos_parts: Vec<String> = self
            .actions
            .iter()
            .filter(|action| action.option_strings.is_empty())
            .filter_map(|action| self.usage_part(action))
            .collect();
        let action_usage = opt_parts
            .iter()
            .chain(&pos_parts)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        let usage = [prog.to_string(), action_usage]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let text_width = width;
        if length(prefix) + length(&usage) <= text_width {
            return format!("{prefix}{usage}\n\n");
        }
        let get_lines = |parts: &[String], indent: &str, prefix: Option<&str>| -> Vec<String> {
            let mut lines: Vec<String> = Vec::new();
            let mut line: Vec<&str> = Vec::new();
            let indent_length = length(indent);
            let mut line_len = prefix.map_or(indent_length - 1, |text| length(text) - 1);
            for part in parts {
                if line_len + 1 + length(part) > text_width && !line.is_empty() {
                    lines.push(format!("{indent}{}", line.join(" ")));
                    line.clear();
                    line_len = indent_length - 1;
                }
                line.push(part);
                line_len += length(part) + 1;
            }
            if !line.is_empty() {
                lines.push(format!("{indent}{}", line.join(" ")));
            }
            if prefix.is_some() {
                lines[0] = lines[0].chars().skip(indent.chars().count()).collect();
            }
            lines
        };
        let lines = if 4 * (length(prefix) + length(prog)) <= 3 * text_width {
            let indent = " ".repeat(prefix.len() + prog.chars().count() + 1);
            if !opt_parts.is_empty() {
                let mut with_prog = vec![prog.to_string()];
                with_prog.extend(opt_parts);
                let mut lines = get_lines(&with_prog, &indent, Some(prefix));
                lines.extend(get_lines(&pos_parts, &indent, None));
                lines
            } else if !pos_parts.is_empty() {
                let mut with_prog = vec![prog.to_string()];
                with_prog.extend(pos_parts);
                get_lines(&with_prog, &indent, Some(prefix))
            } else {
                vec![prog.to_string()]
            }
        } else {
            let indent = " ".repeat(prefix.len());
            let parts: Vec<String> = opt_parts.iter().chain(&pos_parts).cloned().collect();
            let mut lines = get_lines(&parts, &indent, None);
            if lines.len() > 1 {
                lines = get_lines(&opt_parts, &indent, None);
                lines.extend(get_lines(&pos_parts, &indent, None));
            }
            let mut with_prog = vec![prog.to_string()];
            with_prog.extend(lines);
            with_prog
        };
        format!("{prefix}{}\n\n", lines.join("\n"))
    }

    // CPython 3.13, Lib/argparse.py: def _format_action(self, action)
    fn format_action(
        &self,
        header: &str,
        help: Option<PyStr>,
        subactions: &[(String, PyStr)],
        layout: (i128, i128, i128),
        current_indent: i128,
    ) -> PyStr {
        let (width, max_help_position, action_max_length) = layout;
        let help_position = (action_max_length + 2).min(max_help_position);
        let help_width = (width - help_position).max(11);
        let action_width = help_position - current_indent - 2;
        let spaces = |count: i128| " ".repeat(usize::try_from(count).expect("indent"));
        let header_length = header.chars().count() as i128;
        let text = help.filter(|s| !s.is_empty());
        let mut parts = PyStr::new();
        let mut indent_first = 0;
        match text {
            None => parts.push_str(&format!("{}{header}\n", spaces(current_indent))),
            Some(_) if header_length <= action_width => {
                let pad = spaces(action_width - header_length);
                parts.push_str(&format!("{}{header}{pad}  ", spaces(current_indent)));
            }
            Some(_) => {
                parts.push_str(&format!("{}{header}\n", spaces(current_indent)));
                indent_first = help_position;
            }
        }
        match text {
            Some(text) if !text.strip().is_empty() => {
                assert!(!text.contains("%"), "help text needs % expansion");
                for (i, line) in wrap_help(&text, help_width).iter().enumerate() {
                    parts.push_str(&spaces(if i == 0 { indent_first } else { help_position }));
                    parts.append(line);
                    parts.push('\n');
                }
            }
            _ if !parts.ends_with("\n") => parts.push('\n'),
            _ => {}
        }
        for (name, help) in subactions {
            parts.append(&self.format_action(
                name,
                Some(help.clone()),
                &[],
                layout,
                current_indent + 2,
            ));
        }
        parts
    }

    // CPython 3.13, Lib/argparse.py: def _get_subactions(self)
    fn subactions(&self, action: &Action) -> Vec<(String, PyStr)> {
        if action.kind != Kind::Parsers {
            return Vec::new();
        }
        self.commands
            .iter()
            .filter_map(|command| {
                command
                    .help
                    .as_ref()
                    .map(|help| (command.name.clone(), PyStr::from(help)))
            })
            .collect()
    }

    // CPython 3.13, Lib/argparse.py: def format_help(self)
    pub fn format_help(&self, columns: i128) -> String {
        self.format_help_text(columns, None)
            .into_string()
            .expect("scalar help")
    }

    // CPython 3.13, Lib/argparse.py: def format_help(self)
    pub(crate) fn format_help_text(
        &self,
        columns: i128,
        override_help: Option<(&str, PyStr)>,
    ) -> PyStr {
        let width = columns - 2;
        let max_help_position = 24.min((width - 20).max(4));
        let visible: Vec<&Action> = self
            .actions
            .iter()
            .filter(|action| action.help != Help::Suppress)
            .collect();
        let action_max_length = visible
            .iter()
            .flat_map(|action| {
                std::iter::once(self.invocation(action).chars().count() as i128 + 2).chain(
                    self.subactions(action)
                        .into_iter()
                        .map(|(name, _)| name.chars().count() as i128 + 4),
                )
            })
            .max()
            .unwrap_or(0);
        let layout = (width, max_help_position, action_max_length);
        let mut text = PyStr::from(self.format_usage_text(width));
        if let Some(description) = &self.description {
            assert!(
                !description.contains("%(prog)"),
                "description needs % expansion"
            );
            let text_width = width.max(11);
            text.push_str(&textwrap::fill(
                strip(&collapse_whitespace(description)),
                text_width,
                "",
                "",
            ));
            text.push_str("\n\n");
        }
        for (heading, positional) in [("positional arguments", true), ("options", false)] {
            let items: Vec<PyStr> = visible
                .iter()
                .filter(|action| action.option_strings.is_empty() == positional)
                .map(|action| {
                    let help = match (&override_help, &action.help) {
                        (Some((dest, text)), _) if *dest == action.dest => Some(text.clone()),
                        (_, Help::Text(text)) => Some(PyStr::from(text)),
                        _ => None,
                    };
                    self.format_action(
                        &self.invocation(action),
                        help,
                        &self.subactions(action),
                        layout,
                        2,
                    )
                })
                .collect();
            if !items.is_empty() {
                text.push_str(&format!("\n{heading}:\n"));
                text.append(&PyStr::join(&items, ""));
                text.push('\n');
            }
        }
        let text = text.map_utf8(collapse_long_breaks);
        let first = text.codepoints().take_while(|&c| c == 10).count();
        let last = text.len() - text.codepoints().rev().take_while(|&c| c == 10).count();
        text.slice(first, last) + "\n"
    }

    // CPython 3.13, Lib/argparse.py: def format_usage(self)
    pub fn format_usage(&self, columns: i128) -> String {
        self.format_usage_text(columns - 2)
            .trim_matches('\n')
            .to_string()
            + "\n"
    }

    // CPython 3.13, Lib/argparse.py: def error(self, message)
    pub(crate) fn error(&self, message: &str, columns: i128) -> Parsed {
        Parsed::Exit {
            code: 2,
            stdout: String::new(),
            stderr: format!(
                "{}{}: error: {message}\n",
                self.format_usage(columns),
                self.prog
            ),
        }
    }

    // CPython 3.13, Lib/argparse.py: _ActionsContainer._option_string_actions
    fn option_string_action(&self, option_string: &str) -> Option<usize> {
        self.actions
            .iter()
            .position(|action| action.option_strings.iter().any(|s| s == option_string))
    }

    // CPython 3.13, Lib/argparse.py: def _get_option_tuples(self, option_string)
    fn option_tuples(&self, arg: &PyStr, equal: Option<usize>) -> Vec<OptionTuple> {
        let (option_prefix, sep, explicit_arg) = match equal {
            Some(at) => (
                arg.slice(0, at),
                Some("=".to_string()),
                Some(arg.slice(at + 1, arg.len())),
            ),
            None => (arg.clone(), None, None),
        };
        let short = arg.slice(0, 2);
        let mut result = Vec::new();
        for (index, action) in self.actions.iter().enumerate() {
            for option_string in &action.option_strings {
                if short != "--" && short == *option_string {
                    result.push(OptionTuple {
                        action: Some(index),
                        option_string: option_string.clone(),
                        sep: Some(String::new()),
                        explicit_arg: Some(arg.slice(2, arg.len())),
                    });
                } else if option_prefix
                    .as_str()
                    .is_some_and(|prefix| option_string.starts_with(prefix))
                {
                    result.push(OptionTuple {
                        action: Some(index),
                        option_string: option_string.clone(),
                        sep: sep.clone(),
                        explicit_arg: explicit_arg.clone(),
                    });
                }
            }
        }
        result
    }

    // CPython 3.13, Lib/argparse.py: def _parse_optional(self, arg_string)
    fn parse_optional(&self, arg: &PyStr) -> Option<Vec<OptionTuple>> {
        if !arg.starts_with("-") {
            return None;
        }
        if let Some(action) = arg.as_str().and_then(|s| self.option_string_action(s)) {
            return Some(vec![OptionTuple {
                action: Some(action),
                option_string: arg.as_str().expect("known option").to_owned(),
                sep: None,
                explicit_arg: None,
            }]);
        }
        if arg.len() == 1 {
            return None;
        }
        let equal = arg.codepoints().position(|c| c == u32::from('='));
        if let Some(at) = equal {
            let option = arg.slice(0, at);
            if let Some(action) = option.as_str().and_then(|s| self.option_string_action(s)) {
                return Some(vec![OptionTuple {
                    action: Some(action),
                    option_string: option.into_string().expect("known option"),
                    sep: Some("=".to_string()),
                    explicit_arg: Some(arg.slice(at + 1, arg.len())),
                }]);
            }
        }
        let tuples = self.option_tuples(arg, equal);
        if !tuples.is_empty() {
            return Some(tuples);
        }
        if arg.as_str().is_some_and(looks_like_negative_number) || arg.contains(" ") {
            return None;
        }
        Some(vec![OptionTuple {
            action: None,
            option_string: fs_text(arg, None),
            sep: None,
            explicit_arg: None,
        }])
    }

    // CPython 3.13, Lib/argparse.py: def _get_value(self, action, arg_string)
    fn get_value(action: &Action, arg_string: &PyStr) -> Result<Value, Failure> {
        let invalid = |type_name: &str| {
            Failure::Argument(format!(
                "argument {}: invalid {type_name} value: {}",
                action_name(action),
                repr(arg_string)
            ))
        };
        let value = match action.type_func {
            Type::Str => Value::Str(arg_string.clone()),
            Type::Port => {
                let text = arg_string.as_str().ok_or_else(|| invalid("parse_port"))?;
                let port =
                    crate::server::cli::parse_port(text).map_err(|error| match error.class {
                        "ValueError" => invalid("parse_port"),
                        "ArgumentTypeError" => Failure::Argument(format!(
                            "argument {}: {}",
                            action_name(action),
                            error
                                .message
                                .as_str()
                                .expect("fixed port validation message")
                        )),
                        other => panic!("unexpected port error {other}"),
                    })?;
                Value::Int(PyInt::from_i128(i128::from(port)))
            }
            Type::Int => {
                let (negative, digits) = arg_string
                    .as_str()
                    .and_then(int_digits)
                    .ok_or_else(|| invalid("int"))?;
                Value::Int(PyInt::from_digits(negative, &digits))
            }
            Type::Float => Value::Float(
                arg_string
                    .as_str()
                    .and_then(float_from_str)
                    .ok_or_else(|| invalid("float"))?,
            ),
        };
        if let (Some(choices), Value::Str(text)) = (&action.choices, &value) {
            if !choices.iter().any(|choice| text == choice) {
                return Err(Self::invalid_choice(action, text, choices));
            }
        }
        Ok(value)
    }

    // CPython 3.13, Lib/argparse.py: def _check_value(self, action, value)
    fn invalid_choice(action: &Action, value: &PyStr, choices: &[String]) -> Failure {
        let listed: Vec<String> = choices.iter().map(repr).collect();
        Failure::Argument(format!(
            "argument {}: invalid choice: {} (choose from {})",
            action_name(action),
            repr(value),
            listed.join(", ")
        ))
    }

    // CPython 3.13, Lib/argparse.py: def take_action(action, argument_strings, option_string=None)
    fn take_action(
        &self,
        index: usize,
        argument_strings: &[PyStr],
        state: &mut ParseState,
    ) -> Result<(), Failure> {
        let action = &self.actions[index];
        if let Some(group) = action.exclusive_group {
            if let Some(&prior) = state
                .seen
                .iter()
                .find(|&&i| i != index && self.actions[i].exclusive_group == Some(group))
            {
                return Err(Failure::Argument(format!(
                    "argument {}: not allowed with argument {}",
                    action_name(action),
                    action_name(&self.actions[prior])
                )));
            }
        }
        state.seen.push(index);
        let namespace = &mut *state.namespace;
        match action.kind {
            Kind::Version(version) => Err(Failure::Exit(Parsed::Exit {
                code: 0,
                stdout: textwrap::fill(version, (state.columns - 2).max(11), "", "") + "\n",
                stderr: String::new(),
            })),
            Kind::Help => Err(Failure::Exit(Parsed::Exit {
                code: 0,
                stdout: self.format_help(state.columns),
                stderr: String::new(),
            })),
            Kind::StoreTrue => {
                namespace.insert(action.dest.clone(), Value::Bool(true));
                Ok(())
            }
            Kind::Store => {
                let value = Self::get_value(action, &argument_strings[0])?;
                namespace.insert(action.dest.clone(), value);
                Ok(())
            }
            Kind::ZeroOrMore | Kind::OneOrMore => {
                let values = argument_strings
                    .iter()
                    .map(|arg| Self::get_value(action, arg))
                    .collect::<Result<_, _>>()?;
                namespace.insert(action.dest.clone(), Value::List(values));
                Ok(())
            }
            Kind::Append => {
                let value = Self::get_value(action, &argument_strings[0])?;
                let mut items = match namespace.get(&action.dest) {
                    Some(Value::List(items)) => items.clone(),
                    _ => Vec::new(),
                };
                items.push(value);
                namespace.insert(action.dest.clone(), Value::List(items));
                Ok(())
            }
            Kind::Parsers => {
                let parser_name = &argument_strings[0];
                let Some(command) = self.commands.iter().find(|c| &c.name == parser_name) else {
                    let names: Vec<String> = self.commands.iter().map(|c| c.name.clone()).collect();
                    return Err(Self::invalid_choice(action, parser_name, &names));
                };
                namespace.insert(action.dest.clone(), Value::Str(parser_name.clone()));
                let (subnamespace, extras) = command
                    .parser
                    .parse_known_args(&argument_strings[1..], state.columns)
                    .map_err(Failure::Exit)?;
                namespace.extend(subnamespace);
                state.unrecognized.extend(extras);
                Ok(())
            }
        }
    }

    // CPython 3.13, Lib/argparse.py: def consume_optional(start_index)
    fn consume_optional(
        &self,
        arg_strings: &[PyStr],
        pattern: &[u8],
        start_index: usize,
        tuples: &[OptionTuple],
        extras: &mut Vec<PyStr>,
    ) -> Result<(usize, ActionTuples), Failure> {
        if tuples.len() > 1 {
            let matches: Vec<&str> = tuples.iter().map(|t| t.option_string.as_str()).collect();
            return Err(Failure::Argument(format!(
                "ambiguous option: {} could match {}",
                fs_text(&arg_strings[start_index], None),
                matches.join(", ")
            )));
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
        let ignored = |action: usize, explicit: &PyStr| {
            Failure::Argument(format!(
                "argument {}: ignored explicit argument {}",
                action_name(&self.actions[action]),
                repr(explicit)
            ))
        };
        let mut action_tuples = Vec::new();
        loop {
            let takes_value = self.actions[action].takes_value();
            match explicit_arg.take() {
                Some(explicit) => {
                    let second = option_string.chars().nth(1).expect("option string");
                    if !takes_value && second != '-' && !explicit.is_empty() {
                        if sep.as_deref().is_some_and(|s| !s.is_empty())
                            || explicit.starts_with("-")
                        {
                            return Err(ignored(action, &explicit));
                        }
                        action_tuples.push((action, Vec::new()));
                        let first = explicit.slice(0, 1);
                        let Some(first) = first.as_str() else {
                            extras.push(PyStr::from("-") + &explicit);
                            return Ok((start_index + 1, action_tuples));
                        };
                        option_string = format!("-{first}");
                        let rest = explicit.slice(1, explicit.len());
                        match self.option_string_action(&option_string) {
                            Some(next) => {
                                action = next;
                                if rest.is_empty() {
                                    sep = None;
                                    explicit_arg = None;
                                } else if rest.starts_with("=") {
                                    sep = Some("=".to_string());
                                    explicit_arg = Some(rest.slice(1, rest.len()));
                                } else {
                                    sep = Some(String::new());
                                    explicit_arg = Some(rest);
                                }
                            }
                            None => {
                                extras.push(PyStr::from("-") + &explicit);
                                return Ok((start_index + 1, action_tuples));
                            }
                        }
                    } else if takes_value {
                        action_tuples.push((action, vec![explicit]));
                        return Ok((start_index + 1, action_tuples));
                    } else {
                        return Err(ignored(action, &explicit));
                    }
                }
                None => {
                    let start = start_index + 1;
                    if !takes_value {
                        action_tuples.push((action, Vec::new()));
                        return Ok((start, action_tuples));
                    }
                    if self.actions[action].kind == Kind::OneOrMore {
                        let count = pattern[start..].iter().take_while(|&&c| c == b'A').count();
                        if count == 0 {
                            return Err(Failure::Argument(format!(
                                "argument {}: expected at least one argument",
                                action_name(&self.actions[action])
                            )));
                        }
                        action_tuples.push((action, arg_strings[start..start + count].to_vec()));
                        return Ok((start + count, action_tuples));
                    }
                    if pattern.get(start) != Some(&b'A') {
                        return Err(Failure::Argument(format!(
                            "argument {}: expected one argument",
                            action_name(&self.actions[action])
                        )));
                    }
                    action_tuples.push((action, vec![arg_strings[start].clone()]));
                    return Ok((start + 1, action_tuples));
                }
            }
        }
    }

    // CPython 3.13, Lib/argparse.py: def consume_positionals(start_index)
    fn consume_positionals(
        &self,
        arg_strings: &[PyStr],
        pattern: &[u8],
        start_index: usize,
        state: &mut ParseState,
    ) -> Result<usize, Failure> {
        let Some(&index) = state.positionals.first() else {
            return Ok(start_index);
        };
        let selected = &pattern[start_index..];
        if self.actions[index].kind == Kind::ZeroOrMore {
            let count = selected.iter().take_while(|&&c| c != b'O').count();
            let mut args = arg_strings[start_index..start_index + count].to_vec();
            if let Some(split) = selected[..count].iter().position(|&c| c == b'-') {
                args.remove(split);
            }
            state.positionals.remove(0);
            self.take_action(index, &args, state)?;
            return Ok(start_index + count);
        }
        let dashes = selected.iter().take_while(|c| **c == b'-').count();
        if selected.get(dashes) != Some(&b'A') {
            if self.actions[index].kind == Kind::Store && !self.actions[index].required {
                return Ok(start_index + dashes);
            }
            return Ok(start_index);
        }
        if self.actions[index].kind == Kind::Store {
            let first = start_index + dashes;
            state.positionals.remove(0);
            self.take_action(index, &arg_strings[first..=first], state)?;
            let end = first + 1;
            return Ok(end + usize::from(pattern.get(end) == Some(&b'-')));
        }
        let mut args = arg_strings[start_index..].to_vec();
        if pattern[start_index] == b'-' {
            args.remove(0);
        }
        state.positionals.clear();
        self.take_action(index, &args, state)?;
        Ok(arg_strings.len())
    }

    // CPython 3.13, Lib/argparse.py: def _parse_known_args(self, arg_strings, namespace, intermixed)
    fn parse_known(
        &self,
        arg_strings: &[PyStr],
        state: &mut ParseState,
    ) -> Result<Vec<PyStr>, Failure> {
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
                let tuples = self.parse_optional(arg);
                pattern.push(if tuples.is_some() { b'O' } else { b'A' });
                option_string_indices.push(tuples);
            }
        }
        let mut extras: Vec<PyStr> = Vec::new();
        let mut start_index = 0;
        let max_option_string_index = option_string_indices.iter().rposition(Option::is_some);
        while max_option_string_index.is_some_and(|max| start_index <= max) {
            let next = (start_index..arg_strings.len())
                .find(|index| option_string_indices[*index].is_some())
                .expect("an option remains");
            if start_index != next {
                let end = self.consume_positionals(arg_strings, &pattern, start_index, state)?;
                if end > start_index {
                    start_index = end;
                    continue;
                }
            }
            extras.extend_from_slice(&arg_strings[start_index..next]);
            let tuples = option_string_indices[next].clone().expect("option");
            let (stop, action_tuples) =
                self.consume_optional(arg_strings, &pattern, next, &tuples, &mut extras)?;
            for (action, args) in action_tuples {
                self.take_action(action, &args, state)?;
            }
            start_index = stop;
        }
        let stop_index = self.consume_positionals(arg_strings, &pattern, start_index, state)?;
        extras.extend_from_slice(&arg_strings[stop_index..]);
        let required: Vec<String> = self
            .actions
            .iter()
            .enumerate()
            .filter(|(index, action)| action.required && !state.seen.contains(index))
            .map(|(_, action)| action_name(action))
            .collect();
        if !required.is_empty() {
            return Err(Failure::Argument(format!(
                "the following arguments are required: {}",
                required.join(", ")
            )));
        }
        Ok(extras)
    }

    // CPython 3.13, Lib/argparse.py: def parse_known_args(self, args=None, namespace=None)
    fn parse_known_args(
        &self,
        arg_strings: &[PyStr],
        columns: i128,
    ) -> Result<(Namespace, Vec<PyStr>), Parsed> {
        let mut namespace: Namespace = self
            .actions
            .iter()
            .filter_map(|action| Some((action.dest.clone(), action.default.clone()?)))
            .collect();
        let mut state = ParseState {
            namespace: &mut namespace,
            unrecognized: Vec::new(),
            seen: Vec::new(),
            positionals: (0..self.actions.len())
                .filter(|index| self.actions[*index].option_strings.is_empty())
                .collect(),
            columns,
        };
        let parsed = self.parse_known(arg_strings, &mut state);
        let unrecognized = state.unrecognized;
        match parsed {
            Ok(mut extras) => {
                extras.extend(unrecognized);
                Ok((namespace, extras))
            }
            Err(Failure::Argument(message)) => Err(self.error(&message, columns)),
            Err(Failure::Exit(exit)) => Err(exit),
        }
    }

    // CPython 3.13, Lib/argparse.py: def parse_args(self, args=None, namespace=None)
    pub fn parse_args(&self, arg_strings: &[String], columns: Option<&str>) -> Parsed {
        let args = arg_strings.iter().map(PyStr::from).collect::<Vec<_>>();
        self.parse_py_args(&args, columns)
    }

    // CPython 3.13, Lib/argparse.py: def parse_args(self, args=None, namespace=None)
    pub fn parse_py_args(&self, arg_strings: &[PyStr], columns: Option<&str>) -> Parsed {
        let columns = terminal_columns(columns);
        match self.parse_known_args(arg_strings, columns) {
            Ok((_, extras)) if !extras.is_empty() => self.error(
                &format!(
                    "unrecognized arguments: {}",
                    fs_text(&PyStr::join(&extras, " "), None)
                ),
                columns,
            ),
            Ok((namespace, _)) => Parsed::Namespace(namespace),
            Err(exit) => exit,
        }
    }
}
