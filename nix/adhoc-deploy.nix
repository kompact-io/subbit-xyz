# The ad-hoc deployment: the provider and Echo modules' own units, evaluated in a throwaway
# NixOS system, plus the app, for any systemd host with Nix. `bin/activate` installs them
# under /run (gone on reboot), `bin/deactivate` removes them, `bin/check` checks the host's
# configs with this bundle's gate. See deploy/README.md.
{
  lib,
  pkgs,
  nixpkgs,
  self,
}: let
  inherit (pkgs.stdenv.hostPlatform) system;
  inherit
    (nixpkgs.lib.nixosSystem {
      modules = [
        self.nixosModules.provider
        self.nixosModules.echo
        {
          nixpkgs.hostPlatform = system;
          boot.isContainer = true;
          system.stateVersion = "25.11";
          services.subbit.provider.enable = true;
          services.subbit.echo.server.enable = true;
          services.subbit.echo.proxy.enable = true;
        }
      ];
    })
    config
    ;
  inherit (config.services.subbit) host ports;
  # Start order.
  names = ["index" "gate" "claim" "echo-server" "echo-proxy"];
  units = map (n: "subbit-${n}.service") names;
  appRoot = "/var/www/subbit-xyz/app";

  ours = lib.filterAttrs (n: _: lib.hasPrefix "subbit" n);
  sysusers = lib.concatMapStrings (l: l + "\n") (
    lib.mapAttrsToList (n: _: "g ${n} -") (ours config.users.groups)
    ++ lib.mapAttrsToList (n: u: "u ${n} -:${u.group} \"${u.description}\" ${u.home} -") (ours config.users.users)
  );
  manifest = builtins.toJSON {
    rev = self.rev or self.dirtyRev or "dirty";
    inherit host ports units;
  };

  # Both find the bundle from their own path, so they run from any copy of it.
  preamble = ''
    set -euo pipefail
    bundle=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)
  '';

  activate = pkgs.writeShellScript "activate" ''
    ${preamble}
    # Units to restart, by short name (${lib.concatStringsSep " " names}); default all.
    # `app` restarts nothing: the app is relinked every time.
    [ $# -gt 0 ] || set -- ${lib.concatStringsSep " " names}
    restart=()
    for n in "$@"; do
      [ "$n" != app ] || continue
      [ -e "$bundle/units/subbit-$n.service" ] || { echo "no unit subbit-$n" >&2; exit 2; }
      restart+=("subbit-$n.service")
    done

    systemd-sysusers "$bundle/sysusers.d/subbit.conf"
    for link in /run/systemd/system/subbit-*.service; do
      [ -L "$link" ] && rm -f "$link"
    done
    for unit in "$bundle"/units/*.service; do
      ln -sfn "$unit" "/run/systemd/system/''${unit##*/}"
    done
    ln -sfn "$bundle" /nix/var/nix/gcroots/subbit-adhoc-deploy
    ln -sfn "$bundle" /run/subbit-adhoc
    install -d -m 0755 "$(dirname ${appRoot})"
    ln -sfn "$bundle/app" ${appRoot}

    systemctl daemon-reload
    [ ''${#restart[@]} -eq 0 ] || systemctl restart "''${restart[@]}"
    echo "$bundle: $(cat "$bundle/manifest.json")"
  '';

  # The configs on this host, as this bundle's gate reads them: `just push` runs it before
  # restarting anything, so a config the deployed code cannot read fails the push.
  check = let
    inherit (config.services.subbit.provider) configDirectory overlayDirectory;
  in
    pkgs.writeShellScript "check" ''
      set -euo pipefail
      overlay=()
      [ ! -d ${overlayDirectory} ] || overlay=(--overlay ${overlayDirectory})
      exec ${config.services.subbit.provider.gate.package}/bin/subbit-gate-setup \
        check ${configDirectory} "''${overlay[@]}"
    '';

  deactivate = pkgs.writeShellScript "deactivate" ''
    ${preamble}
    # Leaves the user, configs, secrets, state and store paths.
    for unit in "$bundle"/units/*.service; do
      systemctl stop "''${unit##*/}" || true
      rm -f "/run/systemd/system/''${unit##*/}"
    done
    systemctl daemon-reload
    [ "$(readlink ${appRoot})" != "$bundle/app" ] || rm -f ${appRoot}
    rm -f /run/subbit-adhoc /nix/var/nix/gcroots/subbit-adhoc-deploy
  '';
in
  pkgs.runCommand "adhoc-deploy" {
    inherit sysusers manifest;
    passAsFile = ["sysusers" "manifest"];
  } ''
    mkdir -p $out/units $out/sysusers.d $out/bin
    ${lib.concatMapStrings (n: ''
        cp ${config.systemd.units.${n}.unit}/${n} $out/units/${n}
      '')
      units}
    cp $sysusersPath $out/sysusers.d/subbit.conf
    cp $manifestPath $out/manifest.json
    ln -s ${self.packages.${system}.subbit-app} $out/app
    cp ${activate} $out/bin/activate
    cp ${deactivate} $out/bin/deactivate
    cp ${check} $out/bin/check
  ''
