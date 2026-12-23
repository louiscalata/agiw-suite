use super::*;
use crate::fleet_repo_patch_live::suite_oracle::{corpus, Oracle};

// agiw/cli.py: def cmd_accept(args, out, read_pin)
fn prompt_child(count: &str) {
    let status = match prompt("PIN shown on the other machine: ") {
        Ok(value) if value == "x".repeat(count.parse().unwrap()) => 0,
        Ok(_) => 2,
        Err(error) => diagnostic(
            CliError::raised(error.code, error.message),
            &mut io::stderr(),
        )
        .unwrap(),
    };
    std::process::exit(status);
}

// getpass.py: def _raw_input(prompt, stream, input)
fn check(oracle: &mut Oracle, case: &str, width: usize) {
    let reply = oracle.ask(&Value::Array(vec![
        Value::string(env::current_exe().unwrap().to_str().unwrap()),
        Value::string(case),
        Value::integer(width as i128),
    ]));
    let Value::Array(pair) = &reply else {
        panic!("oracle result")
    };
    assert_eq!(pair.len(), 2);
    assert_eq!(pair[0], pair[1], "{case}");
}

#[test]
// getpass.py: def _raw_input(prompt, stream, input)
fn universal_lines() {
    if let Ok(count) = env::var("AGIW_TEST_WIDTH") {
        return prompt_child(&count);
    }
    let mut oracle = Oracle::new(include_str!("../r6_terminal.pyfragment"));
    let endings = ["cr", "lf", "crlf", "final-cr", "two-lines"];
    for case in endings {
        check(&mut oracle, case, 2);
    }
    let (mut rng, count) = corpus(8);
    for _ in 0..count {
        check(&mut oracle, rng.choice(&endings), rng.below(32));
    }
}

#[test]
// agiw/cli.py: def cmd_accept(args, out, read_pin)
fn restore_diagnostic() {
    let mut oracle = Oracle::new(include_str!("../r6_terminal.pyfragment"));
    let expected = oracle.ask(&Value::string("restore"));
    let error = prompt_error(gap_getpass::PasswordError::Restore(
        io::Error::from_raw_os_error(5),
    ));
    let mut output = Vec::new();
    let code = diagnostic(CliError::raised(error.code, error.message), &mut output).unwrap();
    assert_eq!(
        Value::Array(vec![
            Value::integer(code.into()),
            Value::string(String::from_utf8(output).unwrap())
        ]),
        expected
    );
}

#[test]
// getpass.py: def _raw_input(prompt, stream, input)
fn invalid_utf8() {
    let mut oracle = Oracle::new(include_str!("../r6_terminal.pyfragment"));
    let errors = ["invalid", "continuation", "truncated", "after-cr"];
    for case in errors {
        check(&mut oracle, case, 0);
    }
    let (mut rng, count) = corpus(8);
    for _ in 0..count {
        check(&mut oracle, rng.choice(&errors), rng.below(32));
    }
}
