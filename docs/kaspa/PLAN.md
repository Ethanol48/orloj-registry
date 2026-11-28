# PLAN — Orloj × Kaspa L1 (covenants Argent + kascov)

> **Para la sesión de Claude Code que implemente esto.** Léelo entero antes de tocar código.
> Contexto de investigación (léelo bajo demanda, no entero):
> - `docs/kaspa/ORLOJ_KASCOV.md`: **spec funcional principal** (tools MCP, flujos, kascov API, DA, guardrails)
> - `docs/kaspa/ORLOJ_ARGENT.md`: Argent, forma del `artifact.json`, estado on-chain
> - `docs/kaspa/ORLOJ_COVENANTS.md`: base SilverScript (tipos ABI, `silverscript-abi`)
> - `docs/kaspa/KASPA_RESEARCH.md`: Kaspa general, L2 EVM (Igra/Kasplex), crates Rust
>
> Fecha del análisis: 2026-11-28. Repo analizado en `83ddd7a`. **No se compiló nada durante la investigación**; todo el código Kaspa/Argent está sin probar.
> Reglas del repo: `AGENTS.md` (preguntar antes de añadir deps; Next.js 16 ≠ el que conoces; registry = Cargo, no pnpm). **No hacer commits**: el usuario commitea a mano (GPG).

---

## 0. Objetivo y alcance

Un agente con un bearer token `mcpk_live_*` de Orloj puede, sobre **Kaspa testnet-10**:
1. ver su wallet Kaspa (dirección + balance) y enviar KAS: **MCP nativo Kaspa**;
2. operar apps de covenants **Argent** (p.ej. `kcc20-reference` public mint): leer estado, simular y ejecutar entries. **MCP por app**, generado desde el `artifact.json`;
3. todo firmado en background con la clave del **vault** del usuario, como hoy en EVM. El agente nunca ve la clave.

Fuera de alcance: mainnet (solo `dry_run`), indexer propio (usamos **kascov.io**), UI pulida (la demo puede ir por curl/Claude Desktop), vProgs.

---

## 1. Cómo funciona Orloj hoy (lo relevante)

### 1.1 Auth: no se toca, se reutiliza tal cual
- `POST /interface/:name/mcp` → `auth::require_bearer` (`packages/registry/src/auth.rs`) → `DbPool::lookup_token` contra `mcp_api_key` (comparación en tiempo constante) → `agent_id`.
- `agent_id` → `DbPool::resolve_vault(agent_id)` (`src/db.rs:326`, con caché) → `VaultInfo::{Orbitport | Oneclaw}`.
- Los tokens los emite el control plane (`packages/app/lib/mcp-tokens.ts`), los agentes pertenecen a usuarios (`agent_ownership`) y los usuarios a sus vaults (`vault_ownership`). Las grants (`orbitport_grant` o las políticas de 1Claw) tienen `permissions`, `conditions` (JSONB) y `expires_at`.
- **Conclusión: el MCP de Kaspa va detrás del mismo `handle_mcp`. Mismo token, mismo agente, mismo vault.**

### 1.2 Vaults y claves (aquí está la decisión importante)
| Provider | Cómo se crea la clave | Cómo firma hoy (EVM) | ¿Vale para Kaspa? |
|---|---|---|---|
| **1Claw** | `components/profile.tsx:1643` `createWallet`: `viem.generatePrivateKey()` en el navegador → `POST /api/vaults/[id]/secrets` `{key: evmAddress, value: privKey, type: "private_key"}` → guardado en 1Claw (HSM) | `sign_transaction.rs::sign_with_oneclaw`: el registry pide el secreto a 1Claw (`oneclaw_get_secret`) y firma **en local** con alloy | ✅ **Total.** Es una clave secp256k1 en bruto: sirve para **Schnorr** (dirección Kaspa `PubKey`) y para ECDSA |
| **Orbitport** | `lib/vault-providers/orbitport.ts:177` `kms.createKey({keySpec:"ECC_SECG_P256K1"})`. La clave no sale nunca del HSM | `kms.Sign` con `SigningAlgorithm:"ETHEREUM_SECP256K1"`, `MessageType:"DIGEST"` → firma de 65 B (r,s,v) | ⚠️ **Parcial.** El SDK 0.2.1 solo ofrece `ECDSA_SHA_256/384`, `ED25519`, `ETHEREUM_SECP256K1` y RSA: **no hay Schnorr** y tampoco `GetPublicKey`. Kaspa admite direcciones **ECDSA** (`PubKeyECDSA`), así que vale para P2PK/fees y para owners KCC-20 `p2pkh-ecdsa:`, pero **no** para covenants que exijan `checkSig` Schnorr |

**Decisión:** 1Claw primero (cubre todo). Orbitport en una fase opcional y limitada a ECDSA.

**Misma clave, dos cadenas:** la privkey del vault 1Claw controla la dirección EVM (`0x…`) **y** una dirección Kaspa (`kaspa:q…` / `kaspatest:q…`, x-only pubkey de esa misma clave). No hace falta crear ni guardar claves nuevas. Es un buen punto para el pitch: *"tu vault de Orloj ya es una wallet Kaspa"*.

### 1.3 MCPs
- `Registry` en memoria (`src/registry.rs`): `McpEntry` con `is_native: bool`, lazy-load + desalojo a los 30 min.
- Nombres: `{chainId}_{address}` (contrato) y `native_token_chain_id_{chainId}`. **`get_or_load` (`server.rs:519`) parsea con `split_once('_')` como último recurso**, así que cualquier prefijo nuevo hay que tratarlo **antes** de ese branch.
- Patrón a copiar: `mcps/native_mcp.rs`, que tiene `dispatch(body) -> Value` (JSON-RPC: `initialize`, `tools/list`, `tools/call`). `handle_mcp` instancia el servidor por petición con `agent_id` + `db`.
- Logging de uso: `DbPool::log_tool_call` (usarlo también en Kaspa).
- Persistencia: tabla `registered_contracts` (EVM). Kaspa necesita tablas propias (§3.4).

---

## 2. Arquitectura objetivo

```
agente ──Bearer mcpk_live_*──► POST /interface/:name/mcp   (server.rs, sin cambios en auth)
                                   │ require_bearer → agent_id
                                   │ get_or_load(name):
                                   │   "kaspa_{net}_native"      → KaspaNativeMcp
                                   │   "kaspa_{net}_app_{appId}" → KaspaAppMcp (tools desde artifact.json)
                                   ▼
                          mcps/kaspa_native_mcp.rs | mcps/kaspa_app_mcp.rs
                                   │
         ┌─────────────────────────┼──────────────────────────────┐
         ▼                         ▼                              ▼
 kaspa/signer.rs           kaspa/builder.rs                kaspa/kascov.rs (reqwest)
 resolve_vault(agent) →    argent_runtime::TxBuilder        /c/{id}.json, /preflight,
 KaspaSigner::{Schnorr,    + input de fees P2PK + cambio    /address/{a}/balance,
  EcdsaKms}                + simulate local                 /artifacts(.json), /tx/{txid}
 address(), sign_input()   + payload Orloj DA               
         │                         │
         └──────────► kaspa/net.rs (kaspa-wrpc-client: get_utxos_by_addresses, submit_transaction)
                                   │
                          db: kaspa_app, kaspa_covenant_state
```

---

## 3. Diseño detallado

### 3.1 `kaspa/signer.rs`
```rust
pub enum KaspaSigner {
    Schnorr { keypair: secp256k1::Keypair },                      // 1Claw (o dev local)
    EcdsaKms { kms_key_id: String, pubkey_compressed: [u8; 33] }, // Orbitport (fase 5)
}
impl KaspaSigner {
    pub async fn for_agent(db: &DbPool, agent_id: &str) -> Result<Self>;   // usa db.resolve_vault
    pub fn address(&self, net: Network) -> kaspa_addresses::Address;        // PubKey o PubKeyECDSA
    pub fn p2pk_script(&self) -> ScriptPublicKey;
    pub async fn sign_input(&self, tx: &MutableTransaction<Transaction>, idx: usize) -> Result<Vec<u8>>; // 65 B: sig ‖ SIG_HASH_ALL
}
```
- Schnorr: código real de `kcc20-reference/src/bin/kcc20/support.rs`:
  `calc_schnorr_signature_hash(&tx.as_verifiable(), idx, SIG_HASH_ALL, &SigHashReusedValuesUnsync::new())` → `keypair.sign_schnorr(Message::from_digest(..))` → `push(SIG_HASH_ALL.to_u8())`.
- 1Claw: reutilizar `oneclaw_get_secret` (hoy privada en `sign_transaction.rs`: hacerla `pub(crate)`). La clave vive en memoria solo durante la llamada (no cachearla; opcional `zeroize`).
- ⚠️ `sign_input` se invoca dentro de los closures **síncronos** de `argent-runtime` (`EntryCall::args_with`, `InputSigScript::with_transaction`). Con 1Claw: obtener la clave **antes** (async) y firmar dentro del closure (sync). Con Orbitport (firma remota, async) no se puede firmar dentro del closure: hay que construir en 2 pasadas (build con placeholder de 65 B → calcular sighash → firmar async → rebuild). Es otra razón para dejar Orbitport en la fase 5.
- Sig script de un input P2PK: `ScriptBuilder::new().add_data(&sig65)`.

### 3.2 `mcps/kaspa_native_mcp.rs` (copia del patrón de `native_mcp.rs`)
| Tool | Args | Implementación |
|---|---|---|
| `kaspaAddress` | — | `signer.address(net)` |
| `kaspaBalance` | `address?` (default: el del agente) | kascov `GET /data/{net}/address/{a}/balance` (sompi) |
| `kaspaSend` | `to: kaspa address`, `amountKas: string`, `dryRun?: bool` | UTXOs (wRPC `get_utxos_by_addresses`) → tx 1-N con cambio → mass/fee → `sign_input` → `POST /preflight` → submit wRPC → `{txid}` |
| `kaspaTxStatus` | `txid` | kascov `/tx/{txid}.json` o wRPC |

`initialize.instructions`: mismo texto que en native_mcp ("Key management is fully abstracted…") + "amounts in KAS, 1 KAS = 1e8 sompi".

### 3.3 `mcps/kaspa_app_mcp.rs` (MCP por app Argent)
- Entrada: `artifact.json` (argentc) guardado en `kaspa_app.artifact`.
- Generación de tools: reglas en `ORLOJ_KASCOV.md §3.2`. Resumen:
  - una tool por `argent.actors[].entries[]` → nombre `{Actor}_{entry}`; params = `sil_abi.contracts[Actor].entries[entry].params` **menos** `sig` (lo firma Orloj), `hidden_params` y `witnesses`;
  - `+ covenantId` (self), `+ {consumes.name}CovenantIds[]` (min/max = `cardinality`), `+ {emits.name}ValueKas?` si la política es `unrestricted`, `+ dryRun` (default `true`);
  - una tool `{Actor}_getState(covenantId)` por actor;
  - fijas: `appInfo`, `deploy{Actor}(state, valueKas)` (genesis), `covenantHistory(covenantId)`.
- Descripciones auto-generadas con inputs/outputs (`consumes`/`emits`) y `require(...)` extraídos del `.ag` si se guardó (`kaspa_app.source`).
- Tipos portable-ABI ↔ JSON Schema: `ORLOJ_COVENANTS.md §2` (`int`→integer, `bytes`/`fixed_bytes`→hex string, `pubkey`→hex o `"me"`, `struct`→object).

### 3.4 Persistencia (en `DbPool::ensure_tables` del registry)
```sql
CREATE TABLE IF NOT EXISTS kaspa_app (
  app_id        TEXT PRIMARY KEY,          -- artifact.id (hash de argentc)
  network       TEXT NOT NULL,             -- 'testnet-10' | 'mainnet'
  app_name      TEXT NOT NULL,
  artifact      JSONB NOT NULL,            -- artifact.json completo (con consumes/emits)
  manifest      JSONB,
  source        TEXT,                      -- .ag opcional (descripciones/verify)
  kascov_artifact_id TEXT,                 -- si se subió a kascov
  registered_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE IF NOT EXISTS kaspa_covenant_state (   -- disponibilidad del estado ("Orloj DA")
  covenant_id   TEXT NOT NULL,
  network       TEXT NOT NULL,
  app_id        TEXT NOT NULL REFERENCES kaspa_app(app_id),
  actor         TEXT NOT NULL,
  outpoint      TEXT NOT NULL,             -- txid:index del UTXO vivo
  value_sompi   BIGINT NOT NULL,
  state         JSONB NOT NULL,            -- valores portable-ABI
  p2sh_hash     TEXT NOT NULL,             -- blake2b(redeem_script) verificado
  created_by_agent TEXT,
  updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (network, covenant_id, outpoint)
);
```
No hay que tocar las tablas de auth ni de vault. Para la fase 5 (Orbitport): `ALTER TABLE orbitport_vault ADD COLUMN IF NOT EXISTS kaspa_pubkey TEXT`, en `packages/app/lib/db.ts` (lo crea la app).

### 3.5 Endpoints nuevos (`server.rs`)
- `POST /register-kaspa-native` `{network}` → `kaspa_{net}_native` (análogo a `register_native`).
- `POST /register-kaspa-app` `{network, artifact, manifest?, source?, uploadToKascov?: bool}` → valida `schema_version == 1`, recomputa los template hashes (crate `kascov-decode`, o confía en kascov si `uploadToKascov`) → inserta `kaspa_app` → `kaspa_{net}_app_{appId}`.
- `get_or_load`: añadir los branches `kaspa_` **antes** del `split_once('_')`.
- `GET /mcp`: listar también las entradas Kaspa (`McpMeta` necesita `chain_id`; usar un sentinel o ampliar el struct con `kind`).

### 3.6 Guardrails (reutilizar `conditions` de las grants)
- `conditions.kaspa = { maxSompiPerTx, maxSompiPerDay, allowedAppIds[], mainnet: false }`; leerlo al resolver el vault (añadir `conditions` a `VaultInfo` o una query aparte).
- `dryRun` por defecto `true` en mainnet. Simulación local (`argent_runtime::execute_transaction_with_covenants`) + `POST kascov /preflight` **antes de firmar**; si `verdict != ok` → devolver `findings` como error de la tool (el agente se corrige).
- Las entries `emits none` (destruyen el covenant) exigen `confirm: true`.
- Logging: `log_tool_call` en cada tool.

---

## 4. Fases (en orden; cada una tiene que poder demostrarse sola)

### Fase 0 — Spike de dependencias (⚠️ el riesgo nº 1) · 1 h
1. **Pedir confirmación al usuario** antes de añadir deps (regla de AGENTS.md).
2. En `packages/registry/Cargo.toml`, deps **git** alineadas con `kcc20-reference`:
   `argent`, `argent-runtime` (`git = "https://github.com/argent-lang/argent", rev = …`), `kaspa-consensus-core`, `kaspa-txscript`, `kaspa-addresses`, `kaspa-wrpc-client` (`git = "https://github.com/kaspanet/rusty-kaspa", rev = <el que pinee argent>`), `secp256k1 = "0.29"`. Mirar el `Cargo.toml` de argent en el rev elegido para copiar **exactamente** los revs de rusty-kaspa.
   Rev de Argent: preferir el de kascov (`e76ee07`, ver `GET https://kascov.io/data/testnet-10/compilers.json`) para que `POST /artifacts` reproduzca los hashes.
3. `cargo check`. Si alloy 2.0.4 y rusty-kaspa chocan (secp256k1, tokio, edition) → **plan B:** crate hermano `packages/kaspa-engine` (binario aparte, HTTP interno en `:3002`), al que llama el registry. El auth sigue en el registry.
4. Compilar `kcc20-reference/fixtures/public-mint/artifact.json` (o generarlo con `argent-template/./setup` + `argentc build`).
**Hecho cuando:** `cargo check` pasa con un `use argent_runtime::TxBuilder;`.

### Fase 1 — Wallet Kaspa desde el vault + MCP nativo · 2-3 h
- `kaspa/signer.rs` (Schnorr/1Claw), `kaspa/net.rs` (wRPC testnet-10; resolver público o `--rpc` por env `KASPA_WRPC_URL_TESTNET10`), `kaspa/kascov.rs` (balance, preflight).
- `mcps/kaspa_native_mcp.rs` + `POST /register-kaspa-native` + branch en `get_or_load` + `handle_mcp` (que no requiera `rpc_url`: hoy devuelve 502 si `entry.rpc_url` es `None`, así que hay que ajustarlo para Kaspa).
- Fondear la dirección del agente: faucet `https://faucet-testnet.kaspanet.io` (desde el navegador).
**Hecho cuando:** con un token real, `tools/call kaspaAddress` → `kaspatest:q…`; `kaspaSend` a otra dirección → txid visible en `https://kascov.io` / explorer testnet.

### Fase 2 — Registro de apps Argent + tools de lectura · 2 h
- `kaspa_app` (tabla) + `POST /register-kaspa-app` + `mcps/kaspa_app_mcp.rs` (`tools/list` generado, `{Actor}_getState`, `appInfo`, `covenantHistory`).
- `getState`: kascov `/c/{id}.json` → si solo hay `program_hash` → buscar en `kaspa_covenant_state` → **verificar** `blake2b(argent_runtime::materialize_redeem_script(..)) == p2sh`.
**Hecho cuando:** `tools/list` del public mint muestra `PublicMint_mint`, `PublicMint_split`, `KCC20_transfer`… con schemas correctos.

### Fase 3 — Ejecutar entries · 3-4 h (la parte difícil)
- `kaspa/builder.rs`: `TxBuilder::new(&artifact)` → `TxContext::new().actor_input(actor, state, EntryCall::new(entry).args_with(|tx,i| …sign…), outpoint, utxo, 0)` (+ `consumes`) `.input(fee_outpoint, fee_utxo, InputSigScript::with_transaction(|tx,i| p2pk_sigscript(sign(tx,i))), 0)` `.actor_output(actor, new_state, CovenantBinding::new(auth_idx, covenant_id), value)` `.output(agent_p2pk, None, change)` `.payload(orloj_da)` → `build` → `execute_transaction_with_covenants` → `/preflight` → submit → upsert `kaspa_covenant_state`.
- Estado de salida: si la entry lo recibe por arg (`recipient_state`) se usa ese; si se deriva (`next_minter`), **recalcularlo en Rust** a partir del `.ag`. Para la demo vale con hardcodear la transición de 1-2 entries (`mint`, `Counter.bump`) en un `match` (`shortcut:` comment) y generalizar después.
- Payload "Orloj DA": `{"orloj":{"v":1,"app":"<appId>","outputs":[{"i":0,"actor":"…","state":{…}}]}}`.
**Hecho cuando:** `PublicMint_mint(dryRun:false)` en testnet-10 → txid → kascov muestra la transición y `getState` refleja el `remaining` nuevo.

### Fase 4 — Deploy + demo · 1-2 h
- `deploy{Actor}`: `TxContext::actor_genesis_output(0, "launch::demo", actor, state, value)` + input de fees → build → submit → guardar.
- Opcional: `POST https://kascov.io/data/testnet-10/artifacts` (subir el `artifact.json`).
- Guion de demo: `ORLOJ_KASCOV.md §7`.

### Fase 5 (opcional) — Orbitport ECDSA · 2 h
- Al crear el vault (o perezosamente): `kms.Sign(ETHEREUM_SECP256K1, DIGEST)` sobre un digest fijo → recuperar la pubkey con `v` (alloy `Signature::recover_from_prehash`) → comprimir → guardar `orbitport_vault.kaspa_pubkey` → dirección `PubKeyECDSA`.
- Firma: Kaspa ECDSA usa un digest propio derivado del sighash Schnorr (`kaspa_consensus_core::hashing::sighash::calc_ecdsa_signature_hash`, **verificar el nombre y que la firma sea low-s**) → `kms.Sign(DIGEST)` → quedarse con r‖s (64 B) + SIG_HASH_ALL.
- Construcción en 2 pasadas (§3.1). Solo para `kaspaSend` y covenants con owners ECDSA.

### Fase 6 (opcional) — Frontend
- `components/profile.tsx`: mostrar la dirección Kaspa del vault junto a la EVM (derivar en el registry: endpoint `GET /kaspa/address?vault=…` o en el cliente con la misma clave, aunque mejor en el servidor).
- `components/register.tsx`: tercer modo "Kaspa app" (subir `artifact.json`). **Leer `node_modules/next/dist/docs/` antes** (Next 16).
- Mejora de seguridad (se puede decir en el pitch): hoy `createWallet` genera la privkey **en el navegador** y la manda por la API de Next. Mejor generarla en el servidor o directamente en 1Claw.

### Extra rápido — L2 EVM (Igra / Kasplex) · 30 min
- `native_mcp.rs::chain_info`: `38833 → ("Igra", "iKAS")`, `38836 → ("Igra Galleon", "iKAS")`, `202555 → ("Kasplex", "KAS")`.
- ⚠️ `sign_transaction.rs` construye **EIP-1559** con `estimate_eip1559_fees`. En Igra esto falla en la práctica (min gasPrice 1000 gwei; docs recomiendan **legacy** `gasPrice` ~1100 gwei; `eth_gasPrice` devuelve 1 gwei). Añadir override por chainId (legacy o `max_fee = max_priority = 1100 gwei` en Igra y `2000 gwei` en Kasplex), probarlo, y hacer polling del receipt (Igra devuelve el hash antes de minar).
- Sourcify probablemente **no** tiene estas chains. El ABI viene de Blockscout (`https://explorer.igralabs.com/api?module=contract&action=getabi&address=…`, Kasplex: `https://api-explorer.kasplex.org/api`). Añadir un fallback en `sourcify.rs` → `blockscout.rs`. Detalles: `KASPA_RESEARCH.md §2-3`.

---

## 5. Cómo probar (sin frontend)
```bash
# registry
cd packages/registry && cargo run
# registrar (sin auth, como /register)
curl -s localhost:3001/register-kaspa-native -H 'content-type: application/json' -d '{"network":"testnet-10"}'
curl -s localhost:3001/register-kaspa-app -H 'content-type: application/json' \
  -d "{\"network\":\"testnet-10\",\"artifact\":$(cat artifact.json)}"
# llamar como agente (token mcpk_live_* creado en la app → /profile)
curl -s localhost:3001/interface/kaspa_testnet-10_native/mcp -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"kaspaAddress","arguments":{}}}'
```
Claude Desktop/Code: MCP HTTP `http://localhost:3001/interface/<name>/mcp` con header `Authorization: Bearer …`.

---

## 6. Riesgos e incógnitas (verificar en este orden)
1. **Conflicto de deps** alloy ↔ rusty-kaspa/argent (Fase 0; plan B = crate aparte).
2. Endpoint wRPC público de testnet-10 (resolver de `kaspa-wrpc-client` o nodo propio).
3. Que un input P2PK de fees + output de cambio no rompan la política del leader de Argent → probar con `execute_transaction_with_covenants` + `/preflight`.
4. Formato de tx JSON que acepta `POST kascov /preflight` (enviar la tx serializada e iterar con los `findings`).
5. Recalcular el estado de salida de entries con estado derivado (Fase 3: hardcodear para la demo).
6. Orbitport: digest ECDSA de Kaspa y low-s (Fase 5).
7. Argent es experimental ("needs further audit and hardening"): solo testnet.

## 7. Referencias de código ajeno (clonar en un scratch, no en el repo)
- `https://github.com/argent-lang/argent`: `crates/argent-runtime/src/{lib.rs,context.rs}` (`TxBuilder`, `TxContext`, `EntryCall::args_with`, `InputSigScript::with_transaction`, `actor_genesis_output`, `execute_transaction_with_covenants`, `materialize_redeem_script`).
- `https://github.com/argent-lang/argent-template`: `src/bin/counter.rs` (tx mínima), `ag/counter.ag`.
- `https://github.com/argent-lang/kcc20-reference`: `src/bin/kcc20/support.rs` (`sign_input`), `public_mint.rs`, `fixtures/public-mint/{artifact,manifest}.json`, `Cargo.toml` (revs).
- `https://kascov.io/openapi.json` · crate `kascov-decode` 0.3.0.
