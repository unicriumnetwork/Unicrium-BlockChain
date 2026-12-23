//! Conversion of internal types into Ethereum JSON-RPC response objects.

use serde_json::{json, Value};

use unicrium_types::{Block, Receipt, Transaction, TxKind};

use crate::hexfmt::*;

pub fn tx_to_json(tx: &Transaction, block_hash: Option<&alloy_primitives::B256>, block_number: Option<u64>, index: Option<u64>) -> Value {
    let from = tx.recover_signer().ok();
    let (gas_price, max_fee, max_prio, type_hex) = match tx.kind {
        TxKind::Legacy { gas_price } => (Some(gas_price), None, None, "0x0"),
        TxKind::Eip1559 {
            max_fee_per_gas,
            max_priority_fee_per_gas,
        } => (
            None,
            Some(max_fee_per_gas),
            Some(max_priority_fee_per_gas),
            "0x2",
        ),
    };

    let mut obj = json!({
        "hash": b256(&tx.hash()),
        "nonce": quantity(tx.nonce),
        "blockHash": block_hash.map(b256),
        "blockNumber": block_number.map(quantity),
        "transactionIndex": index.map(quantity),
        "from": from.as_ref().map(address),
        "to": tx.to.as_ref().map(address),
        "value": quantity_u256(tx.value),
        "gas": quantity(tx.gas_limit),
        "input": bytes_to_data(&tx.input),
        "chainId": quantity(tx.chain_id),
        "type": type_hex,
        "r": quantity_u256(tx.signature.r),
        "s": quantity_u256(tx.signature.s),
        "v": quantity(tx.signature.y_parity as u64),
    });
    if let Some(gp) = gas_price {
        obj["gasPrice"] = json!(quantity_u128(gp));
    }
    if let Some(mf) = max_fee {
        obj["maxFeePerGas"] = json!(quantity_u128(mf));
    }
    if let Some(mp) = max_prio {
        obj["maxPriorityFeePerGas"] = json!(quantity_u128(mp));
    }
    obj
}

pub fn block_to_json(block: &Block, full_txs: bool) -> Value {
    let hash = block.hash();
    let h = &block.header;

    let transactions: Vec<Value> = if full_txs {
        block
            .transactions
            .iter()
            .enumerate()
            .map(|(i, tx)| tx_to_json(tx, Some(&hash), Some(h.number), Some(i as u64)))
            .collect()
    } else {
        block
            .transactions
            .iter()
            .map(|tx| json!(b256(&tx.hash())))
            .collect()
    };

    json!({
        "number": quantity(h.number),
        "hash": b256(&hash),
        "parentHash": b256(&h.parent_hash),
        "nonce": format!("0x{:016x}", h.nonce),
        "sha3Uncles": b256(&h.ommers_hash),
        "logsBloom": data(h.logs_bloom.as_slice()),
        "transactionsRoot": b256(&h.transactions_root),
        "stateRoot": b256(&h.state_root),
        "receiptsRoot": b256(&h.receipts_root),
        "miner": address(&h.beneficiary),
        "difficulty": quantity_u256(h.difficulty),
        "extraData": bytes_to_data(&h.extra_data),
        "gasLimit": quantity(h.gas_limit),
        "gasUsed": quantity(h.gas_used),
        "timestamp": quantity(h.timestamp),
        "baseFeePerGas": quantity_u128(h.base_fee_per_gas),
        "mixHash": b256(&h.mix_hash),
        "transactions": transactions,
        "uncles": Vec::<Value>::new(),
    })
}

pub fn receipt_to_json(
    receipt: &Receipt,
    block_hash: &alloy_primitives::B256,
    block_number: u64,
    tx_index: u64,
    from: Option<&alloy_primitives::Address>,
    to: Option<&alloy_primitives::Address>,
    first_log_index: u64,
) -> Value {
    let logs: Vec<Value> = receipt
        .logs
        .iter()
        .enumerate()
        .map(|(i, log)| {
            json!({
                "address": address(&log.address),
                "topics": log.topics.iter().map(b256).collect::<Vec<_>>(),
                "data": bytes_to_data(&log.data),
                "blockHash": b256(block_hash),
                "blockNumber": quantity(block_number),
                "transactionHash": b256(&receipt.tx_hash),
                "transactionIndex": quantity(tx_index),
                "logIndex": quantity(first_log_index + i as u64),
                "removed": false,
            })
        })
        .collect();

    json!({
        "transactionHash": b256(&receipt.tx_hash),
        "transactionIndex": quantity(tx_index),
        "blockHash": b256(block_hash),
        "blockNumber": quantity(block_number),
        "from": from.map(address),
        "to": to.map(address),
        "cumulativeGasUsed": quantity(receipt.cumulative_gas_used),
        "gasUsed": quantity(receipt.gas_used),
        "contractAddress": receipt.contract_address.as_ref().map(address),
        "logs": logs,
        "logsBloom": data(&[0u8; 256]),
        "status": if receipt.success { "0x1" } else { "0x0" },
        "type": format!("0x{:x}", receipt.tx_type),
    })
}
