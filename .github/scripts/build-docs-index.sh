#!/usr/bin/env bash
# Writes a landing index.html into a `cargo doc` output directory,
# listing every crate/binary it actually documented. `cargo doc`
# itself never generates a root index for a workspace, only one
# `<name>/index.html` per documented target (and which names show up
# depends on which crates have a lib vs only bin targets), so this is
# generated from what's really there rather than a hardcoded list,
# and never drifts as crates are added or renamed.

set -euo pipefail

doc_dir="${1:-target/doc}"
index="$doc_dir/index.html"

items=""
for dir in "$doc_dir"/*/; do
  name="$(basename "$dir")"
  [ -f "$dir/index.html" ] || continue
  label="${name//_/-}"
  items+="<li><a href=\"./$name/index.html\"><code>$label</code></a></li>\n"
done
items="$(printf '%b' "$items" | sort)"

cat >"$index" <<HTML
<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>subbit-xyz docs</title>
<!-- Served under the Pages site, whose root holds the shared theme. -->
<link rel="stylesheet" href="../theme.css">
</head>
<body>
<header>
<h1>subbit-xyz docs</h1>
<span class="dim">rustdoc for every workspace crate and binary with a doc target</span>
</header>
<ul>
$items
</ul>
</body>
</html>
HTML
