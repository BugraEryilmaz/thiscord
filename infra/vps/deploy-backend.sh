#!/usr/bin/env bash
# Run as ubuntu, not root. Production credentials are loaded only by systemd.
set -Eeuo pipefail
umask 077

usage() {
    echo 'Usage: thiscord-deploy [--pull-only] [GIT_REF]'
    echo 'Default: deploy the CI-built image of the newest client-v* release tag.'
    echo 'GIT_REF is resolved in /home/ubuntu/thiscord.'
    echo '--pull-only downloads and verifies the image without touching production.'
}
pull_only=false
if [[ ${1:-} == --help ]]; then usage; exit 0; fi
if [[ ${1:-} == --pull-only ]]; then pull_only=true; shift; fi
[[ $# -le 1 && ${1:-x} != -* ]] || { usage >&2; exit 2; }
[[ $(id -un) == ubuntu ]] || { echo 'Run as ubuntu, without sudo.' >&2; exit 1; }
repo=/home/ubuntu/thiscord
# Published by .github/workflows/backend-image.yml for each client-v* release tag,
# or for any branch/tag the workflow is run on manually.
image_repository=ghcr.io/bugraeryilmaz/thiscord-backend
# The active release plus this many earlier releases stay in /opt/thiscord/releases.
retained_backups=3
mkdir -p /home/ubuntu/.cache
exec 9>/home/ubuntu/.cache/thiscord-deploy.lock
flock -n 9 || { echo 'Another deployment is running.' >&2; exit 1; }
sudo -n true
git -C "$repo" fetch origin --tags
if [[ $# -eq 1 ]]; then
    ref=$1
else
    ref=$(git -C "$repo" for-each-ref --count=1 --sort=-v:refname --format='%(refname:short)' 'refs/tags/client-v*')
    [[ -n $ref ]] || { echo 'No client-v* release tag found; pass GIT_REF explicitly.' >&2; exit 1; }
fi
commit=$(git -C "$repo" rev-parse --verify --end-of-options "$ref^{commit}")
image="$image_repository:sha-$commit"
source_dir=$(mktemp -d /tmp/thiscord-deploy.XXXXXXXX)
bundle="$source_dir/bundle"
container=''
pulled=false
stopped=false
activated=false
previous=''
release=''
cleanup() {
    result=$?
    trap - EXIT
    if [[ $result -ne 0 && $stopped == true ]]; then
        if [[ $activated == false ]]; then
            echo 'Deployment failed before activation; restarting the previous backend.' >&2
            sudo -n systemctl start thiscord || true
        else
            sudo -n systemctl stop thiscord || true
            echo "Deployment failed after activation. Backend stopped; migrations may have run." >&2
            echo "Previous release: $previous; attempted release: $release" >&2
            echo 'Inspect sudo journalctl -u thiscord. Do not roll back the binary without checking migrations.' >&2
        fi
    fi
    # A release that never became active must not take one of the retained backup slots.
    if [[ $result -ne 0 && $activated == false && -n $release ]]; then
        sudo -n rm -rf -- "$release" || true
    fi
    if [[ -n $container ]]; then sudo -n docker rm "$container" >/dev/null 2>&1 || true; fi
    # The release directory keeps the files; do not keep a second copy in Docker storage.
    if [[ $pulled == true ]]; then sudo -n docker image rm "$image" >/dev/null 2>&1 || true; fi
    case "$source_dir" in /tmp/thiscord-deploy.*) rm -rf -- "$source_dir" ;; esac
    exit "$result"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
prune_releases() {
    local current name kept=0
    current=$(sudo -n readlink -f /opt/thiscord/current) && [[ -n $current ]] || return 1
    # Release names are COMMIT12-UTCSTAMP.RANDOM: newest deployment first.
    # Directories named any other way are never removed.
    while IFS= read -r name; do
        [[ /opt/thiscord/releases/$name != "$current" ]] || continue
        if ((kept < retained_backups)); then
            kept=$((kept + 1))
            continue
        fi
        echo "Removing old release $name"
        sudo -n rm -rf -- "/opt/thiscord/releases/$name"
    done < <(sudo -n find /opt/thiscord/releases -mindepth 1 -maxdepth 1 -type d \
        -regextype posix-extended -regex '.*/[0-9a-f]{12}-[0-9]{8}T[0-9]{6}Z\.[A-Za-z0-9]{8}' \
        -printf '%f\n' | sort -t- -k2,2r)
}
echo "Pulling $image ($ref); the running backend stays available."
pulled=true
if ! sudo -n docker pull --quiet "$image" >/dev/null; then
    echo "No server image for $commit. Wait for the Backend image workflow on that commit," >&2
    echo 'or run that workflow manually for a branch or tag (docs/vps.md).' >&2
    exit 1
fi
container=$(sudo -n docker create "$image")
sudo -n docker cp "$container:/bundle" - | tar -x -C "$source_dir"
sudo -n docker rm "$container" >/dev/null
container=''
[[ $(<"$bundle/COMMIT") == "$commit" ]] || { echo "Image $image does not contain commit $commit." >&2; exit 1; }
for executable in thiscord-backend thiscord-voice-bot; do
    [[ -x "$bundle/$executable" ]] || { echo "$executable is missing from the image." >&2; exit 1; }
    # CI builds in Ubuntu 24.04. Check this host's libraries before touching the
    # running release. CPAL links ALSA even though the voice bot never opens hardware.
    ldd "$bundle/$executable" > "$source_dir/$executable-libraries.txt"
    if grep -q 'not found' "$source_dir/$executable-libraries.txt"; then
        echo "$executable has missing runtime libraries; deployment aborted:" >&2
        grep 'not found' "$source_dir/$executable-libraries.txt" >&2
        exit 1
    fi
done
for site in admin app welcome; do
    [[ -s "$bundle/$site/index.html" ]] || { echo "The $site bundle is missing; deployment aborted." >&2; exit 1; }
done
if [[ $pull_only == true ]]; then
    echo "Image verified: $commit. No production service or database changes."
    exit 0
fi
sudo -n systemctl is-active --quiet thiscord
previous=$(sudo -n readlink -f /opt/thiscord/current)
[[ -x "$previous/thiscord-backend" ]] || { echo 'Previous release is invalid.' >&2; exit 1; }
release=$(sudo -n mktemp -d "/opt/thiscord/releases/${commit:0:12}-$(date -u +%Y%m%dT%H%M%SZ).XXXXXXXX")
sudo -n chmod 0755 "$release"
sudo -n install -o root -g root -m 0755 "$bundle/thiscord-backend" "$release/thiscord-backend"
sudo -n install -o root -g root -m 0755 "$bundle/thiscord-voice-bot" "$release/thiscord-voice-bot"
for site in admin welcome app; do
    sudo -n install -d -o root -g root -m 0755 "$release/$site"
    sudo -n cp -R "$bundle/$site/." "$release/$site/"
    sudo -n chown -R root:root "$release/$site"
    sudo -n find "$release/$site" -type d -exec chmod 0755 {} +
    sudo -n find "$release/$site" -type f -exec chmod 0644 {} +
done
echo "Stopping backend and backing up PostgreSQL before activation: $release"
echo 'Voice and chat clients are told the server is restarting and rejoin automatically.'
stopped=true
stop_started=$SECONDS
# SIGTERM: graceful drain, bounded by the unit's TimeoutStopSec (docs/vps.md).
sudo -n systemctl stop thiscord
echo "Backend drained and stopped in $((SECONDS - stop_started)) s."
sudo -n systemctl start thiscord-backup.service
sudo -n systemctl is-failed --quiet thiscord-backup.service && exit 1
sudo -n ln -s "$release" "$release/current-link"
# Mark before swapping so an interrupted activation never triggers blind rollback.
activated=true
sudo -n mv -Tf "$release/current-link" /opt/thiscord/current
sudo -n systemctl start thiscord
ready=false
for ((attempt=0; attempt<60; attempt++)); do
    if sudo -n systemctl is-active --quiet thiscord &&
       curl --noproxy '*' --silent --fail --max-time 3 \
         --resolve thiscord.com.tr:443:127.0.0.1 \
         https://thiscord.com.tr/api/v1/ready >/dev/null; then
        ready=true
        break
    fi
    sleep 2
done
[[ $ready == true ]] || { echo 'Origin readiness check failed.' >&2; exit 1; }
stopped=false
echo "Deployed $commit. Origin HTTPS and database readiness passed."
prune_releases || echo 'Warning: could not prune old releases; check /opt/thiscord/releases.' >&2
if ! curl --noproxy '*' --silent --show-error --fail --max-time 10 \
    --resolve thiscord.com.tr:443:127.0.0.1 \
    https://thiscord.com.tr/admin >/dev/null; then
    echo 'Admin route check failed; healthy API left running. Check the installed bundle and ADMIN_DIST_DIR.' >&2
    exit 1
fi
if ! curl --noproxy '*' --silent --show-error --fail --max-time 10 \
    --resolve thiscord.com.tr:443:127.0.0.1 \
    https://thiscord.com.tr/app/ >/dev/null; then
    echo 'Web app route check failed; healthy API left running. Check the installed bundle and APP_DIST_DIR.' >&2
    exit 1
fi
if ! curl --silent --show-error --fail --max-time 20 https://thiscord.com.tr/api/v1/ready; then
    echo 'Public access check failed; healthy origin left running. Check DNS/Cloudflare.' >&2
    exit 1
fi
if ! curl --silent --show-error --fail --max-time 20 https://thiscord.com.tr/admin >/dev/null; then
    echo 'Public admin check failed; healthy origin left running. Check Cloudflare routing.' >&2
    exit 1
fi
if [[ -d $previous ]]; then
    echo
    echo "Previous release retained: $previous"
fi
