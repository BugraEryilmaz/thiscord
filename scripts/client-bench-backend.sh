#!/bin/bash
# Isolated local backends for scripts/client-bench.py: own database role, seeded
# fixture, file mail, plain HTTP on localhost. WSL/Linux only; needs passwordless
# sudo for the postgres role. Never point this at a real database.
# Usage: scripts/client-bench-backend.sh BUNDLE_DIR [PORT]   (Ctrl-C stops it)
# BACKEND selects the executable. Each of the four consecutive ports has its own
# copy of the fixture, so benchmark groups that write cannot disturb the others.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source="$(cd "${1:?Usage: client-bench-backend.sh BUNDLE_DIR [PORT]}" && pwd)"
port=${2:-3910}
bin=${BACKEND:-$HOME/.cache/thiscord-target/release/thiscord-backend}
db=thiscord_perfcheck
# Under WSL a browser on Windows reaches this address, but not the VM's loopback, over UDP.
media="$(hostname -I | cut -d' ' -f1):0"
work=$(mktemp -d); pids=()
trap 'kill "${pids[@]}" 2>/dev/null || true; rm -rf "$work"' EXIT
# WSL reads bundles on Windows drives slowly; measure from the Linux disk.
cp -r "$source" "$work/app"
admin() { sudo -n -u postgres psql -v ON_ERROR_STOP=1 -qAt "$@" 2> >(grep -vE 'collation|DETAIL|HINT' >&2); }
# Replaces its (sub)shell, so that `$!` is the backend itself.
serve() { # PORT DATABASE [ARGUMENTS]
    local port=$1 database=$2; shift 2
    exec env DATABASE_URL="postgres://$db:perfcheck-local-only@127.0.0.1/$database" \
    BACKEND_BIND=127.0.0.1:$port ALLOWED_ORIGINS=http://localhost:$port \
    PUBLIC_BACKEND_URL=http://localhost:$port APP_DIST_DIR="$work/app" \
    MAIL_MODE=file MAIL_DIRECTORY="$work/mail" RUST_LOG=warn DATABASE_POOL_SIZE=5 \
    THISCORD_VOICE_BIND="$media" \
        "$bin" "$@"
}
ready() { for _ in $(seq 100); do curl -sf -o /dev/null "http://127.0.0.1:$1/app/" && return; sleep .1; done; echo "Backend on $1 did not start" >&2; exit 1; }
for lane in 0 1 2 3; do
    if (: < "/dev/tcp/127.0.0.1/$((port + lane))") 2>/dev/null; then echo "Port $((port + lane)) is in use" >&2; exit 1; fi
done
install -d -m 700 "$work/mail"
[[ $(admin -c "SELECT 1 FROM pg_roles WHERE rolname='$db'") ]] || admin -c "CREATE ROLE $db LOGIN PASSWORD 'perfcheck-local-only'"
if [[ -z $(admin -c "SELECT 1 FROM pg_database WHERE datname='$db'") ]]; then
    admin -c "CREATE DATABASE $db OWNER $db TEMPLATE template0"
fi
(serve "$port" $db --migrate-only)
if [[ -z $(admin -d $db -c "SELECT 1 FROM guilds WHERE name='Perf 0'") ]]; then
    serve "$port" $db & seed=$!; ready "$port"
    for user in perfalice perfbob; do
        curl -sf -o /dev/null "http://127.0.0.1:$port/api/v1/account" -H 'content-type: application/json' \
            -H "origin: http://localhost:$port" \
            -d "{\"action\":\"register\",\"username\":\"$user\",\"email\":\"$user@example.invalid\",\"password\":\"hill-climb-password-1\",\"device\":\"perf\"}" || true
    done
    kill $seed; wait $seed || true
    PGOPTIONS="-c client_min_messages=error" PGPASSWORD=perfcheck-local-only psql -h 127.0.0.1 -U $db -d $db -q -f "$here/client-bench-seed.sql" >/dev/null
    (serve "$port" $db --bootstrap-owner perfalice)
fi
# Copying needs the fixture unused; connections close slightly after their process.
admin -c "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname='$db'" >/dev/null
for lane in 0 1 2 3; do
    admin -c "DROP DATABASE IF EXISTS ${db}_$lane WITH (FORCE)" -c "CREATE DATABASE ${db}_$lane OWNER $db TEMPLATE $db"
    serve $((port + lane)) "${db}_$lane" & pids+=($!)
done
for lane in 0 1 2 3; do ready $((port + lane)); done
echo "Ready: python scripts/client-bench.py http://localhost:$port"
wait
