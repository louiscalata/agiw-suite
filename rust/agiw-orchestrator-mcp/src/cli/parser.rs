use super::{BEACON_PORT, STATUS_PORT, SUPPORTED_KINDS};
use crate::argparse::{Action, ArgumentParser, Help, Kind, Type, Value};
use crate::contract::CONTRACT;
use crate::py_int::PyInt;

// agiw/cli.py: def build_parser()
fn port<'a>(p: &'a mut ArgumentParser, name: &str, default: i64) -> &'a mut Action {
    let action = p.add_argument(&[name], Kind::Store);
    action.default = Some(Value::Int(PyInt::from_i128(default.into())));
    action.type_func = Type::Int;
    action.help = Help::Text(format!("default {default}"));
    action
}

// agiw/cli.py: def serve_flags(p)
fn serve_flags(p: &mut ArgumentParser) {
    let host = p.add_argument(&["--host"], Kind::Store);
    host.choices = Some(SUPPORTED_KINDS.map(String::from).to_vec());
    host.help = Help::Text("this machine's kind (default: detected)".into());
    p.add_argument(&["--name"], Kind::Store).help =
        Help::Text("name shown to other machines (default: the host name)".into());
    let file = p.add_argument(&["--status-file"], Kind::Store);
    file.exclusive_group = Some("source");
    file.help = Help::Text("schema-1 status JSON kept fresh by a local observer".into());
    let studio = p.add_argument(&["--lmstudio"], Kind::Store);
    studio.exclusive_group = Some("source");
    studio.help = Help::Text("local LM Studio base URL (Mac default http://127.0.0.1:1234)".into());
    port(p, "--beacon-port", BEACON_PORT);
}

// agiw/cli.py: def build_parser()
pub fn build_parser() -> ArgumentParser {
    let mut p = ArgumentParser::new("agiw",Some("Pair your Mac and Windows PC with a PIN and read their signed, read-only status over the LAN (agiw-peer/2). Status is signed, not encrypted; v1.1.0 dispatches no jobs."));
    p.add_argument(&["--version"], Kind::Version("agiw 1.1.0 (agiw-peer/2)"))
        .help = Help::Text("show program's version number and exit".into());
    p.add_argument(&["--state-dir"], Kind::Store).help =
        Help::Text("peer-link state folder (default: the per-OS user folder)".into());
    port(&mut p, "--status-port", STATUS_PORT);
    p.add_subparsers("command", true);
    p.actions.last_mut().expect("subcommands").metavar = Some("COMMAND".into());
    let serve = p.add_parser(
        "serve",
        Some("run the peer link in the foreground (what the login service runs)"),
    );
    serve_flags(serve);
    serve.add_argument(&["--service"], Kind::StoreTrue).help = Help::Suppress;
    let pair = p.add_parser(
        "pair",
        Some("pair with a discovered machine: shows a 6-digit PIN here"),
    );
    pair.add_argument(&["name"], Kind::Store).help =
        Help::Text("its name (or node id) as `agiw peers` lists it".into());
    let accept = p.add_parser("accept", Some("type the PIN another machine is showing"));
    let name = accept.add_argument(&["name"], Kind::Store);
    name.required = false;
    name.default = Some(Value::Str(Default::default()));
    name.help = Help::Text("needed only when several invites wait".into());
    p.add_parser("unpair", Some("forget a paired machine"))
        .add_argument(&["name"], Kind::Store);
    p.add_parser("peers", Some("discovered and paired machines"))
        .add_argument(&["--json"], Kind::StoreTrue);
    let status = p.add_parser(
        "status",
        Some(&format!(
            "{CONTRACT} observations for local and paired machines"
        )),
    );
    status.add_argument(&["--json"], Kind::StoreTrue);
    status.add_argument(&["--full"], Kind::StoreTrue).help =
        Help::Text("include projected source documents with --json".into());
    let doctor = p.add_parser(
        "doctor",
        Some("read-only local checks: ports, firewall hints, folder and token privacy"),
    );
    port(doctor, "--beacon-port", BEACON_PORT).help = Help::Suppress;
    let service = p.add_parser(
        "service",
        Some("start agiw at login (user level; no admin rights)"),
    );
    service.add_argument(&["action"], Kind::Store).choices = Some(
        ["install", "uninstall", "status"]
            .map(String::from)
            .to_vec(),
    );
    service.add_argument(&["--json"], Kind::StoreTrue).help = Help::Text("with status".into());
    serve_flags(service);
    p.add_parser("restore-identity",Some("repair a damaged identity.json from its backup so existing pairings keep working (no PIN)"));
    let uninstall = p.add_parser(
        "uninstall",
        Some("remove the login service; --purge-keys also lists the keys"),
    );
    uninstall
        .add_argument(&["--purge-keys"], Kind::StoreTrue)
        .help = Help::Text("list pairing keys to delete (dry run)".into());
    uninstall.add_argument(&["--yes"], Kind::StoreTrue).help =
        Help::Text("with --purge-keys: really delete them".into());
    p
}
