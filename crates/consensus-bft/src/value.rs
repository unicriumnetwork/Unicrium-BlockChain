// Derived from Malachite (https://github.com/circlefin/malachite, commit 8ee5d998), Copyright Circle Internet Group, Inc.,
// licensed under Apache-2.0 (third_party/malachite/LICENSE). Modified by Unicrium (2025-2026).

use bytes::{Bytes, BytesMut};
use core::fmt;
use malachitebft_proto::{Error as ProtoError, Protobuf};
use serde::{Deserialize, Serialize};

use crate::proto;

/// Identifier of a proposed value: the full 32-byte Unicrium block hash.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Copy, Serialize, Deserialize)]
pub struct ValueId([u8; 32]);

impl ValueId {
    pub const fn new(id: [u8; 32]) -> Self {
        Self(id)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl From<[u8; 32]> for ValueId {
    fn from(value: [u8; 32]) -> Self {
        Self::new(value)
    }
}

impl fmt::Display for ValueId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for b in &self.0[..6] {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl Protobuf for ValueId {
    type Proto = proto::ValueId;

    fn from_proto(proto: Self::Proto) -> Result<Self, ProtoError> {
        let bytes = proto
            .value
            .ok_or_else(|| ProtoError::missing_field::<Self::Proto>("value"))?;
        let arr = <[u8; 32]>::try_from(bytes.as_ref()).map_err(|_| {
            ProtoError::Other(format!("Invalid value id length {}, expected 32", bytes.len()))
        })?;
        Ok(ValueId(arr))
    }

    fn to_proto(&self) -> Result<Self::Proto, ProtoError> {
        Ok(proto::ValueId {
            value: Some(Bytes::copy_from_slice(&self.0)),
        })
    }
}

/// The value consensus decides on: an encoded, fully executed Unicrium block
/// (see [`crate::block_codec`]) and its hash.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Value {
    pub id: ValueId,
    pub block: Bytes,
}

impl Value {
    pub fn new(id: ValueId, block: Bytes) -> Self {
        Self { id, block }
    }

    pub fn id(&self) -> ValueId {
        self.id
    }

    pub fn size_bytes(&self) -> usize {
        32 + self.block.len()
    }
}

impl malachitebft_core_types::Value for Value {
    type Id = ValueId;

    fn id(&self) -> ValueId {
        self.id
    }
}

impl Protobuf for Value {
    type Proto = proto::Value;

    fn from_proto(proto: Self::Proto) -> Result<Self, ProtoError> {
        let bytes = proto
            .value
            .ok_or_else(|| ProtoError::missing_field::<Self::Proto>("value"))?;
        if bytes.len() < 32 {
            return Err(ProtoError::Other("value shorter than its 32-byte id".into()));
        }
        let mut id = [0u8; 32];
        id.copy_from_slice(&bytes[..32]);
        Ok(Value {
            id: ValueId(id),
            block: bytes.slice(32..),
        })
    }

    fn to_proto(&self) -> Result<Self::Proto, ProtoError> {
        let mut bytes = BytesMut::with_capacity(32 + self.block.len());
        bytes.extend_from_slice(&self.id.0);
        bytes.extend_from_slice(&self.block);
        Ok(proto::Value {
            value: Some(bytes.freeze()),
        })
    }
}
