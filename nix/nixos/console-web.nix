{self}: {
  config,
  lib,
  pkgs,
  ...
}: let
  inherit (lib) mkEnableOption mkIf mkOption types;
  cfg = config.services.subbit.consoleWeb;
in {
  options.services.subbit.consoleWeb = {
    enable = mkEnableOption "the static Subbit console web app";
    package = mkOption {
      type = types.package;
      default = self.packages.${pkgs.system}.subbit-app;
      description = "Static web package to serve.";
    };
    address = mkOption {
      type = types.str;
      default = "127.0.0.1";
      description = "Address to bind; loopback is suitable behind a reverse proxy.";
    };
    port = mkOption {
      type = types.port;
      default = 8080;
      description = "HTTP listener port.";
    };
  };

  config = mkIf cfg.enable {
    systemd.services.subbit-console-web = {
      description = "Subbit console static web app";
      wantedBy = ["multi-user.target"];
      after = ["network-online.target"];
      wants = ["network-online.target"];
      serviceConfig = {
        Type = "simple";
        DynamicUser = true;
        ExecStart = "${pkgs.darkhttpd}/bin/darkhttpd ${cfg.package} --addr ${cfg.address} --port ${toString cfg.port} --mimetypes ${pkgs.mailcap}/etc/mime.types --hide-dotfiles --no-listing --no-server-id --header 'X-Content-Type-Options: nosniff'";
        Restart = "on-failure";
        RestartSec = "5s";
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
      };
    };
  };
}
