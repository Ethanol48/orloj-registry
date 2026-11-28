# KASPA — Informe técnico para portar Orloj (MCP registry EVM) a Kaspa

> **Para agentes:** este documento es contexto de investigación (fecha: 2026-11-28). Léelo entero antes de diseñar.
> Marcadores: **[VERIFICADO]** = probado en vivo con curl el 2026-11-28 · **[DOC]** = leído en docs oficiales · **[3P]** = fuente de terceros, revisar.
> Orloj hoy: obtiene el ABI de un contrato verificado vía API de explorer → genera un MCP del contrato → firma txs EVM en background. Backend en Rust.

---

## 0. TL;DR (decisión)

1. **Kaspa L1 NO es EVM.** Es un BlockDAG PoW (GHOSTDAG), modelo **UTXO** tipo Bitcoin, ~10 bloques/s. No hay cuentas, no hay ABI, no hay `eth_*`.
2. **Los smart contracts EVM en Kaspa viven en L2 "based rollups"**: **Igra Network** y **Kasplex L2**. Ambos son **EVM completos**, usan **firmas secp256k1 ECDSA idénticas a Ethereum**, exponen JSON-RPC `eth_*` estándar y tienen **explorers Blockscout** con API de ABI verificado. → **Orloj funciona casi sin cambios**: solo añadir chains (chainId, RPC, explorer API).
3. **L1 tiene ahora "covenants"** (hardfork **Toccata**, activo desde ~2026-06-30): scripts UTXO programables, lenguaje **SilverScript** (estilo CashScript), compilador `silverc` que produce un JSON con un "portable ABI". Esto **sí** requeriría un sistema nuevo en Orloj (UTXO + Schnorr + blake2b). Es la vía "Kaspa-nativa" y más diferenciadora para un hackathon de Kaspa, pero más trabajo.
4. **Recomendación hackathon (1 día):** Fase 1 = añadir Igra + Kasplex a Orloj (horas). Fase 2 (bonus/diferenciador) = tool MCP nativa de L1 (enviar KAS, leer balances/UTXOs, puente KAS→iKAS) con los crates Rust `kaspa-*`. Fase 3 (stretch) = MCP desde artefactos JSON de SilverScript.

---

## 1. Panorama de Kaspa (vista de dev EVM)

| Concepto | Ethereum / EVM | Kaspa L1 |
|---|---|---|
| Consenso | PoS, cadena lineal | PoW (kHeavyHash), **BlockDAG GHOSTDAG** (DAGKnight en roadmap) |
| Bloques | 12 s | **10 BPS** (roadmap 25→40→100 BPS) [3P] |
| Modelo de estado | Cuentas + nonce | **UTXO** (como Bitcoin) |
| Smart contracts | EVM / Solidity | **No EVM en L1.** Script tipo Bitcoin + **covenants** (Toccata) vía **SilverScript** |
| Firmas | secp256k1 **ECDSA** (recoverable, v/r/s) | secp256k1 **Schnorr** (por defecto) o ECDSA |
| Hash de firma | keccak256 (RLP / EIP-712) | **Blake2b-256 con clave** (domain separation), esquema tipo **BIP-143** |
| Direcciones | `0x` + 20 bytes keccak(pubkey) | **Bech32-like** `kaspa:q...` (mainnet) / `kaspatest:` (testnet) con versión `PubKey`/`PubKeyECDSA`/`ScriptHash` |
| Unidad | wei (1e18) | **sompi** (1 KAS = 1e8 sompi) |
| Fees | gas × gasPrice | **mass** (compute/transient/storage, KIP-9 storage mass) × feerate. Min relay ~100 sompi/gram post-Toccata [DOC python-sdk]. Max standard mass 500 000 |
| Tokens | ERC-20 | **KRC-20** (inscripciones + indexer off-chain, Kasplex) → **KCC-20** (covenant-enforced en L1, final 2026-10-21) [3P] |
| RPC | JSON-RPC `eth_*` | gRPC / **wRPC** (WebSocket, Borsh o JSON) del nodo `kaspad` (rusty-kaspa) |
| "ABI" | JSON ABI de solc | No existe en L1 clásico. SilverScript genera `contract.json` con "portable ABI" |

### Hardforks relevantes
- **Crescendo** (KIP-14, mayo 2025): 1→10 BPS, **KIP-10** (opcodes de introspección + aritmética 8 bytes), payload en txs (base para L2).
- **Toccata** (rusty-kaspa **v2.0.0**, activación DAA score **474,165,565 ≈ 2026-06-30 16:15 UTC**) [DOC release]: **KIP-16** (opcodes verificación ZK), **KIP-17** (covenants: introspección total + ops de bytes), **KIP-20** (covenant IDs), **KIP-21** (partitioned sequencing commitments = "lanes" para L2/apps).
- **vProgs** (verifiable programs, contratos nativos sincronamente componibles): **en investigación/desarrollo, sin fecha**. No contar con ello mañana.

---

## 2. Smart contracts EVM en Kaspa: L2 based rollups

"Based rollup" = el orden de txs lo da Kaspa L1 (no hay secuenciador centralizado). La tx L2 (una tx Ethereum firmada normal) se mete en el **payload** de una tx Kaspa L1. Para el usuario/Orloj, **el RPC hace ese envoltorio**.

### 2.1 Igra Network (Igra Labs) — recomendado como target principal

| Campo | Mainnet | Testnet (Galleon) |
|---|---|---|
| chainId | **38833** (`0x97b1`) **[VERIFICADO eth_chainId]** | 38836 (`0x97b4`) [DOC] |
| RPC | `https://rpc.igralabs.com:8545` (ws: `wss://rpc.igralabs.com:8545`) | `https://galleon-testnet.igralabs.com:8545` |
| Explorer (Blockscout) | `https://explorer.igralabs.com` | `https://explorer.galleon-testnet.igralabs.com` |
| Explorer API | `https://explorer.igralabs.com/api` **[VERIFICADO]** | `https://explorer.galleon-testnet.igralabs.com/api` |
| Native token | iKAS, 18 decimales | iKAS, 18 dec |
| Faucet | — | `https://faucet.igralabs.com/` |
| Docs | `https://igra-labs.gitbook.io/igralabs-docs` | |

- **Firma: "secp256k1 ECDSA, identical to Ethereum"** [DOC]. Tipos soportados: Legacy, EIP-2930, EIP-1559, EIP-4844, EIP-7702.
- **Envío:** `eth_sendRawTransaction` normal **[VERIFICADO: el método existe y decodifica la tx]**. El RPC provider (`github.com/IgraLabs/igra-rpc-provider`) valida, devuelve el hash **inmediatamente**, y en background mina un nonce de 4 bytes para que el txid L1 empiece por `97b1`, y lo emite en Kaspa L1 por la lane `97b10000`. → **hay que hacer polling de `eth_getTransactionReceipt`**; el hash devuelto no implica inclusión.
- `eth_sign`, `eth_signTransaction`, `eth_sendTransaction` **no soportados** (firma siempre local — igual que Orloj).
- **Gas (gotchas importantes):** base fee 1 wei, **min gasPrice mainnet 1000 gwei** (testnet 2000 gwei). Docs recomiendan **legacy `type: 0` con `gasPrice` explícito, p.ej. 1100 gwei**. `eth_gasPrice` puede devolver 1 gwei → **no fiarse**. Block gas limit 10 000 000 000. ~1 bloque/s.
- **Silent drop:** si `value + gasLimit×gasPrice > balance`, la tx se acepta pero **nunca se mina** (sin receipt, sin error). Orloj debe comprobar balance antes de enviar y poner timeout al polling.
- Tamaño máx tx 128 KB en RPC. Payload L2 ≤ 24 800 bytes.
- **Finalidad:** práctica ~30 s; formal 12 h. Confirmaciones recomendadas: 10 (bajo valor), 30 (DeFi), 250 (alto valor), tag `finalized` (exchanges). Reorgs descartan txs (no se re-inyectan).
- **Bridge KAS→iKAS:** tx L1 a `kaspa:ppvnxxzm0rr37zpnwux2f2ntvfpr4uqdpm7zsvsztg3en92r7gs0wkmr72q9n` con payload `[0x92][20B dirección EVM destino][8B amount sompi][4B nonce]`, txid con prefijo `97b1`, subnetwork `97b1000000000000000000000000000000000000`, tx version 1, ≥1 KAS en el primer output. iKAS se acuña como withdrawal EIP-4895. Alternativa UI: `https://ikas.katbridge.com/`. (La lib TS `RunOnFlux/kaspa-core` implementa este grinding — referencia útil.)
- Tooling: MetaMask, viem, ethers, Foundry (`--verifier blockscout`), Hardhat (apiURL = explorer `/api`).

### 2.2 Kasplex L2 (Kasplex zkEVM, con KEF)

| Campo | Mainnet | Testnet |
|---|---|---|
| chainId | **202555** (`0x3173b`) **[VERIFICADO eth_chainId]** | 167012 [3P] |
| RPC | `https://evmrpc.kasplex.org` | `https://rpc.kasplextest.xyz` |
| Explorer (Blockscout UI) | `https://explorer.kasplex.org` | `https://frontend.kasplextest.xyz` |
| **Explorer API** | **`https://api-explorer.kasplex.org/api`** **[VERIFICADO]** (¡host distinto del UI!) | no verificado |
| Native token | "Bridged KAS" (KAS), 18 dec, bridge 1:1 desde L1 | idem |
| EVM | Shanghai | |
| Gas | gasPrice fijo **2000 gwei** | 2000 gwei |
| Docs | `https://docs-kasplex.gitbook.io/l2-network` | faucet `https://faucet.kasplextest.xyz/` |

- Firma: tx EVM normal (Legacy o EIP-1559, EIP-155) [DOC].
- **Envío:** la doc oficial describe el flujo "nativo": el usuario mete la tx EVM firmada en el payload de una tx Kaspa L1 con prefijo ASCII `"kasplex"` + byte tipo (`0x00` JSON, `0x01` binario, `0x80`/`0x81` zlib) y la emite **él mismo en L1, pagando el fee L1**. Pero **`evmrpc.kasplex.org` también expone `eth_sendRawTransaction` [VERIFICADO: método existe y decodifica]** → para Orloj, probar primero el camino estándar end-to-end en testnet; no se ha verificado que el RPC lo mine.
- Contratos cerca del límite EIP-170 (24 576 B) deben ir comprimidos zlib por el límite de mass de L1.

### 2.3 Otros
- **Sparkle** (Yonatan Sompolinsky): L2 con ZK — no listo para producción [3P].
- **KRC-20 (Kasplex indexer)**: tokens por inscripción en L1, reglas aplicadas off-chain por indexer; API `docs.kasplex.org` (`/v1/krc20/...`). Incidente: "KRC-20 signature bypass vulnerability" 2026-04-20 [3P]. Migración en curso a **KCC-20**.

---

## 3. Cómo encaja con Orloj (EVM)

### 3.1 Lo que NO cambia para Igra/Kasplex
- Obtención de ABI: **misma API Blockscout/Etherscan-compatible**:
  - `GET {api}?module=contract&action=getabi&address=0x...` → `{"message":"OK","result":"<abi json string>"}` **[VERIFICADO en ambos]**
  - `GET {api}/v2/smart-contracts/{address}` → `{name, is_verified, abi, ...}` **[VERIFICADO en Igra]**
  - `GET {api}/v2/smart-contracts` → lista de contratos verificados (útil para poblar el registry) **[VERIFICADO]**
- Firma: secp256k1 ECDSA, EIP-155 con el chainId de arriba → **las mismas libs Rust (alloy / ethers-rs)**.
- Generación del MCP desde ABI: idéntica.

### 3.2 Lo que hay que añadir (cambios concretos)
1. Config de chains: `{name, chain_id, rpc, explorer_api}` para Igra mainnet/testnet y Kasplex mainnet/testnet. ⚠️ Kasplex: explorer API ≠ explorer UI.
2. **Gas override por chain**: forzar legacy + `gasPrice` fijo (Igra 1100 gwei mainnet / ≥2000 testnet; Kasplex 2000 gwei). No usar `eth_gasPrice` / EIP-1559 fee estimation en Igra.
3. **Receipt polling con timeout** (hash devuelto ≠ inclusión) + chequeo de balance previo (silent drop en Igra).
4. (Opcional) Etiquetar en el MCP que el gas token es iKAS/KAS y no ETH.

### 3.3 Si se quiere algo Kaspa-nativo (L1) — sistema de firma NUEVO
| Paso | EVM (Orloj hoy) | Kaspa L1 |
|---|---|---|
| Clave | secp256k1 privkey | **misma curva secp256k1**, pero dirección = Schnorr x-only pubkey (32 B) → `kaspa:q...` |
| Construir tx | nonce, to, data, gas | **seleccionar UTXOs** (`get_utxos_by_addresses`), outputs, cambio, calcular **mass** y fee |
| Hash a firmar | keccak(RLP) | **sighash Blake2b con clave**, por **input** (commit a script_public_key y amount de cada UTXO), SigHashType `All` por defecto |
| Firma | ECDSA (r,s,v) | **Schnorr BIP-340-style 64 B** + 1 byte sighash type → `signature_script` = `OP_DATA_65 <sig‖type>` |
| Envío | `eth_sendRawTransaction` | wRPC `submit_transaction` al nodo kaspad |
| Contratos | ABI → calldata | **covenants SilverScript**: la "llamada" = gastar un UTXO del covenant con un `signature_script` que cumpla el script; el JSON de `silverc` describe constructor/entrypoints |

Nota: la misma privkey secp256k1 puede controlar una cuenta EVM (ECDSA) y una dirección Kaspa (Schnorr) → Orloj puede derivar ambas de un mismo seed (BIP-44 coin type de Kaspa: 111111 [3P, verificar en `kaspa-bip32`/wallet-core]).

---

## 4. Librerías (prioridad Rust)

### 4.1 Rust oficiales — rusty-kaspa (publicadas en **crates.io**) **[VERIFICADO versiones vía crates.io API 2026-11-28]**
| Crate | Versión | Para qué |
|---|---|---|
| `kaspa-wrpc-client` | 2.1.0 | `KaspaRpcClient` — cliente WebSocket wRPC (Borsh/JSON) a kaspad / nodos públicos (resolver) |
| `kaspa-rpc-core` | 2.1.0 | Tipos y trait `RpcApi` (`get_utxos_by_addresses`, `submit_transaction`, `get_balance_by_address`, …) |
| `kaspa-wallet-core` | 2.1.0 | Wallet SDK: `tx::Generator` (selección UTXO + mass + fees + cambio) → `PendingTransaction` (`sign`, `submit`). Módulos `wallet/core/src/tx/{generator,fees,mass,payment}` |
| `kaspa-consensus-core` | 2.1.0 | `Transaction`, `sign` (Schnorr), sighash (`hashing::sighash`), `SigHashType` |
| `kaspa-txscript` | 2.2.0 | Script engine, `pay_to_address_script`, `pay_to_script_hash_*`, opcodes covenants |
| `kaspa-addresses` | 2.1.0 | `Address` (parse/encode `kaspa:`/`kaspatest:`, versiones) |
| `kaspa-bip32` | 2.1.0 | BIP32/BIP39 |
| `kaspa-wallet-keys` | 2.1.0 | Gestión de claves secp256k1 |
| `kaspa-hashes` | 2.1.1 | Blake2b con domain separation |

- MSRV ~1.91 [3P crates.io]. Las crates arrastran muchas dependencias (workspace grande); compilación pesada → hacer `cargo build` temprano mañana.
- Ejemplos: `rusty-kaspa/rpc/wrpc/examples/{simple_client,subscriber,vcc_v2}`; el wallet CLI (`kaspa-wallet`) y `wallet/core` son la mejor referencia de build+sign+submit. **No se verificó un ejemplo Rust completo de envío** → el agente debe leer `wallet/core/src/tx/generator/{generator.rs,pending.rs,signer.rs}` antes de codear.
- Repo: `https://github.com/kaspanet/rusty-kaspa` (Mainnet Toccata = v2.x).

### 4.2 Covenants
- **SilverScript**: `https://github.com/kaspanet/silverscript` — lenguaje inspirado en CashScript, compilador `silverc` → `contract.json` (constructor args en "portable ABI JSON", crate `silverscript-abi`), debugger, grammar tree-sitter, docs `TUTORIAL.md`, `DECL.md`, "Fungible Token book". Usa crates rusty-kaspa 2.1.0. Live en mainnet ~sep 2026 [3P]. **No hay registry de "covenants verificados"** equivalente a Etherscan/Blockscout → oportunidad de hackathon: "Orloj para covenants".

### 4.3 EVM (para Igra/Kasplex) — lo que Orloj ya usa
- Rust: `alloy` (o `ethers-rs`, deprecado). Nada específico de Kaspa necesario.
- JS: viem / ethers.

### 4.4 Otras (de memoria/terceros, no verificadas en vivo salvo el Python SDK)
- **Python SDK oficial**: `kaspa` (`https://kaspanet.github.io/kaspa-python-sdk/`) — buena doc conceptual de signing/mass/addresses.
- **WASM/TS SDK** oficial (rusty-kaspa `wasm/`) — npm `kaspa-wasm`.
- `RunOnFlux/kaspa-core` (TS puro): multisig P2SH, BIP340, mass KIP-9, REST+wRPC, **grinding de txid `97b1` para entradas Igra**.
- REST API pública: `api.kaspa.org` (balances, UTXOs, txs) — atajo para leer sin nodo.
- KRC-20: `@kasplex/kiwi`, `Kascow/kasplex-api`, indexer API `api.kasplex.org/v1/krc20/...`.

---

## 5. Plan sugerido para el agente (mañana)

1. **(30 min)** Añadir chains Igra (38833/38836) y Kasplex (202555/167012) a la config de Orloj; ABI fetcher apuntando a `explorer.igralabs.com/api` y `api-explorer.kasplex.org/api`.
2. **(1 h)** Gas override legacy + gasPrice fijo por chain; receipt polling con timeout; chequeo de balance.
3. **(30 min)** Probar end-to-end en **Igra Galleon testnet** (faucet) con un contrato verificado: `GET /api/v2/smart-contracts` → elegir uno → generar MCP → llamada `view` + tx de escritura.
4. **(bonus, 3-4 h)** MCP tools nativas Kaspa L1 en Rust (`kaspa-wrpc-client` + `kaspa-wallet-core`): `kaspa_get_balance`, `kaspa_send` (Generator→PendingTransaction.sign→submit), `bridge_kas_to_ikas` (payload `0x92` + grinding `97b1`).
5. **(stretch)** Ingerir `contract.json` de SilverScript → tools MCP por entrypoint de covenant.

## 6. Incertidumbres abiertas (verificar antes de depender)
- Si `evmrpc.kasplex.org` mina de verdad una tx enviada por `eth_sendRawTransaction` (solo verificado que el método decodifica).
- Quién paga el fee L1 en Igra cuando se usa el RPC público (implícito: el operador).
- API exacta de `kaspa-wallet-core` 2.1 para Generator/PendingTransaction (no leída en código).
- Formato exacto del JSON de `silverc` (¿entrypoints con tipos?) — solo documentado el encoding de constructor args.
- Fechas de terceros (KCC-20 final 2026-10-21, SilverScript live sep 2026) vienen de kaspaexplained.com (no oficial).

## 7. Fuentes
- Kaspa docs: https://docs.kaspa.org/ · KIPs: https://github.com/kaspanet/kips (KIP-10, KIP-14, KIP-17)
- Toccata release: https://github.com/kaspanet/rusty-kaspa/releases/tag/v2.0.0 · status: https://kaspaexplained.com/toccata-status · https://kaspa.org/lore
- SilverScript: https://github.com/kaspanet/silverscript
- Igra docs: https://igra-labs.gitbook.io/igralabs-docs · RPC provider: https://github.com/IgraLabs/igra-rpc-provider · https://chainlist.org/chain/38833
- Kasplex L2 docs: https://docs-kasplex.gitbook.io/l2-network · https://chainlist.org/chain/202555 · KRC-20: https://wiki.kaspa.org/en/Kasplex_KRC_20
- Signing/addresses/mass: https://kaspanet.github.io/kaspa-python-sdk/dev/learn/transactions/signing/ · https://docs.rs/crate/kaspa-consensus-core/latest/source/src/sign.rs
- Crates: https://crates.io/crates/kaspa-wallet-core · https://kaspa.aspectron.org/documentation.html
- Blockscout getabi: https://docs.blockscout.com/api-reference/contract/get-contract-abi-for-verified-contract
- vProgs: https://medium.com/@michaelsuttonil/kaspa-covenants-toccata-hard-fork-outlook-a4d81a40900c
- Flux kaspa-core (Igra grinding): https://github.com/RunOnFlux/kaspa-core
