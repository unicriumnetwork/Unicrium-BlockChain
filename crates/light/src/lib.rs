//! Unicrium light client core.
//!
//! Checks a block against a validator set the caller trusts. The set itself is not proven here: where it comes
//! from the same server as the block, that server has to be trusted.
//!  1. the block hash is keccak256 of the header's RLP ([`decode_header`]);
//!  2. the commit certificate carries Ed25519 precommits for that hash from validators holding more
//!     than 2/3 of the voting power ([`verify_block`]); the signed bytes are rebuilt here, the same
//!     protobuf `Vote` the validators sign, and a validator's address is keccak256(pubkey)[..20];
//!  3. account balances and storage come with Merkle-Patricia proofs against the header's state root
//!     ([`verify_account`], [`verify_storage`]).
//!
//! Following the chain from a trusted checkpoint uses the Tendermint rule ([`verify_skip`]): a new
//! validator set is accepted only if validators of the already trusted set holding more than 1/3 of
//! its power also signed.
//!
//! `no_std` + `alloc`: the same code runs on a PC and on an ESP32-S3.
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use sha3::{Digest, Keccak256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Rlp,
    Proto,
    HeaderShape,
    /// the certificate is for another height or value than the header
    CertificateMismatch,
    /// a signature in the certificate does not verify or its signer is not in the set
    BadSignature,
    /// the signers hold 2/3 of the power or less
    NotEnoughPower { signed: u128, total: u128 },
    /// a new validator set was not signed by more than 1/3 of the trusted one
    NotEnoughTrusted { signed: u128, total: u128 },
    /// a proof node does not hash to what its parent references
    ProofHash,
    /// the proof ended before reaching a leaf or proving absence
    ProofIncomplete,
    ProofShape,
}

pub fn keccak(data: &[u8]) -> [u8; 32] {
    Keccak256::digest(data).into()
}

/// Validator address used in votes and certificates: the first 20 bytes of keccak256(pubkey).
pub fn address_of(pubkey: &[u8; 32]) -> [u8; 20] {
    let h = keccak(pubkey);
    let mut a = [0u8; 20];
    a.copy_from_slice(&h[..20]);
    a
}

// ---------------------------------------------------------------- RLP (decode only)

/// One RLP item: `(is_list, payload, total encoded length)`.
fn rlp_item(buf: &[u8]) -> Result<(bool, &[u8], usize), Error> {
    let b0 = *buf.first().ok_or(Error::Rlp)? as usize;
    let (list, off, len) = match b0 {
        0x00..=0x7f => return Ok((false, &buf[..1], 1)),
        0x80..=0xb7 => (false, 1, b0 - 0x80),
        0xb8..=0xbf => {
            let n = b0 - 0xb7;
            (false, 1 + n, be_usize(buf.get(1..1 + n).ok_or(Error::Rlp)?)?)
        }
        0xc0..=0xf7 => (true, 1, b0 - 0xc0),
        _ => {
            let n = b0 - 0xf7;
            (true, 1 + n, be_usize(buf.get(1..1 + n).ok_or(Error::Rlp)?)?)
        }
    };
    let end = off.checked_add(len).ok_or(Error::Rlp)?;
    Ok((list, buf.get(off..end).ok_or(Error::Rlp)?, end))
}

fn be_usize(b: &[u8]) -> Result<usize, Error> {
    if b.len() > 4 {
        return Err(Error::Rlp);
    }
    Ok(b.iter().fold(0usize, |a, &x| (a << 8) | x as usize))
}

/// The items of an RLP list (each as its full encoding).
fn rlp_list(buf: &[u8]) -> Result<Vec<&[u8]>, Error> {
    let (list, mut payload, total) = rlp_item(buf)?;
    if !list || total != buf.len() {
        return Err(Error::Rlp);
    }
    let mut out = Vec::new();
    while !payload.is_empty() {
        let (_, _, n) = rlp_item(payload)?;
        out.push(&payload[..n]);
        payload = &payload[n..];
    }
    Ok(out)
}

/// Payload of an RLP string item.
fn rlp_bytes(item: &[u8]) -> Result<&[u8], Error> {
    let (list, payload, _) = rlp_item(item)?;
    if list {
        return Err(Error::Rlp);
    }
    Ok(payload)
}

fn rlp_u64(item: &[u8]) -> Result<u64, Error> {
    let b = rlp_bytes(item)?;
    if b.len() > 8 {
        return Err(Error::Rlp);
    }
    Ok(b.iter().fold(0u64, |a, &x| (a << 8) | x as u64))
}

fn fixed<const N: usize>(b: &[u8]) -> Result<[u8; N], Error> {
    b.try_into().map_err(|_| Error::HeaderShape)
}

// ---------------------------------------------------------------- header

/// The header fields a light client needs; `hash` is computed here from the RLP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub hash: [u8; 32],
    pub parent_hash: [u8; 32],
    pub state_root: [u8; 32],
    pub number: u64,
    pub timestamp: u64,
    /// post-execution staking root
    pub mix_hash: [u8; 32],
}

/// Decode a header from the RLP its hash is taken over (`unicrium_getLightBlock` → `headerRlp`).
pub fn decode_header(rlp: &[u8]) -> Result<Header, Error> {
    let f = rlp_list(rlp)?;
    if f.len() != 16 {
        return Err(Error::HeaderShape);
    }
    Ok(Header {
        hash: keccak(rlp),
        parent_hash: fixed(rlp_bytes(f[0])?)?,
        state_root: fixed(rlp_bytes(f[3])?)?,
        number: rlp_u64(f[8])?,
        timestamp: rlp_u64(f[11])?,
        mix_hash: fixed(rlp_bytes(f[13])?)?,
    })
}

// ---------------------------------------------------------------- protobuf (just enough)

fn varint(buf: &[u8], pos: &mut usize) -> Result<u64, Error> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let b = *buf.get(*pos).ok_or(Error::Proto)?;
        *pos += 1;
        v |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
    Err(Error::Proto)
}

/// Iterate (field number, wire type, varint value, length-delimited bytes).
fn proto_fields(buf: &[u8]) -> Result<Vec<(u64, u8, u64, &[u8])>, Error> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let key = varint(buf, &mut pos)?;
        let (field, wire) = (key >> 3, (key & 7) as u8);
        match wire {
            0 => {
                let v = varint(buf, &mut pos)?;
                out.push((field, 0, v, &buf[0..0]));
            }
            2 => {
                let len = varint(buf, &mut pos)? as usize;
                let end = pos.checked_add(len).ok_or(Error::Proto)?;
                out.push((field, 2, 0, buf.get(pos..end).ok_or(Error::Proto)?));
                pos = end;
            }
            _ => return Err(Error::Proto),
        }
    }
    Ok(out)
}

/// `message X { bytes value = 1; }` (Address, ValueId, Signature all have this shape).
fn proto_inner_bytes(buf: &[u8]) -> Result<&[u8], Error> {
    proto_fields(buf)?.into_iter().find(|f| f.0 == 1 && f.1 == 2).map(|f| f.3).ok_or(Error::Proto)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Certificate {
    pub height: u64,
    pub round: u32,
    pub value_id: [u8; 32],
    pub signatures: Vec<([u8; 20], [u8; 64])>,
}

/// Decode the commit certificate as stored by the node (`unicrium_getLightBlock` → `certificate`).
pub fn decode_certificate(buf: &[u8]) -> Result<Certificate, Error> {
    let mut c = Certificate { height: 0, round: 0, value_id: [0; 32], signatures: Vec::new() };
    for (field, wire, v, bytes) in proto_fields(buf)? {
        match (field, wire) {
            (1, 0) => c.height = v,
            (2, 0) => c.round = u32::try_from(v).map_err(|_| Error::Proto)?,
            (3, 2) => c.value_id = proto_inner_bytes(bytes)?.try_into().map_err(|_| Error::Proto)?,
            (4, 2) => {
                let mut addr = None;
                let mut sig = None;
                for (f, w, _, b) in proto_fields(bytes)? {
                    match (f, w) {
                        (1, 2) => addr = Some(<[u8; 20]>::try_from(proto_inner_bytes(b)?).map_err(|_| Error::Proto)?),
                        (2, 2) => sig = Some(<[u8; 64]>::try_from(proto_inner_bytes(b)?).map_err(|_| Error::Proto)?),
                        _ => {}
                    }
                }
                c.signatures.push((addr.ok_or(Error::Proto)?, sig.ok_or(Error::Proto)?));
            }
            _ => {}
        }
    }
    Ok(c)
}

fn push_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// The bytes a validator signs for a precommit: protobuf `Vote { vote_type = PRECOMMIT, height,
/// round, value { value = value_id }, validator_address { value = address } }` (default fields omitted).
pub fn precommit_sign_bytes(height: u64, round: u32, value_id: &[u8; 32], address: &[u8; 20]) -> Vec<u8> {
    let mut out = Vec::with_capacity(70);
    out.extend_from_slice(&[0x08, 0x01]); // vote_type = PRECOMMIT
    if height != 0 {
        out.push(0x10);
        push_varint(&mut out, height);
    }
    if round != 0 {
        out.push(0x18);
        push_varint(&mut out, round as u64);
    }
    out.extend_from_slice(&[0x22, 34, 0x0a, 32]); // value: ValueId { value = 32 bytes }
    out.extend_from_slice(value_id);
    out.extend_from_slice(&[0x2a, 22, 0x0a, 20]); // validator_address: Address { value = 20 bytes }
    out.extend_from_slice(address);
    out
}

// ---------------------------------------------------------------- block verification

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Validator {
    pub pubkey: [u8; 32],
    pub power: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verified {
    pub signed_power: u128,
    pub total_power: u128,
    pub signers: usize,
}

/// Signers of `cert` (verified Ed25519 precommits for its height/round/value) among `set`, with their power.
fn signed_power(cert: &Certificate, set: &[Validator]) -> Result<(u128, usize), Error> {
    let mut seen: Vec<[u8; 20]> = Vec::new();
    let mut power = 0u128;
    for (addr, sig) in &cert.signatures {
        if seen.contains(addr) {
            continue; // a validator counts once
        }
        let Some(v) = set.iter().find(|v| &address_of(&v.pubkey) == addr) else {
            continue; // not in this set: ignore (it may be in another)
        };
        // A signature that does not verify counts for nothing; the others must still reach the quorum. (Failing
        // the whole certificate let one validator with an unusual key stop light clients.)
        let Ok(key) = VerifyingKey::from_bytes(&v.pubkey) else { continue };
        let msg = precommit_sign_bytes(cert.height, cert.round, &cert.value_id, addr);
        if key.verify(&msg, &Signature::from_bytes(sig)).is_err() {
            continue;
        }
        seen.push(*addr);
        power += v.power as u128;
    }
    Ok((power, seen.len()))
}

/// Check that `cert` commits `header` and that validators of `set` (the set for this height) holding
/// more than 2/3 of its power signed it.
pub fn verify_block(header: &Header, cert: &Certificate, set: &[Validator]) -> Result<Verified, Error> {
    if cert.height != header.number || cert.value_id != header.hash {
        return Err(Error::CertificateMismatch);
    }
    let total: u128 = set.iter().map(|v| v.power as u128).sum();
    let (signed, signers) = signed_power(cert, set)?;
    if total == 0 || signed * 3 <= total * 2 {
        return Err(Error::NotEnoughPower { signed, total });
    }
    Ok(Verified { signed_power: signed, total_power: total, signers })
}

/// Tendermint skipping rule: on top of [`verify_block`] with the block's own set, validators of the
/// already `trusted` set holding more than 1/3 of its power must have signed too. This lets a client
/// jump from a trusted header to a much later one even if the validator set changed in between.
pub fn verify_skip(header: &Header, cert: &Certificate, set: &[Validator], trusted: &[Validator]) -> Result<Verified, Error> {
    let v = verify_block(header, cert, set)?;
    let total: u128 = trusted.iter().map(|v| v.power as u128).sum();
    let (signed, _) = signed_power(cert, trusted)?;
    if total == 0 || signed * 3 <= total {
        return Err(Error::NotEnoughTrusted { signed, total });
    }
    Ok(v)
}

// ---------------------------------------------------------------- Merkle-Patricia proofs

fn nibbles(key: &[u8; 32]) -> [u8; 64] {
    let mut n = [0u8; 64];
    for (i, b) in key.iter().enumerate() {
        n[2 * i] = b >> 4;
        n[2 * i + 1] = b & 0x0f;
    }
    n
}

/// Hex-prefix (compact) path: `(is_leaf, nibbles)`.
fn compact(path: &[u8]) -> Result<(bool, Vec<u8>), Error> {
    let first = *path.first().ok_or(Error::ProofShape)?;
    let flag = first >> 4;
    let leaf = flag & 2 != 0;
    let mut out = Vec::with_capacity(path.len() * 2);
    if flag & 1 != 0 {
        out.push(first & 0x0f);
    }
    for b in &path[1..] {
        out.push(b >> 4);
        out.push(b & 0x0f);
    }
    Ok((leaf, out))
}

/// Walk `proof` (nodes from the root down) for `key` (already keccak-hashed). Returns the leaf value,
/// or `None` if the proof shows the key is absent.
pub fn verify_proof<'a>(root: &[u8; 32], key: &[u8; 32], proof: &[&'a [u8]]) -> Result<Option<Vec<u8>>, Error> {
    const EMPTY_ROOT: [u8; 32] = [
        0x56, 0xe8, 0x1f, 0x17, 0x1b, 0xcc, 0x55, 0xa6, 0xff, 0x83, 0x45, 0xe6, 0x92, 0xc0, 0xf8, 0x6e, 0x5b, 0x48, 0xe0, 0x1b,
        0x99, 0x6c, 0xad, 0xc0, 0x01, 0x62, 0x2f, 0xb5, 0xe3, 0x63, 0xb4, 0x21,
    ];
    if *root == EMPTY_ROOT && proof.is_empty() {
        return Ok(None);
    }
    /// The next node: a proof node that must hash to the reference, or one embedded in its parent.
    enum Next<'a> {
        Hash([u8; 32]),
        Inline(&'a [u8]),
    }
    let path = nibbles(key);
    let mut at = 0usize;
    let mut idx = 0usize;
    let mut next = Next::Hash(*root);
    loop {
        let node: &'a [u8] = match next {
            Next::Inline(n) => n,
            Next::Hash(h) => {
                let n = *proof.get(idx).ok_or(Error::ProofIncomplete)?;
                idx += 1;
                if keccak(n) != h {
                    return Err(Error::ProofHash);
                }
                n
            }
        };
        if node == [0x80] {
            return Ok(None); // the empty node (an empty trie): the key is absent
        }
        let items = rlp_list(node)?;
        let (child, in_branch): (&'a [u8], bool) = match items.len() {
            17 => {
                if at == 64 {
                    let v = rlp_bytes(items[16])?;
                    return Ok(if v.is_empty() { None } else { Some(v.to_vec()) });
                }
                let c = items[path[at] as usize];
                at += 1;
                (c, true)
            }
            2 => {
                let (leaf, p) = compact(rlp_bytes(items[0])?)?;
                let rest = &path[at..];
                if leaf {
                    return Ok(if rest == p.as_slice() { Some(rlp_bytes(items[1])?.to_vec()) } else { None });
                }
                if !rest.starts_with(&p) {
                    return Ok(None); // the path leaves the trie here: absent
                }
                at += p.len();
                (items[1], false)
            }
            _ => return Err(Error::ProofShape),
        };
        // a child reference is a 32-byte hash, empty, or an embedded node (an RLP list under 32 bytes)
        let (list, payload, _) = rlp_item(child)?;
        next = if list {
            Next::Inline(child)
        } else if payload.is_empty() {
            return if in_branch { Ok(None) } else { Err(Error::ProofShape) };
        } else {
            Next::Hash(payload.try_into().map_err(|_| Error::ProofShape)?)
        };
    }
}

/// An account as stored in the state trie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub nonce: u64,
    /// big-endian, up to 32 bytes
    pub balance: [u8; 32],
    pub storage_root: [u8; 32],
    pub code_hash: [u8; 32],
}

fn be32(b: &[u8]) -> Result<[u8; 32], Error> {
    if b.len() > 32 {
        return Err(Error::Rlp);
    }
    let mut out = [0u8; 32];
    out[32 - b.len()..].copy_from_slice(b);
    Ok(out)
}

/// Verify an `eth_getProof` account proof against a trusted state root. `None` = no such account.
pub fn verify_account(state_root: &[u8; 32], address: &[u8; 20], proof: &[&[u8]]) -> Result<Option<Account>, Error> {
    let Some(leaf) = verify_proof(state_root, &keccak(address), proof)? else {
        return Ok(None);
    };
    let f = rlp_list(&leaf)?;
    if f.len() != 4 {
        return Err(Error::ProofShape);
    }
    Ok(Some(Account {
        nonce: rlp_u64(f[0])?,
        balance: be32(rlp_bytes(f[1])?)?,
        storage_root: fixed(rlp_bytes(f[2])?).map_err(|_| Error::ProofShape)?,
        code_hash: fixed(rlp_bytes(f[3])?).map_err(|_| Error::ProofShape)?,
    }))
}

/// Verify a storage slot proof against an account's storage root; returns the 32-byte value (zero if absent).
pub fn verify_storage(storage_root: &[u8; 32], slot: &[u8; 32], proof: &[&[u8]]) -> Result<[u8; 32], Error> {
    match verify_proof(storage_root, &keccak(slot), proof)? {
        None => Ok([0u8; 32]),
        Some(v) => be32(rlp_bytes(&v)?),
    }
}
