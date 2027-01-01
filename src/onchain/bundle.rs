//! The replay bundle: everything one on-chain replay needs, in one file.
//!
//! A bundle is written by whatever captured the chain (BlockTracer's Solana
//! producer, or the `replay` subcommand for a single signature) and read here
//! with no network access. Keeping the replay offline is what makes a
//! divergence fixture self-contained: the same bundle replays to the same
//! verdict on any machine, and CI can pin it.
//!
//! The bundle says nothing about how its account states were obtained beyond
//! the slot each was read at. Whether those states ARE the transaction's
//! prestate is exactly what the divergence check measures; the bundle does
//! not get to assert it.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use eyre::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// The `format` member a bundle must carry, verbatim.
pub const BUNDLE_FORMAT: &str = "codetracer-solana/replay-bundle@1";

/// A Solana transaction signature is 64 bytes of base-58.
///
/// This lives here, beside the bundle type, because a bundle's `signature` is
/// read from a file that the recorder does not control and then becomes part of
/// an output path (`traces/<signature>/`). Checking it where the bundle is READ
/// means no later code ever holds an unchecked value.
///
/// The single-signature `replay` path checks its command-line argument with the
/// same function, so the two entries cannot drift apart. Checking locally also
/// means a bad argument never needs an RPC call just to be rejected.
pub fn validate_signature(signature: &str) -> Result<()> {
    let bytes = bs58::decode(signature)
        .into_vec()
        .map_err(|e| eyre::eyre!("invalid transaction signature {signature:?}: {e}"))?;
    if bytes.len() != 64 {
        bail!(
            "invalid transaction signature {signature:?}: decoded length is {} bytes, expected 64",
            bytes.len()
        );
    }
    Ok(())
}

/// The folder a transaction's trace is written to, below the output folder. It
/// is named by the signature, so it is made here and nowhere else, and only for
/// one that [`validate_signature`] accepts.
pub fn trace_folder(out_dir: &Path, signature: &str) -> Result<PathBuf> {
    validate_signature(signature)?;
    Ok(out_dir.join("traces").join(signature))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayBundle {
    pub format: String,
    /// `mainnet-beta`, `devnet`, ... Informational; the replay does not branch on it.
    pub cluster: String,
    /// Sysvar accounts as read from the chain. `Clock` is overridden per
    /// transaction from the transaction's own slot and block time.
    #[serde(default)]
    pub sysvars: Vec<AccountEntry>,
    /// Feature-gate accounts as read from the chain. The runtime's active
    /// feature set is built from these and from nothing else, so a replay
    /// runs the features the cluster had rather than a library's guess.
    pub features: Vec<FeatureEntry>,
    /// Every account the transactions may touch, in the state the capture holds.
    pub accounts: Vec<AccountEntry>,
    /// Executed in order, each against the state the previous one left.
    pub transactions: Vec<BundleTransaction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureEntry {
    pub id: String,
    /// The slot the feature activated at; `None` for a feature account that
    /// exists but is pending, which leaves the feature inactive.
    pub activated_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountEntry {
    pub pubkey: String,
    pub lamports: u64,
    pub owner: String,
    pub executable: bool,
    /// Most accounts carry `u64::MAX` (rent-exempt). A JavaScript writer cannot
    /// represent that exactly and sends `1.8446744073709552e19`, so a float is
    /// accepted and saturates to `u64::MAX` rather than being refused.
    #[serde(default, deserialize_with = "lenient_u64")]
    pub rent_epoch: u64,
    /// Base64 of the account data.
    pub data: String,
    /// The slot the state was read at (`context.slot` of the RPC answer), or
    /// the slot of the replay that produced it. Carried for the reader, not
    /// used by the replay.
    #[serde(default)]
    pub read_at_slot: Option<u64>,
}

impl AccountEntry {
    pub fn data_bytes(&self) -> Result<Vec<u8>> {
        base64::engine::general_purpose::STANDARD
            .decode(&self.data)
            .with_context(|| format!("account {}: data is not base64", self.pubkey))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleTransaction {
    pub signature: String,
    pub slot: u64,
    #[serde(default)]
    pub index_in_block: Option<u32>,
    #[serde(default)]
    pub block_time: Option<i64>,
    /// The Clock sysvar's `unix_timestamp` while this slot executes, when the
    /// capture knows it. It is NOT `block_time`. On mainnet in November 2026 a
    /// transaction in slot S reads the PARENT block's time from the Clock, and the
    /// Clock reaches S's own `blockTime` only once the block completes. Replaying
    /// with `block_time` put a self-CPI event's timestamp one second ahead whenever
    /// S's second differed from its parent's. Absent in older bundles, where the
    /// replay falls back to `block_time`, and then not serialized, so such a bundle
    /// is written back byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_time: Option<i64>,
    /// Base64 of the transaction's wire bytes (`getTransaction` with
    /// `encoding: "base64"`), so the replay executes the exact message the
    /// chain did, including v0 lookup-table and v1 forms.
    pub wire: String,
    /// The chain's own record of the execution: `meta` from `getTransaction`
    /// with `encoding: "json"`, verbatim. `None` makes every verdict `unchecked`.
    #[serde(default)]
    pub meta: Option<serde_json::Value>,
    /// Write a trace for this transaction. Untraced transactions still run,
    /// because later transactions read the state they leave.
    #[serde(default)]
    pub trace: bool,
}

impl BundleTransaction {
    pub fn wire_bytes(&self) -> Result<Vec<u8>> {
        base64::engine::general_purpose::STANDARD
            .decode(&self.wire)
            .with_context(|| format!("transaction {}: wire is not base64", self.signature))
    }
}

pub fn read_bundle(path: &Path) -> Result<ReplayBundle> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("cannot read bundle {}", path.display()))?;
    let bundle: ReplayBundle = serde_json::from_str(&text)
        .with_context(|| format!("bundle {} is not a replay bundle", path.display()))?;
    if bundle.format != BUNDLE_FORMAT {
        bail!(
            "bundle {} has format {:?}; this recorder reads {:?} only",
            path.display(),
            bundle.format,
            BUNDLE_FORMAT
        );
    }
    // Refuse the whole bundle before anything is written, rather than when the
    // offending transaction's trace is about to be created: a bundle whose
    // every signature is sound is the only kind this recorder replays.
    for (i, tx) in bundle.transactions.iter().enumerate() {
        validate_signature(&tx.signature).with_context(|| {
            format!(
                "bundle {}: transaction {} does not carry a usable signature",
                path.display(),
                i
            )
        })?;
    }
    Ok(bundle)
}

fn lenient_u64<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    match serde_json::Value::deserialize(d)? {
        serde_json::Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
            .ok_or_else(|| serde::de::Error::custom(format!("{n} is not a u64"))),
        other => Err(serde::de::Error::custom(format!("{other} is not a u64"))),
    }
}
