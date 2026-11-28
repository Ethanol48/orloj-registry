# Orloj Covenants — MCP automático para contratos SilverScript en Kaspa L1

> **Para agentes:** spec de diseño (2026-11-28) de la Idea 3 de `KASPA_IDEAS.md`. Contexto general en `KASPA_RESEARCH.md`.
> Basado en la **lectura directa del código** de `github.com/kaspanet/silverscript` (commit `7eb0463`, 2026-11-23).
> **[CÓDIGO]** = visto en el código fuente · **[DISEÑO]** = propuesta nuestra · **[SIN VERIFICAR]** = hay que confirmarlo.
> No se ha compilado `silverc` ni ejecutado nada; todo sale de leer fuentes y docs.

---

## 0. TL;DR

- **Orloj EVM:** contrato verificado → **ABI JSON** → tools MCP → el agente llama funciones → el backend firma y envía.
- **Orloj Covenants:** covenant SilverScript → **`SilAbiArtifact` JSON** (sale de `silverc`) → tools MCP (una por `entry`) → el agente "llama" → el backend construye la tx Kaspa que **gasta el UTXO del covenant**, firma con Schnorr y la envía.
- **Buena noticia [CÓDIGO]:** el artefacto de SilverScript **es un ABI de verdad**: entrypoints con parámetros tipados, campos de estado tipados, bytecode y template hash. Y existe la crate **`silverscript-abi` 1.0.2 en crates.io** con los codecs ya hechos (`encode_contract_entry_sig_script`, `decode_runtime_state_script`, …). → **No hay que escribir el encoder.**
- **Lo que hace única la idea:** en Kaspa **no existe un "Etherscan de covenants"**. Además, la verificación es **trustless**: dirección P2SH = `blake2b(bytecode)`. Recompilas fuente + args, comparas el hash y listo.

---

## 1. Mapa mental EVM → Covenant

| EVM (Orloj hoy) | Covenant SilverScript (Kaspa L1) |
|---|---|
| Contrato desplegado en una dirección | **UTXO** cuyo `scriptPublicKey` = P2SH(`blake2b(bytecode)`) |
| Dirección del contrato (estable) | **Covenant ID** (KIP-20): identidad estable que sigue al covenant entre UTXOs. La "dirección" P2SH cambia si cambia el estado |
| Code hash | **`template_hash`** [CÓDIGO]: hash del bytecode **sin** el tramo de estado → identifica la plantilla del contrato |
| Storage | **Estado dentro del propio bytecode** (`state_span {offset,len}`); cada transición consume el UTXO y crea otro con el estado nuevo (`validateOutputState`) |
| `function foo(uint a)` | `entry foo(int a)` |
| Selector 4 bytes (keccak) | **`dispatch_tag`** 4 bytes ("KCC-01 dispatch tag") [CÓDIGO] |
| calldata ABI-encoded | **`signature_script`** = `<args empujados al stack> <dispatch_tag> <push(bytecode redeem script)>` |
| `msg.sender` / ECDSA | Parámetros `sig` / `pubkey` explícitos y `checkSig` dentro del contrato (Schnorr) |
| `eth_call` (simulación) | Ejecutar **`TxScriptEngine`** de `kaspa-txscript` en local sobre la tx construida [CÓDIGO: lo hacen los tests] |
| Constructor args | Se **hornean en el bytecode** al compilar (`--constructor-args`), en formato "portable ABI JSON" |
| ERC-20 | **KCC-20** / ejemplo `FungibleToken` + `FungibleTokenMinter` del repo |
| Etherscan "verify source" | **No existe** → lo construimos nosotros |

---

## 2. El artefacto: qué trae exactamente [CÓDIGO]

Crate `silverscript-abi` (`silverscript-abi/src/lib.rs`), `SIL_ABI_SCHEMA_VERSION = 1`:

```text
SilAbiArtifact {
  schema_version: u32,               // = 1
  compiler_version: String,
  structs: { Name -> { fields: [ {name, type} ] } },
  contracts: { ContractName -> SilContractArtifact }
}

SilContractArtifact {
  source_path: String,
  runtime_state: { source, fields: [ {name, type} ] },  // ← estado legible (como variables públicas)
  entries: { entryName -> { dispatch_tag: "8 hex", params: [ {name, type} ] } },  // ← "ABI"
  cov_decl_to_abi: {…},               // covenant declarations (DECL.md) → entry
  delegate_entry_abi: Option<String>,
  compiled: {
    bytecode: bytes,                  // redeem script completo (estado incluido)
    template_hash: [u8;32],
    state_span: { offset, len }       // dónde está el estado dentro del bytecode
  }
}
```

**Tipos (`TypeArtifact`, serde `kind`):** `int`, `temporal`, `bool`, `byte`, `bytes`, `string`, `pubkey`, `sig`, `datasig`, `fixed_bytes{len}`, `fixed_array{item,len}`, `dynamic_array{item}`, `struct{name}`.

**Valores (`ArtifactValue`, `{"kind","value"}`):** `int(i64)`, `bool`, `byte(u8)`, `bytes([u8])`, `text`, `array`, `object`. No hay tuplas.

**Funciones útiles de `silverscript-abi`:**
- `encode_contract_entry_sig_script(abi, contract, entry, &[ArtifactValue]) -> Vec<u8>`: valida número y tipo de args, los codifica y añade el dispatch tag. Comprueba el límite `MAX_SIGNATURE_SCRIPT_LEN = 250_000`. **Luego hay que añadir tú `push(bytecode)`.**
- `encode_contract_covenant_decl_sig_script(...)`: lo mismo para covenant declarations (leader/delegate).
- `encode_runtime_state_script` / `decode_runtime_state_script`: (de)codifica el estado → **leer el estado de un covenant = la tool "view"**.
- `CompiledContractArtifact::script_parts(script)` → `(prefix, state, suffix)`.
- `SilAbiArtifact::check_consistency()`: verifica que el artefacto sea coherente. ⚠️ El doc dice que **no prueba** que el bytecode venga del fuente: para eso hay que recompilar (§5).

**Compilar desde Rust (`silverscript-lang` 1.0.2):**
```rust
use silverscript_lang::compiler::sil_abi_artifact;
let artifact = sil_abi_artifact(source, &[100.into()])?; // constructor args
```
CLI: `silverc contract.sil --constructor-args args.json -o contract.json` · `--ast-only` para el AST.

### Mapeo tipo SilverScript → JSON Schema de la tool MCP [DISEÑO]
| TypeArtifact | JSON Schema para el agente | Notas |
|---|---|---|
| `int` | `integer` (i64) | |
| `temporal` | `integer` | DAA score o timestamp ms; describirlo en la tool |
| `bool` | `boolean` | |
| `byte` | `integer` 0–255 | |
| `bytes`, `fixed_bytes{len}` | `string` hex (`pattern` con longitud) | el agente usa hex; convertimos a `Vec<u8>` |
| `string` | `string` | |
| `pubkey` | `string` hex 32 B **o** dirección `kaspa:` / alias (`"me"`) | Orloj resuelve alias → pubkey |
| `sig` | **NO se expone al agente** | lo rellena el firmador de Orloj (§4) |
| `datasig` | string hex | firma de oráculo (llega de fuera) |
| `fixed_array` / `dynamic_array` | `array` | |
| `struct{name}` | `object` con campos de `structs[name]` | |

---

## 3. Arquitectura propuesta [DISEÑO]

```
          ┌──────────────── Orloj Covenant Registry (nuevo) ────────────────┐
 .sil  →  │ 1. compile (silverscript-lang)  →  SilAbiArtifact               │
 + args   │ 2. verify: blake2b(bytecode) == P2SH on-chain ; template_hash   │
          │ 3. index: covenant_id → UTXO actual → estado decodificado       │
          └──────────────────────────────┬─────────────────────────────────┘
                                         │ ABI
          ┌──────────────── MCP generator (reusa el de EVM) ────────────────┐
          │ por cada entry: tool  <Contract>.<entry>(params sin sig)        │
          │ + tools fijas: get_state, deploy, simulate, list_instances      │
          └──────────────────────────────┬─────────────────────────────────┘
                                         │ llamada del agente
          ┌──────────────── Kaspa tx builder + signer (Rust) ───────────────┐
          │ a. localizar UTXO del covenant (wRPC get_utxos_by_addresses)    │
          │ b. construir outputs (según "recipe" de la entry)               │
          │ c. input de fees P2PK del wallet del agente                     │
          │ d. sighash → firmar Schnorr → rellenar params `sig`             │
          │ e. sig_script = encode_entry(args) ‖ push(bytecode)             │
          │ f. SIMULAR con TxScriptEngine → si falla, error claro al agente │
          │ g. submit_transaction (wRPC) → txid                             │
          └─────────────────────────────────────────────────────────────────┘
```

### Tools MCP generadas por contrato
| Tool | Equivalente EVM | Qué hace |
|---|---|---|
| `<C>_get_state(covenant)` | view functions / getters | UTXO actual → `decode_runtime_state_script` → JSON tipado + valor en KAS |
| `<C>_<entry>(args…, outputs?)` | función non-view | build → simulate → sign → submit |
| `<C>_simulate_<entry>(…)` | `eth_call` / `estimateGas` | igual que la anterior pero sin enviar; devuelve OK o el error del script |
| `<C>_deploy(constructor_args, amount_kas)` | deploy | compila con args → crea output P2SH(bytecode) con N KAS (+ covenant binding) |
| `registry_list_instances(template)` | buscar contratos | instancias conocidas de una plantilla |

### Crates Rust (todas en crates.io)
| Crate | Versión | Uso |
|---|---|---|
| `silverscript-lang` | 1.0.2 | compilar `.sil` → artefacto (registry/verify/deploy) |
| `silverscript-abi` | 1.0.2 | encode sig_script, decode estado |
| `kaspa-txscript` | 2.2.0 | `pay_to_script_hash_script`, `TxScriptEngine` (simulación), `ScriptBuilder` |
| `kaspa-consensus-core` | 2.1.0 | `Transaction`, `TransactionInput/Output`, `CovenantBinding`, `UtxoEntry`, sighash + sign |
| `kaspa-addresses` | 2.1.0 | `Address` P2SH (`Version::ScriptHash`) para buscar UTXOs |
| `kaspa-wrpc-client` | 2.1.0 | `get_utxos_by_addresses`, `submit_transaction` |

⚠️ SilverScript depende de rusty-kaspa **2.1.0**, y `kaspa-txscript` ya va por 2.2.0 → **fijar todas las `kaspa-*` a la misma versión que use SilverScript** para no duplicar tipos (`=2.1.0`, o lo que diga su `Cargo.lock`).

---

## 4. Los tres problemas difíciles (y cómo resolverlos)

### 4.1 Las firmas (`sig`) dependen de la propia tx
Un param `sig` es una firma Schnorr sobre el **sighash de la tx que gasta el covenant**. El agente no puede darla.
**Solución [DISEÑO]:** construir la tx en dos pasadas:
1. tx completa con `signature_script` vacío;
2. calcular el sighash del input del covenant (`kaspa-consensus-core` sighash, `SigHashType::All`), firmar con la key del agente → 64 B + 1 B de tipo = **65 B** (el tutorial usa `vec![5u8; 65]` como sig de ejemplo [CÓDIGO]);
3. codificar los args con la sig real y escribir el `signature_script`. El sighash no cubre los signature scripts, así que no hay dependencia circular. [SIN VERIFICAR para inputs P2SH en Kaspa: confirmar en `kaspa-consensus-core::hashing::sighash`].

`pubkey` del agente: se resuelve igual (alias `"me"` → x-only pubkey de la key de Orloj).

### 4.2 El ABI dice los *args*, no los *outputs* que el covenant exige
En EVM, `transfer(to, amt)` basta. En un covenant, la entry **valida** los outputs de la tx (`tx.outputs[0].scriptPubKey == …`, `validateOutputState(0, State{…})`). El ABI no los describe.
**Soluciones, de menos a más trabajo:**
1. **Parámetro `outputs` genérico** en cada tool: `[{to: address|"self", amount_kas, state?: {...}}]`. Con `"self"` + `state`, Orloj reconstruye el bytecode con el nuevo estado (`encode_runtime_state_script` + `script_parts` → prefix ‖ state ‖ suffix) y saca su P2SH. La **simulación** le dice al agente si se ha equivocado → el agente itera (los LLM lo hacen bien con errores claros).
2. **Recipes** escritas a mano por plantilla (`recipes/<template_hash>.json`): por entry, qué outputs construir en función de los args y el estado. Para la demo: escribir recipes para 2-3 contratos.
3. (Futuro) Inferirlas del AST (`--ast-only`) analizando los `require(tx.outputs[i]…)` / `validateOutputState`.

**Para el hackathon: 1 + 2.**

### 4.3 Descubrir covenants on-chain (para el registry)
- Un UTXO P2SH **solo muestra el hash**. El bytecode aparece on-chain **cuando se gasta** (va en el `signature_script`).
- **Covenant ID (KIP-20)** [CÓDIGO: `CovenantBinding {authorizing_input, covenant_id}` en `TransactionOutput`, `UtxoEntry` con `Some(covenant_id)`]: sigue la cadena de estados de una instancia → equivale a la "dirección del contrato" del registry.
- **Registry hackathon [DISEÑO]:** fuente = **submit manual** (como "verify contract" en Etherscan): el usuario sube `.sil` + constructor args + covenant_id/txid → Orloj compila → comprueba `blake2b(bytecode)` contra el `scriptPublicKey` on-chain → ✅ verificado → genera el MCP.
- Indexer completo (escanear bloques y agrupar por `template_hash`): fuera de alcance para 1 día.

---

## 5. Verificación trustless (el pitch)
```
source.sil + constructor_args.json
      │ silverscript-lang (versión fijada)
      ▼
bytecode ──blake2b──► script_hash ──► P2SH scriptPublicKey  ==  UTXO on-chain ?  ✅
      └──► template_hash (agrupa instancias de la misma plantilla aunque el estado cambie)
```
- En EVM, verificar en Etherscan = confiar en Etherscan. Aquí **cualquiera puede re-verificar** con el compilador abierto.
- Cuando el estado cambia, el bytecode cambia (estado embebido) → re-verificar = reemplazar el estado con `script_parts` y recomputar; la plantilla (`template_hash`) se mantiene.
- Ojo: `check_consistency()` **no** sustituye a esto [CÓDIGO, doc-comment explícito].

---

## 6. Contratos de demo (todos en `silverscript-lang/tests/examples/`) [CÓDIGO]
| Ejemplo | Por qué mola para la demo | Entries |
|---|---|---|
| `covenant_mecenas.sil` — `Mecenas(pubkey recipient, byte[32] funder, int pledge, int period)` | **Pago recurrente / suscripción** gestionada por el agente: "cobra la mensualidad de Patreon" | `receive()`, `reclaim(pubkey pk, sig s)` |
| `hodl_vault.sil` — `HodlVault(ownerPk, oraclePk, minBlock, priceTarget)` | Agente + **oráculo**: "libera cuando KAS > X" (`datasig`) | `spend(sig ownerSig, datasig oracleSig, byte[] oracleMessage)` |
| `Counter` (TUTORIAL §State Transition) | El hello world con **estado**: perfecto para enseñar `get_state` → `step()` → nuevo estado | `step()` |
| `fungible-token.sil` + `fungible-token-minter.sil` | **Token KCC-20 controlado por el agente** (mint/transfer). Complejo (covenant IDs, plantillas cruzadas) → stretch | ver Fungible Token book |
| Transfer-with-timeout (TUTORIAL) | Escrow simple: `transfer(sig)` / `reclaim(sig)` tras timeout | |
| `covenant_escrow.sil`, `covenant_last_will.sil`, `2_of_3_multisig.sil` | Más plantillas para poblar el registry | |

**Demo recomendada (guion de 2 min):**
1. Subir `mecenas.sil` + args al registry → "✅ verificado contra UTXO on-chain" → aparecen las tools `Mecenas_get_state`, `Mecenas_receive`, `Mecenas_reclaim`.
2. Claude (MCP): *"¿cuánto queda en la suscripción y cuándo puedo cobrar?"* → `get_state` + `ageDaa`.
3. *"Cobra el pago de este mes"* → `simulate_receive` → si es pronto, el agente explica el error del script → cuando toca, `receive` → txid en el explorer.
4. Remate: el mismo agente usa el MCP EVM de Orloj en Igra → **un agente, L1 covenants + L2 EVM**.

---

## 7. Plan de implementación (1 día) [DISEÑO]
| # | Tarea | Tiempo | Riesgo |
|---|---|---|---|
| 0 | `cargo add silverscript-lang silverscript-abi kaspa-*` con versiones alineadas; compilar (pesado) | 30-60 min | medio (dependencias) |
| 1 | `sil_abi_artifact(...)` → generar tools MCP desde `entries` + `runtime_state` (reusar el generador EVM y cambiar solo el mapeo de tipos §2) | 1-2 h | bajo |
| 2 | `get_state`: UTXO por dirección P2SH → bytecode (de nuestro artefacto) → `decode_runtime_state_script` | 1 h | bajo |
| 3 | `deploy`: output P2SH(bytecode) desde el wallet del agente (testnet) | 1 h | medio |
| 4 | Spend: tx builder + sig de 2 pasadas + `encode_contract_entry_sig_script` + `push(bytecode)` | 2-3 h | **alto** (sighash, covenant binding, fees) |
| 5 | Simulación local con `TxScriptEngine` (copiar `execute_input_with_covenants` de `silverscript-lang/tests/common.rs`) | 1 h | medio |
| 6 | Verify trustless (recompilar + comparar hash) + página/endpoint del registry | 1 h | bajo |
| 7 | Recipes para Mecenas / Counter | 1 h | bajo |

**Si el tiempo aprieta:** 1 + 2 + 5 + 6 sin enviar a la red ya es una demo potente ("el agente entiende y simula covenants verificados"); 3-4 es el salto a on-chain.

**Red:** testnet con Toccata activo (TN10, donde KNS probó covenants [3P]) o mainnet con poco KAS. Faucet testnet: [SIN VERIFICAR] — buscarlo por la mañana.

---

## 8. Riesgos y cosas a verificar por la mañana
- [ ] `cargo build` con `silverscript-lang` 1.0.2 + `kaspa-*` 2.1.0 juntos (sin tipos duplicados).
- [ ] Ver un `contract.json` real: compilar `covenant_mecenas.sil` y mirar el JSON (formato hex/bytes de `bytecode`, `dispatch_tag`).
- [ ] Sighash para un input P2SH de covenant: qué `SigHashType`, y si `checkSig` dentro del script espera los 65 B.
- [ ] Cómo crear el **primer** output con `CovenantBinding` (genesis del covenant ID) — leer KIP-20 + `covenant_compiler_tests.rs`.
- [ ] ¿El nodo público / wRPC acepta txs con covenant bindings (versión de tx, campos nuevos)?
- [ ] Fee/mass: un sig_script con el bytecode entero puede ser grande → calcular mass (límite estándar 500 000).
- [ ] `pragma silverscript ^0.1.0` en ejemplos vs crate 1.0.2: confirmar compatibilidad.

## 9. Fuentes
- Repo: https://github.com/kaspanet/silverscript — `README.md`, `docs/TUTORIAL.md` (§Programmatic Compilation, §Covenants, §State Transition Builtins), `docs/CONSTRUCTOR_ARGS.md`, `docs/DECL.md`, `silverscript-abi/src/lib.rs`, `silverscript-lang/src/compiler/abi.rs`, `silverscript-lang/tests/common.rs`, `silverscript-lang/tests/examples/*.sil`
- Fungible Token book: https://kaspanet.github.io/silverscript/fungible-token-book/
- crates.io: `silverscript-lang` / `silverscript-abi` / `silverscript-core` 1.0.2 (2026-11-23)
- KIPs (covenants): https://github.com/kaspanet/kips (KIP-17, KIP-20) · Toccata: https://github.com/kaspanet/rusty-kaspa/releases/tag/v2.0.0
