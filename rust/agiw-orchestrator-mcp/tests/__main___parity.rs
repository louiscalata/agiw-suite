pub mod cli_fixture;
pub mod cli_support;
use agiw_orchestrator_mcp::{__main__, json::Value};
use cli_fixture::{context, strings, Fixture};
use cli_support::{fuzz, Oracle};

#[test]
// agiw/__main__.py: sys.exit(main()) from agiw/cli.py: def main(argv=None)
fn module_exit() {
    let (mut rng, count) = fuzz(0xada, 128);
    let mut oracle = Oracle::new(include_str!("__main__.pyfragment"));
    let commands = [
        "",
        "--version",
        "-h",
        "serve",
        "serve --help",
        "pair x",
        "accept",
        "unpair x",
        "peers",
        "status",
        "doctor",
        "service status",
        "restore-identity",
        "uninstall --yes",
        "service install",
        "bad",
    ];
    for i in 0..commands.len() + count {
        let command = if i < commands.len() {
            commands[i]
        } else {
            *rng.choice(&commands)
        };
        let mut args = command
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if i >= commands.len() && rng.below(3) == 0 {
            args.push(
                (*rng.choice(&["--help", "--version", "--json", "--s", "--no", "--", "-"])).into(),
            );
        }
        let width = (rng.below(160) + 8).to_string();
        let expected = oracle.ask(&Value::Array(vec![strings(&args), Value::string(&width)]));
        let ctx = context(&oracle.home, "linux", &width);
        let mut fixture = Fixture {
            home: &oracle.home,
            scenario: "forbid",
            doc: Value::Null,
            calls: Default::default(),
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = __main__::main(&args, &ctx, &mut fixture, &mut out, &mut err).unwrap();
        assert_eq!(
            Value::Array(vec![
                Value::integer(code.into()),
                Value::string(String::from_utf8(out).unwrap()),
                Value::string(String::from_utf8(err).unwrap())
            ]),
            expected,
            "{args:?} {width}"
        );
    }
    oracle.finish();
}
