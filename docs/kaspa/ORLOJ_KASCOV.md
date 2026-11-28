# Orloj on kascov — agentes que operan covenants de Kaspa L1

> **Para agentes:** spec de implementación (2026-11-28). Es la v3 de la idea. Contexto: `KASPA_RESEARCH.md` → `ORLOJ_COVENANTS.md` (SilverScript) → `ORLOJ_ARGENT.md` (Argent + kascov) → **este**.
> Todo lo marcado **[VIVO]** se probó hoy contra `https://kascov.io` (API 0.2.6). **[CÓDIGO]** = leído en `argent-lang/argent` `b66ff11`, `argent-lang/kcc20-reference` `27f8403`, `Knitser/kascov` `82b7ed6`. **[DISEÑO]** = propuesta. **[SIN VERIFICAR]** = confirmar antes de depender.
> No se ha compilado nada (el sistema de permisos bloqueó `cargo build`). El código Rust de abajo es un **boceto** escrito sobre APIs reales vistas en el código; no está compilado.

---

## 0. La idea en una frase

**kascov ve y verifica los covenants. Argent describe qué se puede hacer con ellos. Orloj deja que un agente lo haga: construye, simula, firma y envía.**

| Capa | Quién | Qué aporta |
|---|---|---|
| Lenguaje y ABI | **Argent** (`argentc` → `artifact.json`) | entries tipadas + `consumes`/`emits` (inputs/outputs) |
| Indexación, verificación y estado | **kascov.io** (API abierta, sin key) | historial (que los nodos podan), redeem scripts revelados, `state_fields`, verificación de artefactos, `preflight`, `simulate` |
| Construcción de tx | **argent-runtime** (`TxBuilder`) | tx del covenant a partir del artefacto + estado |
| **Agente** (nuevo) | **Orloj** | tools MCP, wallet, firma Schnorr en background, fees, envío, guardrails, disponibilidad del estado |

kascov dice de sí mismo que *"does not sign or broadcast spends"*, y su terminal de trading es privado. Argent-template: *"does not connect to a Kaspa network, manage a wallet, or submit transactions"*. **Orloj ocupa exactamente ese hueco.**

---

## 1. Lo que kascov nos da (verificado hoy) [VIVO]

Base: `https://kascov.io/data/{network}/…`, `network ∈ {mainnet, testnet-10}`. CORS `*`, sin auth. OpenAPI: `https://kascov.io/openapi.json`. Docs: `https://kascov.io/#/dev`. Guía para desplegar en testnet-10 en ~15 min: `https://kascov.io/guide`.

**Escala testnet-10 hoy:** 5 402 300 covenants, 111 968 activos, 29.5 M eventos, tip DAA 635 290 559.

### 1.1 Endpoints que usa Orloj
| Uso en Orloj | Endpoint | Forma de la respuesta (real) |
|---|---|---|
| Catálogo de apps | `GET /artifacts.json` | `{ok, network, artifacts:[{app, argent_id, artifact_id, generator, schema_version}]}` (mainnet: **0**, testnet-10: **1**) |
| ABI de una app | `GET /artifact/{artifact_id}.json` | `templates:[{actor, contract, entries:[{name, params:[{name,type,hidden}]}], state_fields:[{name,type}], template_hash, hash:"BLAKE3", reproduced:true, instances, covenants:[…≤50]}]` ⚠️ **No trae `consumes`/`emits`** → Orloj necesita también el `artifact.json` original |
| Subir app | `POST /artifacts` (body = `artifact.json` de argentc) | recomputa cada template hash; *"refused whole if one does not reproduce"* |
| Estado de un covenant | `GET /c/{covenant_id}.json` | `{status, live_value, lineage_complete, utxos:[{outpoint, live, value, script_hex, template, state_fields:[{name,value}], revealed_hex?}], events:[{kind: genesis\|transition\|burn, txid, accepting_daa, payload?}]}` |
| Historial | `GET /c/{id}/events` · `GET /events` · `GET /stream` (SSE) | eventos paginados / en vivo |
| Pre-validar tx | `POST /preflight` (body = tx JSON) | `{verdict: "will_fail"\|…, findings:[{code, message, severity, suggestion}], masses, fee, executed}` ← **errores legibles para el agente** |
| Simular | `POST /simulate` | requiere `program_hex` (+ más campos) [SIN VERIFICAR: resto del body] |
| Compilar | `POST /compile` | requiere `source` (+ generación) |
| Reproducir una tx | `GET /debug/{txid}` | replay explicado |
| Wallet del agente | `GET /addr/{address}.json` · `GET /address/{address}/balance` | covenants, tokens y balance en sompi |
| Tokens KCC-20 | `GET /token/{id}` · `/token/{id}/cells` | celdas vivas **con los bytes del programa a revelar** |
| Versión del compilador | `GET /compilers.json` | servidor: SilverScript **v1.0.0**, Argent rev **`e76ee07`** |

### 1.2 Lo que hemos visto en datos reales [VIVO, covenant `d1a43700…` en testnet-10]
- UTXO **vivo**: `template: "p2sh commitment"`, `state_fields: [{name: "program_hash", value: "9a0b…"}]` → **solo el hash**, el estado no se conoce. Confirma tu observación.
- UTXO **gastado**: trae `revealed_hex` (el redeem script revelado al gastarlo, con el estado dentro).
- `payload` de un evento: alguien publicó por su cuenta `{"tn10":{"v":1,"tmpl":"DeadManSwitch","args":[{name,type,value}…]}}` → **ya hay gente improvisando disponibilidad de datos en el payload, sin estándar**. Oportunidad (§5).

### 1.3 Crate `kascov-decode` 0.3.0 (crates.io) [CÓDIGO]
Funciones puras sobre bytes, sin red (deps: `hex`, `serde`, `serde_json`, `blake2b_simd`, `blake3`): identifica programas SilverScript de las 2 generaciones, **apps Argent** (recomputa template hashes), builds KCC-20 fijados, códec ABI KCC-1… CLI: `kascov-decode name|check <hex>`. → **Verificación offline en Orloj sin depender del servidor de kascov.**

---

## 2. Arquitectura de Orloj-Kaspa [DISEÑO]

```
┌──────────────── Claude / cualquier cliente MCP ────────────────┐
└───────────────▲────────────────────────────────────────────────┘
                │ tools tipadas
┌───────────────┴──────────────── orloj-kaspa (Rust) ─────────────────────────────┐
│ registry      : artifact.json (local o subido) ⇄ kascov /artifacts             │
│ mcp_gen       : actor.entry → Tool{json_schema, description}                   │
│ state         : covenant_id → (outpoint, utxo, state) desde kascov /c/{id}     │
│                 + store local (estado que Orloj creó: DA propia)               │
│ builder       : argent_runtime::TxBuilder + TxContext                          │
│ wallet        : clave Schnorr del agente, UTXOs de fees, cambio                │
│ signer        : calc_schnorr_signature_hash → sign_schnorr (+ SIG_HASH_ALL)    │
│ guard         : límites, allowlist, confirmación humana, preflight obligatorio │
│ net           : kaspa-wrpc-client (submit) · kascov (lectura/preflight)        │
└────────────────────────────────────────────────────────────────────────────────┘
```

### 2.1 Dependencias (alinear versiones con kcc20-reference) [CÓDIGO `kcc20-reference/Cargo.toml`]
```toml
argent         = { git = "https://github.com/argent-lang/argent", rev = "<rev>" }
argent-runtime = { git = "https://github.com/argent-lang/argent", rev = "<rev>" }
kaspa-consensus-core = { git = "https://github.com/kaspanet/rusty-kaspa", rev = "<rev que pinee argent>" }
kaspa-txscript       = { git = "https://github.com/kaspanet/rusty-kaspa", rev = "<misma>" }
kaspa-wrpc-client    = { git = "https://github.com/kaspanet/rusty-kaspa", rev = "<misma>" }   # submit
secp256k1 = { version = "0.29", features = ["global-context", "rand-std"] }
kascov-decode = "0.3"          # verificación offline
reqwest + serde_json            # API kascov
```
- kcc20-reference pinea argent `9a9f4b1` y rusty-kaspa `a41a333`. kascov corre Argent `e76ee07`. **Para que `POST /artifacts` reproduzca los hashes, compila con la misma revisión que kascov** [SIN VERIFICAR si diferencias de rev cambian los hashes].
- Todas las `kaspa-*` del **mismo rev** que use argent, o tendrás tipos duplicados que no compilan.

---

## 3. Las tools MCP

### 3.1 Tools fijas (siempre presentes)
| Tool | Qué hace |
|---|---|
| `kaspa_wallet()` | dirección, pubkey x-only y balance del agente (`/address/{a}/balance`) |
| `covenant_apps(network)` | apps Argent conocidas (registry local ∪ kascov `/artifacts.json`) |
| `covenant_inspect(covenant_id)` | `/c/{id}.json` resumido: app/actor (si se reconoce), estado, valor, último evento, si es **operable** (¿conocemos el preimage?) |
| `covenant_history(covenant_id)` | eventos |
| `covenant_deploy(app, actor, state, value_kas)` | crea un covenant nuevo (genesis) |
| `tx_status(txid)` | aceptación (kascov `/tx/{txid}.json` o wRPC) |

### 3.2 Tools generadas por app (`<App>.<Actor>.<entry>`)
Fuente de verdad: el `artifact.json` (bloque `argent.actors[].entries[]` + `sil_abi.contracts[].entries`).

**Reglas de generación:**
| En el artefacto | En el JSON Schema de la tool |
|---|---|
| `covenant_id` del actor activo (`route_plan.active_input`, "self") | `covenant_id: string (hex 32B)` obligatorio |
| `sil_abi…params` tipo `int`/`bool`/`byte`/`bytes`/`fixed_bytes`/`struct`/arrays | como en v1 §2 (int→integer, bytes→hex string, struct→object con `states[]`) |
| param `sig` | **oculto**: lo firma Orloj |
| param `pubkey` | `string` hex 32B **o** `"me"` |
| params `hidden: true` (kascov) / `hidden_params` / `witnesses` (argent) | **ocultos**: los rellena el builder (`witness_recipes`) |
| `consumes: [{name, actor, cardinality}]` | `<name>_covenant_ids: string[]` con `minItems`/`maxItems` de `cardinality` |
| `emits.outputs[{name, actors, cardinality}]` | sin parámetro si el estado lo determina la entry; si la política del valor es `unrestricted(x.value)` → `<name>_value_kas?: number` |
| `emits none` | descripción: "⚠️ destruye el covenant" |
| Siempre | `dry_run: boolean` (default **true** en mainnet) |

**Descripción auto-generada** (clave para que el LLM la use bien), p.ej. para `PublicMint.mint`:
```
Mint KCC-20 tokens from a PublicMint covenant.
Inputs:  self (PublicMint).
Outputs: minter → PublicMint (same KAS value, remaining -= amount), recipient → KCC20 (new token cell).
Constraints (from source): 0 < amount ≤ mint_amount, amount ≤ remaining, extension_commitment must match.
Current state is read automatically; signatures are added by Orloj.
```
Las "Constraints" salen de los `require(...)` del `.ag` o del `.sil` generado [DISEÑO: extracción simple por regex sobre el fuente; opcional].

### 3.3 Ejemplo — tools de `KCC20PublicMint` (kcc20-reference) [CÓDIGO del `.ag`]
| Tool | Params visibles |
|---|---|
| `KCC20PublicMint.PublicMint.mint` | `covenant_id`, `recipient_state{amount, owner_scheme, borrow_scheme, extension_commitment, …}` |
| `…PublicMint.split` | `covenant_id`, `take:int`, `new_owner:pubkey\|"me"`, `additional_value_kas?` |
| `…PublicMint.rebalance_value` | `covenant_id`, `minter_value_kas` (la firma del owner la pone Orloj) |
| `…PublicMint.reclaim` | `covenant_id` (requiere `remaining == 0`) |
| `…PublicMint.reclaim_into` | `covenant_id`, `retiring_covenant_ids[1]` |
| `…KCC20.transfer` | `covenant_id`, `next_states[]`, `delegates_covenant_ids[0..2]` |
| `…_get_state` (una por actor) | `covenant_id` → estado tipado |

---

## 4. Flujos

### 4.1 Lectura — `get_state(covenant_id)`
1. `GET /c/{id}.json` → UTXO `live:true`.
2. ¿Hay `state_fields` decodificados (no solo `program_hash`)? → devolverlos tipados.
3. Si solo hay `program_hash` → buscar en el **store local de Orloj** el preimage (estado) cuyo `blake2b(redeem_script)` coincida.
   - Encontrado → ✅ operable.
   - No encontrado → buscar en el `payload` del último evento (§5). Si no aparece, devolver `operable:false, reason:"state preimage unknown"`.
4. **Verificar siempre**: `blake2b(materialize_redeem_script(actor, state)) == P2SH(script_hex)` (`argent_runtime::materialize_redeem_script`). No fiarse ciegamente de kascov ni del payload.

### 4.2 Llamada — `<App>.<Actor>.<entry>(args)`
```
args del agente
  → resolver: estado actual (4.1) de self y de cada `consumes`
  → calcular estado(s) de salida (emits): re-ejecutar la lógica o usar args (`recipient_state`)
  → TxContext:
       .actor_input(actor, state, EntryCall::new(entry).args_with(|tx,i| …firma…), outpoint, utxo, 0)
       .actor_input(… consumes …)                       // si los hay
       .input(fee_outpoint, fee_utxo, InputSigScript::with_transaction(|tx,i| p2pk_sig(tx,i)), 0)
       .actor_output(actor, new_state, CovenantBinding::new(auth_idx, covenant_id), value)
       .output(p2pk(agent), None, change)
       .payload(orloj_da_payload(...))                  // §5
  → TxBuilder::build(&ctx)
  → simulate local: argent_runtime::execute_transaction_with_covenants(&mut tx, utxo_entries)
  → preflight remoto: POST kascov /preflight  → si verdict != ok ⇒ devolver findings al agente
  → guard (§6) → submit wRPC → guardar nuevo estado → txid
```

**Firma (código real de kcc20-reference `support.rs`)** [CÓDIGO]:
```rust
fn sign_input(tx: &MutableTransaction<Transaction>, input_index: usize, key: &Keypair) -> Vec<u8> {
    let digest = calc_schnorr_signature_hash(&tx.as_verifiable(), input_index, SIG_HASH_ALL, &SigHashReusedValuesUnsync::new());
    let mut sig = key.sign_schnorr(Message::from_digest(digest.as_bytes())).as_ref().to_vec();
    sig.push(SIG_HASH_ALL.to_u8());   // 64 + 1 bytes
    sig
}
// Uso real en el repo:
EntryCall::new("transfer").args_with(|tx, index| {
    let mut witness = vec![0x00];
    witness.extend(sign_input(tx, index, &alice));
    args!(vec![recipient.clone()], witness)
});
```
→ El mismo `sign_input` sirve para el input de fees P2PK (sig script = `push(sig‖type)`).

**Fees** [CÓDIGO + SIN VERIFICAR]: los ejemplos usan un input `OP_TRUE` sintético (`.input(outpoint, funding(), Vec::new(), 0)`), así que **un input ordinario extra está permitido** por el builder. Con uno P2PK real del agente + output de cambio, la fee = Σinputs − Σoutputs. Confirmar con `/preflight` (`masses`, `fee`) que el leader no restringe inputs/outputs no-covenant (ver `docs/argent-design.md` §"Input and output shape" / §"Output value policy"). kascov hace lo mismo en su terminal: *"Your wallet signs only your own funding input"*.

### 4.3 Deploy — `covenant_deploy`
`TxContext::actor_genesis_output(authorizing_input, "launch::<name>", actor, state, value)` + input de fees → `TxBuilder::build` (rellena el covenant ID genesis, `populate_genesis_covenants`) → submit → guardar `(covenant_id, state, artifact_id)` → opcional `POST /artifacts` para que kascov lo etiquete.
Prueba de origen: `argentc genesis compose/verify` (crate `argent-genesis`).

---

## 5. Disponibilidad del estado: la pieza que falta en el ecosistema [DISEÑO]
Problema (confirmado en vivo): el UTXO solo guarda `P2SH(blake2b(redeem_script))`. Sin el preimage, **nadie puede gastar ese covenant**, ni siquiera su dueño. Hoy cada uno lo resuelve como puede (el payload `{"tn10":{…"tmpl":"DeadManSwitch"…}}`).

**Propuesta "Orloj DA" (mínima, verificable):** en cada tx que crea o transiciona un covenant, Orloj escribe en `payload`:
```json
{"orloj":{"v":1,"artifact":"<artifact_id kascov>","outputs":[{"i":0,"actor":"PublicMint","state":{…portable ABI values…}}]}}
```
- Cualquiera (incluido kascov) puede reconstruir el redeem script y **comprobar** que `blake2b(...) == P2SH` del output `i`. Es trustless: un payload falso no verifica.
- Coste: bytes extra → más mass y más fee. Limitar a estados pequeños, o publicar `hash` + guardar el cuerpo en el store de Orloj.
- Formato de valores = el "portable ABI" de SilverScript (`{"kind","value"}`), que ya entiende todo el toolchain.
- **Pitch:** *"Un estándar abierto para que los covenants no se queden huérfanos. Lo proponemos como KCC."*

---

## 6. Guardrails (agente con dinero real) [DISEÑO]
- **Simulación + preflight obligatorios** antes de firmar; si `verdict` ≠ ok, no se firma y se devuelven los `findings`.
- **`dry_run` por defecto en mainnet**; enviar exige `dry_run:false` explícito.
- **Límites** por política: KAS máx por tx y por día, allowlist de `template_hash` (solo apps verificadas: `reproduced:true` en kascov o verificadas en local con `kascov-decode`).
- **Confirmación humana** (MCP elicitation o un flag) para `emits none` (destruir) y para valores por encima del umbral.
- **Resumen legible antes de firmar**: inputs, outputs, valores, estados antes/después (igual que hace el terminal de kascov: *"shows every output before anything is signed"*).
- Clave en el backend (como Orloj hoy); el LLM nunca ve la clave ni firma bytes arbitrarios.

---

## 7. Demo (3 min) [DISEÑO]
1. **Setup:** `argentc build kcc20-reference/contracts/public_mint.ag` → `POST kascov /artifacts` (testnet-10) → aparece en kascov con `reproduced:true` → Orloj genera las tools.
2. *"Lanza un token con 1 000 000 de supply y un máximo de 1 000 por mint"* → `covenant_deploy` (TokenSeed / PublicMint) → txid → se ve en kascov.
3. *"¿Cuánto queda por mintear?"* → `PublicMint.get_state`.
4. *"Mintéame 5 000"* → simulación → ❌ `amount <= mint_amount` → el agente lo corrige solo → 5 mints de 1 000 (o un mint de 1 000 y lo explica).
5. *"Pásale 300 a kaspatest:…"* → `KCC20.transfer`.
6. Abrir el covenant en kascov: historial, estados y el **payload Orloj DA** decodificado.
7. Remate: el mismo agente usa Orloj EVM en Igra → **L1 covenants + L2 EVM en un solo agente**.

**Plan B (si KCC-20 se complica):** `argent-template/ag/counter.ag` (`bump(int delta)`): deploy → get_state → bump → get_state. Misma arquitectura, una sola entry.

---

## 8. Plan del día
| # | Tarea | h | Riesgo |
|---|---|---|---|
| 0 | `argent` + `argent-template` como hermanos, `./setup` (compila y corre el demo) | 0.5–1 | medio |
| 1 | Cliente kascov (reqwest): `/artifacts.json`, `/artifact/{id}`, `/c/{id}`, `/preflight`, `/address/{a}/balance` | 1 | bajo |
| 2 | `mcp_gen`: `artifact.json` → tools (reglas §3.2) + descripciones | 2 | bajo |
| 3 | `get_state` con verificación de hash + store local | 1 | bajo |
| 4 | Llamada: `TxBuilder` + `args_with` (firma) + input de fees P2PK + cambio + simulate local + preflight | 3 | **alto** |
| 5 | Submit wRPC testnet-10 + guardar estado + payload Orloj DA | 1 | medio |
| 6 | Deploy genesis + `POST /artifacts` | 1 | medio |
| 7 | Guardrails mínimos (dry_run, límite, resumen) | 0.5 | bajo |

**Mínimo demostrable sin enviar a la red:** 1 + 2 + 3 + simulate/preflight.

---

## 9. Riesgos y comprobaciones (por orden)
- [ ] `./setup` de argent-template compila (toolchain de `rust-toolchain.toml`).
- [ ] Faucet testnet-10: `https://faucet-testnet.kaspanet.io` (desde el navegador, detrás de Cloudflare).
- [ ] Endpoint wRPC de testnet-10 (resolver público de `kaspa-wrpc-client` o nodo propio) [SIN VERIFICAR].
- [ ] Formato de tx JSON que acepta `POST /preflight` (probar con la salida de `TxBuilder` serializada; los findings guían) y body completo de `/simulate`.
- [ ] Que un input P2PK + output de cambio no rompan la política del leader (prueba con `execute_transaction_with_covenants` + preflight).
- [ ] Revisión de Argent = `e76ee07` para que `POST /artifacts` reproduzca los hashes.
- [ ] Tamaño del payload DA vs mass (límite estándar 500 000).
- [ ] Argent es experimental (*"needs further audit and hardening"*): solo testnet en la demo.

## 10. Fuentes
- kascov: https://kascov.io · https://kascov.io/openapi.json · https://kascov.io/#/dev · https://kascov.io/guide · https://github.com/Knitser/kascov (`kascov-decode`) · https://crates.io/crates/kascov-decode
- Argent: https://github.com/argent-lang/argent (`crates/argent-runtime/src/{lib,context}.rs`, `docs/argent-design.md`) · https://github.com/argent-lang/argent-template (`src/bin/counter.rs`) · https://github.com/argent-lang/kcc20-reference (`contracts/public_mint.ag`, `src/bin/kcc20/support.rs`, `fixtures/public-mint/`)
- Kaspa: https://docs.kaspa.org/toccata/argent · https://docs.kaspa.org/programmability/covenant-state · KIP-20: https://github.com/kaspanet/kips/blob/master/kip-0020.md
