use crate::simulation::types::State;
use sha2::{Digest, Sha256};

pub fn hash_state(state: &State) -> String {
    let bytes =
        bincode::serialize(state).expect("state serialization must not fail");
    let mut hasher = Sha256::new();
    hasher.update(b"attention-sim-v1:");
    hasher.update(&bytes);
    hex_encode(&hasher.finalize())
}

pub fn hash_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex_encode(&hasher.finalize())
}

pub fn chain_hash(prev_hash: &str, entry_hash: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prev_hash.as_bytes());
    hasher.update(b"|");
    hasher.update(entry_hash.as_bytes());
    hex_encode(&hasher.finalize())
}

pub fn chain_hash_with_seq(prev_hash: &str, seq: u64, entry_hash: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prev_hash.as_bytes());
    hasher.update(b"|");
    hasher.update(seq.to_le_bytes());
    hasher.update(b"|");
    hasher.update(entry_hash.as_bytes());
    hex_encode(&hasher.finalize())
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

pub const GENESIS_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";
