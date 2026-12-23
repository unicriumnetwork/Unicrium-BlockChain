//! The consensus data a Unicrium BFT block carries ([`BftData`]): the
//! parent's commit certificate with its signer list (liveness accounting)
//! and double-sign evidence (slashing). The chain applies both
//! deterministically; this module builds them on the proposer and verifies
//! them cryptographically on every other node before the block is accepted.

use alloy_primitives::{Bytes, B256};
use eyre::{eyre, Result};
use malachitebft_core_types::{CommitCertificate, DoubleVote, NilOrVal, Round, VoteType};
use prost::Message;

use unicrium_types::{BftData, DoubleSignEvidence};

use crate::codec::proto::{decode_commit_certificate, encode_commit_certificate};
use crate::{Address, Ed25519Verifier, Height, PublicKey, Signature, UnicriumContext, ValidatorSet, ValueId, Vote};

/// Pubkeys (sorted, unique) of the validators whose signatures are in
/// `certificate`. Signatures from addresses outside `vset` are ignored here;
/// [`verify_last_commit`] rejects such certificates.
pub fn signers_of(certificate: &CommitCertificate<UnicriumContext>, vset: &ValidatorSet) -> Vec<B256> {
    let mut out: Vec<B256> = certificate
        .commit_signatures
        .iter()
        .filter_map(|s| vset.get_by_address(&s.address))
        .map(|v| B256::from(*v.public_key.as_bytes()))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The `BftData` a proposer puts in block `height`: the certificate it stored
/// when it committed `height - 1` (with its signer list), plus evidence.
pub fn build(
    height: u64,
    parent_certificate: Option<&[u8]>,
    parent_vset: Option<&ValidatorSet>,
    evidence: Vec<DoubleSignEvidence>,
) -> Result<BftData> {
    if height <= 1 {
        return Ok(BftData { evidence, ..Default::default() });
    }
    let bytes = parent_certificate.ok_or_else(|| eyre!("no commit certificate stored for {}", height - 1))?;
    let vset = parent_vset.ok_or_else(|| eyre!("no validator set for {}", height - 1))?;
    let cert = decode(bytes)?;
    Ok(BftData {
        last_commit: Bytes::copy_from_slice(bytes),
        last_commit_signers: signers_of(&cert, vset),
        evidence,
    })
}

fn decode(bytes: &[u8]) -> Result<CommitCertificate<UnicriumContext>> {
    let proto = crate::proto::CommitCertificate::decode(bytes).map_err(|e| eyre!("certificate: {e}"))?;
    decode_commit_certificate(proto).map_err(|e| eyre!("certificate: {e}"))
}

/// Encode a certificate the way it is stored and carried in blocks.
pub fn encode(certificate: &CommitCertificate<UnicriumContext>) -> Result<Vec<u8>> {
    Ok(encode_commit_certificate(certificate)?.encode_to_vec())
}

/// Check that `data.last_commit` is a valid commit certificate for the
/// parent (`parent_height`, `parent_hash`) signed by more than 2/3 of
/// `parent_vset`'s voting power, and that `data.last_commit_signers` is
/// exactly its signer list. Height 1 must carry neither.
pub fn verify_last_commit(
    data: &BftData,
    parent_height: u64,
    parent_hash: B256,
    parent_vset: Option<&ValidatorSet>,
) -> Result<()> {
    if parent_height == 0 {
        if !data.last_commit.is_empty() || !data.last_commit_signers.is_empty() {
            return Err(eyre!("height 1 carries a last commit"));
        }
        return Ok(());
    }
    let vset = parent_vset.ok_or_else(|| eyre!("no validator set for {parent_height}"))?;
    let cert = decode(&data.last_commit)?;
    if cert.height.as_u64() != parent_height {
        return Err(eyre!("certificate is for {}, parent is {parent_height}", cert.height));
    }
    if cert.value_id.as_bytes() != &parent_hash.0 {
        return Err(eyre!("certificate is not for the parent block"));
    }
    let mut signed_power: u64 = 0;
    let mut seen = std::collections::BTreeSet::new();
    for sig in &cert.commit_signatures {
        let v = vset
            .get_by_address(&sig.address)
            .ok_or_else(|| eyre!("certificate signer {} not in the parent's validator set", sig.address))?;
        if !seen.insert(sig.address) {
            return Err(eyre!("duplicate signature from {}", sig.address));
        }
        let vote = Vote::new_precommit(
            cert.height,
            cert.round,
            NilOrVal::Val(cert.value_id),
            sig.address,
        );
        if !Ed25519Verifier::verify(&vote.to_sign_bytes(), &sig.signature, &v.public_key) {
            return Err(eyre!("bad precommit signature from {}", sig.address));
        }
        signed_power += v.voting_power;
    }
    let total = vset.total_voting_power();
    if signed_power.saturating_mul(3) <= total.saturating_mul(2) {
        return Err(eyre!("certificate has {signed_power}/{total} voting power, need > 2/3"));
    }
    if data.last_commit_signers != signers_of(&cert, vset) {
        return Err(eyre!("last-commit signer list does not match the certificate"));
    }
    Ok(())
}

/// Evidence records for the double votes Malachite reported at `height`
/// (whose validator set is `vset`).
pub fn evidence_from(pairs: &[DoubleVote<UnicriumContext>], vset: &ValidatorSet) -> Vec<DoubleSignEvidence> {
    pairs
        .iter()
        .filter_map(|(a, b)| {
            let v = vset.get_by_address(&a.message.validator_address)?;
            Some(DoubleSignEvidence {
                pubkey: B256::from(*v.public_key.as_bytes()),
                height: a.message.height.as_u64(),
                round: a.message.round.as_u32()?,
                vote_a: Bytes::from(a.message.to_sign_bytes().to_vec()),
                sig_a: Bytes::copy_from_slice(&a.signature.to_bytes()),
                vote_b: Bytes::from(b.message.to_sign_bytes().to_vec()),
                sig_b: Bytes::copy_from_slice(&b.signature.to_bytes()),
            })
        })
        .collect()
}

/// Check one double-sign record: two votes of the same type, height and
/// round, for different values, both signed by `ev.pubkey`, which was a
/// validator at that height (`vset_at`).
pub fn verify_evidence(ev: &DoubleSignEvidence, vset_at: Option<&ValidatorSet>) -> Result<()> {
    let pk = PublicKey::from_bytes(ev.pubkey.0).map_err(|e| eyre!("evidence pubkey: {e}"))?;
    let addr = Address::from_public_key(&pk);
    let vset = vset_at.ok_or_else(|| eyre!("no validator set at evidence height {}", ev.height))?;
    if vset.get_by_address(&addr).is_none() {
        return Err(eyre!("{addr} was not a validator at {}", ev.height));
    }
    let a = Vote::from_sign_bytes(&ev.vote_a).map_err(|e| eyre!("vote a: {e}"))?;
    let b = Vote::from_sign_bytes(&ev.vote_b).map_err(|e| eyre!("vote b: {e}"))?;
    let same_slot = a.typ == b.typ
        && a.height == b.height
        && a.round == b.round
        && a.height == Height::new(ev.height)
        && a.round == Round::new(ev.round);
    if !same_slot {
        return Err(eyre!("votes are not for the same height/round/type"));
    }
    if a.validator_address != addr || b.validator_address != addr {
        return Err(eyre!("votes are not both from {addr}"));
    }
    if a.value == b.value {
        return Err(eyre!("votes do not conflict"));
    }
    let _ = matches!(a.typ, VoteType::Prevote | VoteType::Precommit);
    for (vote, sig) in [(&ev.vote_a, &ev.sig_a), (&ev.vote_b, &ev.sig_b)] {
        let sig: [u8; 64] = sig.as_ref().try_into().map_err(|_| eyre!("signature length"))?;
        if !Ed25519Verifier::verify(vote, &Signature::from_bytes(sig), &pk) {
            return Err(eyre!("bad signature in evidence"));
        }
    }
    Ok(())
}

/// Key identifying one offence, for de-duplicating the evidence pool.
pub fn evidence_key(ev: &DoubleSignEvidence) -> (B256, u64, u32) {
    (ev.pubkey, ev.height, ev.round)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PrivateKey, Validator};
    use malachitebft_core_types::SignedVote;

    fn keys() -> Vec<PrivateKey> {
        (1u8..=4).map(|n| PrivateKey::from([n; 32])).collect()
    }

    fn vset(keys: &[PrivateKey]) -> ValidatorSet {
        ValidatorSet::new(keys.iter().map(|k| Validator::new(k.public_key(), 10)))
    }

    fn precommit(k: &PrivateKey, height: u64, id: [u8; 32]) -> SignedVote<UnicriumContext> {
        let addr = Address::from_public_key(&k.public_key());
        let vote = Vote::new_precommit(Height::new(height), Round::new(0), NilOrVal::Val(ValueId::new(id)), addr);
        let sig = k.sign(&vote.to_sign_bytes());
        SignedVote::new(vote, sig)
    }

    fn cert(signers: &[PrivateKey], height: u64, id: [u8; 32]) -> CommitCertificate<UnicriumContext> {
        CommitCertificate::new(
            Height::new(height),
            Round::new(0),
            ValueId::new(id),
            signers.iter().map(|k| precommit(k, height, id)).collect(),
        )
    }

    #[test]
    fn valid_last_commit_round_trips() {
        let ks = keys();
        let vs = vset(&ks);
        let id = [7u8; 32];
        let bytes = encode(&cert(&ks[..3], 5, id)).unwrap();
        let data = build(6, Some(&bytes), Some(&vs), vec![]).unwrap();
        assert_eq!(data.last_commit_signers.len(), 3);
        verify_last_commit(&data, 5, B256::from(id), Some(&vs)).unwrap();
    }

    #[test]
    fn last_commit_rejects_wrong_parent_low_power_and_forged_signers() {
        let ks = keys();
        let vs = vset(&ks);
        let id = [7u8; 32];
        let good = build(6, Some(&encode(&cert(&ks[..3], 5, id)).unwrap()), Some(&vs), vec![]).unwrap();
        // Certificate for another block.
        assert!(verify_last_commit(&good, 5, B256::from([8u8; 32]), Some(&vs)).is_err());
        // Only 2 of 4 equal validators: not > 2/3.
        let weak = build(6, Some(&encode(&cert(&ks[..2], 5, id)).unwrap()), Some(&vs), vec![]).unwrap();
        assert!(verify_last_commit(&weak, 5, B256::from(id), Some(&vs)).is_err());
        // Signer list claiming someone who did not sign (frames liveness).
        let mut forged = good.clone();
        forged.last_commit_signers.push(B256::from(*ks[3].public_key().as_bytes()));
        forged.last_commit_signers.sort();
        assert!(verify_last_commit(&forged, 5, B256::from(id), Some(&vs)).is_err());
        // A signature made by the wrong key.
        let mut bad = cert(&ks[..3], 5, id);
        bad.commit_signatures[0].signature = ks[3].sign(b"something else");
        let bad = build(6, Some(&encode(&bad).unwrap()), Some(&vs), vec![]).unwrap();
        assert!(verify_last_commit(&bad, 5, B256::from(id), Some(&vs)).is_err());
        // Height 1 carries nothing.
        assert!(verify_last_commit(&BftData::default(), 0, B256::ZERO, None).is_ok());
        assert!(verify_last_commit(&good, 0, B256::ZERO, None).is_err());
    }

    #[test]
    fn evidence_requires_two_conflicting_votes_signed_by_the_offender() {
        let ks = keys();
        let vs = vset(&ks);
        let a = precommit(&ks[1], 9, [1u8; 32]);
        let b = precommit(&ks[1], 9, [2u8; 32]);
        let ev = evidence_from(&[(a.clone(), b)], &vs);
        assert_eq!(ev.len(), 1);
        verify_evidence(&ev[0], Some(&vs)).unwrap();
        // Same value twice is not an offence.
        let same = evidence_from(&[(a.clone(), a.clone())], &vs);
        assert!(verify_evidence(&same[0], Some(&vs)).is_err());
        // Framing someone else: pubkey of another validator.
        let mut framed = ev[0].clone();
        framed.pubkey = B256::from(*ks[2].public_key().as_bytes());
        assert!(verify_evidence(&framed, Some(&vs)).is_err());
        // Tampered signature.
        let mut tampered = ev[0].clone();
        tampered.sig_b = Bytes::copy_from_slice(&ks[1].sign(b"x").to_bytes());
        assert!(verify_evidence(&tampered, Some(&vs)).is_err());
        // Not a validator at that height.
        let others = vset(&ks[2..]);
        assert!(verify_evidence(&ev[0], Some(&others)).is_err());
    }
}
