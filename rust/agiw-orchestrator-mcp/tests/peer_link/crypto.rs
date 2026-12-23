use super::{oracle, Temp};
use crate::fuzz_support::{soup, XorShift64Star};
use agiw_orchestrator_mcp::{json::Value, peer_link::crypto::*, sha256};

const SCRIPT: &str = include_str!("../peer_link_crypto.pyfragment");

// peer_link.py: def __init__(self, role, pin, inviter, joiner, invite)
fn corpus(default: usize) -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5eed_a61f, |s| s.parse().expect("seed"));
    let count = std::env::var("AGIW_FUZZ_CASES").map_or(default, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}

// peer_link.py: def __init__(self, role, pin, inviter, joiner, invite)
fn peer(rng: &mut XorShift64Star, host: &str) -> Value {
    Value::object(vec![
        ("node", Value::string(format!("{:016x}", rng.next_u64()))),
        ("host", Value::string(host)),
        ("name", Value::string(soup(rng, 8))),
        ("ignored", Value::Bool(true)),
    ])
}

#[test]
// peer_link.py: def finish(self, other_hex)
fn both_roles_pair_with_python_and_refuse_invalid_elements() {
    let home = Temp::new();
    let (mut rng, count) = corpus(6);
    let mut cases = Vec::new();
    let mut exchanges = Vec::new();
    for i in 0..count + 2 {
        let role = if i % 2 == 0 { "joiner" } else { "inviter" };
        let a = peer(&mut rng, "mac");
        let b = peer(&mut rng, "windows");
        let pin = match i {
            0 => "０１２３４５".into(),
            1 => "p".repeat(129),
            _ => format!("{:06}", rng.below(1_000_000)),
        };
        let invite = soup(&mut rng, 5);
        let exchange = Spake::new(role, &pin, &a, &b, &invite).expect("exchange");
        cases.push(Value::Array(vec![
            Value::string("exchange"),
            Value::string(role),
            Value::string(pin),
            a,
            b,
            Value::string(invite),
            Value::string(&exchange.public),
        ]));
        exchanges.push(exchange);
    }
    let mut invalid = vec![
        Value::Null,
        Value::integer(4),
        Value::string(""),
        Value::string("1".repeat(511)),
        Value::string("1".repeat(513)),
        Value::string("A".repeat(512)),
        Value::string("é".repeat(256)),
        Value::string("g".repeat(512)),
        Value::string("f".repeat(512)),
    ];
    invalid.extend([0, 1, 11, 13, 17].map(|n| Value::string(format!("{n:0512x}"))));
    for _ in 0..count {
        let mut text = exchanges[rng.below(exchanges.len())].public.clone();
        let i = rng.below(512);
        text.replace_range(i..i + 1, rng.choice(&["G", " ", "\n", "X"]));
        invalid.push(Value::string(text));
    }
    cases.extend(
        invalid
            .iter()
            .map(|v| Value::Array(vec![Value::string("refuse"), v.clone()])),
    );
    let results = oracle(SCRIPT, &cases, &home.0);
    let (accepted, refused) = results.split_at(exchanges.len());
    for (exchange, expected) in exchanges.iter().zip(accepted) {
        let Value::Array(fields) = expected else {
            panic!("exchange result")
        };
        let keys = exchange.finish(&fields[0]).expect("valid group element");
        let actual = [
            Value::string(sha256::hexdigest(&keys.link)),
            Value::string(keys.inviter_confirm),
            Value::string(keys.joiner_confirm),
            Value::string(keys.finish_ack),
        ];
        assert!(actual == fields[1..], "different pairing results");
    }
    let last = exchanges.last().expect("exchange");
    for (element, expected) in invalid.iter().zip(refused) {
        let Err(error) = last.finish(element) else {
            panic!("accepted invalid element")
        };
        assert_eq!(
            Value::Array(vec![
                Value::string(error.code),
                Value::string(error.message)
            ]),
            *expected
        );
    }
}

#[test]
// peer_link.py: def control_client_proof(token, ns, nc, method, path, body)
fn control_proofs_and_subkeys() {
    let home = Temp::new();
    let (mut rng, count) = corpus(128);
    let mut cases = Vec::new();
    let mut actual = Vec::new();
    let lengths = [0, 1, 55, 56, 63, 64, 65, 128, 129];
    for i in 0..count + lengths.len() {
        let label = lengths
            .get(i)
            .map_or_else(|| soup(&mut rng, 30), |n| "x".repeat(*n));
        let nc = soup(&mut rng, 6);
        let ns = soup(&mut rng, 6);
        let method = *rng.choice(&["GET", "POST", "PUT"]);
        let path = format!("/{}", soup(&mut rng, 8));
        let body = soup(&mut rng, 40);
        let subkeys = Subkeys::new(label.as_bytes());
        actual.push(Value::Array(vec![
            Value::string(sha256::hexdigest(&subkeys.request)),
            Value::string(sha256::hexdigest(&subkeys.reply)),
            Value::string(control_token_id(&label)),
            Value::string(control_server_proof(&label, &nc, &ns)),
            Value::string(control_client_proof(
                &label,
                &ns,
                &nc,
                method,
                &path,
                body.as_bytes(),
            )),
            Value::string(String::from_utf8(reply_header(&nc, &ns, &label)).expect("UTF-8")),
        ]));
        cases.push(Value::Array(vec![
            Value::string("proof"),
            Value::string(label),
            Value::string(nc),
            Value::string(ns),
            Value::string(method),
            Value::string(path),
            Value::string(body),
        ]));
    }
    assert!(
        oracle(SCRIPT, &cases, &home.0) == actual,
        "different control proofs"
    );
}
