# Orloj × Argent — MCP para apps de covenants en Kaspa L1 (v2 de la idea)

> **Para agentes:** actualiza `ORLOJ_COVENANTS.md` (v1, centrado en SilverScript). Fecha: 2026-11-28.
> Basado en la **lectura del código** de `argent-lang/argent` (commit `b66ff11`, 2026-11-27), `argent-lang/argent-template`, `argent-lang/kcc20-reference` (`27f8403`), `kaspanet/silverscript` (`7eb0463`), la API pública de **kascov.io** (OpenAPI 0.2.6, consultada en vivo) y `docs.kaspa.org/toccata`.
> **[CÓDIGO]** visto en el código · **[VIVO]** probado con curl hoy · **[DOC]** docs oficiales · **[DISEÑO]** propuesta nuestra · **[SIN VERIFICAR]**.
> No se ha compilado nada: el sistema de permisos bloqueó el `cargo build`.

---

## 0. TL;DR

1. **Argent** es un lenguaje **basado en actores**, por encima de SilverScript: `.ag` → `argentc` → `sil/*.sil` + **`artifact.json`** + `manifest.json`. Modela una **app entera** como un grafo de covenants ("actores") que cambian de estado de forma atómica en una sola tx. [CÓDIGO/DOC]
2. **El artefacto de Argent es mejor ABI para Orloj que el de SilverScript solo.** Incluye el `sil_abi` completo (entries tipadas, estado, bytecode, template_hash) **y además**, por cada entry, qué actores **consume** (inputs) y qué actores **emite** (outputs), con cardinalidades y rutas. → **Resuelve el problema 4.2 de la v1** (el ABI no decía qué outputs construir). [CÓDIGO, visto en `fixtures/public-mint/artifact.json`]
3. **`argent-runtime`** ya tiene un `TxBuilder` que construye la tx del covenant a partir del artefacto. Pero, según su propia plantilla, **"no se conecta a la red, no gestiona wallet ni envía txs"**. **Ese hueco es exactamente Orloj**: wallet, fees, firma en background, envío y MCP. [CÓDIGO]
4. **Tienes razón con el estado:** on-chain solo vive el **hash P2SH**. El estado va dentro del redeem script y **solo se revela al gastar**; los nodos podan el historial (~30 h). Sin alguien que guarde *fuente + args + estado actual*, un covenant es **imposible de usar** aunque su dinero esté on-chain. [DOC `docs.kaspa.org/programmability/covenant-state`]
5. ⚠️ **Competencia: kascov.io ya existe.** Es un explorer e indexer de covenants con API pública que acepta `artifact.json` de `argentc` (recomputa los template hashes y rechaza los que no reproducen), con publish-source "community-verified", `compile`, `simulate`, `preflight` y `deploy` (este último solo en testnet). **El registry "puro" ya está hecho.** Hoy tiene **0 artefactos Argent en mainnet y 1 en testnet-10**. [VIVO]
6. **Pivot recomendado:** no competir con kascov como registry. **Orloj = la capa de agente encima.** Artefacto Argent verificado (propio o de kascov) → tools MCP con inputs **y outputs** tipados → el agente opera la app → Orloj construye la tx con `argent-runtime`, la firma, la simula y la envía. Nadie hace esto.

---

## 1. Argent en 2 minutos

### Ejemplo real — `kcc20-reference/contracts/public_mint.ag` (tu ejemplo) [CÓDIGO]
```text
state PublicMintState { int remaining; int mint_amount; pubkey owner; byte[32] extension_commitment; }

actor PublicMint owns PublicMintState {
    entry mint(KCC20State recipient_state) emits { minter: PublicMint, recipient: KCC20 } {
        require(recipient_state.amount <= mint_amount);
        require(recipient_state.amount <= remaining);
        ...
        require(minter.value == self.value);
        unrestricted(recipient.value);
        become { minter <- PublicMint(next_minter), recipient <- KCC20(recipient_state) };
    }
    entry split(int take, pubkey new_owner) emits { minter: PublicMint, additional: PublicMint } { ... }
    entry rebalance_value(sig owner_signature) emits { minter: PublicMint } { ... }
    entry reclaim(sig owner_signature) emits none { ... }
    entry reclaim_into() consumes { retiring: PublicMint } emits { minter: PublicMint } { ... }
    delegate reclaim_delegator(sig owner_signature) consumes { leader: PublicMint } { ... }
}
app KCC20PublicMint { actor KCC20; actor PublicMint; actor TokenSeed; }
```

| Concepto Argent | Qué es | Equivalente EVM |
|---|---|---|
| `state X {…}` | layout tipado del estado de un actor | storage layout |
| `actor A owns X` | un tipo de covenant (→ 1 contrato `.sil`) | un contrato |
| `app App { actor …; }` | conjunto de actores que se coordinan | un protocolo (varios contratos) |
| `entry f(args) emits {out: Actor}` | transición; **declara los outputs** que crea | función non-view + sus efectos |
| `consumes {in: Actor}` | otros actores que entran como inputs en la misma tx | llamadas a otros contratos (pero atómicas por UTXO) |
| `become out <- Actor(state)` | fija el estado nuevo del output | escribir storage |
| `self.value`, `unrestricted(x.value)` | política del valor en KAS del UTXO | `msg.value` / balance |
| `delegate` | entry de un input "no líder" en tx multi-covenant | — |
| `emits none` | destruye el actor (burn) | `selfdestruct` |

El modelo "leader/delegate": en una tx con varios covenants, un input **líder** valida los outputs (`OpAuthOutput*`) y los **delegados** solo comprueban que no son líderes. [CÓDIGO `docs/argent-design.md`]

### Toolchain [DOC/CÓDIGO]
- `argentc build app.ag --out build/app` → `sil/*.sil`, `artifact.json`, `manifest.json`
- `argentc inspect build/app`
- `argentc genesis compose app.ag --bootstrap genesis.json --out proof.json` · `argentc genesis verify proof.json --covenant-id <id> --source app.ag` → **prueba de que un covenant ID nació de ese fuente** (crate `argent-genesis`).
- Crates (**NO están en crates.io**, son dependencias por path/git): `argent` (`build_file`), `argent-artifact`, `argent-runtime` (`TxBuilder`, `TxContext`, `EntryCall`, `ArtifactBundle`), `argent-genesis`. Ojo: el crate `argent` de crates.io es otro proyecto de 2016, no este.
- Pinned a **SilverScript 1.0.2** y kaspa txscript/ZK **2.2.0** (PR #76, tras el advisory de RISC Zero). La plantilla usa `kaspa-consensus-core = "2.1.0"`.
- Madurez: docs.kaspa.org → *"under active development… still needs further audit and hardening before unreviewed general production use"*; recomiendan auditar el `.sil` generado. SilverScript es *"released for production use"*. [DOC]

---

## 2. El `artifact.json` de Argent (forma real) [CÓDIGO: `kcc20-reference/fixtures/public-mint/artifact.json`, 115 KB]

```text
{
  schema_version: 1,
  id: "32a141fd…",                       // id del artefacto
  generator: { name: "argentc", version: "0.1.0" },
  app: "KCC20PublicMint", root: "contracts/public_mint.ag", modules: [...], dependencies: [],
  argent: {
    templates:     [{ id: "template/kcc20", actor: "KCC20", symbol: "gen__kcc20_template" }, …],
    template_plan: { templates[{…, sil_template_hash, actor_type_handle{prefix,suffix}}], runtime_states,
                     route_tables, route_proofs, route_families, witness_recipes[…] },
    interfaces:    { exports: [{ id: "interface/actor/KCC20", state: "KCC20State", fingerprint_hex }], imports: [] },
    states:        [{ name: "KCC20State", fields: [{ name: "amount", type: {kind:"int"} }, …] }],
    actors: [{
      name: "PublicMint", state: "PublicMintState", abi: { contract: "PublicMint" },
      leader_for: [...],
      entries: [{
        name: "mint", kind: "leader", abi: { contract, entry },
        consumes: [{ name, actor, cardinality: { kind: "range", minimum, maximum } }],   // ← INPUTS
        emits:    { kind: "outputs", outputs: [{ name, actors: [...], cardinality, auth_index }] }, // ← OUTPUTS
        routes:   [{ output, successor: { kind: "constructed", actor, state } }],
        route_plan, hidden_params: [], template_selectors: [], witnesses: []
      }]
    }]
  },
  sil_abi: {                               // ← exactamente el SilAbiArtifact de SilverScript (ver v1 §2)
    schema_version: 1, structs: {…},
    contracts: { PublicMint: {
      runtime_state: { fields: [...] },
      entries: { mint: { dispatch_tag: "0fe04b09", params: [{ name: "recipient_state", type: {kind:"struct",…} }] },
                 split: { dispatch_tag: "52f03341", params: [{ take:int }, { new_owner:pubkey }] }, … },
      compiled: { bytecode: [107,32,…], template_hash: [140,135,…], state_span: { offset: 1, len: 150 } } } }
  }
}
```
- `manifest.json` (5.6 KB): versión resumida y legible (actors → entries → `kind`, `emits`, `consumes`, `routes`). **Buen input para generar descripciones de tools.**
- **Hashes:** `template_hash` = **BLAKE3** sobre `len(prefix)‖prefix‖len(suffix)‖suffix` (sin el estado) [CÓDIGO `silverscript-core/src/utils.rs`]. Dirección P2SH = **blake2b** del redeem script completo (con estado) [DOC TUTORIAL `ScriptPubKeyP2SH(blake2b(redeemScript))`].

---

## 3. El problema del estado (tu observación, precisada)

```
UTXO vivo:      script_public_key = P2SH( blake2b(redeem_script) )        ← solo 32 bytes on-chain
redeem_script = [ push state ] [ push constantes ] [ código ]             ← NO está on-chain
al gastar:      signature_script = args ‖ dispatch_tag ‖ push(redeem_script) ← aquí se revela el estado ANTERIOR
UTXO nuevo:     P2SH( blake2b(redeem_script') )   con state' dentro       ← otra vez solo el hash
```
- *"There is no mutable storage inside a Kaspa node. The live UTXO stores a P2SH commitment, not a decoded state object."* Consensus solo guarda el `covenant_id` (32 B) en el UTXO entry. [DOC]
- El estado **nuevo** queda determinado por la tx (los args están en claro en el sig_script), así que se puede **reconstruir re-ejecutando la transición**, pero alguien tiene que hacerlo y guardarlo. Los nodos podan en ~30 h.
- **Consecuencia práctica:** para **gastar** un covenant necesitas el preimage exacto (fuente + constructor args + estado actual). Si lo pierdes, ese dinero queda bloqueado. → Un registry de covenants no es solo "verificar código": es **disponibilidad de datos**.
- La verificación es trustless: recompilar → `blake2b(redeem_script)` == P2SH on-chain; o por plantilla, recomputar el `template_hash` BLAKE3. Para el **origen** de un covenant ID: `argentc genesis verify`.

---

## 4. kascov.io — lo que YA existe (no reinventar) [VIVO + DOC]

- Explorer + indexer de covenants en **mainnet y testnet-10**, guarda el historial que los nodos podan. API **pública, sin key, con CORS abierto**, OpenAPI en `https://kascov.io/openapi.json` (v0.2.6). No afiliado a la Kaspa Foundation. Repo: `Knitser/kascov`.
- Endpoints relevantes para Orloj:
  | Endpoint | Para qué nos sirve |
  |---|---|
  | `POST /data/{net}/artifacts` | subir un `artifact.json` de argentc (recomputa los hashes y rechaza los que no reproducen) |
  | `GET /data/{net}/artifacts.json` · `/artifact/{id}.json` | **listar artefactos verificados con su ABI** → fuente de MCPs |
  | `GET /data/{net}/c/{covenant_id}.json` · `/c/{id}/events` | historia completa de un covenant (estados revelados, `state_fields`) |
  | `GET /data/{net}/template/{hash}.json` · `/templates.json` | plantillas verificadas |
  | `POST /data/{net}/compile` · `/simulate` · `/preflight` | compilar, simular y pre-validar txs |
  | `GET /data/{net}/token/{id}/cells` | celdas KCC-20 vivas **con los bytes del programa a revelar** (= estado disponible para gastar) |
  | `POST /data/{net}/publish` · `GET /data/{net}/verified/{hash}` | publish-source community-verified |
  | `GET /data/{net}/addr/{address}.json` | covenants y tokens de una dirección |
  | `GET /data/{net}/stream` (SSE) | eventos en vivo |
- Compiladores en el servidor [VIVO `compilers.json`]: SilverScript **v1.0.0** (generación `v1`) y Argent rev `e76ee07`. ⚠️ Puede no coincidir con tu versión local: fija la misma.
- Artefactos Argent subidos [VIVO]: **mainnet 0**, **testnet-10 1** (`ArgentApp`).
- Lo que **no** hace: no firma ni envía spends por ti ("kascov does not sign or broadcast spends"), y no ofrece interfaz para agentes ni MCP.
- Otros: SilverScript Studio (`silverscriptstudio.com`, IDE web), KasStacker (guía y estado del ecosistema), kcc20.info.
- Faucet testnet que enlaza kascov: `https://faucet-testnet.kaspanet.io` (detrás de Cloudflare, hay que usar el navegador).

---

## 5. Diseño: Orloj Covenants v2 (Argent-first) [DISEÑO]

```
 fuentes de artefactos                       Orloj
 ┌──────────────────────┐   artifact.json   ┌────────────────────────────────────────────┐
 │ argentc build local  │ ────────────────► │ 1. verify: recomputar template hashes      │
 │ kascov /artifacts    │                   │    (+ opcional: subirlo a kascov)          │
 └──────────────────────┘                   │ 2. MCP gen: una tool por actor.entry       │
                                            │    params = sil_abi params (sin `sig`)     │
 estado actual                              │    + consumes/emits → inputs/outputs       │
 ┌──────────────────────┐   state_fields    │ 3. get_state(covenant_id)                  │
 │ kascov /c/{id}       │ ────────────────► │ 4. call: argent-runtime TxBuilder          │
 │ store local de Orloj │                   │    + input de fee del wallet del agente    │
 └──────────────────────┘                   │    + firma Schnorr en 2 pasadas            │
                                            │    + simulate (local o kascov /simulate)   │
                                            │    + submit (wRPC kaspad)                  │
                                            │ 5. guardar el nuevo estado (DA)            │
                                            └────────────────────────────────────────────┘
```

### Tools MCP generadas (ejemplo: app `KCC20PublicMint`)
| Tool | Schema que ve el agente (derivado del artefacto) |
|---|---|
| `PublicMint_get_state(covenant_id)` | → `{remaining, mint_amount, owner, extension_commitment, value_kas}` |
| `PublicMint_mint(covenant_id, recipient_state: {amount, owner_scheme, …})` | descripción auto: *"emits: minter → PublicMint (mismo valor), recipient → KCC20 (valor libre)"* |
| `PublicMint_split(covenant_id, take: int, new_owner: pubkey\|"me")` | *"emits: minter, additional (ambos PublicMint)"* |
| `PublicMint_rebalance_value(covenant_id, new_value_kas)` | `owner_signature` lo rellena Orloj |
| `PublicMint_reclaim(covenant_id)` | *"emits none: destruye el minter; requiere remaining == 0"* |
| `PublicMint_reclaim_into(covenant_id, retiring_covenant_id)` | *"consumes: retiring (PublicMint)"* → el agente pasa el ID del otro covenant |
| `KCC20_transfer(...)`, `KCC20_balance(owner)` | del actor KCC20 de la misma app |
| `*_simulate_*` | igual, pero sin enviar; devuelve OK o el error del script |

**Reglas de mapeo:**
- `consumes {x: Actor}` → parámetro `x_covenant_id` (el agente elige qué covenant entra; Orloj resuelve su UTXO y su estado).
- `emits {y: Actor}` → Orloj **calcula** el estado del output re-ejecutando la entry (o se lo pide al agente si es `constructed` con `state` = param, como `recipient_state` en `mint`). Para la **política de valor**, `unrestricted(y.value)` → parámetro opcional `y_value_kas`; `require(y.value == self.value)` → automático.
- `sig` → firma Orloj; `pubkey` → acepta `"me"`.
- Las `cardinality` (`range min..max`) → arrays con `minItems`/`maxItems` en el JSON Schema.

### Flujo de una llamada (código conocido de la plantilla) [CÓDIGO `argent-template/src/bin/counter.rs`]
```rust
let artifact = argent::build_file("ag/counter.ag", "build/counter")?;   // o cargar artifact.json
let builder  = argent_runtime::TxBuilder::new(&artifact)?;
let utxo     = builder.covenant_utxo("Counter", before.clone(), value, 0, false, Some(covenant_id))?;
let ctx = TxContext::new()
    .actor_input("Counter", before, EntryCall::new("bump").args(args![delta]), outpoint, utxo, 0)
    .actor_output("Counter", after, CovenantBinding::new(0, covenant_id), value);
let tx = builder.build(&ctx)?;
// Orloj añade: input/output de fees (P2PK del agente) → sighash → firma → rellenar `sig`
// → argent_runtime::execute_transaction_with_covenants(&mut tx, utxo_entries) (simulación)
// → kaspa-wrpc-client submit_transaction
```
Otras APIs útiles de `argent-runtime` [CÓDIGO `crates/argent-runtime/src/lib.rs`]: `materialize_actor_state`, `genesis_output`, `populate_genesis_covenants` (crear un covenant nuevo = deploy), `CovenantOutput::from_tx`, `execute_input_with_covenants`, `materialize_redeem_script`, `ArtifactBundle::with_app` (apps que importan otras).

---

## 6. Demo propuesta (KCC-20 public mint con un agente) [DISEÑO]
1. `argentc build kcc20-reference/contracts/public_mint.ag` → subir a kascov (testnet-10) **y** a Orloj → aparecen tools `PublicMint_*` y `KCC20_*`.
2. Deploy en testnet-10 (genesis vía `populate_genesis_covenants`, o el deploy de kascov).
3. Claude: *"¿cuántos tokens quedan por mintear?"* → `PublicMint_get_state`.
4. *"Mintéame 100 tokens"* → `PublicMint_simulate_mint` → `PublicMint_mint` → txid → aparece en kascov.
5. *"Pásale 30 a kaspatest:…"* → `KCC20_transfer`.
6. Pitch: *"Argent te da el ABI con inputs y outputs; kascov verifica y guarda el estado; Orloj hace que un agente lo use de forma segura. El Etherscan + MetaMask de los covenants, pero para agentes."*

**Alternativa más fácil (si el tiempo aprieta):** `argent-template/ag/counter.ag` (1 actor, 1 entry `bump(int delta) emits next: Counter`). El Counter tiene ejemplo Rust completo de construcción de tx.

---

## 7. Plan de implementación (1 día) [DISEÑO]
| # | Tarea | Tiempo | Riesgo |
|---|---|---|---|
| 0 | Clonar `argent` + `argent-template` como hermanos, ejecutar `./setup` (compila y corre el smoke demo) | 30-60 min | medio (compilación) |
| 1 | Cargar `artifact.json` → generar tools MCP (sil_abi params + consumes/emits del bloque `argent`) | 2 h | bajo |
| 2 | `get_state` vía kascov `/c/{id}.json` (`state_fields`) | 45 min | bajo |
| 3 | Llamada: `TxBuilder` + input de fees + firma + simulate local | 3 h | **alto** (fees, sighash, signing de `sig`) |
| 4 | Submit por wRPC a testnet-10 + guardar el nuevo estado | 1 h | medio |
| 5 | Deploy (genesis) del public mint en testnet-10 | 1 h | medio |
| 6 | Subir el artefacto a kascov `POST /artifacts` (integración, queda bonito en la demo) | 30 min | bajo |

**Mínimo demostrable:** 1 + 2 + simulate (sin enviar) = "el agente entiende y simula apps Argent verificadas".

---

## 8. Verificar por la mañana
- [ ] `./setup` de argent-template compila y corre en tu máquina (Rust toolchain del `rust-toolchain.toml`).
- [ ] La revisión de Argent que uses == la de kascov (`e76ee07`) si quieres que `POST /artifacts` reproduzca los hashes; si no, verificar solo en local.
- [ ] Cómo firma `argent-runtime` los params `sig` (¿hay helper? buscar `sig`/`sighash` en `crates/argent-runtime/src/context.rs`).
- [ ] Cómo se pagan las fees: ¿input P2PK extra permitido por la política del leader (`OpAuthOutput*` / conteo de inputs)? Mirar "Input and output shape" y "Output value policy" en `docs/argent-design.md`.
- [ ] Formato de `state_fields` en kascov `/c/{id}.json` para mapear al `state!{}` de `argent-runtime`.
- [ ] Faucet de testnet-10 (`faucet-testnet.kaspanet.io`, desde el navegador).

## 9. Fuentes
- Argent: https://github.com/argent-lang/argent (`docs/argent-design.md`, `crates/argent-runtime`) · plantilla: https://github.com/argent-lang/argent-template · KCC-20: https://github.com/argent-lang/kcc20-reference (`contracts/public_mint.ag`, `fixtures/public-mint/`)
- Docs Kaspa: https://docs.kaspa.org/toccata · https://docs.kaspa.org/toccata/argent · https://docs.kaspa.org/toccata/silverscript · https://docs.kaspa.org/programmability/covenant-state
- PR SilverScript 1.0.2: https://github.com/argent-lang/argent/pull/76
- kascov: https://kascov.io · https://kascov.io/openapi.json · https://github.com/Knitser/kascov
- Toolchain explicado (3P): https://kaspaforge.org/blog/argent-silverscript-kaspa-covenant-toolchain.html · https://kasstacker.org/
- SilverScript: https://github.com/kaspanet/silverscript
