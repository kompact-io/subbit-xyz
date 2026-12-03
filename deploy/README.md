# Nix deployment

The flake provides reusable NixOS modules and build outputs. They do not
configure DNS, TLS, a reverse proxy, or firewall rules: the host decides which
listeners are public, private, or proxied.

## Provider services

Import `nixosModules.provider-services` to enable any subset of index, gate,
and claim independently. Each service takes an external TOML config file,
optional config overlays, environment overrides, a package, and an independent
working/state directory. Services run as dedicated system users under systemd.
The module does not open firewall ports or publish telemetry.

Example host configuration:

```nix
{
  imports = [ subbit.nixosModules.provider-services ];

  services.subbit.index = {
    enable = true;
    configFile = "/etc/subbit/preprod/index.toml";
    environment.SUBBIT_INDEX_TELEMETRY__LISTEN = "127.0.0.1:9823";
  };
}
```

Repeat for `services.subbit.gate` and `services.subbit.claim`. Use
`extraConfigFiles` for additional TOML layers. Environment values follow each
binary's existing prefix (`SUBBIT_INDEX_`, `SUBBIT_GATE_`, or
`SUBBIT_CLAIM_`) and take precedence over files.

Config TOML and referenced secret files must be installed outside the Nix
store, readable by the corresponding service user, and kept together according
to the paths in those configs. The service's `StateDirectory` is created by
systemd; point database paths in config/environment into that directory when
appropriate. Secret provisioning and backups remain host responsibilities.

## Colocated provider profile

For a single-machine provider, import `nixosModules.colocated-provider`.
This also imports the independent service module, enables all three services,
sets loopback service/telemetry listeners, and wires gate to index and claim to
gate. It expects these external files:

```text
/etc/subbit/preprod/index.toml
/etc/subbit/preprod/gate.toml
/etc/subbit/preprod/claim.toml
```

Override `services.subbit.colocated.configDirectory` to use another location.
To layer a second TOML set (for example, scenario tuning), set
`services.subbit.colocated.overlayDirectory`; matching service files are
passed as later config layers. The repository's `stack/preprod/` and
`stack/scenarios/<scenario>/` files are examples of these base/overlay layers.
The network/config contents and secrets are still operator-managed; this
profile supplies the colocation wiring, not a baked-in preprod identity or
chain configuration. Import `provider-services` instead when services need
different hosts or exposure policies.

## Echo test service

Import `nixosModules.echo`. The upstream echo server is loopback-bound by
default; enable the proxy separately and provide its external config file.
That config chooses the proxy listener and its upstream/gate addresses. The
proxy binary embeds the browser demo assets. The module does not publish ports
or choose a DNS name.

The mobile-friendly browser demo uses the current origin by default and keeps
the manually entered test key in memory only. It is a test client, not a
wallet integration.

## Static console app

`packages.subbit-app` is the complete Vite/PWA static output, including
the WASM console engine. Serve its output directory with the host's static web
server (for example, as the document root of an operator-configured Nginx
virtual host). TLS and hostnames are host configuration; no domain is embedded
in this flake.

For a minimal static service, import `nixosModules.console-web` and set
`services.subbit.consoleWeb.enable = true`. It serves the flake's app package
on loopback by default, ready for an operator-configured reverse proxy. The
package, bind address, and port can all be overridden.

## Single-host composition

The modules can be composed without declaring any hostnames:

```nix
{
  imports = [
    subbit.nixosModules.colocated-provider
    subbit.nixosModules.console-web
    subbit.nixosModules.echo
  ];

  services.subbit.colocated.enable = true;
  services.subbit.consoleWeb.enable = true;
  services.subbit.echo = {
    server.enable = true;
    proxy = {
      enable = true;
      configFile = "/etc/subbit/echo/proxy.toml";
    };
  };
}
```

The host's reverse proxy can then route selected names or paths to the
loopback listeners. It can expose the gate directly or proxy selected API
routes, while leaving index, telemetry, and claim private. The individual
module options remain available to bind a service elsewhere or on another
machine.
