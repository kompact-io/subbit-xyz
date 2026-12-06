# The Echo demo, listening on `services.subbit.{host,ports}`; no config file.
{self}: {
  config,
  lib,
  pkgs,
  ...
}: let
  inherit (lib) mkEnableOption mkIf mkOption types;
  packages = self.packages.${pkgs.stdenv.hostPlatform.system};
  cfg = config.services.subbit.echo;
  inherit (config.services.subbit) host ports;
  addr = port: "${host}:${toString port}";
  # Stateless and secretless: nothing for a static user to own.
  serviceConfig = {
    Type = "simple";
    DynamicUser = true;
    Restart = "on-failure";
    RestartSec = "5s";
    NoNewPrivileges = true;
    PrivateTmp = true;
    ProtectSystem = "strict";
    ProtectHome = true;
  };
in {
  imports = [./wiring.nix];

  options.services.subbit.echo = {
    server.enable = mkEnableOption "the Echo upstream test service";
    server.package = mkOption {
      type = types.package;
      default = packages.subbit-examples-echo-server;
      defaultText = lib.literalExpression "self.packages.\${system}.subbit-examples-echo-server";
      description = "Package providing echo-server.";
    };
    proxy.enable = mkEnableOption "the Echo Subbit proxy and embedded browser demo";
    proxy.package = mkOption {
      type = types.package;
      default = packages.subbit-examples-echo-proxy;
      defaultText = lib.literalExpression "self.packages.\${system}.subbit-examples-echo-proxy";
      description = "Package providing echo-proxy.";
    };
  };

  config.systemd.services = lib.mkMerge [
    (mkIf cfg.server.enable {
      subbit-echo-server = {
        description = "Subbit Echo upstream test service";
        wantedBy = ["multi-user.target"];
        after = ["network-online.target"];
        wants = ["network-online.target"];
        serviceConfig =
          serviceConfig
          // {
            ExecStart = "${cfg.server.package}/bin/echo-server --addr ${host} --port ${toString ports.echo-server}";
          };
      };
    })
    (mkIf cfg.proxy.enable {
      subbit-echo-proxy = let
        dep = lib.optional cfg.server.enable "subbit-echo-server.service";
      in {
        description = "Subbit Echo demo proxy";
        wantedBy = ["multi-user.target"];
        # The gate, when on this host, only orders: the proxy runs without it.
        after = ["network-online.target"] ++ dep ++ lib.optional config.services.subbit.provider.enable "subbit-gate.service";
        wants = ["network-online.target"] ++ dep;
        environment = {
          ECHO_PROXY_LISTEN = addr ports.echo-proxy;
          ECHO_PROXY_UPSTREAM = addr ports.echo-server;
          ECHO_PROXY_SUBBIT__GATE = addr ports.gate;
        };
        serviceConfig =
          serviceConfig
          // {
            # An absent file: no layer but the env.
            ExecStart = "${cfg.proxy.package}/bin/echo-proxy --config /dev/null run";
          };
      };
    })
  ];
}
