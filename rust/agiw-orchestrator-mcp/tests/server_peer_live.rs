#![deny(warnings)]

use agiw_orchestrator_mcp::json::{PyStr, Value};
use agiw_orchestrator_mcp::model_control::ControlError;
use agiw_orchestrator_mcp::peer_feed::{self, FeedError};
use agiw_orchestrator_mcp::peer_link::{directed_broadcasts, Error};
use agiw_orchestrator_mcp::server::PeerFeed;
use agiw_orchestrator_mcp::server_peer_live::{
    feed_error, link_error, provider_error, LivePeerFeed,
};
use std::path::PathBuf;

const PAIRS: [(&str, &str); 38] = [
    ("ValueError", "VALUEERROR"),
    ("TypeError", "TYPEERROR"),
    ("KeyError", "KEYERROR"),
    ("IndexError", "INDEXERROR"),
    ("AttributeError", "ATTRIBUTEERROR"),
    ("RuntimeError", "RUNTIMEERROR"),
    ("RecursionError", "RECURSIONERROR"),
    ("OverflowError", "OVERFLOWERROR"),
    ("MemoryError", "MEMORYERROR"),
    ("AssertionError", "ASSERTIONERROR"),
    ("UnicodeDecodeError", "UNICODEDECODEERROR"),
    ("UnicodeEncodeError", "UNICODEENCODEERROR"),
    ("JSONDecodeError", "JSONDECODEERROR"),
    ("OSError", "OSERROR"),
    ("FileNotFoundError", "FILENOTFOUNDERROR"),
    ("PermissionError", "PERMISSIONERROR"),
    ("FileExistsError", "FILEEXISTSERROR"),
    ("IsADirectoryError", "ISADIRECTORYERROR"),
    ("NotADirectoryError", "NOTADIRECTORYERROR"),
    ("InterruptedError", "INTERRUPTEDERROR"),
    ("BlockingIOError", "BLOCKINGIOERROR"),
    ("TimeoutError", "TIMEOUTERROR"),
    ("BrokenPipeError", "BROKENPIPEERROR"),
    ("ChildProcessError", "CHILDPROCESSERROR"),
    ("ProcessLookupError", "PROCESSLOOKUPERROR"),
    ("ConnectionError", "CONNECTIONERROR"),
    ("ConnectionRefusedError", "CONNECTIONREFUSEDERROR"),
    ("ConnectionResetError", "CONNECTIONRESETERROR"),
    ("ConnectionAbortedError", "CONNECTIONABORTEDERROR"),
    ("LooseSecret", "LOOSESECRET"),
    ("gaierror", "GAIERROR"),
    ("herror", "HERROR"),
    ("InventoryUnknown", "INVENTORYUNKNOWN"),
    ("FeedUnavailable", "FEEDUNAVAILABLE"),
    ("ShareRefused", "SHAREREFUSED"),
    ("ControlError", "CONTROLERROR"),
    ("_Cancelled", "_CANCELLED"),
    ("Exception", "EXCEPTION"),
];

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
fn scratch() -> (PathBuf, PathBuf) {
    let mut root = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    root.push(format!(
        "agiw-server-peer-live-{}-{}",
        std::process::id(),
        nanos
    ));
    let home = root.join("home");
    let here = root.join("here");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&here).expect("here");
    (home, here)
}

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
fn feed() -> LivePeerFeed {
    let (home, here) = scratch();
    LivePeerFeed::new(
        &home,
        &here,
        Box::new(|| Ok(Vec::<std::net::Ipv4Addr>::new())),
    )
}

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
fn assert_link(got: Result<Value, ControlError>, expected: Result<Value, FeedError>) {
    match (got, expected.map_err(feed_error)) {
        (Ok(left), Ok(right)) => assert_eq!(left, right),
        (Err(left), Err(right)) => assert_eq!(left, right),
        (Ok(_), Err(error)) => panic!("live ok feed {error:?}"),
        (Err(error), Ok(_)) => panic!("live {error:?} feed ok"),
    }
}

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
#[test]
fn class_table_maps_both_ways() {
    for (class, code) in PAIRS {
        assert_eq!(
            link_error(&Error::new(code, "m")),
            ControlError::exception(class, "m")
        );
        let provided = provider_error(&ControlError::exception(class, "m"));
        assert_eq!(provided.code, code);
        assert_eq!(
            provided.message,
            ControlError::exception(class, "m").message
        );
    }
    assert_eq!(
        link_error(&Error::new("NOTINMAP", "m")),
        ControlError::exception("NOTINMAP", "m")
    );
    let unknown = provider_error(&ControlError::exception("NotInMap", "m"));
    assert_eq!(unknown.code, "EXCEPTION");
    assert_eq!(
        unknown.message,
        ControlError::exception("NotInMap", "m").message
    );
}

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
#[test]
fn feed_error_keeps_class_and_message() {
    assert_eq!(
        feed_error(FeedError::new("OSError", "kept")),
        ControlError::exception("OSError", "kept")
    );
}

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
#[test]
fn link_options_match_peer_feed() {
    let live = feed();
    assert_link(
        live.link_options(false, false, None),
        peer_feed::link_options(false, false, None),
    );
    assert_link(
        live.link_options(true, false, None),
        peer_feed::link_options(true, false, None),
    );
    assert_link(
        live.link_options(false, true, None),
        peer_feed::link_options(false, true, None),
    );
    let (home, _) = scratch();
    let missing = home.join("missing-config.json");
    assert_link(
        live.link_options(false, false, Some(&missing)),
        peer_feed::link_options(false, false, Some(&missing)),
    );
}

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
#[test]
fn publisher_disabled_and_missing_keys() {
    let live = feed();
    let options = Value::object(vec![
        ("presence", Value::Bool(false)),
        ("enabledBy", Value::string("flag")),
        ("configSource", Value::Null),
    ]);
    let publisher = match live.publisher(&options, Some(8765)) {
        Ok(publisher) => publisher,
        Err(error) => panic!("{error:?}"),
    };
    assert_eq!(
        publisher.link_failed(&ControlError::exception("OSError", "x")),
        Ok(())
    );
    assert_eq!(
        publisher.link_failed(&ControlError::exception("OSError", "x")),
        Ok(())
    );
    publisher.close();
    publisher.close();
    let cases = [
        (
            Value::object(vec![
                ("enabledBy", Value::string("flag")),
                ("configSource", Value::Null),
            ]),
            "presence",
        ),
        (
            Value::object(vec![
                ("presence", Value::Bool(false)),
                ("configSource", Value::Null),
            ]),
            "enabledBy",
        ),
        (
            Value::object(vec![
                ("presence", Value::Bool(false)),
                ("enabledBy", Value::string("flag")),
            ]),
            "configSource",
        ),
    ];
    for (options, key) in cases {
        let error = match live.publisher(&options, Some(8765)) {
            Err(error) => error,
            Ok(_) => panic!("{key}"),
        };
        assert_eq!(
            error,
            ControlError::exception("KeyError", format!("'{key}'"))
        );
    }
}

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
#[test]
fn publisher_option_matrix_builds() {
    let live = feed();
    let cases = [
        (true, "flag", Value::Null, None),
        (false, "config", Value::string("file.json"), Some(4173u16)),
    ];
    for (presence, enabled_by, config_source, port) in cases {
        let options = Value::object(vec![
            ("presence", Value::Bool(presence)),
            ("enabledBy", Value::string(enabled_by)),
            ("configSource", config_source),
        ]);
        let publisher = match live.publisher(&options, port) {
            Ok(publisher) => publisher,
            Err(error) => panic!("{error:?}"),
        };
        assert_eq!(
            publisher.link_failed(&ControlError::exception("OSError", "x")),
            Ok(())
        );
        publisher.close();
    }
}

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
#[test]
fn publisher_options_maps_presence_and_port() {
    let live = feed();
    let cases = [
        (true, "flag", Value::Null, None),
        (false, "config", Value::string("file.json"), Some(4173u16)),
    ];
    for (presence, enabled_by, config_source, port) in cases {
        let expected_source = match config_source {
            Value::Null => None,
            ref other => Some(other.clone()),
        };
        let options = Value::object(vec![
            ("presence", Value::Bool(presence)),
            ("enabledBy", Value::string(enabled_by)),
            ("configSource", config_source),
        ]);
        let configured = match live.publisher_options(&options, port) {
            Ok(configured) => configured,
            Err(error) => panic!("{error:?}"),
        };
        assert_eq!(configured.enabled, presence);
        assert_eq!(configured.enabled_by, enabled_by);
        assert_eq!(configured.config_source, expected_source);
        assert_eq!(configured.dashboard_port, port);
    }
    let missing = Value::object(vec![
        ("enabledBy", Value::string("flag")),
        ("configSource", Value::Null),
    ]);
    let error = match live.publisher_options(&missing, None) {
        Err(error) => error,
        Ok(_) => panic!("presence"),
    };
    assert_eq!(error, ControlError::exception("KeyError", "'presence'"));
}

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
#[test]
fn mac_presence_matches_peer_feed() {
    let live = feed();
    assert_link(
        live.mac_presence(None, "name"),
        peer_feed::mac_presence(&Value::Null, "name", None, None),
    );
    let snapshot = Value::object(vec![("host", Value::string("box"))]);
    assert_link(
        live.mac_presence(Some(snapshot.clone()), "name"),
        peer_feed::mac_presence(&snapshot, "name", None, None),
    );
}

// server.py: def peer_options(publish_status=False, peer_link=False, config=None, port=None)
#[test]
fn hostname_is_non_empty() {
    let name = match feed().hostname() {
        Ok(name) => name,
        Err(error) => panic!("{error:?}"),
    };
    assert!(!name.is_empty());
}

// server.py: def start_peer_link(store, report=None)
#[test]
fn default_state_dir_matches_link_configuration() {
    let (home, here) = scratch();
    let live = LivePeerFeed::new(
        &home,
        &here,
        Box::new(|| Ok(Vec::<std::net::Ipv4Addr>::new())),
    );
    let options = live.link_configuration("mac", "box", Box::new(|| Ok(Value::Null)));
    let expected = home.join("Library/Application Support/AGIW/peer-link");
    assert_eq!(options.state_dir, live.default_state_dir());
    assert_eq!(options.state_dir, expected);
    assert_eq!(options.host, "mac");
    assert_eq!(options.name, PyStr::from("box"));
    assert_eq!(
        options.broadcast,
        directed_broadcasts(Vec::<std::net::Ipv4Addr>::new())
    );
}
