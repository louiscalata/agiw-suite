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
fn heredoc(command: &str) -> Option<(&str, bool, bool, &str)> {
    let body = command.strip_prefix("<<")?;
    let strip_tabs = body.starts_with('-');
    let body = body
        .strip_prefix('-')
        .unwrap_or(body)
        .trim_start_matches([' ', '\t']);
    if let Some(quote @ ('\'' | '"')) = body.chars().next() {
        let (word, rest) = body[1..].split_once(quote)?;
        return (!word.contains('\n')).then_some((word, strip_tabs, false, rest));
    }
    let expand = !body.starts_with('\\');
    let body = body.strip_prefix('\\').unwrap_or(body);
    let first = body.chars().next()?;
    if !first.is_ascii_alphabetic() && first != '_' {
        return None;
    }
    let end = body
        .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '.' | '-'))
        .unwrap_or(body.len());
    Some((&body[..end], strip_tabs, expand, &body[end..]))
}

// mem_guard.py: def _heredoc_commands(body)
fn heredoc_commands(body: &str, out: &mut String) {
    let mut start = 0;
    let mut depth = 0;
    let mut quote = None;
    let mut escaped = false;
    for (i, ch) in body.char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' && quote != Some('\'') {
            escaped = true;
        } else if start == 0 {
            if ch == '`' {
                start = i + 1;
            } else if body[i..].starts_with("$(") {
                start = i + 2;
                depth = 1;
            }
        } else if i < start {
            continue;
        } else if let Some(delimiter) = quote {
            if ch == delimiter {
                quote = None;
            }
        } else if depth > 0 && matches!(ch, '\'' | '"') {
            quote = Some(ch);
        } else if depth > 0 && ch == '(' {
            depth += 1;
        } else if (depth > 0 && ch == ')') || (depth == 0 && ch == '`') {
            if depth > 1 {
                depth -= 1;
                continue;
            }
            out.push_str(&body[start..i]);
            out.push('\n');
            start = 0;
            depth = 0;
        }
    }
}

// mem_guard.py: def _shell_text(command)
pub fn shell_text(mut command: &str) -> String {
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
        if let Some(after) = command.strip_prefix("<<<") {
            out.push_str("<<<");
            command = after;
            word_start = true;
            continue;
        }
        if ch == '<' {
            if let Some((word, strip_tabs, expand, after)) = heredoc(command) {
                pending.push((word, strip_tabs, expand));
                out.push_str(" ; ");
                command = after;
                word_start = true;
                continue;
            }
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
            for (word, strip_tabs, expand) in pending.drain(..) {
                let body = command;
                let mut stop = body.len();
                while !command.is_empty() {
                    let offset = body.len() - command.len();
                    let (line, after) = command.split_once('\n').unwrap_or((command, ""));
                    command = after;
                    let line = if strip_tabs {
                        line.trim_start_matches('\t')
                    } else {
                        line
                    };
                    if line == word {
                        stop = offset;
                        break;
                    }
                }
                if expand {
                    heredoc_commands(&body[..stop], &mut out);
                }
            }
        }
    }
    out
}

// mem_guard.py: def _simple_commands(command)
pub fn simple_commands(command: &str) -> Result<Vec<Vec<String>>, &'static str> {
    let text = shell_text(command).replace('\n', " ; ");
    let mut chars = text.chars().peekable();
    let mut commands = Vec::new();
    let mut current = Vec::new();
    let mut redirect = false;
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
        if redirect {
            redirect = false;
            continue;
        }
        if matches!(
            token.as_str(),
            "<" | ">" | ">>" | "<>" | ">|" | "<&" | ">&" | "&>" | "&>>" | "<<<"
        ) {
            redirect = true;
            continue;
        }
        if !token.is_empty() && token.chars().all(|ch| OPERATORS.contains(ch)) {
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

// mem_guard.py: def _match_simple(tokens, depth)
fn match_simple(mut tokens: &[&str], depth: usize) -> Result<Option<HookMatch>, &'static str> {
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
            "sudo" => "-u -g -h -p -C -D -r -t -T -U --user",
            "env" => "-u -C -P -S",
            "nice" => "-n --adjustment",
            "timeout" | "gtimeout" => "-s -k --signal --kill-after",
            "caffeinate" => "-t -w",
            "stdbuf" => "-i -o -e",
            "exec" => "-a",
            "nohup" | "time" | "command" | "then" | "do" | "else" | "elif" | "if" | "while"
            | "until" | "!" | "{" | "}" => "",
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
        return match_simple(nested, depth + 1);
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
    if crate::json::text::codepoints(command).count() > 64 << 10 {
        return Err(VALUE_ERROR);
    }
    let mut strongest: Option<HookMatch> = None;
    for tokens in simple_commands(command)? {
        let words: Vec<_> = tokens.iter().map(String::as_str).collect();
        if let Some(found) = match_simple(&words, depth)? {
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
