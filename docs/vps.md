# VPS backend deployment

The backend is deployed through `ssh vps` to Ubuntu 26.04 at `57.129.178.14`.
The public origin remains `https://thiscord.com.tr`; desktop clients and Google
OAuth callback URLs do not need changing. In the Cloudflare dashboard this
hostname's AAAA record (origin `2001:41d0:801:2000::1151`) is proxied and its A
record (origin `57.129.178.14`) is DNS-only. Cloudflare treats a hostname with any
proxied A/AAAA record as proxied
([mixed records](https://developers.cloudflare.com/dns/proxy-status/#mix-proxied-and-unproxied)),
and public DNS returned only Cloudflare addresses for both families on 2026-11-18.
Clients therefore arrive through Cloudflare over either family, which may use
either origin address. Use SSL/TLS Full (strict). The API readiness check passes
through Cloudflare.
STUN/TURN must use a separate `turn.thiscord.com.tr` hostname with the same A/AAAA
addresses and **DNS-only** records. Cloudflare's ordinary HTTP proxy does not
forward TURN UDP traffic. This exposes the VPS address; media traffic relies on
the hosting provider's network protection, not Cloudflare's HTTP protection.
Public TCP 443 belongs to nginx (dual-stack), not to the backend; see
[shared HTTPS front](#shared-https-front). Coturn listens and relays on both
public address families. PostgreSQL 18 listens only on loopback.

## Layout and services

- `/home/ubuntu/thiscord`: source checkout; build as `ubuntu`, not root.
- `/opt/thiscord/releases/<commit>/thiscord-backend`: deployed native binary.
- `/opt/thiscord/releases/<commit>/thiscord-voice-bot`: matching headless voice
  client, required for owner test bots. Deploy both binaries from the same commit.
- `/opt/thiscord/releases/<commit>/admin`: browser bundle installed by new deployments;
  see [admin build and access](admin.md). The build host requires Trunk 0.21.14.
- `/opt/thiscord/releases/<commit>/app`: browser web client bundle served at `/app`;
  see [web.md](web.md). `ALLOWED_ORIGINS` in `/etc/thiscord/backend.env` must include
  `https://thiscord.com.tr` for web sign-in.
- `/opt/thiscord/current`: symlink to the selected release directory.
- `/etc/thiscord/backend.env`: root-owned, service-readable production settings.
  It preserves provider credentials and uses a separate VPS database password.
- `/etc/thiscord/tls`: restricted TLS files read by the backend.
- `/etc/letsencrypt`: migrated ACME account, certificate lineage and renewal config.
- `/var/lib/thiscord`: private writable state for the `thiscord` service account.
- `/opt/thiscord/compose.yml` and `/etc/thiscord/coturn.conf`: Docker coturn setup.
  The latter contains a secret; never commit it or print it in diagnostics.
- `/etc/nginx/streams-enabled/sni.conf`: the shared TCP 443 front (below).

## Shared HTTPS front

The VPS also hosts an unrelated application, torflix, at `torflix.thiscord.com.tr`.
Since 2026-12-14 nginx owns TCP 443 on both address families and routes
connections by TLS SNI without decrypting them (`stream` with `ssl_preread`):
`torflix.thiscord.com.tr` goes to torflix's own nginx TLS server on
`127.0.0.1:8444`, every other name (and no SNI) to the backend at
`BACKEND_BIND=127.0.0.1:8443`. The backend still terminates TLS with its own
certificate, so certificate reloads, WebSockets and the `Secure` cookie work as
before. nginx accepts 443 only from Cloudflare's ranges and loopback; direct
connections to either origin address are refused, so the deploy script's origin
checks use `--resolve thiscord.com.tr:443:127.0.0.1`. Keep that allow-list in step
with `TRUSTED_PROXY_CIDRS` when Cloudflare changes its ranges.

Each proxied client holds two nginx connections, so `/etc/nginx/nginx.conf` sets
`worker_connections 4096` and `worker_rlimit_nofile 16384`. The Debian default of
768 would cap the host at a few hundred concurrent clients, below the backend's
socket limits ([admission limits](load-benchmarks.md#admission-limits)). The
stream `proxy_timeout 1h` is an idle limit; client sockets ping well within it.

`infra/vps/thiscord.service` runs the backend as an unprivileged system account,
with only the capability to bind privileged ports (unused while nginx fronts it).
Startup applies embedded Diesel migrations. systemd restarts failures and starts the service on reboot. Stops send
SIGTERM and allow 30 s (`KillSignal`, `TimeoutStopSec`): the backend drains voice
and sockets for planned restarts in about 13 s at most (see [restarts.md](restarts.md)).
Install an updated unit with `sudo install -m 0644 infra/vps/thiscord.service
/etc/systemd/system/` and `sudo systemctl daemon-reload`.

```sh
sudo systemctl status thiscord
sudo journalctl -u thiscord --since '10 minutes ago'
sudo docker compose -f /opt/thiscord/compose.yml ps
curl --fail https://thiscord.com.tr/api/v1/ready
```

The [October 21 responsiveness investigation](performance-2026-10-21.md) records
HTTP timings, voice deadline failures and historical resource measurements.
Fast handler logs alone do not measure TLS/proxy delivery or desktop rendering.

Coturn uses host networking on native Linux, avoiding the Docker Desktop NAT
translation used by the old installation. Its pinned image and sandbox settings
are in `infra/vps/compose.yml`. Coturn uses both public relay addresses.
The native backend SFU bind remains IPv4, while
coturn also accepts IPv6 clients. Private/loopback relay peers remain denied.

UFW allows SSH TCP 22, ACME HTTP TCP 80, backend HTTPS TCP 443, STUN/TURN UDP/TCP
3478 and UDP 32768–60999. The last range covers the OS-selected ephemeral SFU
ports and coturn's 49160–49259 relay range. Do not expose PostgreSQL 5432.
If the kernel ephemeral port range changes, review the media firewall rules.

## Client addresses for rate limits

Account, verification and reset rate limits, huddle changes and unauthenticated
real-time upgrades ([admission limits](load-benchmarks.md#admission-limits))
count per client address ([accounts.md](accounts.md)). Clients arrive through
Cloudflare and then the nginx front, so the backend's peer is `127.0.0.1`. Set
Cloudflare's published ranges (https://www.cloudflare.com/ips/, checked
2026-11-18) and `127.0.0.1/32` in `/etc/thiscord/backend.env` and restart the backend:

```dotenv
TRUSTED_PROXY_CIDRS=173.245.48.0/20,103.21.244.0/22,103.22.200.0/22,103.31.4.0/22,141.101.64.0/18,108.162.192.0/18,190.93.240.0/20,188.114.96.0/20,197.234.240.0/22,198.41.128.0/17,162.158.0.0/15,104.16.0.0/13,104.24.0.0/14,172.64.0.0/13,131.0.72.0/22,2400:cb00::/32,2606:4700::/32,2803:f800::/32,2405:b500::/32,2405:8100::/32,2a06:98c0::/29,2c0f:f248::/32,127.0.0.1/32
```

Trusting loopback is safe only because nginx admits nothing but Cloudflare and
loopback, and Cloudflare overwrites `CF-Connecting-IP`; local processes can
still set the header. Without `127.0.0.1/32` every client shares one loopback
budget, and a few clients can exhaust sign-in and session restore for the rest.
The Cloudflare ranges keep the backend correct if it is again exposed without
nginx; both families are listed because Cloudflare may reach either origin. Update
the list when Cloudflare changes its ranges. Leave Cloudflare's Pseudo IPv4
setting off so the header carries the client's real address.

UFW still allows TCP 443 from anywhere, but nginx's allow-list (above) refuses
connections from outside Cloudflare's ranges, so direct connections can no longer
bypass Cloudflare's protection. Keep port 80 reachable for ACME (below) and the
TURN ports unchanged. Cloudflare ranges are shared by all its customers; only
zone-level or per-hostname Authenticated Origin Pulls with a custom certificate,
enforced by the origin, would restrict trusted peers to this zone's proxy.

## Account email settings

Production account email uses these settings in `/etc/thiscord/backend.env`:

```dotenv
MAIL_MODE=resend
RESEND_API_KEY=YOUR_EXISTING_RESEND_API_KEY
RESEND_FROM=onboarding@thiscord.com.tr
PUBLIC_BACKEND_URL=https://thiscord.com.tr
```

Preserve the existing API key and verify the sender domain in Resend. Keep each
setting only once: a later `RESEND_FROM=onboarding@resend.dev` overrides the
production sender. The source checkout's `backend/.env` is not used by systemd,
and `thiscord-deploy` preserves the production environment file.

After editing, run `sudo systemctl restart thiscord` and check
`https://thiscord.com.tr/api/v1/ready`. Restarts are graceful: voice and chat
clients are told the server is restarting and rejoin on their own once it is ready
([restarts.md](restarts.md)). SIGHUP reloads certificates only and does not reload
mail settings.

## Backups and certificate renewal

`thiscord-backup.timer` creates a protected custom-format database dump daily at
03:15 UTC with up to 15 minutes of jitter. Dumps are in `/var/backups/thiscord`
and retained for 14 days. The separately named migration archive is retained.
These are on-server backups; keep an additional protected off-server copy.
Attachments, avatars and soundboard clips are stored in PostgreSQL, so a dump is
a complete copy of the instance data.

```sh
sudo systemctl start thiscord-backup.service
sudo systemctl list-timers thiscord-backup.timer certbot.timer
sudo certbot renew --dry-run
```

`scripts/pull-vps-backup.ps1` makes that copy on a Windows workstation. It reads
the newest dump with `sudo -n cat` over the `vps` SSH alias (the server directory
stays root-only), verifies the SHA-256 and the custom-format header, stores it in
`%USERPROFILE%\.thiscord\backups` (owner and SYSTEM only) and keeps the newest 30.
`-Register` installs a stable copy under `%USERPROFILE%\.thiscord\tools` and a daily
06:00 scheduled task, *Thiscord VPS backup copy*. It runs as the signed-in user and
catches up after missed runs; a failed run waits for the next day. Results go to
`pull.log` in the backup directory. Check a copy by restoring it into a scratch database:

```sh
createdb -T template0 thiscord_restore_check
pg_restore --no-owner --no-acl --exit-on-error -d thiscord_restore_check thiscord-<timestamp>.dump
dropdb thiscord_restore_check
```

Certbot uses standalone HTTP validation on port 80. Cloudflare must forward
`/.well-known/acme-challenge/*` to this VPS on HTTP port 80 without redirecting it
to the application's HTTPS listener, caching it, or requiring a browser challenge.
Verify this with a renewal dry run after DNS delegation has propagated.
Its deploy hook `/etc/letsencrypt/renewal-hooks/deploy/thiscord` installs the new
certificate pair with restricted permissions and sends SIGHUP to the backend.
This reloads TLS without disconnecting active sessions. The source hook is
`infra/vps/renew-certificate.sh`.

## Updating the backend

The installed deployment command performs the update as `ubuntu`:

```sh
# Deploy the newest client-v* release tag:
ssh vps thiscord-deploy
# Or select an explicit reviewed tag/commit that has an image:
ssh vps thiscord-deploy TAG_OR_COMMIT
# Download and verify the image without changing the production service/database:
ssh vps thiscord-deploy --pull-only
```

Source: `infra/vps/deploy-backend.sh`, installed at `/usr/local/bin/thiscord-deploy`.
The VPS does not compile anything. The `Backend image` workflow
(`.github/workflows/backend-image.yml`) has the same trigger as client releases:
pushing a `client-v*` tag. It builds the backend and the `frontend` package's
`voice-bot` binary in the pinned Ubuntu 24.04 build image
(`scripts/build-backend-binaries.sh`) with the normal release profile, and builds
the admin, web app and welcome bundles. It publishes them as
`ghcr.io/bugraeryilmaz/thiscord-backend:sha-<full commit>`, also tagged with the
release tag. The image is only a transport for these files (`FROM scratch`); the
backend still runs under systemd. To deploy a commit between releases, run the
workflow manually on that branch or tag (`gh workflow run backend-image.yml --ref
main`), then pass that commit explicitly: `thiscord-deploy COMMIT`. Tags created
before this workflow existed (up to `client-v0.1.70`) have no image, so the
no-argument command fails until the next release tag publishes one.

The deploy script fetches Git only to resolve the selected revision (default: the
newest `client-v*` tag) to a commit. It then pulls that commit's image, extracts the
bundle and removes the image from Docker storage again. It checks that the bundle
belongs to that commit, that both executables have all their runtime libraries on
this host (`ldd`), and that all three web bundles exist, all before touching the
running release. A missing image means the workflow has not finished, or failed,
for that commit. Bots use virtual audio devices; the server needs no sound hardware
or audio daemon, but the ALSA and libpq runtime libraries must stay installed.

The GHCR package must be public so the VPS can pull it without credentials.
After the first workflow run, set its visibility once under the package settings
on GitHub. Alternatively, run `sudo docker login ghcr.io` on the VPS with a token
that only has `read:packages`.

Updating Git alone does not update `/usr/local/bin/thiscord-deploy`: install the
reviewed script there with
`sudo install -o root -g root -m 0755 infra/vps/deploy-backend.sh /usr/local/bin/thiscord-deploy`.

An immediate 503 when adding a bot can mean the companion is absent. Check
`test -x /opt/thiscord/current/thiscord-voice-bot` and
`ldd /opt/thiscord/current/thiscord-voice-bot`; correlate the response request ID
with the service journal. The bot endpoint reports companion failures separately
from account authentication errors. Installing a missing companion from the
**exact deployed commit** does not require restarting the backend; it launches
the executable on each bot addition.

After a successful verification it installs a new release directory, stops the backend,
runs the database backup service, atomically switches `/opt/thiscord/current`,
and starts the backend using the existing production environment. Startup applies
migrations. It checks origin HTTPS/database readiness directly before checking
public access through Cloudflare. Stopping drains voice gracefully: clients hear
that the server is restarting and rejoin automatically after the brief
backup/restart window, keeping mute/deafen ([restarts.md](restarts.md)). A lock
prevents concurrent runs of this script.

A failure before activation restarts the previous backend if it was stopped.
A failure after activation stops the attempted release for investigation; it does
not automatically roll back because migrations may have changed the database.
The previous release and database backups remain available. Use reviewed migration
rollback behavior or restore a pre-update backup to a separate database. A public
DNS/proxy check failure leaves a healthy origin running and reports the failure.
The command does not update OS packages, coturn, secrets, or its own installed copy.

Once origin readiness passes, the script keeps the active release and the three
most recently deployed other releases in `/opt/thiscord/releases`, and deletes
older ones. A release directory from an attempt that failed before activation is
removed, so it never takes a backup slot. A release activated manually for a rollback still counts as active.
Directories that do not follow the `COMMIT12-UTCSTAMP.RANDOM` naming are left
alone. To roll back by hand, check migrations first, then point
`/opt/thiscord/current` at one of the retained releases and restart `thiscord`.

## Migration evidence

On 2026-10-07 the local PostgreSQL 17 `thiscord` database was logically dumped and
restored into a fresh PostgreSQL 18 database owned by a non-superuser `thiscord`
role. All 21 original tables matched in row count and row-content checksums
before startup migrations, with timestamps normalized to UTC. Database locale
`en_US.UTF-8` was preserved and indexes were rebuilt by the logical restore.
The local development `thiscord_test` database remains local.
The local `thiscord` database has `default_transaction_read_only=on` after cutover
to prevent accidental writes to the old instance. Keep the old backend stopped.
For a deliberate rollback, stop writes on the VPS first and reconcile any newer
data before running `ALTER DATABASE thiscord RESET default_transaction_read_only`
locally; merely switching DNS back after new writes would lose those changes.

The local rollback dump is
`/var/backups/thiscord/vps-migration-20261007/thiscord.dump` inside Kali WSL.
The VPS copy is `/var/backups/thiscord/cutover-20261007.dump`. Both are private
and contain account/session data. Keep them outside Git and public artifacts.

The initial deployed application commit is `e8a141bdbd87`. HTTPS liveness and
database readiness passed from the home network using curl's `--resolve` override
before DNS cutover. The native WebRTC probe on the VPS passed relay-to-relay and
relay-to-public-host tests with ten encrypted RTP packets received each direction.
An external authenticated coturn send-indication probe delivered 20/20 packets
with zero loss. The local older `turnutils_uclient` channel-bind mode returned
400, so that diagnostic alone is not evidence of app-client playback failure;
real desktop voice/screen-sharing acceptance remains necessary.

IPv6 HTTPS and authenticated TURN were also tested locally on the VPS; an
external IPv6 connection could not be established from the migration workstation.
External IPv6 media acceptance remains unverified.

Cloudflare serves the API successfully. DNS-only A/AAAA records for
`turn.thiscord.com.tr` were verified and production `THISCORD_STUN_URL` /
`THISCORD_TURN_URL` now use `stun:turn.thiscord.com.tr:3478` and
`turn:turn.thiscord.com.tr:3478?transport=udp`. After restarting the backend,
the native relay-to-relay and relay-to-host probes passed using this hostname,
with ten encrypted RTP packets received in each direction in each test.
Certbot's simulated renewal passed through Cloudflare on 2026-10-07 using
`certbot renew --dry-run --no-random-sleep-on-renew`. Public HTTPS readiness
also passed without a DNS override. Do not restart the old backend to bridge
DNS propagation: its database
is retained for rollback, not as a second writable production instance.
