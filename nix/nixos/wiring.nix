# Where every Subbit service listens and reaches the others: shared by the provider and
# Echo modules, so both read one table.
{lib, ...}: let
  inherit (lib) mkOption types;
in {
  options.services.subbit = {
    host = mkOption {
      type = types.str;
      default = "127.0.0.1";
      description = "Address every service listens on and reaches the others at.";
    };
    ports = mkOption {
      default = {};
      description = "Listener ports; each defaults from nix/ports.nix.";
      type = types.submodule {
        options = lib.mapAttrs (name: port:
          mkOption {
            type = types.port;
            default = port;
            description = "Port of ${name}.";
          })
        (import ../ports.nix);
      };
    };
  };
}
