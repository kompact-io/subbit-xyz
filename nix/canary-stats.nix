# canary-stats: the canary stack's static page over VictoriaMetrics' Prometheus API
# (`stack/canary-stats/`), with uPlot beside it under `vendor/`. uPlot is the npm release,
# fetched by file at a pinned version and hash.
{
  pkgs,
  page,
}: let
  uplot = file: sha256:
    pkgs.fetchurl {
      url = "https://cdn.jsdelivr.net/npm/uplot@1.6.32/dist/${file}";
      inherit sha256;
    };
in
  pkgs.runCommand "canary-stats" {} ''
    mkdir -p $out/vendor
    cp ${page} $out/index.html
    cp ${uplot "uPlot.iife.min.js" "19c8d4c6ad88929a79f4ae49d6f7161566dfd0ba3d15cc495e974f787eb78f1f"} $out/vendor/uPlot.iife.min.js
    cp ${uplot "uPlot.min.css" "df630c6a8d6f8eeaff264b50f73ce5b114f646ffd9a0bb74f049b0a00135fa04"} $out/vendor/uPlot.min.css
  ''
