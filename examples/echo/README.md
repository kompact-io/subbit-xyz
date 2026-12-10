# Try Subbit with Echo

Echo sends your payload back to you. In a paid setup, the Echo proxy asks
Subbit Gate to authorize the request before forwarding it to the Echo server.

## Run the local demo

On a private devnet, with no external wallet or faucet ([stack](../../stack/README.md#devnet)
has the one-off tool setup):

```sh
# from repo root
STACK_NETWORK=devnet STACK_APPS=echo stack/bin/run.sh
```

1. Open the [Subbit console](http://127.0.0.1:6433/): Settings → Data → **Load test store**.
2. Open a channel to `echo`; once it is final, **Copy stamp setup**.
3. Paste it into [Echo](http://127.0.0.1:6432/), connect, and send a request.

The stack's on-demand `smoke` job (`F7`) does the same from the CLI and waits for Claim's
`Sub` ([stack](../../stack/README.md#echo)).

## Test paid requests without a blockchain

The integration tests run the real Gate, Echo server, proxy, and CLI client
against a fake chain index, over both dialects (vanilla, x402) and the flat,
byte-based, and custom pricing models:

```sh
cargo build -p subbit-gate -p subbit-examples-echo-server \
  -p subbit-examples-echo-proxy -p subbit-examples-echo-client
cargo test -p subbit-examples-echo-tests
```

## Browser client and provider integration

The page uses `subbit-stamp` WASM (vanilla dialect) with controls for `/echo/flat`,
`/echo/bytes`, and `/echo/custom`. The stamp setup holds the channel's IOU signing key:
paste it only into a client you trust. The page keeps it in memory only.

See the [Gate integration design](../../docs/design/gate.md#integration-shapes)
for how the proxy fits together and how to call Gate directly from an app.

![Echo request sequence](./sequence.png)
