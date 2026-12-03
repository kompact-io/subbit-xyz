{
  config,
  lib,
  ...
}: let
  inherit (lib) mkEnableOption mkIf mkOption types;
  cfg = config.services.subbit.colocated;
in {
  options.services.subbit.colocated = {
    enable = mkEnableOption "a colocated Subbit provider";
    configDirectory = mkOption {
      type = types.str;
      default = "/etc/subbit/preprod";
      description = "Directory containing index.toml, gate.toml, and claim.toml.";
    };
    overlayDirectory = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "Optional directory with matching scenario TOML overlays.";
    };
    indexListen = mkOption {
      type = types.str;
      default = "127.0.0.1:7823";
      description = "Indexer API listener; set to a reachable interface only when intended.";
    };
    gateListen = mkOption {
      type = types.str;
      default = "127.0.0.1:7822";
      description = "Gate API listener; may be bound publicly or kept behind a proxy.";
    };
    indexUrl = mkOption {
      type = types.str;
      default = "http://127.0.0.1:7823";
      description = "Internal URL used by gate to reach index.";
    };
    gateUrl = mkOption {
      type = types.str;
      default = "http://127.0.0.1:7822";
      description = "Internal URL used by claim to reach gate.";
    };
    gateDatabase = mkOption {
      type = types.str;
      default = "/var/lib/subbit-gate/gate.redb";
      description = "Persistent gate database path.";
    };
    indexTelemetryListen = mkOption {
      type = types.str;
      default = "127.0.0.1:9823";
      description = "Indexer telemetry listener.";
    };
    gateTelemetryListen = mkOption {
      type = types.str;
      default = "127.0.0.1:9822";
      description = "Gate telemetry listener.";
    };
    claimTelemetryListen = mkOption {
      type = types.str;
      default = "127.0.0.1:9824";
      description = "Claim telemetry listener.";
    };
  };

  config = mkIf cfg.enable {
    services.subbit = {
      index = {
        enable = true;
        configFile = "${cfg.configDirectory}/index.toml";
        extraConfigFiles = lib.optional (cfg.overlayDirectory != null) "${cfg.overlayDirectory}/index.toml";
        environment = {
          SUBBIT_INDEX_LISTEN = cfg.indexListen;
          SUBBIT_INDEX_TELEMETRY__LISTEN = cfg.indexTelemetryListen;
        };
      };
      gate = {
        enable = true;
        configFile = "${cfg.configDirectory}/gate.toml";
        extraConfigFiles = lib.optional (cfg.overlayDirectory != null) "${cfg.overlayDirectory}/gate.toml";
        environment = {
          SUBBIT_GATE_LISTEN = cfg.gateListen;
          SUBBIT_GATE_METRICS__LISTEN = cfg.gateTelemetryListen;
          SUBBIT_GATE_INDEX__URL = cfg.indexUrl;
          SUBBIT_GATE_DB__DB_PATH = cfg.gateDatabase;
        };
      };
      claim = {
        enable = true;
        configFile = "${cfg.configDirectory}/claim.toml";
        extraConfigFiles = lib.optional (cfg.overlayDirectory != null) "${cfg.overlayDirectory}/claim.toml";
        environment = {
          SUBBIT_CLAIM_TELEMETRY__LISTEN = cfg.claimTelemetryListen;
          SUBBIT_CLAIM_SERVER_ENDPOINT = "${cfg.gateUrl}/v1/a/channels";
        };
      };
    };

    systemd.services.subbit-gate.after = ["subbit-index.service"];
    systemd.services.subbit-gate.wants = ["subbit-index.service"];
    systemd.services.subbit-claim.after = ["subbit-gate.service"];
    systemd.services.subbit-claim.wants = ["subbit-gate.service"];
  };
}
