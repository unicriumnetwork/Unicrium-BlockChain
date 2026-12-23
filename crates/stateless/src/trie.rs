//! Sparse Ethereum Merkle-Patricia trie (secure trie: 32-byte, already-hashed keys).
//!
//! `no_std` + `alloc`. Only `core` and `alloc` are used.
//!
//! The trie starts from a root hash. Nodes that are not in memory are `Hash` stubs and are
//! resolved lazily through a caller-supplied resolver `(path_nibbles, hash) -> Option<rlp>`:
//! on a device the resolver looks the hash up in a witness, on a server it reads the full
//! state and records every node it hands out, so the witness holds exactly the nodes the
//! trie asked for. Inline (< 32 byte) nodes are decoded straight from their parent and are
//! never requested separately.
//!
//! Encoding is identical to `alloy_trie::HashBuilder`:
//! leaf = rlp[hp(path, leaf), value], extension = rlp[hp(path, ext), child_ref],
//! branch = rlp[16 child refs, 0x80]; child_ref = rlp if < 32 bytes else rlp(keccak(rlp)).
//! Values are opaque byte strings stored as RLP strings inside leaves.

use alloc::{boxed::Box, vec, vec::Vec};
use alloy_primitives::{b256, keccak256, B256};
use alloy_rlp::{Encodable, Header, EMPTY_STRING_CODE};

/// Root of the empty trie: keccak256(0x80).
pub const EMPTY_ROOT: B256 =
    b256!("56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421");

/// Errors returned by trie operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrieError {
    /// A node needed for the operation could not be resolved.
    /// `path` is the node's position in nibbles, `hash` its keccak hash.
    MissingNode { path: Vec<u8>, hash: B256 },
    /// A resolved node is malformed or non-canonical.
    BadNode,
    /// The resolver returned bytes that do not hash to the requested hash.
    HashMismatch,
}

impl core::fmt::Display for TrieError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            TrieError::MissingNode { path, hash } => {
                write!(f, "missing trie node {hash} at path of {} nibbles", path.len())
            }
            TrieError::BadNode => f.write_str("malformed trie node"),
            TrieError::HashMismatch => f.write_str("trie node does not match its hash"),
        }
    }
}

/// Node resolver: `(path_nibbles, hash) -> rlp`. The returned RLP must hash to `hash`.
pub type Resolver<'a> = dyn FnMut(&[u8], B256) -> Option<Vec<u8>> + 'a;

/// A child reference: inline RLP (< 32 bytes) or 0xa0 || keccak (33 bytes).
#[derive(Clone, Copy)]
struct NodeRef {
    len: u8,
    buf: [u8; 33],
}

impl NodeRef {
    fn empty() -> Self {
        let mut buf = [0u8; 33];
        buf[0] = EMPTY_STRING_CODE;
        Self { len: 1, buf }
    }

    fn hash(h: &B256) -> Self {
        let mut buf = [0u8; 33];
        buf[0] = EMPTY_STRING_CODE + 32;
        buf[1..].copy_from_slice(h.as_slice());
        Self { len: 33, buf }
    }

    fn from_rlp(rlp: &[u8]) -> Self {
        if rlp.len() < 32 {
            let mut buf = [0u8; 33];
            buf[..rlp.len()].copy_from_slice(rlp);
            Self { len: rlp.len() as u8, buf }
        } else {
            Self::hash(&keccak256(rlp))
        }
    }

    fn as_slice(&self) -> &[u8] {
        &self.buf[..self.len as usize]
    }
}

enum Node {
    Empty,
    /// Unresolved subtree, referenced by hash (its RLP is >= 32 bytes, or it is the root).
    Hash(B256),
    /// `key` = remaining nibbles of the full 64-nibble key.
    Leaf { key: Vec<u8>, value: Vec<u8> },
    /// `key` is non-empty; `child` is always a branch (or a stub of one).
    Ext { key: Vec<u8>, child: Box<Node>, cache: Option<NodeRef> },
    Branch { children: Box<[Node; 16]>, cache: Option<NodeRef> },
}

impl Node {
    fn set_cache(&mut self, r: NodeRef) {
        match self {
            Node::Ext { cache, .. } | Node::Branch { cache, .. } => *cache = Some(r),
            _ => {}
        }
    }
}

fn new_children() -> Box<[Node; 16]> {
    Box::new(core::array::from_fn(|_| Node::Empty))
}

/// Sparse Merkle-Patricia trie over 32-byte hashed keys.
pub struct SparseTrie {
    root: Node,
}

impl SparseTrie {
    /// Start from a known root hash. Nodes are resolved lazily.
    pub fn new(root: B256) -> Self {
        Self { root: if root == EMPTY_ROOT { Node::Empty } else { Node::Hash(root) } }
    }

    /// An empty trie.
    pub fn empty() -> Self {
        Self { root: Node::Empty }
    }

    /// Look up `key`. Proves absence too (diverging path, empty slot).
    pub fn get(
        &mut self,
        key: &B256,
        resolve: &mut Resolver<'_>,
    ) -> Result<Option<Vec<u8>>, TrieError> {
        let nibs = unpack(key);
        get_at(&mut self.root, &nibs, 0, false, resolve)
    }

    /// Insert or update `key`. An empty `value` deletes the key (Ethereum semantics).
    pub fn insert(
        &mut self,
        key: &B256,
        value: Vec<u8>,
        resolve: &mut Resolver<'_>,
    ) -> Result<(), TrieError> {
        if value.is_empty() {
            return self.remove(key, resolve);
        }
        let nibs = unpack(key);
        insert_at(&mut self.root, &nibs, 0, value, false, resolve)
    }

    /// Remove `key`. Removing an absent key is a no-op.
    /// On error the trie is left unchanged (in content and root).
    pub fn remove(&mut self, key: &B256, resolve: &mut Resolver<'_>) -> Result<(), TrieError> {
        self.take(key, resolve).map(|_| ())
    }

    /// Like [`remove`](Self::remove), but returns the previous value.
    pub fn take(
        &mut self,
        key: &B256,
        resolve: &mut Resolver<'_>,
    ) -> Result<Option<Vec<u8>>, TrieError> {
        let nibs = unpack(key);
        remove_at(&mut self.root, &nibs, 0, false, resolve)
    }

    /// Recompute the root hash. Unresolved stubs keep their hash; resolved branch and
    /// extension nodes cache their reference until something below them changes.
    pub fn root(&mut self) -> B256 {
        match &mut self.root {
            Node::Empty => EMPTY_ROOT,
            Node::Hash(h) => *h,
            n => {
                let r = node_ref(n);
                if r.len == 33 {
                    B256::from_slice(&r.buf[1..])
                } else {
                    keccak256(r.as_slice())
                }
            }
        }
    }
}

fn unpack(key: &B256) -> [u8; 64] {
    let mut out = [0u8; 64];
    for (i, b) in key.as_slice().iter().enumerate() {
        out[2 * i] = b >> 4;
        out[2 * i + 1] = b & 0x0f;
    }
    out
}

fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

fn prepend(n: u8, rest: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(rest.len() + 1);
    v.push(n);
    v.extend_from_slice(rest);
    v
}

fn wrap_ext(prefix: &[u8], child: Node) -> Node {
    if prefix.is_empty() {
        child
    } else {
        Node::Ext { key: prefix.to_vec(), child: Box::new(child), cache: None }
    }
}

/// Replace a `Hash` stub at `path` by its decoded node.
fn resolve_node(
    node: &mut Node,
    path: &[u8],
    ext_child: bool,
    r: &mut Resolver<'_>,
) -> Result<(), TrieError> {
    let Node::Hash(hash) = *node else { return Ok(()) };
    let rlp = r(path, hash).ok_or_else(|| TrieError::MissingNode { path: path.to_vec(), hash })?;
    if keccak256(&rlp) != hash {
        return Err(TrieError::HashMismatch);
    }
    let small = rlp.len() < 32;
    // Only the root may be referenced by hash while being shorter than 32 bytes.
    if small && !path.is_empty() {
        return Err(TrieError::BadNode);
    }
    let mut n = decode_node(&rlp, path.len())?;
    if ext_child && !matches!(n, Node::Branch { .. }) {
        return Err(TrieError::BadNode);
    }
    if !small {
        n.set_cache(NodeRef::hash(&hash));
    }
    *node = n;
    Ok(())
}

fn get_at(
    node: &mut Node,
    nibs: &[u8; 64],
    depth: usize,
    ext_child: bool,
    r: &mut Resolver<'_>,
) -> Result<Option<Vec<u8>>, TrieError> {
    resolve_node(node, &nibs[..depth], ext_child, r)?;
    let rest = &nibs[depth..];
    match node {
        Node::Empty | Node::Hash(_) => Ok(None),
        Node::Leaf { key, value } => Ok((key[..] == *rest).then(|| value.clone())),
        Node::Ext { key, child, .. } => {
            if rest.starts_with(key) {
                let d = depth + key.len();
                get_at(child, nibs, d, true, r)
            } else {
                Ok(None)
            }
        }
        Node::Branch { children, .. } => {
            get_at(&mut children[rest[0] as usize], nibs, depth + 1, false, r)
        }
    }
}

fn insert_at(
    node: &mut Node,
    nibs: &[u8; 64],
    depth: usize,
    value: Vec<u8>,
    ext_child: bool,
    r: &mut Resolver<'_>,
) -> Result<(), TrieError> {
    resolve_node(node, &nibs[..depth], ext_child, r)?;
    let rest = &nibs[depth..];
    match node {
        Node::Empty => {
            *node = Node::Leaf { key: rest.to_vec(), value };
        }
        Node::Hash(_) => return Err(TrieError::BadNode), // unreachable: resolved above
        Node::Leaf { key, value: old } => {
            if key[..] == *rest {
                *old = value;
                return Ok(());
            }
            // Both keys have the same length and differ: split at the first difference.
            let c = common_prefix(key, rest);
            let old_key = core::mem::take(key);
            let old_val = core::mem::take(old);
            let mut children = new_children();
            children[old_key[c] as usize] =
                Node::Leaf { key: old_key[c + 1..].to_vec(), value: old_val };
            children[rest[c] as usize] = Node::Leaf { key: rest[c + 1..].to_vec(), value };
            *node = wrap_ext(&rest[..c], Node::Branch { children, cache: None });
        }
        Node::Ext { key, child, cache } => {
            let c = common_prefix(key, rest);
            if c == key.len() {
                *cache = None;
                let d = depth + c;
                return insert_at(child, nibs, d, value, true, r);
            }
            // Split the extension; its child (possibly a stub) is moved, not inspected.
            let Node::Ext { key: ok, child: oc, .. } = core::mem::replace(node, Node::Empty)
            else {
                return Err(TrieError::BadNode);
            };
            let mut children = new_children();
            children[ok[c] as usize] = if c + 1 == ok.len() {
                *oc
            } else {
                Node::Ext { key: ok[c + 1..].to_vec(), child: oc, cache: None }
            };
            children[rest[c] as usize] = Node::Leaf { key: rest[c + 1..].to_vec(), value };
            *node = wrap_ext(&rest[..c], Node::Branch { children, cache: None });
        }
        Node::Branch { children, cache } => {
            *cache = None;
            return insert_at(&mut children[rest[0] as usize], nibs, depth + 1, value, false, r);
        }
    }
    Ok(())
}

fn remove_at(
    node: &mut Node,
    nibs: &[u8; 64],
    depth: usize,
    ext_child: bool,
    r: &mut Resolver<'_>,
) -> Result<Option<Vec<u8>>, TrieError> {
    resolve_node(node, &nibs[..depth], ext_child, r)?;
    let rest = &nibs[depth..];
    match node {
        Node::Empty | Node::Hash(_) => Ok(None),
        Node::Leaf { key, value } => {
            if key[..] != *rest {
                return Ok(None);
            }
            let v = core::mem::take(value);
            *node = Node::Empty;
            Ok(Some(v))
        }
        Node::Ext { key, child, cache } => {
            if !rest.starts_with(key) {
                return Ok(None);
            }
            let d = depth + key.len();
            let Some(v) = remove_at(child, nibs, d, true, r)? else { return Ok(None) };
            *cache = None;
            if matches!(**child, Node::Branch { .. }) {
                return Ok(Some(v));
            }
            // The child branch collapsed into a leaf or extension: merge with it.
            let ok = core::mem::take(key);
            let ch = core::mem::replace(&mut **child, Node::Empty);
            *node = match ch {
                Node::Leaf { key: ck, value } => {
                    let mut k = ok;
                    k.extend_from_slice(&ck);
                    Node::Leaf { key: k, value }
                }
                Node::Ext { key: ck, child: gc, .. } => {
                    let mut k = ok;
                    k.extend_from_slice(&ck);
                    Node::Ext { key: k, child: gc, cache: None }
                }
                Node::Empty => Node::Empty, // unreachable: a branch never becomes empty
                other => Node::Ext { key: ok, child: Box::new(other), cache: None },
            };
            Ok(Some(v))
        }
        Node::Branch { children, cache } => {
            let i = rest[0] as usize;
            let Some(v) = remove_at(&mut children[i], nibs, depth + 1, false, r)? else {
                return Ok(None);
            };
            *cache = None;
            if !matches!(children[i], Node::Empty) {
                return Ok(Some(v));
            }
            let mut it = children
                .iter()
                .enumerate()
                .filter(|(_, c)| !matches!(c, Node::Empty))
                .map(|(j, _)| j);
            let j = match (it.next(), it.next()) {
                (Some(j), None) => j,
                (Some(_), Some(_)) => return Ok(Some(v)),
                _ => {
                    // unreachable for canonical branches (>= 2 children)
                    *node = Node::Empty;
                    return Ok(Some(v));
                }
            };
            // One child left: the branch collapses, which needs that child's content.
            let mut path = Vec::with_capacity(depth + 1);
            path.extend_from_slice(&nibs[..depth]);
            path.push(j as u8);
            if let Err(e) = resolve_node(&mut children[j], &path, false, r) {
                // Undo: the removed slot was a leaf with the rest of the key.
                children[i] = Node::Leaf { key: nibs[depth + 1..].to_vec(), value: v };
                return Err(e);
            }
            let sib = core::mem::replace(&mut children[j], Node::Empty);
            let j = j as u8;
            *node = match sib {
                Node::Leaf { key: k, value } => Node::Leaf { key: prepend(j, &k), value },
                Node::Ext { key: k, child, .. } => {
                    Node::Ext { key: prepend(j, &k), child, cache: None }
                }
                other => Node::Ext { key: vec![j], child: Box::new(other), cache: None },
            };
            Ok(Some(v))
        }
    }
}

// ---------------------------------------------------------------------------------------
// Encoding
// ---------------------------------------------------------------------------------------

fn hex_prefix(nibbles: &[u8], leaf: bool) -> Vec<u8> {
    let odd = nibbles.len() % 2 == 1;
    let flag = if leaf { 2u8 } else { 0 } + odd as u8;
    let mut out = Vec::with_capacity(nibbles.len() / 2 + 1);
    let rest = if odd {
        out.push(flag << 4 | nibbles[0]);
        &nibbles[1..]
    } else {
        out.push(flag << 4);
        nibbles
    };
    for pair in rest.chunks_exact(2) {
        out.push(pair[0] << 4 | pair[1]);
    }
    out
}

fn node_ref(node: &mut Node) -> NodeRef {
    match node {
        Node::Empty => return NodeRef::empty(),
        Node::Hash(h) => return NodeRef::hash(h),
        Node::Ext { cache: Some(c), .. } | Node::Branch { cache: Some(c), .. } => return *c,
        _ => {}
    }
    let r = NodeRef::from_rlp(&encode_node(node));
    node.set_cache(r);
    r
}

fn encode_node(node: &mut Node) -> Vec<u8> {
    let mut payload = Vec::new();
    match node {
        Node::Leaf { key, value } => {
            hex_prefix(key, true).as_slice().encode(&mut payload);
            value.as_slice().encode(&mut payload);
        }
        Node::Ext { key, child, .. } => {
            hex_prefix(key, false).as_slice().encode(&mut payload);
            payload.extend_from_slice(node_ref(child).as_slice());
        }
        Node::Branch { children, .. } => {
            for c in children.iter_mut() {
                payload.extend_from_slice(node_ref(c).as_slice());
            }
            payload.push(EMPTY_STRING_CODE);
        }
        Node::Empty | Node::Hash(_) => return vec![EMPTY_STRING_CODE], // not reached
    }
    let mut out = Vec::with_capacity(payload.len() + 3);
    Header { list: true, payload_length: payload.len() }.encode(&mut out);
    out.extend_from_slice(&payload);
    out
}

// ---------------------------------------------------------------------------------------
// Decoding
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Item<'a> {
    list: bool,
    payload: &'a [u8],
    raw: &'a [u8],
}

fn next_item<'a>(buf: &mut &'a [u8]) -> Result<Item<'a>, TrieError> {
    let start: &'a [u8] = buf;
    let h = Header::decode(buf).map_err(|_| TrieError::BadNode)?;
    if buf.len() < h.payload_length {
        return Err(TrieError::BadNode);
    }
    let payload = &buf[..h.payload_length];
    *buf = &buf[h.payload_length..];
    let raw = &start[..start.len() - buf.len()];
    Ok(Item { list: h.list, payload, raw })
}

fn decode_hex_prefix(b: &[u8]) -> Result<(Vec<u8>, bool), TrieError> {
    let (&first, rest) = b.split_first().ok_or(TrieError::BadNode)?;
    let flag = first >> 4;
    if flag > 3 {
        return Err(TrieError::BadNode);
    }
    let mut out = Vec::with_capacity(rest.len() * 2 + 1);
    if flag & 1 == 1 {
        out.push(first & 0x0f);
    } else if first & 0x0f != 0 {
        return Err(TrieError::BadNode);
    }
    for &x in rest {
        out.push(x >> 4);
        out.push(x & 0x0f);
    }
    Ok((out, flag & 2 == 2))
}

/// Decode a node located `depth` nibbles below the root, validating key lengths.
fn decode_node(rlp: &[u8], depth: usize) -> Result<Node, TrieError> {
    let mut buf = rlp;
    let outer = next_item(&mut buf)?;
    if !buf.is_empty() || !outer.list {
        return Err(TrieError::BadNode);
    }
    let mut items = [Item::default(); 17];
    let mut n = 0;
    let mut p = outer.payload;
    while !p.is_empty() {
        if n == 17 {
            return Err(TrieError::BadNode);
        }
        items[n] = next_item(&mut p)?;
        n += 1;
    }
    match n {
        2 => {
            if items[0].list {
                return Err(TrieError::BadNode);
            }
            let (key, leaf) = decode_hex_prefix(items[0].payload)?;
            if leaf {
                if items[1].list || depth + key.len() != 64 {
                    return Err(TrieError::BadNode);
                }
                Ok(Node::Leaf { key, value: items[1].payload.to_vec() })
            } else {
                if key.is_empty() || depth + key.len() >= 64 {
                    return Err(TrieError::BadNode);
                }
                let child = decode_child(&items[1], depth + key.len())?;
                if !matches!(child, Node::Hash(_) | Node::Branch { .. }) {
                    return Err(TrieError::BadNode);
                }
                Ok(Node::Ext { key, child: Box::new(child), cache: None })
            }
        }
        17 => {
            if depth >= 64 || items[16].raw != [EMPTY_STRING_CODE] {
                return Err(TrieError::BadNode);
            }
            let mut children = new_children();
            let mut count = 0;
            for (slot, it) in children.iter_mut().zip(items[..16].iter()) {
                *slot = decode_child(it, depth + 1)?;
                if !matches!(slot, Node::Empty) {
                    count += 1;
                }
            }
            if count < 2 {
                return Err(TrieError::BadNode);
            }
            Ok(Node::Branch { children, cache: None })
        }
        _ => Err(TrieError::BadNode),
    }
}

fn decode_child(it: &Item<'_>, depth: usize) -> Result<Node, TrieError> {
    if !it.list {
        return match it.payload.len() {
            0 => Ok(Node::Empty),
            32 => Ok(Node::Hash(B256::from_slice(it.payload))),
            _ => Err(TrieError::BadNode),
        };
    }
    if it.raw.len() >= 32 {
        return Err(TrieError::BadNode);
    }
    let mut n = decode_node(it.raw, depth)?;
    n.set_cache(NodeRef::from_rlp(it.raw));
    Ok(n)
}
