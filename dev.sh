#!/usr/bin/env bash
# Everything the Notion connect flow needs, locally.
#
# The flow crosses four things, and three of them have to be right at once or
# it fails in a way that looks like a bug in the fourth:
#
#   Keycloak   auth.opendiy.vn, real          -- localhost:8091 is a registered redirect
#   Notion     api.notion.com, real           -- http://localhost:8091/notion/callback is
#                                                 registered, and localhost is the ONLY
#                                                 host Notion accepts over plain http
#   caldav-rs  local, two ports               -- 8099 serves CalDAV, 8100 provisions
#   portal     local, cargo leptos watch      -- 8091
#
# Which is why this is a script and not a paragraph in a README: assembling it
# by hand is how `NOTION_REDIRECT_URI` ended up pointing at a Tailscale name
# that does not exist on this machine, and the symptom was Notion refusing a
# redirect that looked correct.
#
# Browse at http://localhost:8091 -- NOT 127.0.0.1. They are the same machine
# and different origins, and only one of them is registered with Notion.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
caldav="${CALDAV_RS_DIR:-$here/../caldav-rs}"
pg="${LOCAL_PG:-postgres://postgres:bench@127.0.0.1:55432}"

[ -f "$here/.local-dev.env" ] || { echo "missing .local-dev.env"; exit 1; }
set -a; . "$here/.local-dev.env"; set +a

# caldav_portal_test is separate from caldav_portal on purpose: `set -a` above
# exports DATABASE_URL into this shell, so a `cargo test` run from a shell that
# sourced .local-dev.env used to land its fixtures in the dev database. See the
# comment on db() in tests/credential.rs.
echo "==> databases"
for db in caldav_local caldav_portal caldav_portal_test; do
  psql "$pg/postgres" -tAc "SELECT 1 FROM pg_database WHERE datname='$db'" | grep -q 1 \
    || psql "$pg/postgres" -c "CREATE DATABASE $db" >/dev/null
  echo "    $db"
done

echo "==> caldav-rs"
if nc -z 127.0.0.1 8099 2>/dev/null; then
  echo "    already on 8099"
else
  ( cd "$caldav" && cargo build --release -q )
  DATABASE_URL="$pg/caldav_local" \
  BIND=0.0.0.0:8099 \
  ADMIN_BIND=127.0.0.1:8100 \
  ADMIN_TOKEN="${CALDAV_ADMIN_TOKEN:?set in .local-dev.env}" \
  RUST_LOG=info \
    "$caldav/target/release/caldav-rs" >"$here/.caldav-rs.log" 2>&1 &
  # The admin listener binds loopback only, mirroring production, where it is
  # on a port the Ingress does not route. Reachable from this machine and
  # from nowhere else.
  until nc -z 127.0.0.1 8099 2>/dev/null; do sleep 1; done
  echo "    started (log: .caldav-rs.log)"
fi

echo "==> portal"
echo "    http://localhost:8091"
# LEPTOS_HASH_FILES=false, and this is not a preference.
#
# `hash-files = true` in Cargo.toml is right for the release image: the
# bundle filenames carry a content hash so a deploy cannot be served a
# cached one. Under `watch` it is a trap. cargo-leptos writes the hashes to
# target/debug/hash.txt on a full build and the watcher never regenerates
# it, so the server keeps emitting HTML that points at the hashed copy from
# whenever that file was written, while the rebuilt bundle sits next to it
# under its unhashed name, unserved.
#
# The failure is silent and specifically misleading: SSR output updates on
# every change, so text and layout look correct, while every bit of
# client-side behaviour comes from an hour-old wasm. A browser check of
# anything interactive proves nothing until this is off.
exec env LEPTOS_HASH_FILES=false cargo leptos watch
