{self}: {
  config,
  lib,
  pkgs,
  ...
}: let
  inherit (lib) mkEnableOption mkIf mkOption types;
  packageSet = self.packages.${pkgs.system};
  serviceOptions = name: defaultPackage: binary: defaultCommand: {config, ...}: {
    options = {
      enable = mkEnableOption "the Subbit ${name} service";
      package = mkOption {
        type = types.package;
        default = defaultPackage;
        description = "Package providing ${binary}.";
      };
      configFile = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "Path to an external TOML config file. Keep secret files outside the Nix store.";
      };
      command = mkOption {
        type = types.listOf types.str;
        default = [defaultCommand];
        description = "Service subcommand arguments; may be overridden by downstream packages.";
      };
      environment = mkOption {
        type = types.attrsOf types.str;
        default = {};
        description = "Additional environment overrides for the service.";
      };
      extraConfigFiles = mkOption {
        type = types.listOf types.str;
        default = [];
        description = "Additional TOML config overlays, passed after configFile.";
      };
      stateDirectory = mkOption {
        type = types.str;
        default = "subbit-${name}";
        description = "StateDirectory name created and owned by this service.";
      };
      workingDirectory = mkOption {
        type = types.str;
        description = "Working directory; defaults to the service state directory.";
      };
      user = mkOption {
        type = types.str;
        default = "subbit-${name}";
        description = "Dedicated system user.";
      };
    };
    config.workingDirectory = lib.mkDefault "/var/lib/${config.stateDirectory}";
  };
  serviceConfig = name: binary: cfg:
    mkIf cfg.enable {
      assertions = [
        {
          assertion = cfg.configFile != null;
          message = "services.subbit.${name}.configFile must point to an externally managed TOML file.";
        }
      ];
      users.groups.${cfg.user} = {};
      users.users.${cfg.user} = {
        isSystemUser = true;
        group = cfg.user;
      };
      systemd.services."subbit-${name}" = {
        description = "Subbit ${name} service";
        wantedBy = ["multi-user.target"];
        after = ["network-online.target"];
        wants = ["network-online.target"];
        serviceConfig = {
          Type = "simple";
          User = cfg.user;
          Group = cfg.user;
          StateDirectory = cfg.stateDirectory;
          StateDirectoryMode = "0700";
          WorkingDirectory = cfg.workingDirectory;
          ExecStart = lib.escapeShellArgs (
            ["${cfg.package}/bin/${binary}" "--config" cfg.configFile]
            ++ lib.concatMap (file: ["--config" file]) cfg.extraConfigFiles
            ++ cfg.command
          );
          Restart = "on-failure";
          RestartSec = "5s";
          NoNewPrivileges = true;
          PrivateTmp = true;
          ProtectSystem = "strict";
          ProtectHome = true;
          ReadWritePaths = ["/var/lib/${cfg.stateDirectory}"];
        };
        environment = cfg.environment;
      };
    };
in {
  options.services.subbit = {
    index = mkOption {
      default = {};
      description = "Chain indexer service.";
      type = types.submodule (serviceOptions "index" packageSet.subbit-index "subbit-index" "run");
    };
    gate = mkOption {
      default = {};
      description = "Provider gate service.";
      type = types.submodule (serviceOptions "gate" packageSet.subbit-gate "subbit-gate" "serve");
    };
    claim = mkOption {
      default = {};
      description = "L1 claim and settlement service.";
      type = types.submodule (serviceOptions "claim" packageSet.subbit-claim "subbit-claim" "run");
    };
  };

  config = lib.mkMerge [
    (serviceConfig "index" "subbit-index" config.services.subbit.index)
    (serviceConfig "gate" "subbit-gate" config.services.subbit.gate)
    (serviceConfig "claim" "subbit-claim" config.services.subbit.claim)
  ];
}
