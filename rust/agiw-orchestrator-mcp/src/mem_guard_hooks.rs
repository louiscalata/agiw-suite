use crate::json::Value;
use crate::mem_guard_common::GIB;

pub const HOOK_TRIGGER_SUBSTRINGS: &[&str] = &[
    "lms",
    "simctl",
    "Simulator",
    "iphonesimulator",
    "xcodebuild",
    "docker",
    "npm",
    "astra-review",
    "codex",
    "ollama",
    "mlx_lm",
    "Workflow",
    "Agent",
];

const VALUE_ERROR: &str = "VALUEERROR";
const OPERATORS: &str = "();<>|&";
const WHITESPACE: &str = " \t\r\n";
const XARGS_VALUES: &str = "-a -d -E -I -J -L -n -P -R -S -s --arg-file --delimiter --max-args \
    --max-chars --max-procs --process-slot-var";
const XCODEBUILD_INFO: &[&str] = &[
    "-version",
    "-list",
    "-showsdks",
    "-showBuildSettings",
    "-showdestinations",
    "-showTestPlans",
    "-help",
    "-usage",
    "-h",
    "--help",
];

#[derive(Clone, Copy)]
struct Options {
    values: &'static str,
    flags: &'static str,
}

const DOCKER: Options = Options {
    values: "--config --context -c --host -H --log-level -l --tlscacert --tlscert --tlskey",
    flags: "--debug -D --tls --tlsverify --version -v",
};
const COMPOSE: Options = Options {
    values: "--ansi --env-file --file -f --parallel --profile --project-directory --project-name -p --progress",
    flags: "--all-resources --compatibility --dry-run --verbose --version",
};
const DOCKER_RUN: Options = Options {
    values: "--add-host --annotation --attach -a --blkio-weight --blkio-weight-device --cap-add --cap-drop \
        --cgroup-parent --cgroupns --cidfile --cpu-period --cpu-quota --cpu-rt-period --cpu-rt-runtime \
        --cpu-shares -c --cpus --cpuset-cpus --cpuset-mems --device --device-cgroup-rule --device-read-bps \
        --device-read-iops --device-write-bps --device-write-iops --dns --dns-option --dns-search --domainname \
        --entrypoint --env -e --env-file --expose --gpus --group-add --health-cmd --health-interval \
        --health-retries --health-start-interval --health-start-period --health-timeout --hostname -h \
        --init-path --ip --ip6 --ipc --isolation --label -l --label-file --link --link-local-ip --log-driver \
        --log-opt --mac-address --memory -m --memory-reservation --memory-swap --memory-swappiness --mount \
        --name --network --network-alias --oom-score-adj --pid --pids-limit --platform --publish -p --pull \
        --restart --runtime --security-opt --shm-size --stop-signal --stop-timeout --storage-opt --sysctl \
        --tmpfs --ulimit --user -u --userns --uts --volume -v --volume-driver --volumes-from --workdir -w",
    flags: "--detach -d --disable-content-trust --init --interactive -i --no-healthcheck --oom-kill-disable \
        --privileged --publish-all -P --quiet -q --read-only --rm --sig-proxy --tty -t",
};
const DOCKER_START: Options = Options {
    values: "--checkpoint --checkpoint-dir --detach-keys",
    flags: "--attach -a --interactive -i",
};
const COMPOSE_UP: Options = Options {
    values: "--attach --exit-code-from --no-attach --pull --scale --timeout -t --wait-timeout",
    flags: "--abort-on-container-exit --abort-on-container-failure --always-recreate-deps --attach-dependencies \
        --build --detach -d --force-recreate --menu --no-build --no-color --no-deps --no-log-prefix \
        --no-recreate --no-start --quiet-build --quiet-pull --remove-orphans --renew-anon-volumes -V \
        --timestamps --wait --watch -w --yes -y",
};
const COMPOSE_RUN: Options = Options {
    values: "--cap-add --cap-drop --entrypoint --env -e --env-from-file --label -l --name --publish -p --pull \
        --user -u --volume -v --workdir -w",
    flags: "--build --detach -d --interactive -i --no-TTY -T --no-deps --quiet -q --quiet-build --quiet-pull \
        --remove-orphans --rm --service-ports -P --tty -t --use-aliases",
};
const COMPOSE_RESTART: Options = Options {
    values: "--timeout -t",
    flags: "--no-deps",
};

pub type HookMatch = (String, &'static str);

// mem_guard.py: def hook_decide(payload, probes, cfg=None, gpu=None, publish=None)
pub fn hook_needs(category: &str) -> (i128, &'static str) {
    match category {
        "model" => (8 * GIB, "heavy"),
        "simulator" | "build" | "docker" => (4 * GIB, "heavy"),
        "review" | "agent" => (GIB, "light"),
        _ => panic!("unknown hook category"),
    }
}

// mem_guard.py: def _shell_text(command)
fn heredoc(command: &str) -> Option<(&str, bool, &str)> {
    let body = command.strip_prefix("<<")?;
    let strip_tabs = body.starts_with('-');
    let body = body
        .strip_prefix('-')
        .unwrap_or(body)
        .trim_start_matches([' ', '\t']);
    if let Some(quote @ ('\'' | '"')) = body.chars().next() {
        let (word, rest) = body[1..].split_once(quote)?;
        return (!word.contains('\n')).then_some((word, strip_tabs, rest));
    }
    let body = body.strip_prefix('\\').unwrap_or(body);
    let first = body.chars().next()?;
    if !first.is_ascii_alphabetic() && first != '_' {
        return None;
    }
    let end = body
        .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '.' | '-'))
        .unwrap_or(body.len());
    Some((&body[..end], strip_tabs, &body[end..]))
}

// mem_guard.py: def _shell_text(command)
pub fn shell_text(command: &str) -> String {
    shell_input(command, false, &mut Vec::new(), false)
}

fn backtick_body(body: &str) -> String {
    body.replace("\\`", "`").replace("\\\\", "\\")
}

fn input_substitutions(text: &str, out: &mut String, nested: &mut Vec<String>) {
    let (mut end, mut quote) = (None, None);
    let mut escaped = false;
    let (mut level, mut start) = (0usize, 0);
    for (i, ch) in text.char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' && quote != Some('\'') {
            escaped = true;
        } else if end.is_none() {
            if ch == '`' {
                end = Some(ch);
                start = i + 1;
            } else if text[i..].starts_with("$(") {
                end = Some(')');
                start = i + 2;
            }
        } else if let Some(delimiter) = quote {
            if ch == delimiter {
                quote = None;
            }
        } else if Some(ch) == end {
            level = level.saturating_sub(1);
            if level == 0 {
                let body = &text[start..i];
                if body.contains('`') {
                    nested.push(if ch == '`' {
                        backtick_body(body)
                    } else {
                        body.to_owned()
                    });
                }
                out.push('\n');
                out.push_str(body);
                end = None;
            }
        } else if end == Some(')') && ch == '(' {
            level += 1;
        } else if end == Some(')') && matches!(ch, '\'' | '"') {
            quote = Some(ch);
        }
    }
}

fn printed_words(body: &str) -> Option<String> {
    let words = crate::telemetry_live::shell_words(body)?;
    let (base, args) = words.split_first()?;
    let output = match base.rsplit('/').next()? {
        "echo" => if args.first().is_some_and(|arg| arg == "-n") {
            &args[1..]
        } else {
            args
        }
        .join(" "),
        "printf" => {
            let (mut fmt, mut args) = args.split_first()?;
            if fmt == "--" {
                (fmt, args) = args.split_first()?;
            }
            let fmt = fmt.replace(r"\n", " ").replace(r"\t", " ");
            if fmt.replace("%s", "").contains('%') {
                return None;
            }
            let width = fmt.matches("%s").count();
            let repeats = if width == 0 {
                1
            } else {
                args.len().div_ceil(width).max(1)
            };
            if repeats * fmt.chars().count() > 64 << 10 {
                return None;
            }
            let format = fmt.repeat(repeats);
            let mut parts = format.split("%s");
            let mut output = parts.next()?.to_owned();
            for (i, part) in parts.enumerate() {
                if let Some(value) = args.get(i) {
                    output.push_str(value);
                }
                output.push_str(part);
            }
            output
        }
        _ => return None,
    };
    (!output.is_empty() && !output.contains(['\'', '"', '\\'])).then_some(output)
}

fn printed_substitution(command: &str) -> Option<(String, &str)> {
    let (body, end) = if let Some(body) = command.strip_prefix('`') {
        (body, '`')
    } else {
        (command.strip_prefix("$(")?, ')')
    };
    let stop = body.find(|ch| "$`();&|<>*?[]{}~#\r\n".contains(ch))?;
    let rest = body[stop..].strip_prefix(end)?;
    Some((printed_words(&body[..stop])?, rest))
}

fn shell_input(mut command: &str, expand: bool, nested: &mut Vec<String>, printed: bool) -> String {
    let mut changed = false;
    let mut substitutions = String::new();
    let mut backtick: Option<&str> = None;
    let mut quoted = "";
    let mut out = String::with_capacity(command.len());
    let mut pending = Vec::new();
    let mut quote = None;
    let mut word_start = true;
    while let Some(ch) = command.chars().next() {
        let rest = &command[ch.len_utf8()..];
        if ch == '\\' && quote != Some("'") && !rest.is_empty() {
            let next = rest.chars().next().expect("escaped character");
            if next != '\n' || quote == Some("$'") {
                out.push(ch);
                out.push(next);
                word_start = false;
            }
            command = &rest[next.len_utf8()..];
            continue;
        }
        if let Some(delimiter) = quote {
            out.push(ch);
            if delimiter.ends_with(ch) {
                if expand && ch == '"' {
                    input_substitutions(
                        &quoted[..quoted.len() - command.len()],
                        &mut substitutions,
                        nested,
                    );
                }
                quote = None;
                word_start = false;
            }
            command = rest;
            continue;
        }
        if ch == '#' && word_start {
            command = &command[command.find('\n').unwrap_or(command.len())..];
            continue;
        }
        if printed {
            if let Some((output, after)) = printed_substitution(command) {
                out.push_str(&output);
                changed = true;
                word_start = false;
                command = after;
                continue;
            }
        }
        if expand && ch == '`' {
            if let Some(body) = backtick.take() {
                nested.push(backtick_body(&body[..body.len() - command.len()]));
            } else {
                backtick = Some(rest);
            }
        }
        if expand && command.starts_with("<<<") {
            out.push_str(" <<< ");
            command = &command[3..];
            word_start = true;
            continue;
        }
        if ch == '<' && !command.starts_with("<<<") {
            if let Some((word, strip_tabs, after)) = heredoc(command) {
                let unquoted = !command[..command.len() - after.len()].contains(['\'', '"', '\\'])
                    && after
                        .chars()
                        .next()
                        .is_none_or(|c| WHITESPACE.contains(c) || OPERATORS.contains(c));
                pending.push((word, strip_tabs, unquoted));
                out.push_str(" ; ");
                command = after;
                word_start = true;
                continue;
            }
        }
        if ch == '"' {
            quoted = rest;
        }
        quote = match ch {
            '\'' if out.ends_with('$') => Some("$'"),
            '\'' => Some("'"),
            '"' => Some("\""),
            _ => None,
        };
        out.push(ch);
        command = rest;
        word_start = WHITESPACE.contains(ch) || OPERATORS.contains(ch);
        if ch == '\n' {
            for (word, strip_tabs, unquoted) in pending.drain(..) {
                let body = command;
                while !command.is_empty() {
                    let (line, after) = command.split_once('\n').unwrap_or((command, ""));
                    command = after;
                    let line = if strip_tabs {
                        line.trim_start_matches('\t')
                    } else {
                        line
                    };
                    if line == word {
                        break;
                    }
                }
                if expand && unquoted {
                    input_substitutions(
                        &body[..body.len() - command.len()],
                        &mut substitutions,
                        nested,
                    );
                }
            }
        }
    }
    if printed && !changed {
        return String::new();
    }
    out.push_str(&substitutions);
    out
}

// mem_guard.py: def _simple_commands(command)
pub fn simple_commands(command: &str) -> Result<Vec<Vec<String>>, &'static str> {
    parse_commands(command, false, &mut Vec::new())
}

fn parse_commands(
    command: &str,
    expand: bool,
    nested: &mut Vec<String>,
) -> Result<Vec<Vec<String>>, &'static str> {
    let mut redirect = false;
    let text = shell_input(command, expand, nested, false).replace('\n', " ; ");
    let mut chars = text.chars().peekable();
    let mut commands = Vec::new();
    let mut current = Vec::new();
    let mut count = 0;
    while let Some(&first) = chars.peek() {
        if WHITESPACE.contains(first) {
            chars.next();
            continue;
        }
        count += 1;
        if count > 4096 {
            return Err(VALUE_ERROR);
        }
        let mut token = String::new();
        if OPERATORS.contains(first) {
            while let Some(c) = chars.next_if(|c| OPERATORS.contains(*c)) {
                token.push(c);
            }
        } else {
            while let Some(c) =
                chars.next_if(|c| !WHITESPACE.contains(*c) && !OPERATORS.contains(*c))
            {
                match c {
                    '\\' => token.push(chars.next().ok_or(VALUE_ERROR)?),
                    '\'' | '"' => loop {
                        let ch = chars.next().ok_or(VALUE_ERROR)?;
                        if ch == c {
                            break;
                        }
                        if c == '"' && ch == '\\' {
                            let escaped = chars.next().ok_or(VALUE_ERROR)?;
                            if !matches!(escaped, '"' | '\\') {
                                token.push('\\');
                            }
                            token.push(escaped);
                        } else {
                            token.push(ch);
                        }
                    },
                    _ => token.push(c),
                }
            }
        }
        let operator = !token.is_empty() && token.chars().all(|ch| OPERATORS.contains(ch));
        if redirect {
            redirect = false;
            if !operator {
                continue;
            }
        }
        if expand
            && matches!(
                token.as_str(),
                "<" | ">" | ">>" | "<<<" | "<>" | ">|" | ">&" | "<&" | "&>" | "&>>"
            )
        {
            if current.last().is_some_and(|word: &String| {
                !word.is_empty() && word.bytes().all(|c| c.is_ascii_digit())
            }) {
                current.pop();
            }
            redirect = true;
            continue;
        }
        if operator {
            if !current.is_empty() {
                commands.push(std::mem::take(&mut current));
            }
        } else {
            current.push(token);
        }
    }
    if !current.is_empty() {
        commands.push(current);
    }
    Ok(commands)
}

// mem_guard.py: def _command_args(args, value_options)
fn command_args<'a>(mut args: &'a [&'a str], value_options: &str) -> &'a [&'a str] {
    let takes_value = |arg: &str| {
        value_options
            .split_ascii_whitespace()
            .any(|name| name == arg)
    };
    while let Some((&option, rest)) = args.split_first() {
        if !option.starts_with('-') {
            break;
        }
        args = rest;
        if option == "--" {
            break;
        }
        let mut skip = takes_value(option);
        if !skip && !option.starts_with("--") {
            for (offset, ch) in option.char_indices().skip(1) {
                if takes_value(&format!("-{ch}")) {
                    skip = offset + ch.len_utf8() == option.len();
                    break;
                }
            }
        }
        if skip {
            args = args.get(1..).unwrap_or_default();
        }
    }
    args
}

// mem_guard.py: def _docker_client_help(args, value_options, flag_options, *, interspersed=False)
fn docker_client_help(
    args: &[&str],
    options: &[Options],
    interspersed: bool,
) -> Result<bool, &'static str> {
    let takes_value = |arg: &str| {
        options
            .iter()
            .any(|set| set.values.split_ascii_whitespace().any(|name| name == arg))
    };
    let is_flag = |arg: &str| {
        options
            .iter()
            .any(|set| set.flags.split_ascii_whitespace().any(|name| name == arg))
    };
    let mut args = args.iter().copied();
    while let Some(option) = args.next() {
        if option == "--" {
            return Ok(false);
        }
        if !option.starts_with('-') {
            if !interspersed {
                return Ok(false);
            }
            continue;
        }
        if option == "--help" {
            return Ok(true);
        }
        let name = option.split('=').next().expect("option name");
        if takes_value(name) {
            if !option.contains('=') {
                args.next().ok_or(VALUE_ERROR)?;
            }
        } else if !is_flag(name) {
            if option.starts_with("--") || option.chars().nth(2).is_none() {
                return Err(VALUE_ERROR);
            }
            for (offset, ch) in option.char_indices().skip(1) {
                let short = format!("-{ch}");
                if takes_value(&short) {
                    if offset + ch.len_utf8() == option.len() {
                        args.next().ok_or(VALUE_ERROR)?;
                    }
                    break;
                }
                if !is_flag(&short) {
                    return Err(VALUE_ERROR);
                }
            }
        }
    }
    Ok(false)
}

// mem_guard.py: def _docker_match(base, args)
fn docker_match(base: &str, args: &[&str]) -> Result<Option<HookMatch>, &'static str> {
    let global = if base == "docker" { DOCKER } else { COMPOSE };
    if docker_client_help(args, &[global], false)? {
        return Ok(None);
    }
    let mut remaining = command_args(args, global.values);
    if base == "docker" {
        if let Some(rest) = remaining.strip_prefix(&["container"]) {
            if docker_client_help(rest, &[], false)? {
                return Ok(None);
            }
            remaining = rest;
        }
        match remaining {
            [verb @ ("run" | "start"), rest @ ..] => {
                let options = if *verb == "run" {
                    DOCKER_RUN
                } else {
                    DOCKER_START
                };
                if docker_client_help(rest, &[options, DOCKER], *verb == "start")? {
                    return Ok(None);
                }
                return Ok(Some((format!("docker {verb}"), "docker")));
            }
            ["compose", rest @ ..] => {
                if docker_client_help(rest, &[COMPOSE], false)? {
                    return Ok(None);
                }
                remaining = command_args(rest, COMPOSE.values);
            }
            _ => return Ok(None),
        }
    }
    let Some((&verb, rest)) = remaining.split_first() else {
        return Ok(None);
    };
    let options = match verb {
        "up" => COMPOSE_UP,
        "run" => COMPOSE_RUN,
        "start" => Options {
            values: "",
            flags: "",
        },
        "restart" => COMPOSE_RESTART,
        _ => return Ok(None),
    };
    if docker_client_help(rest, &[options, COMPOSE, DOCKER], verb != "run")? {
        return Ok(None);
    }
    let prefix = if base == "docker" {
        "docker compose"
    } else {
        "docker-compose"
    };
    Ok(Some((format!("{prefix} {verb}"), "docker")))
}

// Split env -S escapes without looking up environment variables.
fn env_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote = None;
    let mut chars = text.chars();
    while let Some(mut ch) = chars.next() {
        if ch == '\\' {
            ch = chars.next()?;
            match (quote, ch) {
                (Some('\''), c) if !matches!(c, '\'' | '\\') => word.push('\\'),
                (None, 'c') => break,
                (None, '_') => ch = ' ',
                _ => {
                    word.push(match ch {
                        'f' => '\x0c',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'v' => '\x0b',
                        '_' => ' ',
                        c => c,
                    });
                    started = true;
                    continue;
                }
            }
        } else if quote == Some(ch) {
            quote = None;
            continue;
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
            started = true;
            continue;
        } else if quote.is_none() && ch == '#' && !started {
            break;
        }
        if quote.is_none() && matches!(ch, ' ' | '\t') {
            if started {
                words.push(std::mem::take(&mut word));
                started = false;
            }
        } else {
            word.push(ch);
            started = true;
        }
    }
    if started {
        words.push(word);
    }
    quote.is_none().then_some(words)
}

type Split = fn(&str) -> Option<Vec<String>>;

// mem_guard.py: def _match_simple(tokens, depth)
fn match_simple(
    mut tokens: &[&str],
    depth: usize,
    expand: Option<Split>,
) -> Result<Option<HookMatch>, &'static str> {
    let (base, args) = loop {
        let Some((&token, rest)) = tokens.split_first() else {
            return Ok(None);
        };
        let word = token.trim_start_matches(['`', '$']);
        tokens = rest;
        let assignment = word.split_once('=').is_some_and(|(name, _)| {
            name.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
                && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
        });
        if word.is_empty() || assignment {
            continue;
        }
        let wrapper = word.rsplit('/').next().expect("word basename");
        let values = match wrapper {
            "sudo" => {
                "-u -g -h -p -C -D -r -t -T -U -R --user --group --host --prompt \
                --close-from --chdir --chroot --role --type --command-timeout --other-user"
            }
            "env" => "-u -C -P -S -a --unset --chdir --split-string --argv0",
            "nice" => "-n --adjustment",
            "timeout" | "gtimeout" => "-s -k --signal --kill-after",
            "caffeinate" => "-t -w",
            "stdbuf" => "-i -o -e --input --output --error",
            "time" => "-o -f --output --format",
            "exec" => "-a",
            "nohup" | "command" | "then" | "do" | "else" | "elif" | "if" | "while" | "until"
            | "!" | "{" | "}" => "",
            _ => {
                let base = word
                    .trim_end_matches('`')
                    .rsplit('/')
                    .next()
                    .expect("command basename");
                let args: Vec<_> = tokens.iter().map(|arg| arg.trim_end_matches('`')).collect();
                break (base, args);
            }
        };
        while let Some((&option, rest)) = tokens.split_first() {
            if !option.starts_with('-') {
                break;
            }
            tokens = rest;
            if option == "--" {
                break;
            }
            // getopt: in `-iuNAME`, the first letter that takes a value owns the rest.
            let mut joined = None;
            if !option.starts_with("--") && option.len() > 2 {
                joined = option[1..]
                    .char_indices()
                    .find(|&(_, flag)| {
                        values
                            .split_ascii_whitespace()
                            .any(|value| value.len() == 2 && value.ends_with(flag))
                    })
                    .map(|(at, _)| format!("-{}", &option[1 + at..]));
            }
            let option = joined.as_deref().unwrap_or(option);
            if let Some(split) = expand.filter(|_| wrapper == "env") {
                let operand = if matches!(option, "-S" | "--split-string") {
                    let Some((&value, tail)) = rest.split_first() else {
                        return Ok(None);
                    };
                    tokens = tail;
                    Some(value)
                } else {
                    option
                        .strip_prefix("-S")
                        .or_else(|| option.strip_prefix("--split-string="))
                };
                if let Some(value) = operand {
                    let words = split(value).ok_or(VALUE_ERROR)?;
                    if depth >= 3 || words.len() + tokens.len() > 4096 {
                        return Err(VALUE_ERROR);
                    }
                    let mut nested = vec!["env"];
                    nested.extend(words.iter().map(String::as_str));
                    nested.extend_from_slice(tokens);
                    return match_simple(&nested, depth + 1, expand);
                }
            }
            if values.split_ascii_whitespace().any(|value| value == option) {
                tokens = rest.get(1..).unwrap_or_default();
            }
        }
        if matches!(wrapper, "timeout" | "gtimeout") {
            tokens = tokens.get(1..).unwrap_or_default();
        }
    };
    if matches!(base, "bash" | "sh" | "zsh" | "dash") {
        for pair in args.windows(2) {
            let arg = pair[0];
            if arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c') {
                if depth >= 3 {
                    return Err(VALUE_ERROR);
                }
                return match_command(pair[1], depth + 1);
            }
        }
        return Ok(None);
    }
    if matches!(base, "eval" | "xargs") {
        let nested = if base == "xargs" {
            command_args(&args, XARGS_VALUES)
        } else {
            args.strip_prefix(&["--"]).unwrap_or(&args)
        };
        if nested.is_empty() {
            return Ok(None);
        }
        if depth >= 3 {
            return Err(VALUE_ERROR);
        }
        if base == "eval" {
            return match_command(&nested.join(" "), depth + 1);
        }
        return match_simple(nested, depth + 1, expand);
    }
    if matches!(base, "docker" | "docker-compose") {
        return docker_match(base, &args);
    }
    if args.contains(&"--help") || args.contains(&"-h") {
        return Ok(None);
    }
    let mut plain = args.iter().copied().filter(|arg| !arg.starts_with('-'));
    let (what, category) = match base {
        "xcodebuild" if args.iter().any(|arg| XCODEBUILD_INFO.contains(arg)) => return Ok(None),
        "lms" if args.starts_with(&["load"]) => ("lms load", "model"),
        "lms" if args.starts_with(&["server", "start"]) => ("lms server start", "model"),
        "xcrun" if args.starts_with(&["simctl", "boot"]) => ("simctl boot", "simulator"),
        "simctl" if args.starts_with(&["boot"]) => ("simctl boot", "simulator"),
        "open"
            if args.windows(2).any(|pair| {
                let app = pair[1]
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .expect("app basename");
                (pair[0] == "-a" && matches!(app, "Simulator" | "Simulator.app"))
                    || (pair[0] == "-b" && pair[1] == "com.apple.iphonesimulator")
            }) =>
        {
            ("open Simulator", "simulator")
        }
        "xcodebuild" => ("xcodebuild", "build"),
        "npm" if plain.next() == Some("ci") => ("npm ci", "build"),
        "astra-review" => ("astra-review", "review"),
        "codex" if plain.by_ref().take(3).any(|arg| arg == "exec") => ("codex exec", "review"),
        "ollama" => match plain.next() {
            Some("run") => ("ollama run", "model"),
            Some("pull") => ("ollama pull", "model"),
            _ => return Ok(None),
        },
        _ if base.starts_with("mlx_lm")
            || (base.starts_with("python")
                && args.iter().take(4).any(|arg| arg.starts_with("mlx_lm"))) =>
        {
            ("mlx_lm", "model")
        }
        _ => return Ok(None),
    };
    Ok(Some((what.to_string(), category)))
}

// mem_guard.py: def _match_command(command, depth=0)
pub fn match_command(command: &str, depth: usize) -> Result<Option<HookMatch>, &'static str> {
    let mut nested = Vec::new();
    let mut best = match_pass(command, depth, None, &mut nested)?;
    // Quotes and backslashes vanish in the shell, so they must not hide the flag.
    let plain = command.replace(['\\', '\'', '"'], "");
    // `env -iS` has no "-S" in it. S is a flag unless an earlier env letter took it as a value.
    let joined_split = plain.contains("env")
        && plain.split_whitespace().any(|word| {
            word.strip_prefix('-')
                .filter(|flags| !flags.starts_with('-'))
                .and_then(|flags| flags.find(['u', 'C', 'P', 'a', 'S']).map(|at| (flags, at)))
                .is_some_and(|(flags, at)| flags.as_bytes()[at] == b'S')
        });
    let split_env = plain.contains("-S") || plain.contains("--split-string") || joined_split;
    if !split_env && !command.contains(['<', '>', '`']) && !command.contains("$(") {
        return Ok(best);
    }
    // Preserve matches from both earlier parses.
    let splitters: &[Split] = if split_env {
        &[crate::telemetry_live::shell_words, env_words]
    } else {
        &[crate::telemetry_live::shell_words]
    };
    let mut consider = |result: Result<Option<HookMatch>, &'static str>| {
        match result {
            Err(error) if best.is_none() => return Err(error),
            Ok(Some(new))
                if best
                    .as_ref()
                    .is_none_or(|old| hook_needs(new.1).0 > hook_needs(old.1).0) =>
            {
                best = Some(new)
            }
            _ => {}
        }
        Ok(())
    };
    for &split in splitters {
        nested.clear();
        consider(match_pass(command, depth, Some(split), &mut nested))?;
    }
    if command.contains("echo") || command.contains("printf") {
        let printed = shell_input(command, false, &mut Vec::new(), true);
        if !printed.is_empty() {
            consider(match_pass(
                &printed,
                depth,
                Some(crate::telemetry_live::shell_words),
                &mut Vec::new(),
            ))?;
        }
    }
    if !nested.is_empty() {
        consider(if depth >= 3 {
            Err(VALUE_ERROR)
        } else {
            match_command(&nested.join("\n"), depth + 1)
        })?;
    }
    Ok(best)
}

fn match_pass(
    command: &str,
    depth: usize,
    expand: Option<Split>,
    nested: &mut Vec<String>,
) -> Result<Option<HookMatch>, &'static str> {
    if crate::json::text::codepoints(command).count() > 64 << 10 {
        return Err(VALUE_ERROR);
    }
    let mut strongest: Option<HookMatch> = None;
    for tokens in parse_commands(command, expand.is_some(), nested)? {
        let words: Vec<_> = tokens.iter().map(String::as_str).collect();
        if let Some(found) = match_simple(&words, depth, expand)? {
            if strongest
                .as_ref()
                .is_none_or(|best| hook_needs(found.1).0 > hook_needs(best.1).0)
            {
                strongest = Some(found);
            }
        }
    }
    Ok(strongest)
}

// mem_guard.py: def _may_be_guarded(command)
pub fn may_be_guarded(command: &str) -> bool {
    let text = command.replace(['"', '\'', '\\'], "").to_lowercase();
    [
        "docker",
        "lms",
        "simctl",
        "simulator",
        "xcodebuild",
        "npm",
        "astra-review",
        "codex",
        "ollama",
        "mlx_lm",
    ]
    .iter()
    .any(|word| text.contains(word))
}

// mem_guard.py: def _shell_text(command)
fn shell_codepoints(command: &crate::json::PyStr) -> Result<String, &'static str> {
    if command.len() > 64 << 10 {
        return Ok(crate::python_str::fs_text(
            command,
            Some(char::REPLACEMENT_CHARACTER),
        ));
    }
    let used: std::collections::HashSet<_> = command.codepoints().collect();
    let mut private = (0xf0000..=0x10fffd).filter(|code| !used.contains(code));
    let mut mapped = std::collections::HashMap::new();
    let mut text = String::new();
    for code in command.codepoints() {
        if let Some(ch) = char::from_u32(code) {
            text.push(ch);
        } else if let Some(&ch) = mapped.get(&code) {
            text.push(ch);
        } else {
            let ch = private.next().and_then(char::from_u32).ok_or(VALUE_ERROR)?;
            mapped.insert(code, ch);
            text.push(ch);
        }
    }
    Ok(text)
}

// mem_guard.py: def hook_match(payload)
pub fn hook_match(payload: &Value) -> Result<Option<HookMatch>, &'static str> {
    let Some(tool) = payload.get("tool_name").and_then(Value::as_str) else {
        return Ok(None);
    };
    let input = payload.get("tool_input").unwrap_or(const { &Value::Null });
    match tool {
        "Bash" => {
            let Some(Value::String(command)) = input.get("command") else {
                return Ok(None);
            };
            let projected;
            let command = if let Some(text) = command.as_str() {
                text
            } else {
                projected = shell_codepoints(command)?;
                &projected
            };
            match match_command(command, 0) {
                Err(VALUE_ERROR) if !may_be_guarded(command) => Ok(None),
                result => result,
            }
        }
        "mcp__Claude_Code_iOS_Simulator__control" if matches!(input.get("action"), Some(Value::String(action)) if action == "launch") => {
            Ok(Some(("iOS Simulator app launch".to_string(), "simulator")))
        }
        "mcp__Claude_Code_iOS_Simulator__build" => {
            Ok(Some(("iOS Simulator build".to_string(), "build")))
        }
        "Workflow" | "Agent" => Ok(Some((format!("a {tool} run"), "agent"))),
        _ => Ok(None),
    }
}
