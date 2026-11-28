//! Launch and mint a KCC-20 token (kcc20-reference `KCC20PublicMint`) on Kaspa
//! testnet-10, paying fees from an Orloj agent's 1Claw vault key.
//!
//!   kaspa-kcc20 address              agent's Kaspa address + balance
//!   kaspa-kcc20 launch [--supply N] [--lot N] [--dry-run]
//!   kaspa-kcc20 mint   [--amount N] [--dry-run]
//!
//! Env: KASPA_AGENT_ID, plus the registry's DATABASE_URL / ONECLAW_* (read from
//! ORLOJ_ENV, default ../registry/.env). State of the launch lives in build/launch.json.

use std::{collections::BTreeMap, path::Path};

use anyhow::{Context, Result, anyhow, bail, ensure};
use argent_runtime::{ArtifactValue, CovenantOutput, EntryCall, InputSigScript, TxBuilder, TxContext, args, state};
use kaspa_consensus_core::{
    Hash,
    tx::{CovenantBinding, ScriptPublicKey, Transaction, TransactionId, TransactionOutpoint, UtxoEntry},
};
use orloj_backend_rust::{
    db::DbPool,
    kaspa::{self, SOMPI_PER_KAS, Utxo},
};
use secp256k1::Keypair;
use serde_json::{Value, json};

/// KAS locked in each covenant output; small outputs explode KIP-9 storage mass.
const COV_VALUE: u64 = SOMPI_PER_KAS;
const MIN_CHANGE: u64 = 20_000_000;
const OWNER_P2PK_SCHNORR: u8 = 0x00;
const BORROW_DISABLED: u8 = 0x00;
const EXTENSION: [u8; 32] = [0u8; 32];

type State = BTreeMap<String, ArtifactValue>;

fn minter_state(remaining: i64, lot: i64, owner: &[u8; 32]) -> State {
    state! { remaining: remaining, mint_amount: lot, owner: owner.to_vec(), extension_commitment: EXTENSION.to_vec() }
}

fn token_state(owner: &[u8; 32], amount: i64) -> State {
    state! {
        amount: amount,
        owner: owner.to_vec(),
        owner_scheme: OWNER_P2PK_SCHNORR,
        borrow_scheme: BORROW_DISABLED,
        borrow_guard: vec![0u8; 32],
        extension_commitment: EXTENSION.to_vec()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Result<Vec<u8>> {
    ensure!(s.len() % 2 == 0, "odd hex length");
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).context("bad hex")).collect()
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

/// Builds a tx whose fee covers its mass: `make(fee)` returns the tx + input entries.
fn with_fee(feerate: f64, make: impl Fn(u64) -> Result<(Transaction, Vec<UtxoEntry>, u64)>) -> Result<(Transaction, u64)> {
    let mut fee = 0;
    for _ in 0..5 {
        let (tx, entries, paid) = make(fee)?;
        let required = kaspa::required_fee(&tx, &entries, feerate)?;
        if paid >= required {
            return Ok((tx, paid));
        }
        fee = required;
    }
    bail!("fee did not converge")
}

/// Largest-first selection of the agent's plain UTXOs covering `need`.
fn pick(utxos: &[Utxo], need: u64) -> Result<(Vec<Utxo>, u64)> {
    let mut sorted: Vec<&Utxo> = utxos.iter().filter(|u| !u.entry.is_coinbase).collect();
    sorted.sort_by(|a, b| b.entry.amount.cmp(&a.entry.amount));
    let (mut picked, mut total) = (Vec::new(), 0);
    for u in sorted {
        if total >= need {
            break;
        }
        total += u.entry.amount;
        picked.push(u.clone());
    }
    ensure!(total >= need, "insufficient KAS: have {}, need {}", kaspa::sompi_to_kas(total), kaspa::sompi_to_kas(need));
    Ok((picked, total))
}

/// Adds funding inputs (signed by the agent) and a change output to `ctx`.
fn fund<'a>(mut ctx: TxContext<'a>, kp: &'a Keypair, picked: &[Utxo], change: u64) -> TxContext<'a> {
    for u in picked {
        ctx = ctx.input(
            u.outpoint,
            u.entry.clone(),
            InputSigScript::with_transaction(move |tx, i| kaspa::p2pk_sig_script(tx, i, kp)),
            0,
        );
    }
    if change > 0 {
        ctx = ctx.output(kaspa::p2pk_script(kp), None, change);
    }
    ctx
}

fn save_output(tx: &Transaction, index: u32) -> Result<Value> {
    let o = CovenantOutput::from_tx(tx, index)?;
    Ok(json!({
        "txid": o.outpoint.transaction_id.to_string(), "index": index, "value": o.utxo.amount,
        "spk": hex(o.utxo.script_public_key.script()), "covenantId": o.covenant_id.to_string(),
    }))
}

fn load_output(v: &Value) -> Result<CovenantOutput> {
    let txid: TransactionId = v["txid"].as_str().context("txid")?.parse()?;
    let index = v["index"].as_u64().context("index")? as u32;
    let covenant_id: Hash = v["covenantId"].as_str().context("covenantId")?.parse()?;
    let spk = ScriptPublicKey::from_vec(0, unhex(v["spk"].as_str().context("spk")?)?);
    Ok(CovenantOutput {
        index,
        covenant_id,
        outpoint: TransactionOutpoint::new(txid, index),
        utxo: UtxoEntry::new(v["value"].as_u64().context("value")?, spk, 0, false, Some(covenant_id)),
    })
}

fn build_launch(builder: &TxBuilder, kp: &Keypair, utxos: &[Utxo], feerate: f64, supply: i64, lot: i64) -> Result<(Transaction, u64)> {
    let owner = kp.x_only_public_key().0.serialize();
    with_fee(feerate, |fee| {
        let need = 2 * COV_VALUE + fee;
        let (picked, total) = pick(utxos, need)?;
        let change = if total - need >= MIN_CHANGE { total - need } else { 0 };
        let seeder = state! { owner: owner.to_vec(), extension_commitment: EXTENSION.to_vec() };
        // Genesis authorizing input 0 = the first funding input added by `fund`.
        let ctx = TxContext::new()
            .actor_genesis_output(0, "launch::token", "PublicMint", minter_state(supply, lot, &owner), COV_VALUE)
            .actor_genesis_output(0, "launch::token", "TokenSeed", seeder, COV_VALUE);
        let tx = builder.build(&fund(ctx, kp, &picked, change))?;
        let entries = picked.iter().map(|u| u.entry.clone()).collect();
        Ok((tx, entries, total - 2 * COV_VALUE - change))
    })
}

#[allow(clippy::too_many_arguments)]
fn build_mint(
    builder: &TxBuilder,
    kp: &Keypair,
    utxos: &[Utxo],
    feerate: f64,
    minter: &CovenantOutput,
    remaining: i64,
    lot: i64,
    amount: i64,
) -> Result<(Transaction, u64)> {
    let owner = kp.x_only_public_key().0.serialize();
    let recipient = token_state(&owner, amount);
    with_fee(feerate, |fee| {
        // The minter keeps its deposit; we fund the new token output and the fee.
        let need = COV_VALUE + fee;
        let (picked, total) = pick(utxos, need)?;
        let change = if total - need >= MIN_CHANGE { total - need } else { 0 };
        let ctx = TxContext::new()
            .actor_input(
                "PublicMint",
                minter_state(remaining, lot, &owner),
                EntryCall::new("mint").args(args!(recipient.clone())),
                minter.outpoint,
                minter.utxo.clone(),
                0,
            )
            .actor_output("PublicMint", minter_state(remaining - amount, lot, &owner), CovenantBinding::new(0, minter.covenant_id), minter.utxo.amount)
            .actor_output("KCC20", recipient.clone(), CovenantBinding::new(0, minter.covenant_id), COV_VALUE);
        let tx = builder.build(&fund(ctx, kp, &picked, change))?;
        let entries = std::iter::once(minter.utxo.clone()).chain(picked.iter().map(|u| u.entry.clone())).collect();
        Ok((tx, entries, total - COV_VALUE - change))
    })
}

async fn broadcast(tx: &Transaction, dry_run: bool) -> Result<String> {
    if dry_run {
        println!("dry run, not broadcasting:\n{}", kaspa::tx_to_rest_json(tx));
        return Ok(tx.id().to_string());
    }
    kaspa::submit(tx).await
}

#[tokio::main]
async fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let env_path = std::env::var("ORLOJ_ENV").unwrap_or_else(|_| root.join("../registry/.env").display().to_string());
    dotenvy::from_path(&env_path).with_context(|| format!("cannot load {env_path}"))?;

    let argv: Vec<String> = std::env::args().skip(1).collect();
    let cmd = argv.first().map(String::as_str).unwrap_or("");
    let dry_run = argv.iter().any(|a| a == "--dry-run");
    let agent_id = std::env::var("KASPA_AGENT_ID").context("set KASPA_AGENT_ID (an agent with a 1Claw vault)")?;

    let db = DbPool::connect(&std::env::var("DATABASE_URL").context("DATABASE_URL")?).await?;
    let kp = kaspa::agent_keypair(&db, &agent_id).await?;
    let me = kaspa::address_of(&kp);
    println!("agent address: {me}");

    let build_dir = root.join("build/public-mint");
    let launch_path = root.join("build/launch.json");

    match cmd {
        "address" => {
            println!("balance: {} KAS", kaspa::sompi_to_kas(kaspa::get_balance(&me).await?));
        }
        "launch" => {
            ensure!(!launch_path.exists() || dry_run, "{} exists: already launched", launch_path.display());
            let supply: i64 = flag(&argv, "--supply").unwrap_or("1000000".into()).parse()?;
            let lot: i64 = flag(&argv, "--lot").unwrap_or("1000".into()).parse()?;
            ensure!(supply > 0 && lot > 0 && lot <= supply, "need 0 < lot <= supply");

            let artifact = argent::build_file(root.join("contracts/public_mint.ag"), &build_dir)?;
            let builder = TxBuilder::new(&artifact)?;
            let (utxos, feerate) = tokio::try_join!(kaspa::get_utxos(&me), kaspa::get_feerate())?;

            let (tx, fee) = build_launch(&builder, &kp, &utxos, feerate, supply, lot)?;

            let txid = broadcast(&tx, dry_run).await?;
            let minter = save_output(&tx, 0)?;
            println!("launch tx: {txid} (fee {} KAS)", kaspa::sompi_to_kas(fee));
            println!("PublicMint covenant: {}", minter["covenantId"].as_str().unwrap_or(""));
            println!("TokenSeed covenant:  {}", save_output(&tx, 1)?["covenantId"].as_str().unwrap_or(""));
            println!("artifact: {}", build_dir.join("artifact.json").display());
            if !dry_run {
                let doc = json!({ "artifactId": artifact.id, "launchTxid": txid, "supply": supply, "lot": lot,
                                  "remaining": supply, "minter": minter, "seeder": save_output(&tx, 1)?, "mints": [] });
                std::fs::write(&launch_path, serde_json::to_string_pretty(&doc)?)?;
            }
        }
        "mint" => {
            let mut doc: Value = serde_json::from_str(
                &std::fs::read_to_string(&launch_path).context("no build/launch.json: run `launch` first")?,
            )?;
            let artifact = argent::build_file(root.join("contracts/public_mint.ag"), &build_dir)?;
            ensure!(doc["artifactId"] == json!(artifact.id), "contracts changed since launch (artifact id differs)");
            let builder = TxBuilder::new(&artifact)?;
            let lot = doc["lot"].as_i64().context("lot")?;
            let remaining = doc["remaining"].as_i64().context("remaining")?;
            let amount: i64 = flag(&argv, "--amount").map(|a| a.parse()).transpose()?.unwrap_or(lot.min(remaining));
            ensure!(amount > 0 && amount <= lot && amount <= remaining, "amount must be in 1..=min(lot, remaining)");
            let minter = load_output(&doc["minter"])?;
            let (utxos, feerate) = tokio::try_join!(kaspa::get_utxos(&me), kaspa::get_feerate())?;
            let (tx, fee) = build_mint(&builder, &kp, &utxos, feerate, &minter, remaining, lot, amount)?;

            let txid = broadcast(&tx, dry_run).await?;
            println!("mint tx: {txid}: {amount} tokens to {me} (fee {} KAS), {} remaining", kaspa::sompi_to_kas(fee), remaining - amount);
            if !dry_run {
                doc["minter"] = save_output(&tx, 0)?;
                doc["remaining"] = json!(remaining - amount);
                doc["mints"].as_array_mut().ok_or_else(|| anyhow!("mints"))?.push(save_output(&tx, 1)?);
                std::fs::write(&launch_path, serde_json::to_string_pretty(&doc)?)?;
            }
        }
        _ => bail!("usage: kaspa-kcc20 <address|launch|mint> [--supply N] [--lot N] [--amount N] [--dry-run]"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Offline launch → mint with synthetic P2PK UTXOs. `build` runs every input
    /// (covenant scripts and our Schnorr funding sigs) through the script engine.
    #[test]
    fn launch_then_mint_offline() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let out = std::env::temp_dir().join(format!("kaspa-kcc20-test-{}", std::process::id()));
        let artifact = argent::build_file(root.join("contracts/public_mint.ag"), &out).unwrap();
        let builder = TxBuilder::new(&artifact).unwrap();
        let kp = kaspa::keypair_from_hex(&"05".repeat(32)).unwrap();
        let utxo = |seed: u8| Utxo {
            outpoint: TransactionOutpoint::new(TransactionId::from_bytes([seed; 32]), 0),
            entry: UtxoEntry::new(5 * SOMPI_PER_KAS, kaspa::p2pk_script(&kp), 1, false, None),
        };

        let (launch, fee) = build_launch(&builder, &kp, &[utxo(1)], 100.0, 1_000_000, 1000).unwrap();
        assert!(fee > 0);
        assert_eq!(launch.outputs.len(), 3, "minter, seeder, change");
        let required = kaspa::required_fee(&launch, &[utxo(1).entry], 100.0).unwrap();
        assert!(fee >= required);

        let minter = load_output(&save_output(&launch, 0).unwrap()).unwrap();
        let (mint, _) = build_mint(&builder, &kp, &[utxo(2)], 100.0, &minter, 1_000_000, 1000, 1000).unwrap();
        assert_eq!(mint.outputs.len(), 3, "minter, token, change");
        assert_eq!(mint.outputs[1].value, COV_VALUE);
        // Body the REST API gets carries the covenant bindings and v1 compute budgets.
        let body = kaspa::tx_to_rest_json(&mint);
        assert!(body["transaction"]["outputs"][1]["covenant"]["covenantId"].is_string());
        assert!(body["transaction"]["inputs"][0]["computeBudget"].as_u64().unwrap() > 0);

        // Minting more than the lot must fail in the covenant.
        assert!(build_mint(&builder, &kp, &[utxo(3)], 100.0, &minter, 1_000_000, 1000, 1001).is_err());
        let _ = std::fs::remove_dir_all(out);
    }
}
