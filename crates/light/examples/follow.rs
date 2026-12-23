//! Follow the chain as a light client and watch one account, trusting nothing the server says.
//!
//!   cargo run -p unicrium-light --example follow -- <rpc host:port> <trusted height> <trusted block hash> <address>
//!
//! The trusted block is the anchor (as a device would have it built in). Every new head is checked
//! with the Tendermint skipping rule against the last trusted validator set; the account's balance is
//! checked with a Merkle proof against the verified header's state root. Plain HTTP only (a test tool;
//! the server is untrusted anyway).
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::{json, Value};
use unicrium_light as light;

fn rpc(host: &str, method: &str, params: Value) -> Result<Value, String> {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
    let mut s = TcpStream::connect(host).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(20))).ok();
    write!(s, "POST / HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
        .map_err(|e| e.to_string())?;
    let mut resp = String::new();
    s.read_to_string(&mut resp).map_err(|e| e.to_string())?;
    let json_start = resp.find("\r\n\r\n").ok_or("bad HTTP response")? + 4;
    let v: Value = serde_json::from_str(&resp[json_start..]).map_err(|e| e.to_string())?;
    if let Some(e) = v.get("error") {
        return Err(e.to_string());
    }
    Ok(v["result"].clone())
}

fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s.trim_start_matches("0x")).expect("hex")
}

struct Light {
    header: light::Header,
    cert: light::Certificate,
    set: Vec<light::Validator>,
}

fn light_block(host: &str, tag: Value) -> Result<Light, String> {
    let r = rpc(host, "unicrium_getLightBlock", json!([tag]))?;
    if r.is_null() {
        return Err("no such block".into());
    }
    let header = light::decode_header(&unhex(r["headerRlp"].as_str().ok_or("headerRlp")?)).map_err(|e| format!("{e:?}"))?;
    let cert = light::decode_certificate(&unhex(r["certificate"].as_str().ok_or("no certificate")?)).map_err(|e| format!("{e:?}"))?;
    let set = r["validators"]
        .as_array()
        .ok_or("validators")?
        .iter()
        .map(|v| light::Validator {
            pubkey: unhex(v["pubkey"].as_str().unwrap()).try_into().unwrap(),
            power: v["power"].as_u64().unwrap(),
        })
        .collect();
    Ok(Light { header, cert, set })
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() != 5 {
        eprintln!("usage: follow <rpc host:port> <trusted height> <trusted block hash> <address>");
        std::process::exit(2);
    }
    let (host, anchor_h, anchor_hash, address) = (&a[1], a[2].parse::<u64>().unwrap(), unhex(&a[3]), unhex(&a[4]));
    let address: [u8; 20] = address.try_into().expect("20-byte address");

    // 1. the anchor: its hash must be the one we were given, and its certificate must hold
    let anchor = light_block(host, json!(format!("0x{anchor_h:x}"))).expect("anchor block");
    assert_eq!(anchor.header.hash.to_vec(), anchor_hash, "the server's block at the anchor height is not the trusted one");
    let v = light::verify_block(&anchor.header, &anchor.cert, &anchor.set).expect("anchor certificate");
    println!("anchor {anchor_h} ok: {}/{} power from {} validators", v.signed_power, v.total_power, v.signers);
    let mut trusted = anchor.set;
    let mut height = anchor_h;

    loop {
        // 2. a proof for the account, and the light block of the head it was made at
        match rpc(host, "eth_getProof", json!([format!("0x{}", hex::encode(address)), [], "latest"])) {
            Ok(p) => {
                let n = u64::from_str_radix(p["blockNumber"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
                match light_block(host, json!(format!("0x{n:x}"))) {
                    Ok(b) if n > height => match light::verify_skip(&b.header, &b.cert, &b.set, &trusted) {
                        Ok(v) => {
                            let nodes: Vec<Vec<u8>> = p["accountProof"].as_array().unwrap().iter().map(|x| unhex(x.as_str().unwrap())).collect();
                            let refs: Vec<&[u8]> = nodes.iter().map(|x| x.as_slice()).collect();
                            match light::verify_account(&b.header.state_root, &address, &refs) {
                                Ok(acct) => {
                                    let bal = acct.map(|a| a.balance).unwrap_or([0; 32]);
                                    let wei = bal.iter().fold(0u128, |x, &b| x.wrapping_shl(8) | b as u128);
                                    println!(
                                        "block {n}: {}/{} power, {} signers; balance {}.{:06} UNM (proof verified)",
                                        v.signed_power, v.total_power, v.signers, wei / 1_000_000_000_000_000_000, (wei / 1_000_000_000_000) % 1_000_000
                                    );
                                    trusted = b.set;
                                    height = n;
                                }
                                Err(e) => println!("block {n}: BAD ACCOUNT PROOF {e:?}"),
                            }
                        }
                        Err(e) => println!("block {n}: REJECTED {e:?}"),
                    },
                    Ok(_) => {}
                    Err(e) => println!("light block {n}: {e}"),
                }
            }
            Err(e) => println!("eth_getProof: {e}"),
        }
        std::thread::sleep(Duration::from_secs(10));
    }
}
