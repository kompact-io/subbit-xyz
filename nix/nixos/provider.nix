# The provider's services, run from external configs, with wiring as env from `host` and
# `ports` (docs/design/deploy.md).
{self}: {
  config,
  lib,
  pkgs,
  ...
}: let
  inherit (lib) mkEnableOption mkIf mkOption types;
  packages = self.packages.${pkgs.stdenv.hostPlatform.system};
  cfg = config.services.subbit.provider;
  inherit (config.services.subbit) host ports;
  addr = port: "${host}:${toString port}";

  services = {
    index = {
      description = "chain indexer";
      subcommand = "run";
      env = {
        SUBBIT_INDEX_LISTEN = addr ports.index;
        SUBBIT_INDEX_TELEMETRY__LISTEN = addr ports.index-telemetry;
      };
      after = null;
    };
    gate = {
      description = "provider gate";
      subcommand = "serve";
      env = {
        SUBBIT_GATE_LISTEN = addr ports.gate;
        SUBBIT_GATE_METRICS__LISTEN = addr ports.gate-metrics;
        SUBBIT_GATE_INDEX__URL = "http://${addr ports.index}";
        SUBBIT_GATE_DB__DB_PATH = "/var/lib/subbit-gate/gate.redb";
      };
      after = "index";
    };
    claim = {
      description = "L1 claim and settlement";
      subcommand = "run";
      env = {
        SUBBIT_CLAIM_SERVER_ENDPOINT = "http://${addr ports.gate}/v1/a/channels";
        SUBBIT_CLAIM_TELEMETRY__LISTEN = addr ports.claim-telemetry;
      };
      after = "gate";
    };
  };

  # One user for the three: they share one config dir and its secrets (docs/design/deploy.md).
  user = "subbit";
  unit = name: svc: let
    state = "/var/lib/subbit-${name}";
    dep = lib.optional (svc.after != null && cfg.${svc.after}.enable) "subbit-${svc.after}.service";
  in
    mkIf cfg.${name}.enable {
      systemd.services."subbit-${name}" = {
        description = "Subbit ${svc.description}";
        wantedBy = ["multi-user.target"];
        after = ["network-online.target"] ++ dep;
        wants = ["network-online.target"] ++ dep;
        environment = svc.env // cfg.${name}.environment;
        serviceConfig = {
          Type = "simple";
          User = user;
          Group = user;
          StateDirectory = "subbit-${name}";
          StateDirectoryMode = "0700";
          WorkingDirectory = state;
          ExecStart = lib.escapeShellArgs [
            "${cfg.${name}.package}/bin/subbit-${name}"
            "--config"
            "${cfg.configDirectory}/${name}.toml"
            "--config"
            "${cfg.overlayDirectory}/${name}.toml"
            svc.subcommand
          ];
          Restart = "on-failure";
          RestartSec = "5s";
          NoNewPrivileges = true;
          PrivateTmp = true;
          ProtectSystem = "strict";
          ProtectHome = true;
          ReadWritePaths = [state];
        };
      };
    };
in {
  imports = [./wiring.nix];

  options.services.subbit.provider =
    {
      enable = mkEnableOption "the Subbit provider services";
      configDirectory = mkOption {
        type = types.str;
        default = "/etc/subbit/provider";
        description = "Directory of the base `{index,gate,claim}.toml`, written by `subbit-gate-setup`.";
      };
      overlayDirectory = mkOption {
        type = types.str;
        default = "${cfg.configDirectory}/overlay";
        defaultText = lib.literalExpression ''"''${configDirectory}/overlay"'';
        description = "Directory of scenario overlays, same names; a missing file is an empty layer.";
      };
    }
    // lib.mapAttrs (name: svc: {
      enable = mkOption {
        type = types.bool;
        default = true;
        description = "Whether to run subbit-${name}, when the provider is enabled.";
      };
      package = mkOption {
        type = types.package;
        default = packages."subbit-${name}";
        defaultText = lib.literalExpression "self.packages.\${system}.subbit-${name}";
        description = "Package providing subbit-${name}.";
      };
      environment = mkOption {
        type = types.attrsOf types.str;
        default = {};
        description = "Extra environment, over the wiring.";
      };
    })
    services;

  config = mkIf cfg.enable (lib.mkMerge (
    [
      {
        users.groups.${user} = {};
        users.users.${user} = {
          isSystemUser = true;
          group = user;
          description = "Subbit provider services";
        };
      }
    ]
    ++ lib.mapAttrsToList unit services
  ));
}
