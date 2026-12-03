{self}: {
  config,
  lib,
  pkgs,
  ...
}: let
  inherit (lib) mkEnableOption mkIf mkOption types;
  packages = self.packages.${pkgs.system};
  cfg = config.services.subbit.echo;
in {
  options.services.subbit.echo = {
    server.enable = mkEnableOption "the Echo upstream test service";
    server.package = mkOption {
      type = types.package;
      default = packages.subbit-examples-echo-server;
      description = "Package providing the Echo server.";
    };
    server.address = mkOption {
      type = types.str;
      default = "127.0.0.1";
      description = "Address for the unmetered Echo upstream.";
    };
    server.port = mkOption {
      type = types.port;
      default = 3246;
      description = "Port for the unmetered Echo upstream.";
    };

    proxy.enable = mkEnableOption "the Echo Subbit proxy and embedded browser demo";
    proxy.package = mkOption {
      type = types.package;
      default = packages.subbit-examples-echo-proxy;
      description = "Package providing echo-proxy.";
    };
    proxy.configFile = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "External proxy TOML config, including listen, upstream, and gate addresses.";
    };
  };

  config = {
    assertions = [
      {
        assertion = !cfg.proxy.enable || cfg.proxy.configFile != null;
        message = "services.subbit.echo.proxy.configFile must point to an external TOML file.";
      }
    ];

    systemd.services = lib.mkMerge [
      (mkIf cfg.server.enable {
        subbit-echo-server = {
          description = "Subbit Echo upstream test service";
          wantedBy = ["multi-user.target"];
          after = ["network-online.target"];
          wants = ["network-online.target"];
          serviceConfig = {
            Type = "simple";
            DynamicUser = true;
            ExecStart = "${cfg.server.package}/bin/echo-server --addr ${cfg.server.address} --port ${toString cfg.server.port}";
            Restart = "on-failure";
            RestartSec = "5s";
            NoNewPrivileges = true;
            PrivateTmp = true;
            ProtectSystem = "strict";
            ProtectHome = true;
          };
        };
      })
      (mkIf cfg.proxy.enable {
        subbit-echo-proxy = {
          description = "Subbit Echo demo proxy";
          wantedBy = ["multi-user.target"];
          after = ["network-online.target"] ++ lib.optional cfg.server.enable "subbit-echo-server.service";
          wants = ["network-online.target"] ++ lib.optional cfg.server.enable "subbit-echo-server.service";
          serviceConfig = {
            Type = "simple";
            DynamicUser = true;
            ExecStart = "${cfg.proxy.package}/bin/echo-proxy --config ${cfg.proxy.configFile} run";
            Restart = "on-failure";
            RestartSec = "5s";
            NoNewPrivileges = true;
            PrivateTmp = true;
            ProtectSystem = "strict";
            ProtectHome = true;
          };
        };
      })
    ];
  };
}
