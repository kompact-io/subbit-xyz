# Try Subbit with Echo

Echo sends your payload back to you. In a paid setup, the Echo proxy asks
Subbit Gate to authorize the request before forwarding it to the Echo server.

## Run the local demo

Echo starts a private Amaru devnet (network magic 42), Floe, and Subbit Index,
Gate, and Claim. A startup transaction funds Claim's wallet with four 25 ADA
outputs, sends 100 ADA to the seeded consumer, and publishes the validator
reference script. All funds are on the private chain; no external wallet or
faucet is required.

Before using either launcher, prepare Amaru, the seed tool, and Floe once
from the repository root. The [devnet runbook](../../stack/devnet/README.md)
lists the build dependencies; the preparation scripts target Linux x86-64.

```sh
bash stack/devnet/prepare.sh
bash stack/devnet/prepare-floe.sh
```

With Nix installed, run from the repository root:

```sh
nix run .#echo-stack
```

If Nix reports that `nix-command` or `flakes` is disabled, enable both for
this invocation without changing your Nix configuration:

```sh
nix --extra-experimental-features 'nix-command flakes' run .#echo-stack
```

On a machine without a terminal, append `-- -t=false` to the Nix command.

Without Nix, install Rust via rustup (the checkout pins the toolchain), Git,
`wasm-pack`, `clang`, Node.js 24 with npm, Process Compose, curl, jq, tar, zstd,
and native build tools (C/C++ compiler, CMake, pkg-config, Perl, and OpenSSL
development headers). Then run:

```sh
bash examples/echo/run.sh
```

The script builds the browser bundles and native binaries, then starts the
stack. Use `-t=false` to run without the Process Compose UI.

Open [Echo](http://127.0.0.1:6432/) and use **Fetch terms** to see the prices.
The [Subbit console](http://127.0.0.1:6433/) is served alongside it.
Or check that the proxy returns the private-network terms and the published
reference script from a second terminal:

```sh
curl -fsS http://127.0.0.1:6432/v1/terms
```

Floe serves gRPC on `127.0.0.1:18422`, HTTP on `127.0.0.1:18423`, and
health on [127.0.0.1:18424/health](http://127.0.0.1:18424/health). Stop Process
Compose when finished; don't run the standalone devnet at the same time,
since it uses the same ports. By default, each launch creates a fresh chain
and provider under the printed `tmp/echo-stack-*` directory, which is retained
for inspection.

## Run the on-chain smoke test

The `smoke` job is off by default and runs only on demand: select it in the
Process Compose UI and press `F7`. It opens a funded channel, sends a paid
`/echo/flat` request, and waits for Claim's 1 ADA `Sub` transaction to appear
in Floe and Index. The stack keeps running afterwards, with the channel still
open, so you can inspect it or run the test again. This does not test channel
closure or final settlement.

## Test paid requests without a blockchain

The integration tests run the real Gate, Echo server, proxy, and CLI client,
with a fake chain index supplying a funded channel. They exercise both the
native Subbit and x402 request formats and the flat, byte-based, and custom
pricing models. No wallet, faucet, or running `echo-stack` is needed.

From the repository root, build the binaries before running the tests:

```sh
cargo build -p subbit-gate -p subbit-examples-echo-server \
  -p subbit-examples-echo-proxy -p subbit-examples-echo-client
cargo test -p subbit-examples-echo-tests
```

## Run only the devnet or use Preprod

- **Private devnet:** The [devnet runbook](../../stack/devnet/README.md) covers
  starting Amaru and Floe without the Echo stack.
- **Cardano preprod:** The [provider test stack](../../stack/README.md) exercises
  the channel lifecycle with Canary and a funded test wallet. It does not run
  the Echo browser demo.

## Browser client and provider integration

The page uses `subbit-stamp` WASM for the vanilla dialect and has controls for
`/echo/flat`, `/echo/bytes`, and `/echo/custom`. It is designed to take the
channel's **Copy stamp setup** value from the [browser console](../../packages/console/README.md)
when connected to a configured provider. This value includes an IOU signing
key; paste it only into a client you trust. The page keeps it in memory only.
There is no verified checkout-to-paid-request browser walkthrough yet.

See the [Gate integration design](../../docs/design/gate.md#integration-shapes)
for how the proxy fits together and how to call Gate directly from an app.

![Echo request sequence](./sequence.png)
