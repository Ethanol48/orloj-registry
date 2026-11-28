# kaspa-kcc20

Launches and mints a KCC-20 token (the `KCC20PublicMint` app from
[kcc20-reference](https://github.com/argent-lang/kcc20-reference), vendored in `contracts/`)
on Kaspa testnet-10. It pays from an Orloj agent's 1Claw vault key: the same key that
signs EVM transactions also controls a `kaspatest:` Schnorr address.

```bash
# needs the registry's .env (DATABASE_URL, ONECLAW_*); override with ORLOJ_ENV=path
export KASPA_AGENT_ID=<agent id with a 1Claw vault>
cargo run --release -- address                 # address + balance (fund it at faucet-testnet.kaspanet.io)
cargo run --release -- launch --supply 1000000 --lot 1000 [--dry-run]
cargo run --release -- mint [--amount 1000] [--dry-run]
```

`launch` compiles `contracts/public_mint.ag` into `build/public-mint/artifact.json`, creates the
PublicMint and TokenSeed covenants (1 KAS each), and writes `build/launch.json`. `mint` spends
the live minter and gives the agent a KCC20 token cell.

Expose it to agents through Orloj (the registry generates one MCP tool per covenant entry):

```bash
curl -s $REGISTRY/register-kaspa-app -H 'content-type: application/json' \
  -d "{\"artifact\": $(cat build/public-mint/artifact.json)}"
# optional: publish the artifact on kascov so its explorer names the covenants (body shape not verified yet)
curl -s https://kascov.io/data/testnet-10/artifacts -H 'content-type: application/json' \
  --data-binary @build/public-mint/artifact.json
```

Or upload the same `artifact.json` from the app: `/register` → "Kaspa covenant app".

`cargo test` runs an offline launch → mint through Argent's script engine. That covers the
covenant scripts and our Schnorr funding signatures.
