// Kaspa L1 (testnet-10) wallet: the agent's 1Claw vault key doubles as a Kaspa
// Schnorr key. UTXOs, balance, fees and submit go through the public kaspa REST
// API (no wRPC node needed); covenant data comes from kascov.io.

use alloy::hex;
use anyhow::{Context, Result, bail, ensure};
use kaspa_addresses::{Address, Prefix, Version};
use kaspa_consensus_core::{
    config::params::TESTNET_PARAMS,
    constants::TX_VERSION,
    mass::{Mass, MassCalculator},
    sign::sign,
    subnets::SUBNETWORK_ID_NATIVE,
    tx::{
        MutableTransaction, ScriptPublicKey, Transaction, TransactionId, TransactionInput,
        TransactionOutpoint, TransactionOutput, UtxoEntry,
    },
};
use kaspa_txscript::pay_to_address_script;
use secp256k1::Keypair;
use serde_json::{Value, json};

use crate::{
    db::{DbPool, VaultInfo},
    vault::sign_transaction::oneclaw_get_secret,
};

pub const NETWORK: &str = "testnet-10";
pub const SOMPI_PER_KAS: u64 = 100_000_000;
/// Change below this is folded into the fee: tiny outputs blow up KIP-9 storage mass.
const MIN_CHANGE_SOMPI: u64 = 20_000_000;

pub fn rest_url() -> String {
    std::env::var("KASPA_REST_URL_TESTNET10").unwrap_or_else(|_| "https://api-tn10.kaspa.org".into())
}

pub fn kascov_url() -> String {
    format!("https://kascov.io/data/{NETWORK}")
}

// ---------------------------------------------------------------------------
// Keys & addresses
// ---------------------------------------------------------------------------

/// Same secp256k1 key the vault uses for EVM, read from 1Claw for this call only.
pub async fn agent_keypair(db: &DbPool, agent_id: &str) -> Result<Keypair> {
    match db.resolve_vault(agent_id).await.context("vault resolution failed")? {
        VaultInfo::Oneclaw { vault_id, signing_key_path } => {
            keypair_from_hex(&oneclaw_get_secret(&vault_id, &signing_key_path).await?)
        }
        VaultInfo::Orbitport { .. } => bail!(
            "Kaspa needs a 1Claw vault: Orbitport KMS cannot sign Schnorr (ECDSA support not implemented)"
        ),
    }
}

pub fn keypair_from_hex(s: &str) -> Result<Keypair> {
    let bytes = hex::decode(s.trim()).context("private key is not hex")?;
    Keypair::from_seckey_slice(secp256k1::SECP256K1, &bytes).context("invalid secp256k1 private key")
}

pub fn address_of(kp: &Keypair) -> Address {
    Address::new(Prefix::Testnet, Version::PubKey, &kp.x_only_public_key().0.serialize())
}

pub fn p2pk_script(kp: &Keypair) -> ScriptPublicKey {
    pay_to_address_script(&address_of(kp))
}

/// Parses and checks the address is for testnet (we never sign for mainnet).
pub fn parse_address(s: &str) -> Result<Address> {
    let addr = Address::try_from(s.trim()).map_err(|e| anyhow::anyhow!("invalid Kaspa address: {e}"))?;
    ensure!(addr.prefix == Prefix::Testnet, "only kaspatest: addresses are supported (testnet-10)");
    Ok(addr)
}

/// "1.5" KAS → 150_000_000 sompi. Exact decimal parsing, max 8 decimals.
pub fn kas_to_sompi(s: &str) -> Result<u64> {
    let s = s.trim();
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    ensure!(
        !(int.is_empty() && frac.is_empty())
            && int.chars().chain(frac.chars()).all(|c| c.is_ascii_digit())
            && frac.len() <= 8,
        "amount must be a decimal KAS string with at most 8 decimals"
    );
    let int: u64 = if int.is_empty() { 0 } else { int.parse()? };
    let frac: u64 = if frac.is_empty() { 0 } else { format!("{frac:0<8}").parse()? };
    int.checked_mul(SOMPI_PER_KAS)
        .and_then(|v| v.checked_add(frac))
        .context("amount overflow")
}

pub fn sompi_to_kas(v: u64) -> String {
    format!("{}.{:08}", v / SOMPI_PER_KAS, v % SOMPI_PER_KAS)
}

// ---------------------------------------------------------------------------
// Transaction building (pure, unit-tested)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Utxo {
    pub outpoint: TransactionOutpoint,
    pub entry: UtxoEntry,
}

/// 1-to-1 transfer with change back to the sender, signed. Returns (tx, fee).
/// `feerate` is sompi per gram of mass.
pub fn build_send(
    kp: &Keypair,
    utxos: &[Utxo],
    to: &Address,
    amount: u64,
    feerate: f64,
) -> Result<(MutableTransaction<Transaction>, u64)> {
    ensure!(amount > 0, "amount must be > 0");
    let change_spk = pay_to_address_script(&address_of(kp));
    let calc = MassCalculator::new_with_consensus_params(&TESTNET_PARAMS);
    let cofactors = TESTNET_PARAMS.block_mass_cofactors();

    // shortcut: largest-first coin selection, no maturity check beyond skipping coinbase.
    let mut sorted: Vec<&Utxo> = utxos.iter().filter(|u| !u.entry.is_coinbase).collect();
    sorted.sort_by(|a, b| b.entry.amount.cmp(&a.entry.amount));

    let mut fee = 0u64;
    for _ in 0..5 {
        let mut picked = Vec::new();
        let mut total = 0u64;
        for u in &sorted {
            if total >= amount + fee {
                break;
            }
            total += u.entry.amount;
            picked.push(*u);
        }
        ensure!(
            total >= amount + fee,
            "insufficient funds: have {} KAS, need {} KAS + fee",
            sompi_to_kas(total),
            sompi_to_kas(amount)
        );

        let mut change = total - amount - fee;
        let mut outputs = vec![TransactionOutput::new(amount, pay_to_address_script(to))];
        if change >= MIN_CHANGE_SOMPI {
            outputs.push(TransactionOutput::new(change, change_spk.clone()));
        } else {
            change = 0;
        }
        let inputs = picked
            .iter()
            .map(|u| TransactionInput::new(u.outpoint, vec![], 0, 1))
            .collect();
        let tx = Transaction::new(TX_VERSION, inputs, outputs, 0, SUBNETWORK_ID_NATIVE, 0, vec![]);
        let mtx = MutableTransaction::with_entries(tx, picked.iter().map(|u| u.entry.clone()).collect());

        // Storage mass is committed in the tx, so set it before signing.
        let ctx_mass = calc
            .calc_contextual_masses(&mtx.as_verifiable())
            .context("storage mass incomputable (amount too small?)")?;
        mtx.tx.set_storage_mass(ctx_mass.storage_mass);
        let mut signed = sign(mtx, *kp);
        signed.tx.finalize();

        let nc_mass = calc.calc_non_contextual_masses(&signed.tx);
        let mass = Mass::new(nc_mass, ctx_mass).normalized_max(&cofactors);
        let required = (mass as f64 * feerate).ceil() as u64;
        let actual_fee = total - amount - change;
        if actual_fee >= required {
            return Ok((signed, actual_fee));
        }
        fee = required;
    }
    bail!("fee did not converge")
}

/// Signature script for a P2PK (Schnorr) input of `tx`: OP_DATA_65 <sig ‖ SIGHASH_ALL>.
pub fn p2pk_sig_script(tx: &MutableTransaction<Transaction>, input_index: usize, kp: &Keypair) -> Vec<u8> {
    use kaspa_consensus_core::hashing::{
        sighash::{SigHashReusedValuesUnsync, calc_schnorr_signature_hash},
        sighash_type::SIG_HASH_ALL,
    };
    let digest = calc_schnorr_signature_hash(&tx.as_verifiable(), input_index, SIG_HASH_ALL, &SigHashReusedValuesUnsync::new());
    let sig = kp.sign_schnorr(secp256k1::Message::from_digest(digest.as_bytes()));
    std::iter::once(65u8).chain(*sig.as_ref()).chain([SIG_HASH_ALL.to_u8()]).collect()
}

/// Minimum fee (sompi) for a fully signed tx: max(compute, transient, storage) mass × feerate.
pub fn required_fee(tx: &Transaction, entries: &[UtxoEntry], feerate: f64) -> Result<u64> {
    let calc = MassCalculator::new_with_consensus_params(&TESTNET_PARAMS);
    let mtx = MutableTransaction::with_entries(tx.clone(), entries.to_vec());
    let ctx_mass = calc
        .calc_contextual_masses(&mtx.as_verifiable())
        .context("storage mass incomputable (an output is too small?)")?;
    let mass = Mass::new(calc.calc_non_contextual_masses(tx), ctx_mass).normalized_max(&TESTNET_PARAMS.block_mass_cofactors());
    Ok((mass as f64 * feerate).ceil() as u64)
}

/// JSON body for POST {rest}/transactions.
pub fn tx_to_rest_json(tx: &Transaction) -> Value {
    json!({
        "transaction": {
            "version": tx.version,
            "inputs": tx.inputs.iter().map(|i| json!({
                "previousOutpoint": {
                    "transactionId": i.previous_outpoint.transaction_id.to_string(),
                    "index": i.previous_outpoint.index,
                },
                "signatureScript": hex::encode(&i.signature_script),
                "sequence": i.sequence,
                "sigOpCount": i.compute_commit.sig_op_count().unwrap_or(0),
                "computeBudget": i.compute_commit.compute_budget().unwrap_or(0),
            })).collect::<Vec<_>>(),
            "outputs": tx.outputs.iter().map(|o| {
                let mut out = json!({
                    "amount": o.value,
                    "scriptPublicKey": {
                        "version": o.script_public_key.version(),
                        "scriptPublicKey": hex::encode(o.script_public_key.script()),
                    },
                });
                if let Some(c) = &o.covenant {
                    out["covenant"] = json!({ "authorizingInput": c.authorizing_input, "covenantId": c.covenant_id.to_string() });
                }
                out
            }).collect::<Vec<_>>(),
            "lockTime": tx.lock_time,
            "subnetworkId": tx.subnetwork_id.to_string(),
            "gas": tx.gas,
            "payload": hex::encode(&tx.payload),
        },
        "allowOrphan": false,
    })
}

// ---------------------------------------------------------------------------
// REST client
// ---------------------------------------------------------------------------

async fn get_json(url: &str) -> Result<Value> {
    let resp = reqwest::Client::new().get(url).send().await.with_context(|| format!("GET {url}"))?;
    let status = resp.status();
    let body: Value = resp.json().await.with_context(|| format!("GET {url}: invalid JSON"))?;
    ensure!(status.is_success(), "GET {url} → {status}: {body}");
    Ok(body)
}

pub async fn get_balance(addr: &Address) -> Result<u64> {
    let v = get_json(&format!("{}/addresses/{addr}/balance", rest_url())).await?;
    v["balance"].as_u64().context("missing balance in response")
}

pub async fn get_utxos(addr: &Address) -> Result<Vec<Utxo>> {
    let v = get_json(&format!("{}/addresses/{addr}/utxos", rest_url())).await?;
    parse_utxos(&v)
}

fn parse_utxos(v: &Value) -> Result<Vec<Utxo>> {
    v.as_array()
        .context("utxos response is not an array")?
        .iter()
        .map(|u| {
            let txid: TransactionId = u["outpoint"]["transactionId"]
                .as_str()
                .context("utxo txid")?
                .parse()
                .context("utxo txid hex")?;
            let index = u["outpoint"]["index"].as_u64().context("utxo index")? as u32;
            let e = &u["utxoEntry"];
            let amount: u64 = e["amount"].as_str().context("utxo amount")?.parse()?;
            let spk = hex::decode(e["scriptPublicKey"]["scriptPublicKey"].as_str().context("utxo spk")?)?;
            let daa: u64 = e["blockDaaScore"].as_str().unwrap_or("0").parse()?;
            Ok(Utxo {
                outpoint: TransactionOutpoint::new(txid, index),
                entry: UtxoEntry::new(
                    amount,
                    ScriptPublicKey::from_vec(0, spk),
                    daa,
                    e["isCoinbase"].as_bool().unwrap_or(false),
                    None,
                ),
            })
        })
        .collect()
}

/// Node's normal-priority feerate (sompi/gram), floored at the 1 sompi/gram relay minimum.
pub async fn get_feerate() -> Result<f64> {
    let v = get_json(&format!("{}/info/fee-estimate", rest_url())).await?;
    Ok(v["normalBuckets"][0]["feerate"].as_f64().unwrap_or(1.0).max(1.0))
}

/// Submits a signed tx; returns the txid the node accepted.
pub async fn submit(tx: &Transaction) -> Result<String> {
    let url = format!("{}/transactions", rest_url());
    let resp = reqwest::Client::new()
        .post(&url)
        .json(&tx_to_rest_json(tx))
        .send()
        .await
        .context("submit request failed")?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    ensure!(status.is_success(), "node rejected tx ({status}): {body}");
    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    Ok(v["transactionId"].as_str().map(str::to_string).unwrap_or_else(|| tx.id().to_string()))
}

pub async fn get_tx(txid: &str) -> Result<Value> {
    ensure!(txid.len() == 64 && txid.chars().all(|c| c.is_ascii_hexdigit()), "txid must be 64 hex chars");
    get_json(&format!("{}/transactions/{txid}?inputs=false&outputs=true&resolve_previous_outpoints=no", rest_url())).await
}

/// kascov covenant story (lineage + UTXOs with revealed redeem scripts).
pub async fn get_covenant(covenant_id: &str) -> Result<Value> {
    ensure!(
        covenant_id.len() == 64 && covenant_id.chars().all(|c| c.is_ascii_hexdigit()),
        "covenantId must be 64 hex chars"
    );
    get_json(&format!("{}/c/{covenant_id}.json", kascov_url())).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_consensus_core::tx::VerifiableTransaction;
    use kaspa_txscript::{caches::Cache, covenants::CovenantsContext, EngineCtx, TxScriptEngine};
    use kaspa_consensus_core::hashing::sighash::SigHashReusedValuesUnsync;

    #[test]
    fn kas_amounts() {
        assert_eq!(kas_to_sompi("1.5").unwrap(), 150_000_000);
        assert_eq!(kas_to_sompi("0.00000001").unwrap(), 1);
        assert_eq!(kas_to_sompi("12").unwrap(), 1_200_000_000);
        assert!(kas_to_sompi("1.123456789").is_err());
        assert!(kas_to_sompi("-1").is_err());
        assert!(kas_to_sompi(".").is_err());
        assert_eq!(sompi_to_kas(150_000_001), "1.50000001");
    }

    #[test]
    fn address_and_mainnet_guard() {
        let kp = keypair_from_hex("0x0101010101010101010101010101010101010101010101010101010101010101").unwrap();
        let a = address_of(&kp).to_string();
        assert!(a.starts_with("kaspatest:q"), "{a}");
        assert_eq!(parse_address(&a).unwrap().to_string(), a);
        let main = Address::new(Prefix::Mainnet, Version::PubKey, &[1u8; 32]).to_string();
        assert!(parse_address(&main).is_err());
    }

    /// Builds a send from fake UTXOs and runs every input through the real script engine.
    #[test]
    fn send_tx_signatures_verify() {
        let kp = keypair_from_hex("0202020202020202020202020202020202020202020202020202020202020202").unwrap();
        let me = pay_to_address_script(&address_of(&kp));
        let utxos: Vec<Utxo> = (0..3u8)
            .map(|i| Utxo {
                outpoint: TransactionOutpoint::new(TransactionId::from_bytes([i + 1; 32]), 0),
                entry: UtxoEntry::new(2 * SOMPI_PER_KAS, me.clone(), 100, false, None),
            })
            .collect();
        let to = Address::new(Prefix::Testnet, Version::PubKey, &[7u8; 32]);
        let (tx, fee) = build_send(&kp, &utxos, &to, 3 * SOMPI_PER_KAS, 100.0).unwrap();

        assert_eq!(tx.tx.inputs.len(), 2);
        assert_eq!(tx.tx.outputs[0].value, 3 * SOMPI_PER_KAS);
        assert!(fee > 0);
        let out_sum: u64 = tx.tx.outputs.iter().map(|o| o.value).sum();
        assert_eq!(out_sum + fee, 4 * SOMPI_PER_KAS);

        let verifiable = tx.as_verifiable();
        let cache = Cache::new(0);
        let reused = SigHashReusedValuesUnsync::new();
        let cov = CovenantsContext::default();
        for i in 0..tx.tx.inputs.len() {
            let ctx = EngineCtx::new(&cache).with_reused(&reused).with_covenants_ctx(&cov);
            let mut vm = TxScriptEngine::from_transaction_input(
                &verifiable,
                &tx.tx.inputs[i],
                i,
                verifiable.utxo(i).unwrap(),
                ctx,
                Default::default(),
            );
            vm.execute().unwrap_or_else(|e| panic!("input {i} failed script check: {e}"));
        }

        let body = tx_to_rest_json(&tx.tx);
        assert_eq!(body["transaction"]["inputs"][0]["signatureScript"].as_str().unwrap().len(), 132);
    }

    /// Live: real tn10 UTXOs signed with the wrong key. The node must parse the tx and
    /// reject it on the signature, which proves format/version/mass are accepted.
    /// cargo test --lib live_submit_format -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn live_submit_format() {
        let src = parse_address("kaspatest:qpqz2vxj23kvh0m73ta2jjn2u4cv4tlufqns2eap8mxyyt0rvrxy6ejkful67").unwrap();
        let utxos = get_utxos(&src).await.unwrap();
        println!("utxos: {}, balance: {}", utxos.len(), get_balance(&src).await.unwrap());
        let feerate = get_feerate().await.unwrap();
        let kp = keypair_from_hex("0404040404040404040404040404040404040404040404040404040404040404").unwrap();
        let (tx, fee) = build_send(&kp, &utxos, &address_of(&kp), SOMPI_PER_KAS, feerate).unwrap();
        println!("feerate {feerate}, fee {fee}");
        let err = submit(&tx.tx).await.unwrap_err().to_string();
        println!("{err}");
        assert!(err.contains("signature") || err.contains("script"), "{err}");
    }

    #[test]
    fn insufficient_funds() {
        let kp = keypair_from_hex("0303030303030303030303030303030303030303030303030303030303030303").unwrap();
        let to = Address::new(Prefix::Testnet, Version::PubKey, &[7u8; 32]);
        assert!(build_send(&kp, &[], &to, SOMPI_PER_KAS, 1.0).is_err());
    }
}
