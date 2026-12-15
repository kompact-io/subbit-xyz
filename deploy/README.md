# Deploy

How config is owned, checked and run is in
[`docs/design/deploy.md`](../docs/design/deploy.md). This is the how-to.

## Config

Write a provider's configs and keys, then check them:

```sh
subbit-gate-setup setup deploy/adhoc     # a walkthrough; --defaults to script it
subbit-gate-setup check deploy/adhoc --overlay examples/canary/scenarios/smoke
```

Fund the claim wallet it prints with a plain utxo of at least 4 ₳, for collateral.
Listeners and URLs are not in these files: they come from `nix/ports.nix`, as env.

## Ad-hoc deployment

To a test host with Nix, systemd and sudo, built on the same architecture. Put
`SUBBIT_HOST=<ssh host>` in `.env` (or pass `host=<ssh host>` to any recipe). Two jobs:

```sh
just push DIR [OVERLAY]   # files: DIR's checked configs + the secrets they reference
just up [UNIT...]         # services: install units and app, restart (default all)
just status               # what is deployed (rev, ports), and the units' states
just down                 # stop and remove units and app
```

First time: `push`, then `up`. After a config change, `push` (it restarts what runs);
after a code change, `up`. Units: `index gate claim echo-server echo-proxy`; starting one
starts what it needs. `just up app` updates only the app (every `up` relinks it).

- `push` runs `check`, creates the `subbit` user, and rsyncs to `/etc/subbit/provider/`
  (owned by `subbit`, `0600`). Local wins. The overlay goes to `overlay/`, or is removed.
  Then the deployed bundle's `bin/check` reads them with the deployed gate; only if it
  accepts them does anything restart, so a config the running code cannot read fails the
  push, not the service.
- `up` builds `.#adhoc-deploy` (the modules' units, `sysusers.d`, the app,
  `bin/{activate,deactivate,check}`), copies it, and runs `activate`.
- Units live in `/run/systemd/system`: gone on reboot, `up` again. `down` leaves the user,
  configs, secrets and state (`/var/lib/subbit-*`).

Logs, on the host: `journalctl -u subbit-gate`.

The app is at `/var/www/subbit-xyz/app`. Routing public names to the loopback ports is the
host's reverse proxy; for example, with Caddy: the app as a static root, `echo-proxy`
(6432) for the Echo demo, and the gate's terms (7822, `/.well-known/subbit`, `/v1/terms`)
where clients need them. Never route the gate's `/v1/a/*`, the index, or any telemetry
port.

## NixOS

The same units, permanently: import the modules in the host's config.

```nix
{
  imports = [subbit.nixosModules.provider subbit.nixosModules.echo];
  services.subbit.provider.enable = true;   # configDirectory: /etc/subbit/provider
  services.subbit.echo = {
    server.enable = true;
    proxy.enable = true;
  };
}
```

`services.subbit.{host,ports}` move every listener; `services.subbit.provider.<svc>.enable`
drops a service. Configs and secrets are the host's to provision, owned by `subbit`.
