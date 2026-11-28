// Kaspa MCPs over the same JSON-RPC shape as native_mcp:
//   kaspa_testnet-10_native        → wallet tools (address, balance, send, tx status)
//   kaspa_testnet-10_app_{appId}   → tools generated from an argentc artifact.json

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Map, Value, json};

use crate::{
    db::DbPool,
    kaspa::{self, NETWORK},
    mcps::native_mcp::{json_rpc_error, json_rpc_ok},
};

const INSTRUCTIONS: &str = "Key management is fully abstracted. You do not need to provide private keys, sign transactions, or manage wallets. Simply call the available tools — transactions are signed and broadcast automatically on your behalf. Network: Kaspa testnet-10. Amounts are in KAS (decimal strings), 1 KAS = 100000000 sompi.";

pub fn native_name() -> String {
    format!("kaspa_{NETWORK}_native")
}

pub fn app_name(app_id: &str) -> String {
    format!("kaspa_{NETWORK}_app_{app_id}")
}

/// Shared JSON-RPC loop; `call` runs a tool and returns its JSON result.
async fn dispatch<F, Fut>(db: &DbPool, agent_id: &str, mcp_name: &str, tools: Value, body: Value, call: F) -> Value
where
    F: FnOnce(String, Map<String, Value>) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    let method = body["method"].as_str().unwrap_or("");
    let id = body.get("id").cloned();
    match method {
        "initialize" => json_rpc_ok(
            id,
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": mcp_name, "version": "1.0.0", "instructions": INSTRUCTIONS },
            }),
        ),
        "notifications/initialized" | "notifications/cancelled" => Value::Null,
        "ping" => json_rpc_ok(id, json!({})),
        "tools/list" => json_rpc_ok(id, json!({ "tools": tools })),
        "tools/call" => {
            let tool = body["params"]["name"].as_str().unwrap_or("").to_string();
            let args = body["params"]["arguments"].as_object().cloned().unwrap_or_default();
            let args_log = Value::Object(args.clone());
            let result = call(tool.clone(), args).await;
            let (text, is_error) = match &result {
                Ok(v) => (v.to_string(), false),
                Err(e) => (format!("{e:#}"), true),
            };
            db.log_tool_call(
                agent_id,
                mcp_name,
                Some("Kaspa"),
                &tool,
                Some(&args_log),
                if is_error { "error" } else { "ok" },
                (!is_error).then_some(text.as_str()),
                is_error.then_some(text.as_str()),
            )
            .await;
            json_rpc_ok(id, json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }))
        }
        _ => json_rpc_error(id, -32601, format!("method not found: {method}")),
    }
}

fn str_arg<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| anyhow!("missing '{key}' argument"))
}

// ---------------------------------------------------------------------------
// Native wallet MCP
// ---------------------------------------------------------------------------

pub const NATIVE_TOOL_COUNT: usize = 4;

fn native_tools() -> Value {
    let addr = json!({ "type": "string", "description": "Kaspa testnet address (kaspatest:...)" });
    json!([
        { "name": "kaspaAddress", "description": "Your agent's Kaspa testnet-10 address (derived from your Orloj vault key)",
          "inputSchema": { "type": "object", "properties": {} } },
        { "name": "kaspaBalance", "description": "KAS balance of an address (defaults to your own)",
          "inputSchema": { "type": "object", "properties": { "address": addr } } },
        { "name": "kaspaSend", "description": "Send KAS from your wallet. Change returns to you; the fee is computed from tx mass and the node feerate.",
          "inputSchema": { "type": "object", "properties": {
              "to": addr,
              "amountKas": { "type": "string", "description": "Amount in KAS, decimal string, e.g. \"1.5\"" },
              "dryRun": { "type": "boolean", "description": "Build and sign but do not broadcast (default false)" },
          }, "required": ["to", "amountKas"] } },
        { "name": "kaspaTxStatus", "description": "Look up a transaction by id (acceptance, outputs)",
          "inputSchema": { "type": "object", "properties": { "txid": { "type": "string" } }, "required": ["txid"] } },
    ])
}

pub async fn dispatch_native(db: &DbPool, agent_id: &str, body: Value) -> Value {
    dispatch(db, agent_id, &native_name(), native_tools(), body, |tool, args| async move {
        match tool.as_str() {
            "kaspaAddress" => {
                let kp = kaspa::agent_keypair(db, agent_id).await?;
                Ok(json!({ "address": kaspa::address_of(&kp).to_string(), "network": NETWORK }))
            }
            "kaspaBalance" => {
                let addr = match args.get("address").and_then(Value::as_str) {
                    Some(a) => kaspa::parse_address(a)?,
                    None => kaspa::address_of(&kaspa::agent_keypair(db, agent_id).await?),
                };
                let sompi = kaspa::get_balance(&addr).await?;
                Ok(json!({ "address": addr.to_string(), "balanceKas": kaspa::sompi_to_kas(sompi), "balanceSompi": sompi.to_string() }))
            }
            "kaspaSend" => {
                let to = kaspa::parse_address(str_arg(&args, "to")?)?;
                let amount = kaspa::kas_to_sompi(str_arg(&args, "amountKas")?)?;
                let dry_run = args.get("dryRun").and_then(Value::as_bool).unwrap_or(false);
                let kp = kaspa::agent_keypair(db, agent_id).await?;
                let from = kaspa::address_of(&kp);
                let (utxos, feerate) = tokio::try_join!(kaspa::get_utxos(&from), kaspa::get_feerate())?;
                let (tx, fee) = kaspa::build_send(&kp, &utxos, &to, amount, feerate)?;
                let txid = if dry_run { tx.tx.id().to_string() } else { kaspa::submit(&tx.tx).await? };
                Ok(json!({
                    "txid": txid, "broadcast": !dry_run, "from": from.to_string(), "to": to.to_string(),
                    "amountKas": kaspa::sompi_to_kas(amount), "feeKas": kaspa::sompi_to_kas(fee),
                }))
            }
            "kaspaTxStatus" => kaspa::get_tx(str_arg(&args, "txid")?).await,
            other => bail!("unknown tool: {other}"),
        }
    })
    .await
}

// ---------------------------------------------------------------------------
// Argent app MCP: artifact.json → tools
// ---------------------------------------------------------------------------

/// Validates the parts of an argentc artifact we rely on. Returns (app_id, app_name).
pub fn validate_artifact(a: &Value) -> Result<(String, String)> {
    ensure!(a["schema_version"] == 1, "unsupported artifact schema_version (expected 1)");
    ensure!(a["generator"]["name"] == "argentc", "artifact must be produced by argentc");
    let id = a["id"].as_str().context("artifact.id missing")?;
    ensure!(id.len() == 64 && id.chars().all(|c| c.is_ascii_hexdigit()), "artifact.id must be 64 hex chars");
    let app = a["app"].as_str().context("artifact.app missing")?;
    ensure!(!app.is_empty() && app.len() <= 128, "artifact.app must be 1..128 chars");
    ensure!(a["argent"]["actors"].as_array().is_some_and(|v| !v.is_empty()), "artifact.argent.actors missing");
    ensure!(a["sil_abi"]["contracts"].is_object(), "artifact.sil_abi.contracts missing");
    app_tools(a)?;
    Ok((id.to_lowercase(), app.to_string()))
}

/// Portable-ABI type → JSON Schema. `sig`/`datasig` never reach here (Orloj signs).
fn type_schema(ty: &Value, structs: &Value, depth: u8) -> Result<Value> {
    ensure!(depth < 16, "ABI type nesting too deep");
    let kind = ty["kind"].as_str().context("ABI type without kind")?;
    Ok(match kind {
        "int" | "temporal" => json!({ "type": "integer", "description": kind }),
        "bool" => json!({ "type": "boolean" }),
        "byte" => json!({ "type": "integer", "minimum": 0, "maximum": 255 }),
        "string" => json!({ "type": "string" }),
        "bytes" => json!({ "type": "string", "description": "hex bytes" }),
        "fixed_bytes" => json!({ "type": "string", "description": format!("hex, exactly {} bytes", ty["len"]) }),
        "pubkey" => json!({ "type": "string", "description": "32-byte x-only pubkey hex, or \"me\" for your agent key" }),
        "fixed_array" => {
            let n = ty["len"].as_u64().context("fixed_array len")?;
            json!({ "type": "array", "items": type_schema(&ty["item"], structs, depth + 1)?, "minItems": n, "maxItems": n })
        }
        "dynamic_array" => json!({ "type": "array", "items": type_schema(&ty["item"], structs, depth + 1)? }),
        "struct" => {
            let name = ty["name"].as_str().context("struct name")?;
            let fields = structs[name]["fields"].as_array().with_context(|| format!("unknown struct {name}"))?;
            let mut props = Map::new();
            for f in fields {
                props.insert(f["name"].as_str().context("field name")?.into(), type_schema(&f["type"], structs, depth + 1)?);
            }
            json!({ "type": "object", "description": name, "properties": props, "required": props.keys().collect::<Vec<_>>() })
        }
        other => bail!("unsupported ABI type kind: {other}"),
    })
}

fn names(v: &Value) -> String {
    v.as_array()
        .map(|a| a.iter().filter_map(|x| x["name"].as_str()).collect::<Vec<_>>().join(", "))
        .unwrap_or_default()
}

/// One tool per actor entry (+ getState per actor + appInfo).
pub fn app_tools(a: &Value) -> Result<Vec<Value>> {
    let structs = &a["sil_abi"]["structs"];
    let hex32 = json!({ "type": "string", "description": "covenant id (64 hex)" });
    let mut tools = vec![json!({
        "name": "appInfo",
        "description": format!("Info about the Argent app {} (actors, state layout, entries)", a["app"].as_str().unwrap_or("")),
        "inputSchema": { "type": "object", "properties": {} },
    })];

    for actor in a["argent"]["actors"].as_array().context("actors")? {
        let actor_name = actor["name"].as_str().context("actor name")?;
        tools.push(json!({
            "name": format!("{actor_name}_getState"),
            "description": format!("Live UTXOs and lineage of a {actor_name} covenant (from kascov.io)"),
            "inputSchema": { "type": "object", "properties": { "covenantId": hex32 }, "required": ["covenantId"] },
        }));

        for entry in actor["entries"].as_array().context("actor entries")? {
            let entry_name = entry["name"].as_str().context("entry name")?;
            let contract = entry["abi"]["contract"].as_str().unwrap_or(actor_name);
            let abi_entry = entry["abi"]["entry"].as_str().unwrap_or(entry_name);
            let params = a["sil_abi"]["contracts"][contract]["entries"][abi_entry]["params"]
                .as_array()
                .with_context(|| format!("sil_abi has no {contract}.{abi_entry}"))?;
            // Witnesses and hidden params are filled by Orloj from the artifact, not by the agent.
            let hidden: Vec<&str> = entry["hidden_params"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|h| h["name"].as_str())
                .chain(entry["witnesses"].as_array().into_iter().flatten().filter_map(|w| w["param"].as_str()))
                .collect();

            let mut props = Map::new();
            let mut required = vec![json!("covenantId")];
            props.insert("covenantId".into(), hex32.clone());
            for p in params {
                let pname = p["name"].as_str().context("param name")?;
                if matches!(p["type"]["kind"].as_str(), Some("sig" | "datasig")) || hidden.contains(&pname) {
                    continue;
                }
                props.insert(pname.into(), type_schema(&p["type"], structs, 0)?);
                required.push(json!(pname));
            }
            for c in entry["consumes"].as_array().into_iter().flatten() {
                let cname = format!("{}CovenantIds", c["name"].as_str().context("consumes name")?);
                let (min, max) = match c["cardinality"]["kind"].as_str() {
                    Some("range") => (c["cardinality"]["minimum"].as_u64().unwrap_or(0), c["cardinality"]["maximum"].as_u64()),
                    _ => (1, Some(1)),
                };
                props.insert(cname.clone(), json!({ "type": "array", "items": hex32, "minItems": min, "maxItems": max,
                    "description": format!("{} covenant(s) consumed alongside", c["actor"].as_str().unwrap_or("?")) }));
                if min > 0 {
                    required.push(json!(cname));
                }
            }
            props.insert("dryRun".into(), json!({ "type": "boolean", "description": "Simulate only (default true)" }));

            let emits = match entry["emits"]["kind"].as_str() {
                Some("none") => "destroys the covenant".to_string(),
                _ => format!("emits: {}", names(&entry["emits"]["outputs"])),
            };
            let consumes = match names(&entry["consumes"]) {
                s if s.is_empty() => String::new(),
                s => format!("; consumes: {s}"),
            };
            tools.push(json!({
                "name": format!("{actor_name}_{entry_name}"),
                "description": format!("{actor_name}.{entry_name} ({} entry): {emits}{consumes}", entry["kind"].as_str().unwrap_or("?")),
                "inputSchema": { "type": "object", "properties": props, "required": required },
            }));
        }
    }
    Ok(tools)
}

fn app_info(a: &Value) -> Value {
    let states = &a["argent"]["states"];
    let actors: Vec<Value> = a["argent"]["actors"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|act| {
            let state = act["state"].as_str().unwrap_or("");
            let fields = states.as_array().and_then(|s| s.iter().find(|x| x["name"] == state)).map(|s| s["fields"].clone());
            json!({ "name": act["name"], "state": state, "stateFields": fields,
                    "entries": act["entries"].as_array().into_iter().flatten().map(|e| e["name"].clone()).collect::<Vec<_>>() })
        })
        .collect();
    json!({ "app": a["app"], "artifactId": a["id"], "network": NETWORK, "actors": actors })
}

pub async fn dispatch_app(db: &DbPool, agent_id: &str, app_id: &str, artifact: &Value, body: Value) -> Value {
    let tools = match app_tools(artifact) {
        Ok(t) => t,
        Err(e) => return json_rpc_error(body.get("id").cloned(), -32603, format!("bad artifact: {e:#}")),
    };
    let entry_tools: Vec<String> = tools.iter().filter_map(|t| t["name"].as_str().map(str::to_string)).collect();
    dispatch(db, agent_id, &app_name(app_id), Value::Array(tools), body, |tool, args| async move {
        if tool == "appInfo" {
            return Ok(app_info(artifact));
        }
        if tool.ends_with("_getState") {
            let c = kaspa::get_covenant(str_arg(&args, "covenantId")?).await?;
            let live: Vec<&Value> = c["utxos"].as_array().into_iter().flatten().filter(|u| u["live"] == true).collect();
            return Ok(json!({
                "covenantId": c["covenant_id"], "status": c["status"], "liveValueSompi": c["live_value"],
                "liveUtxos": live, "eventCount": c["event_count"], "argentBuild": c.get("argent_build"),
            }));
        }
        ensure!(entry_tools.contains(&tool), "unknown tool: {tool}");
        // shortcut: entry execution (TxBuilder + witnesses + preflight) is PLAN.md phase 3; read-only PoC for now.
        bail!("{tool}: executing covenant entries is not enabled in this PoC yet (read-only). Use appInfo / *_getState.")
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../../tests/fixtures/kcc20-public-mint.artifact.json")).unwrap()
    }

    #[test]
    fn public_mint_tools() {
        let a = fixture();
        let (id, app) = validate_artifact(&a).unwrap();
        assert_eq!(app, "KCC20PublicMint");
        assert_eq!(id.len(), 64);

        let tools = app_tools(&a).unwrap();
        let get = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap_or_else(|| panic!("no tool {n}"));
        for n in ["appInfo", "PublicMint_getState", "PublicMint_mint", "PublicMint_split", "KCC20_transfer", "TokenSeed_create"] {
            get(n);
        }

        // mint: recipient_state struct exposed; witnesses hidden.
        let mint = &get("PublicMint_mint")["inputSchema"];
        assert_eq!(mint["properties"]["recipient_state"]["type"], "object");
        assert!(mint["properties"]["recipient_state"]["properties"]["amount"].is_object());
        assert!(mint["properties"].get("gen__kcc20_prefix").is_none());

        // reclaim: signature is Orloj's job, not an argument.
        let reclaim = &get("PublicMint_reclaim")["inputSchema"];
        assert!(reclaim["properties"].get("owner_signature").is_none());

        // transfer consumes 0..2 delegates.
        let delegates = &get("KCC20_transfer")["inputSchema"]["properties"]["delegatesCovenantIds"];
        assert_eq!(delegates["maxItems"], 2);
    }

    #[test]
    fn native_tool_count_matches() {
        assert_eq!(native_tools().as_array().unwrap().len(), NATIVE_TOOL_COUNT);
    }

    #[test]
    fn rejects_bad_artifacts() {
        let mut a = fixture();
        a["schema_version"] = json!(2);
        assert!(validate_artifact(&a).is_err());
        let mut a = fixture();
        a["id"] = json!("../etc");
        assert!(validate_artifact(&a).is_err());
        assert!(validate_artifact(&json!({})).is_err());
    }
}
