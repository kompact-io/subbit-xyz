# canary-stats: the canary stack's static page over VictoriaMetrics' Prometheus API
# (`examples/canary/stats/`), with uPlot beside it under `vendor/`. uPlot is the npm release,
# fetched by file at a pinned version and hash.
{
  pkgs,
  page,
}: let
  pins = (builtins.fromJSON (builtins.readFile ../stack/assets.json)).canary;
  install = pkgs.lib.mapAttrsToList (name: pin: "cp ${pkgs.fetchurl pin} $out/vendor/${name}") pins;
in
  pkgs.runCommand "canary-stats" {} ''
    mkdir -p $out/vendor
    cp ${page} $out/index.html
    ${pkgs.lib.concatStringsSep "\n" install}
  ''
