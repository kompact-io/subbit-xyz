# DDD example

Run DDD with the shared Subbit provider on the private devnet. The stack starts
the DDD server, proxy, console, and the DDD-specific paid-write smoke test.

```sh
STACK_NETWORK=devnet STACK_APPS=ddd nix run ./examples#stack-ddd
```

Combine it with another example on the same provider stack:

```sh
STACK_NETWORK=devnet STACK_APPS=ddd,echo nix run ./examples#stack-ddd
```

The `stack-ddd` package supplies the pinned DDD server, app, and WASM artifacts.
The ordinary `stack` package intentionally omits these optional DDD build
dependencies.

Without Nix, build/install DDD's server, app, and wasm-bindgen web output, then
put `ddd-server` on `PATH` and set `STACK_DDD_APP` and `STACK_DDD_WASM` to their
output directories. Build Subbit's stamp web package or set `STACK_STAMP_PKG`,
then run:

```sh
STACK_NETWORK=devnet STACK_APPS=ddd,echo nix run ./examples#stack-ddd
```

The DDD smoke process is part of the example fragment and runs automatically.
It opens a channel on the local devnet and pays for a DDD write; do not run it
at the same time as the browser flow using that consumer wallet.
