// Derived from Malachite (https://github.com/circlefin/malachite, commit 8ee5d998), Copyright Circle Internet Group, Inc.,
// licensed under Apache-2.0 (third_party/malachite/LICENSE). Modified by Unicrium (2025-2026).

use bytes::Bytes;
use malachitebft_core_types::Round;
use malachitebft_proto::{Error as ProtoError, Protobuf};

use crate::{Address, Height, UnicriumContext, Value};

/// A proposal for a value in a round
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    pub height: Height,
    pub round: Round,
    pub value: Value,
    pub pol_round: Round,
    pub validator_address: Address,
}

impl Proposal {
    pub fn new(
        height: Height,
        round: Round,
        value: Value,
        pol_round: Round,
        validator_address: Address,
    ) -> Self {
        Self {
            height,
            round,
            value,
            pol_round,
            validator_address,
        }
    }

    pub fn to_sign_bytes(&self) -> Bytes {
        Protobuf::to_bytes(self).unwrap()
    }

    pub fn from_sign_bytes(bytes: &[u8]) -> Result<Self, ProtoError> {
        Protobuf::from_bytes(bytes)
    }
}

impl malachitebft_core_types::Proposal<UnicriumContext> for Proposal {
    fn height(&self) -> Height {
        self.height
    }

    fn round(&self) -> Round {
        self.round
    }

    fn value(&self) -> &Value {
        &self.value
    }

    fn take_value(self) -> Value {
        self.value
    }

    fn pol_round(&self) -> Round {
        self.pol_round
    }

    fn validator_address(&self) -> &Address {
        &self.validator_address
    }
}

impl Protobuf for Proposal {
    type Proto = crate::proto::Proposal;

    fn to_proto(&self) -> Result<Self::Proto, ProtoError> {
        Ok(Self::Proto {
            height: self.height.to_proto()?,
            round: self.round.as_u32().expect("round should not be nil"),
            value: Some(self.value.to_proto()?),
            pol_round: self.pol_round.as_u32(),
            validator_address: Some(self.validator_address.to_proto()?),
        })
    }

    fn from_proto(proto: Self::Proto) -> Result<Self, ProtoError> {
        Ok(Self {
            height: Height::from_proto(proto.height)?,
            round: Round::new(proto.round),
            value: Value::from_proto(
                proto
                    .value
                    .ok_or_else(|| ProtoError::missing_field::<Self::Proto>("value"))?,
            )?,
            pol_round: Round::from(proto.pol_round),
            validator_address: Address::from_proto(
                proto
                    .validator_address
                    .ok_or_else(|| ProtoError::missing_field::<Self::Proto>("validator_address"))?,
            )?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ValueId;
    use sha2::{Digest, Sha256};

    /// The ESP32 firmware builds these bytes itself (ul_proposal_sign_bytes, esp32/test/proposal_bytes.c checks
    /// the same two hashes): a change of the encoding here must fail this test.
    #[test]
    fn sign_bytes_are_what_the_firmware_builds() {
        let block: Vec<u8> = (0..5000usize).map(|i| ((i * 7) & 255) as u8).collect();
        let addr: [u8; 20] = std::array::from_fn(|i| i as u8);
        for (round, len, want) in [
            (3, 5068, "9e8fd4b62f4b179f6b90d41f61cc1dcbf5cbef3a27385df6c5c97db339728851"),
            (0, 5066, "bd9b5b9684e96693c1628eb92f6685e51de48bdc01d5ef46bb0986cc3fc7e7ff"),
        ] {
            let value = Value::new(ValueId::new([0xab; 32]), block.clone().into());
            let p = Proposal::new(Height::new(1_226_242), Round::new(round), value, Round::Nil, Address::new(addr));
            let sb = p.to_sign_bytes();
            assert_eq!(sb.len(), len);
            assert_eq!(hex::encode(Sha256::digest(&sb)), want);
        }
    }
}
