//! A transaction of the main network from `tests/fixtures/onchain/`, and an RPC
//! endpoint on this machine that answers for it.

// Not every test file uses all of it.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use codetracer_solana_recorder::onchain::bundle::{AccountEntry, ReplayBundle, read_bundle};
use serde_json::{Value, json};

pub fn fixture() -> ReplayBundle {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/onchain");
    let mut bundle = read_bundle(&dir.join("p-token-transfer.bundle.json")).unwrap();
    bundle.transactions[0].trace = true;
    bundle
}

/// Every file and folder below `dir`. A link is not followed.
pub fn all_below(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            found.extend(all_below(&entry.path()));
        }
        found.push(entry.path());
    }
    found.sort();
    found
}

fn encoded(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

fn answer(bundle: &ReplayBundle, method: &str, params: &Value) -> Value {
    let tx = &bundle.transactions[0];
    match method {
        "getTransaction" if params[1]["encoding"] == "base64" => {
            json!({"transaction": [tx.wire, "base64"]})
        }
        "getTransaction" => {
            // Signatures, perhaps a version, three counts, the keys.
            let wire = base64::engine::general_purpose::STANDARD
                .decode(&tx.wire)
                .unwrap();
            let mut at = 1 + 64 * wire[0] as usize;
            if wire[at] >= 0x80 {
                at += 1;
            }
            let keys: Vec<String> = wire[at + 4..]
                .chunks(32)
                .take(wire[at + 3] as usize)
                .map(|key| bs58::encode(key).into_string())
                .collect();
            json!({
                "slot": tx.slot, "blockTime": tx.block_time, "meta": tx.meta,
                "transaction": {"message": {"accountKeys": keys, "header": {
                    "numRequiredSignatures": wire[at],
                    "numReadonlySignedAccounts": wire[at + 1],
                    "numReadonlyUnsignedAccounts": wire[at + 2]}}},
            })
        }
        "getBlock" => json!({"parentSlot": tx.slot - 1}),
        "getBlockTime" => json!(tx.block_time),
        "getSignaturesForAddress" => json!([{"signature": tx.signature}]),
        "getGenesisHash" => json!("5eykt4UsFv8P8NJdTREpY1vzqKqZKvdpKuc147dw2N9d"),
        "getMultipleAccounts" => {
            let account = |a: &AccountEntry| {
                json!({"lamports": a.lamports, "owner": a.owner, "executable": a.executable,
                       "rentEpoch": a.rent_epoch, "data": [a.data, "base64"]})
            };
            let value: Vec<Value> = params[0]
                .as_array()
                .unwrap()
                .iter()
                .map(|key| {
                    let mut accounts = bundle.accounts.iter().chain(&bundle.sysvars);
                    if let Some(a) = accounts.find(|a| *key == a.pubkey) {
                        return account(a);
                    }
                    let Some(f) = bundle.features.iter().find(|f| *key == f.id) else {
                        return Value::Null;
                    };
                    let mut data = vec![u8::from(f.activated_at.is_some())];
                    data.extend(f.activated_at.unwrap_or(0).to_le_bytes());
                    json!({"lamports": 1, "executable": false, "rentEpoch": 0,
                           "owner": "Feature111111111111111111111111111111111111",
                           "data": [encoded(&data), "base64"]})
                })
                .collect();
            json!({"context": {"slot": tx.slot + 9}, "value": value})
        }
        _ => Value::Null,
    }
}

/// The URL of an endpoint that knows the transaction of [`fixture`].
pub fn endpoint() -> String {
    let bundle = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let call: Value = serde_json::from_slice(&body).unwrap();
            let result = answer(&bundle, call["method"].as_str().unwrap(), &call["params"]);
            let body = json!({"jsonrpc": "2.0", "id": 1, "result": result}).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n\
                 content-length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    url
}
