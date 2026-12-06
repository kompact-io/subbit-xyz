# Echo + Subbit

Here is a sequence diagram of the components.

![sequence](./sequence.png)

Both wire dialects and all three cost models are demonstrated end to
end in `examples/echo/tests` (`cargo test -p subbit-examples-echo-tests`).

## Browser demo

`examples/echo/www/index.html` is embedded in `echo-proxy` and provides a
mobile-friendly browser client for `/echo/flat`, `/echo/bytes`, `/echo/custom`, and
the proxy's terms relay. It drives the vanilla dialect using `subbit-stamp`
WASM. Open a channel to the provider in a Subbit console, then paste the channel
page's "Copy stamp setup" line into the page. The setup is held in page memory
only and is not persisted.

Run the colocated local demo and open the proxy's address (the browser UI and
API share an origin, just as they should in a hosted test deployment):

```
nix run .#echo-stack
```
