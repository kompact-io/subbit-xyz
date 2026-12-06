# Ad-hoc deployment to a test host with Nix, systemd and sudo: see deploy/README.md.

set dotenv-load

# `SUBBIT_HOST=<ssh host>` in .env, or `just host=<ssh host> ...`.
host := env("SUBBIT_HOST", "")
provider := "/etc/subbit/provider"

[private]
need-host:
    @[ -n "{{ host }}" ] || { echo "no host: set SUBBIT_HOST in .env, or pass host=<ssh host>" >&2; exit 2; }

# Files: DIR's checked configs and the secrets they reference, plus a scenario overlay.
push dir overlay="": need-host
    #!/usr/bin/env bash
    set -euo pipefail
    dir=$(realpath "{{ dir }}")
    overlay="{{ overlay }}"
    summary=$(nix shell .#subbit-gate -c subbit-gate-setup check "$dir" ${overlay:+--overlay "$overlay"} --json)
    bundle=$(nix build --no-link --print-out-paths .#adhoc-deploy)
    ssh {{ host }} 'sudo systemd-sysusers - && sudo install -d -m 0755 /etc/subbit' < "$bundle/sysusers.d/subbit.conf"
    rsync -a --rsync-path="sudo rsync" --chown=subbit:subbit --chmod=D700,F600 \
      --files-from=<(jq -r --arg d "$dir/" '".", "index.toml", "gate.toml", "claim.toml", (.secrets[][] | ltrimstr($d))' <<< "$summary") \
      "$dir/" {{ host }}:{{ provider }}/
    if [ -n "$overlay" ]; then
      rsync -a --delete --rsync-path="sudo rsync" --chown=subbit:subbit --chmod=D700,F600 \
        --include={index,gate,claim}.toml --exclude='*' "$overlay/" {{ host }}:{{ provider }}/overlay/
    else
      ssh {{ host }} sudo rm -rf {{ provider }}/overlay
    fi
    # The deployed code must read what was pushed before anything restarts on it.
    ssh {{ host }} 'set -e; b=/run/subbit-adhoc
      if [ ! -e "$b" ]; then echo "nothing deployed yet: just up"; exit 0; fi
      sudo "$b/bin/check" || { echo "the deployed code rejects these configs: nothing restarted; just up deploys matching code" >&2; exit 1; }
      sudo systemctl try-restart "subbit-*.service"'

# Services: install the units and the app, restart UNITS (default all; `app` alone restarts none).
up *units: need-host
    #!/usr/bin/env bash
    set -euo pipefail
    bundle=$(nix build --no-link --print-out-paths .#adhoc-deploy)
    nix copy --to ssh://{{ host }} "$bundle"
    ssh {{ host }} sudo "$bundle/bin/activate" {{ units }}

# What is deployed (rev, ports), and the units' states.
status: need-host
    ssh {{ host }} 'cat /run/subbit-adhoc/manifest.json 2>/dev/null || echo "nothing deployed"; systemctl --no-pager list-units --all "subbit-*"'

# Why UNITS (default all) are up or not: state, exit status, restart count, last LINES of journal.
logs *units: need-host
    #!/usr/bin/env bash
    set -euo pipefail
    units="{{ units }}"
    ssh {{ host }} "for u in ${units:-index gate claim echo-server echo-proxy}; do
      echo \"=== subbit-\$u\"
      systemctl --no-pager show subbit-\$u -p ActiveState,SubState,Result,ExecMainStatus,NRestarts
      sudo journalctl --no-pager -o cat -u subbit-\$u -n ${LINES:-30}
    done"

# Stop and remove the units and the app; keeps configs, secrets and state.
down: need-host
    ssh {{ host }} 'sudo "$(readlink /run/subbit-adhoc)/bin/deactivate"'
