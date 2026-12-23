//! The light client must agree byte for byte with the node: vote sign bytes and addresses with the
//! BFT crate, certificates with the node's codec, proofs with the node's own state trie.
use alloy_primitives::{Address as EvmAddress, B256, U256};
use malachitebft_core_types::{CommitCertificate, NilOrVal, Round, SignedVote};
use prost::Message;
use unicrium_bft::{codec::proto::encode_commit_certificate, Address, Height, PrivateKey, UnicriumContext, ValueId, Vote};
use unicrium_light as light;

fn keys(n: u8) -> Vec<PrivateKey> {
    (1..=n).map(|i| PrivateKey::from([i; 32])).collect()
}

fn header(number: u64) -> unicrium_types::Header {
    unicrium_types::Header {
        parent_hash: B256::repeat_byte(1),
        ommers_hash: B256::repeat_byte(2),
        beneficiary: EvmAddress::repeat_byte(3),
        state_root: B256::repeat_byte(4),
        transactions_root: B256::repeat_byte(5),
        receipts_root: B256::repeat_byte(6),
        logs_bloom: Default::default(),
        difficulty: U256::ZERO,
        number,
        gas_limit: 30_000_000,
        gas_used: 21_000,
        timestamp: 1_800_000_000,
        extra_data: Default::default(),
        mix_hash: B256::repeat_byte(7),
        nonce: 1,
        base_fee_per_gas: 1_000_000_000,
    }
}

fn certificate(signers: &[PrivateKey], height: u64, round: u32, id: [u8; 32]) -> Vec<u8> {
    let votes: Vec<SignedVote<UnicriumContext>> = signers
        .iter()
        .map(|k| {
            let addr = Address::from_public_key(&k.public_key());
            let vote = Vote::new_precommit(Height::new(height), Round::new(round), NilOrVal::Val(ValueId::new(id)), addr);
            let sig = k.sign(&vote.to_sign_bytes());
            SignedVote::new(vote, sig)
        })
        .collect();
    let cert = CommitCertificate::new(Height::new(height), Round::new(round), ValueId::new(id), votes);
    encode_commit_certificate(&cert).unwrap().encode_to_vec()
}

fn set(keys: &[PrivateKey], power: u64) -> Vec<light::Validator> {
    keys.iter().map(|k| light::Validator { pubkey: *k.public_key().as_bytes(), power }).collect()
}

#[test]
fn sign_bytes_and_addresses_match_the_bft_crate() {
    for k in keys(3) {
        let addr = Address::from_public_key(&k.public_key());
        assert_eq!(light::address_of(k.public_key().as_bytes()), addr.into_inner());
        for (h, r) in [(1u64, 0u32), (1_117_000, 0), (1_117_001, 3), (u64::from(u32::MAX) + 9, 300)] {
            let id = [0xab; 32];
            let vote = Vote::new_precommit(Height::new(h), Round::new(r), NilOrVal::Val(ValueId::new(id)), addr);
            assert_eq!(light::precommit_sign_bytes(h, r, &id, &addr.into_inner()), vote.to_sign_bytes().to_vec(), "h={h} r={r}");
        }
    }
}

#[test]
fn header_hash_and_fields() {
    let h = header(1_117_000);
    let d = light::decode_header(&h.rlp()).unwrap();
    assert_eq!(d.hash, h.hash().0);
    assert_eq!(d.number, 1_117_000);
    assert_eq!(d.state_root, [4; 32]);
    assert_eq!(d.parent_hash, [1; 32]);
    assert_eq!(d.mix_hash, [7; 32]);
    assert_eq!(d.timestamp, 1_800_000_000);
}

#[test]
fn certificates_verify_and_bad_ones_fail() {
    let ks = keys(4);
    let vs = set(&ks, 100);
    let h = header(42);
    let hd = light::decode_header(&h.rlp()).unwrap();
    // 3 of 4 equal validators: > 2/3
    let c = light::decode_certificate(&certificate(&ks[..3], 42, 1, hd.hash)).unwrap();
    assert_eq!((c.height, c.round, c.signatures.len()), (42, 1, 3));
    let v = light::verify_block(&hd, &c, &vs).unwrap();
    assert_eq!((v.signed_power, v.total_power, v.signers), (300, 400, 3));
    // 2 of 4: not enough
    let weak = light::decode_certificate(&certificate(&ks[..2], 42, 0, hd.hash)).unwrap();
    assert_eq!(light::verify_block(&hd, &weak, &vs), Err(light::Error::NotEnoughPower { signed: 200, total: 400 }));
    // certificate for another block
    let other = light::decode_certificate(&certificate(&ks, 42, 0, [9; 32])).unwrap();
    assert_eq!(light::verify_block(&hd, &other, &vs), Err(light::Error::CertificateMismatch));
    // a forged signature
    let mut forged = c.clone();
    forged.signatures[0].1[10] ^= 1;
    // it does not count, so 2 of 4 are left: not enough
    assert_eq!(light::verify_block(&hd, &forged, &vs), Err(light::Error::NotEnoughPower { signed: 200, total: 400 }));
    // a server lying about the validator set: signers not in the trusted set do not count
    let fake = keys(7)[4..].to_vec();
    let fc = light::decode_certificate(&certificate(&fake, 42, 0, hd.hash)).unwrap();
    assert!(light::verify_block(&hd, &fc, &set(&fake, 100)).is_ok(), "fine on its own...");
    assert!(matches!(light::verify_skip(&hd, &fc, &set(&fake, 100), &vs), Err(light::Error::NotEnoughTrusted { .. })), "...but not from the trusted set");
    // skipping with real overlap passes
    assert!(light::verify_skip(&hd, &c, &vs, &vs[..2]).is_ok());
}

#[test]
fn proofs_match_the_node_state_trie() {
    let dir = tempfile::tempdir().unwrap();
    let state = unicrium_storage::StateDb::new(unicrium_storage::Database::open(dir.path()).unwrap());
    let accounts: Vec<EvmAddress> = (1u8..=40).map(|i| EvmAddress::repeat_byte(i)).collect();
    for (i, a) in accounts.iter().enumerate() {
        let acct = unicrium_types::Account { nonce: i as u64, balance: U256::from(1_000_000u64 * (i as u64 + 1)), ..Default::default() };
        state.set_account(a, &acct).unwrap();
    }
    let contract = accounts[5];
    for s in 0u64..30 {
        state.set_storage(&contract, &U256::from(s), &U256::from(s * 7 + 1)).unwrap();
    }
    let root = state.compute_state_root().unwrap();
    // present accounts, an absent one, present and absent slots
    for a in [accounts[0], accounts[5], accounts[39], EvmAddress::repeat_byte(0xee)] {
        let slots = [B256::from(U256::from(3u64)), B256::from(U256::from(29u64)), B256::from(U256::from(999u64))];
        let p = state.proof(&a, &slots).unwrap();
        assert_eq!(p.state_root, root);
        let nodes: Vec<&[u8]> = p.account_proof.iter().map(|n| n.as_slice()).collect();
        let got = light::verify_account(&root.0, &a.0 .0, &nodes).unwrap();
        match &p.account {
            None => assert!(got.is_none(), "absent account {a}"),
            Some(acct) => {
                let g = got.expect("present account");
                assert_eq!(g.nonce, acct.nonce);
                assert_eq!(U256::from_be_bytes(g.balance), acct.balance);
                assert_eq!(g.storage_root, p.storage_root.0);
                for (slot, value, proof) in &p.storage {
                    let sn: Vec<&[u8]> = proof.iter().map(|n| n.as_slice()).collect();
                    assert_eq!(U256::from_be_bytes(light::verify_storage(&g.storage_root, &slot.0, &sn).unwrap()), *value, "slot {slot}");
                }
            }
        }
        // a tampered proof is rejected
        if let Some(first) = p.account_proof.first() {
            let mut bad = first.clone();
            let n = bad.len();
            bad[n - 1] ^= 1;
            let mut nodes: Vec<&[u8]> = vec![bad.as_slice()];
            nodes.extend(p.account_proof[1..].iter().map(|n| n.as_slice()));
            assert!(light::verify_account(&root.0, &a.0 .0, &nodes).is_err());
        }
    }
}
