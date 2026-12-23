//! Witnesses for stateless validators (the light validator gateway).
//!
//! A witness is found by running the stateless verifier itself (crates/stateless, the code the
//! device runs) on the proposed block: whatever it lacks — a trie node on some path, a contract's
//! code — is read from this node's state (the parent's, the head) and added, until the check
//! passes. So the witness holds exactly what the device needs, and every block is also checked by
//! the ported rules against the node's own state: a disagreement is logged loudly.

use std::collections::HashSet;

use alloy_primitives::{keccak256, Address, Bytes, B256};
use serde::{de::DeserializeOwned, Serialize};
use unicrium_consensus::Chain;
use unicrium_stateless::{touched, verify_block, Direct, Missing, TrieId, VerifyError, Witness};

/// Same JSON on both sides: node types to the stateless crate's copies.
fn conv<A: Serialize, B: DeserializeOwned>(a: &A) -> Result<B, String> {
    serde_json::from_slice(&serde_json::to_vec(a).map_err(|e| e.to_string())?).map_err(|e| format!("type copy: {e}"))
}

/// The node's state as the stateless crate's direct reads.
struct NodeState<'a>(&'a Chain);

impl Direct for NodeState<'_> {
    fn account(&self, address: &Address) -> Option<unicrium_stateless::types::Account> {
        let a = self.0.state().get_account(address).ok().flatten()?;
        conv(&a).ok()
    }
    fn storage(&self, address: &Address, slot: &alloy_primitives::U256) -> alloy_primitives::U256 {
        self.0.state().get_storage(address, slot).unwrap_or_default()
    }
    fn code(&self, hash: &B256) -> Bytes {
        self.0.state().get_code(hash).unwrap_or_default()
    }
}

pub struct Built {
    /// encoded witness without the bytecode (sent once per connection, see `codes`)
    pub witness: Vec<u8>,
    /// the bytecode the block runs: (keccak, code)
    pub codes: Vec<(B256, Bytes)>,
    pub nodes: usize,
    pub rounds: usize,
}

/// Build (and check) the witness for `block_json`, a proposal on top of the current head.
pub fn build(chain: &Chain, block_json: &[u8]) -> Result<Built, String> {
    let parent = chain.head_block().map_err(|e| e.to_string())?;
    let block: unicrium_stateless::types::Block =
        serde_json::from_slice(block_json).map_err(|e| format!("block JSON: {e}"))?;
    if block.header.parent_hash.0 != parent.hash().0 {
        return Err("proposal is not on this node's head".into());
    }
    let parent_header: unicrium_stateless::types::Header = conv(&parent.header)?;
    let n = block.header.number;
    let mut w = Witness {
        nodes: Vec::new(),
        codes: Vec::new(),
        stakes: conv(&chain.state().all_stakes().map_err(|e| e.to_string())?)?,
        prev_snapshot: conv(&chain.validator_snapshot(n - 1).map_err(|e| e.to_string())?.unwrap_or_default())?,
        params: conv(&chain.staking_params())?,
        genesis_ts: unicrium_types::genesis_timestamp(),
        chain_id: unicrium_types::chain_id(),
    };
    let mut have: HashSet<B256> = HashSet::new();
    // 1. what the block touches, read straight from this node's state; 2. their proofs in one pass
    // per trie; 3. the check itself, adding whatever is still missing (deletions may need a sibling)
    match touched(&parent_header, &block, &w, &NodeState(chain)) {
        Ok(t) => {
            let mut by_account: std::collections::BTreeMap<Address, Vec<B256>> = Default::default();
            for (a, s) in &t.slots {
                by_account.entry(*a).or_default().push(B256::from(*s));
            }
            let slots: Vec<(Address, Vec<B256>)> = by_account.into_iter().collect();
            for node in chain.state().multiproof_nodes(&t.accounts, &slots).map_err(|e| e.to_string())? {
                if have.insert(keccak256(&node)) {
                    w.nodes.push(Bytes::from(node));
                }
            }
            w.codes = t.codes;
        }
        Err(VerifyError::Invalid(why)) => return Err(format!("STATELESS RULES DISAGREE: {why}")),
        Err(VerifyError::Missing(_)) => {}
    }
    // This runs with commits paused: stop early rather than hold up consensus for a crafted block.
    let started = std::time::Instant::now();
    for round in 1..=64 {
        if started.elapsed() > std::time::Duration::from_millis(750) {
            return Err("building the witness took too long".into());
        }
        match verify_block(&parent_header, &block, &w, None) {
            Ok(_) => {
                if chain.head_number().map_err(|e| e.to_string())? != parent.header.number {
                    return Err("the head moved while the witness was built".into());
                }
                let codes: Vec<(B256, Bytes)> = w.codes.iter().map(|c| (keccak256(c), c.clone())).collect();
                w.codes.clear();
                return Ok(Built { nodes: w.nodes.len(), codes, witness: w.encode(), rounds: round });
            }
            Err(VerifyError::Missing(Missing::Node { trie, path, hash })) => {
                let account = match &trie {
                    TrieId::Accounts => None,
                    TrieId::Storage(a) => Some(Address::from(a.0 .0)),
                };
                let nodes = chain
                    .state()
                    .trie_nodes(account.as_ref(), &path)
                    .map_err(|e| e.to_string())?;
                let mut added = 0;
                for node in nodes {
                    if have.insert(keccak256(&node)) {
                        w.nodes.push(Bytes::from(node));
                        added += 1;
                    }
                }
                if added == 0 || !have.contains(&hash) {
                    return Err(format!("node {hash} at {path:?} in {trie:?} not found in this node's state"));
                }
            }
            Err(VerifyError::Missing(Missing::Code(h))) => {
                let code = chain.state().get_code(&h).map_err(|e| e.to_string())?;
                if code.is_empty() || keccak256(&code) != h {
                    return Err(format!("code {h} not found"));
                }
                w.codes.push(code);
            }
            Err(VerifyError::Missing(Missing::BadWitness)) => return Err("witness node does not decode".into()),
            Err(VerifyError::Invalid(why)) => return Err(format!("STATELESS RULES DISAGREE: {why}")),
        }
    }
    Err("witness did not converge".into())
}
