# Every listener's port, for the stack and the NixOS modules alike (docs/design/deploy.md).
{
  index = 7823;
  index-telemetry = 9823;
  gate = 7822;
  gate-metrics = 9822;
  claim-telemetry = 9824;
  canary-metrics = 9825;
  victoriametrics = 8428;
  canary-stats = 7826;
  echo-proxy = 6432;
  echo-console = 6433;
  echo-server = 3246;
  ddd-console = 6436;
  ddd-app = 6434;
  ddd-proxy = 6435;
  ddd-server = 3247;
  # The local devnet (examples/stack/bin/devnet.sh). examples/stack/devnet/*.toml name the Floe ones too.
  amaru-peer = 18420;
  amaru-submit = 18421;
  floe-grpc = 18422;
  floe-http = 18423;
  floe-metrics = 18424;
}
