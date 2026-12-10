# Accounts and sessions

Start the backend with `backend/run-wsl.ps1` and the desktop with `cargo tauri dev`
from `frontend/`. Restart an already-running backend after updating the Rust code.
The account migration runs automatically; it preserves the installation record.
The migration rollback permanently removes account data and must not be used to
restart development. Passwords, session tokens and provider secrets never belong
in shared models, logs or checked-in configuration.

## Local walkthrough

1. The login screen contains only sign-in, with **Sign up** and **Forgot password?**
   text buttons opening modal dialogs. Create an account using **Sign up**.
   Usernames are normalized to lowercase ASCII and
   accept 3–32 letters, numbers or underscores. Emails are lowercase ASCII,
   validated and unique. Passwords need 12 characters and may use up to 1024 bytes.
2. Within five seconds the email worker writes a `.txt` message to `backend/.mail/`.
   Open the verification URL in that local file. With Resend or SMTP configured, click the
   link directly in your email. Opened in a browser, it verifies the address at once
   and shows a confirmation page; there is no verification-code input (see
   [Verification links and link scanners](#verification-links-and-link-scanners)
   for the rare **Confirm email address** page). Tokens are never
   printed in the terminal. The directory is ignored by Git. On Linux, newly
   created directories/files use 0700/0600; Windows-mounted files inherit Windows
   ACLs. Set `MAIL_DIRECTORY` to a private Linux directory if needed.
   Until the address is verified the account is *pending*: it is signed in, but
   the app shows only a **Check your email** screen instead of servers, friends and
   voice. The screen checks every five seconds and on window focus (or **I've
   verified my email**) and opens the app as soon as the link was used on any
   device. It offers **Resend email** (a 60-second client cooldown on top of the
   server rate limits and the [account mail limits](#account-mail-limits)),
   **Change email** for a mistyped address and **Sign out**.
   The backend independently refuses pending accounts for creating/joining servers,
   invites and friend requests, and hides them from friend search and requests, so
   other people never see a half-created account. Google sign-in creates verified
   accounts and never shows this step.
3. **Forgot password** emails a link only for verified accounts, with the same
   response for absent accounts. Click **Reset password** to choose and confirm a
   new password directly in your browser; you do not need to reopen the app.
   The email also includes a backup code for **I already have a reset code** in
   the app's Forgot password dialog. Links and codes expire after 30 minutes,
   are single-use and are replaced on resend, unless the resend comes within the
   [account mail limits](#account-mail-limits): then nothing is sent and the earlier
   link stays valid, with the same response. The reset link and backup code
   represent the same credential: using either invalidates both. Opening or
   previewing a reset link does not consume it; submitting a valid new password does.
   The worker removes expired mail files and database codes. Production email
   already delivered to an inbox cannot be recalled.
4. **Reauthenticate** before changing/adding a password, linking/unlinking Google,
   or deleting your account. There is no separate step: when the server refuses an
   action for lack of recent reauthentication, a **Confirm it’s you** dialog opens
   in place (see [In-place confirmation](#in-place-confirmation)) and the action
   finishes once you confirm. Confirmation lasts five minutes. Setting a password
   also requires a verified email, and so does linking Google. Changes/reset revoke
   every existing session; a reset also cancels a pending email change.
5. **Devices & identities** lists active sessions and lets you revoke a device
   or sign out everywhere. Removing an identity revokes all sessions and cannot
   remove the last login method. A Google-only account can add a password after
   Google reauthentication, or through verified-email recovery.

Profiles support display name, bio and a profile picture. Open **Settings > Profile**
to choose a PNG, JPEG or WebP up to 2 MiB and 4096 × 4096 pixels, or remove the current
picture. Choosing a file saves immediately. The backend applies image orientation,
center-crops/resizes to 256 × 256 and re-encodes a static PNG without the original
metadata. Active voice participants and the desktop overlay update within the next
roster refresh (normally two seconds), without leaving the call. Initials remain
visible when no picture is set or loading fails.

`set_avatar` on `POST /api/v1/account` takes `image_base64` (standard padded base64,
or `null` to remove). Every signed-in account may change only its own picture;
neither a verified email nor a guild/instance role is required. The existing account
lock, session validation, rate limits and four bounded blocking workers apply.
Uploads are limited to 2 MiB decoded, with decoder dimensions and memory bounded.
Account request bodies allow up to 2,797,228 bytes for encoded images and JSON.
`avatar_id` is optional in account, voice participant and overlay metadata, so older
responses still decode. Only the ID travels in roster/IPC updates, not image bytes.

`GET /api/v1/avatars/{avatar_id}` serves presentation media without a bearer token
so the overlay does not need session access. IDs are random UUIDs, exposed with the
profile/authorized voice roster; there is no image listing or account-ID lookup.
Anyone given the image URL can view it. Every replacement gets a new ID, and the
old URL returns 404. Images use `image/png`, `nosniff`, no referrer in clients, and
a private five-minute browser cache. Removal/account deletion deletes the stored
image; previously downloaded/cached copies cannot be recalled. The migration stores
one bounded image per account in PostgreSQL; rollback drops only these pictures.

### Custom status

The smiley button in the account ribbon opens **Set custom status**: an optional
emoji from the shared picker palette, up to 128 characters of single-line text,
and **Clear after** (Don't clear, 30 minutes, 1 hour, 4 hours or Today). Save or
**Clear status** applies it to every device; the ribbon then shows it instead of
the connection label while connected. Text is plain text: it is rendered as a
text node, never Markdown or HTML.

`set_custom_status` on `POST /api/v1/account` takes `status` (`null` clears it)
with `emoji`, `text` and `expires_in` (1–604,800 seconds, or `null` for no expiry).
"Today" is computed by the client as seconds until local midnight; the server
always derives `expires_at` from its own clock, and a client cannot submit an
instant. Validation (`CustomStatusUpdate::validate` in `shared/src/account.rs`)
trims text, rejects control characters (including newlines), non-palette or
multiple emoji, an empty status and out-of-range lifetimes. The command uses the
account/session lock and the sensitive account rate budget like profile edits.
`Account.custom_status` is optional and omitted when unset, so older clients
ignore it; older servers simply never send it.

Statuses live in `account_custom_statuses`, one row per account, cascading on
account deletion. Expired rows are treated as cleared by every read (account,
friends snapshots, member lists, profiles) without a scheduled write; setting or
clearing the status replaces/deletes the row. Sockets schedule a refresh at the
earliest listed expiry, so expired statuses disappear without a commit. The
`20261103100000_custom_status` rollback drops every status.

The audience matches the public profile: the account itself (all devices, via
the friends socket `own_status`), accepted friends (`Person.custom_status`; never
search results or pending requests) and fellow guild members (member list and
profile cards, see [chat.md](chat.md#member-list-and-profile-cards)). A block in
either direction withholds it in all of those places. Do Not Disturb remains
private and is never part of the status.

### Changing username or email

**Settings → Profile → Account details** has **Edit** beside the username and the
email. Each opens an inline form that asks only for the new value; without a recent
confirmation the save opens the [in-place confirmation](#in-place-confirmation)
(password, or Google for Google-only accounts) and then completes. Both changes need recent
reauthentication and keep every session signed in.

`change_username` validates like registration (3–32 lower-case letters, digits or
underscores), rejects the current name and a taken one, and is limited per target
name like registration. Friends, member lists and voice rosters refresh right away.
The old username becomes available to others immediately; sign-in uses the new one.

`change_email` on a verified account starts a confirmed change: the current address
stays in use for sign-in and recovery, and a link (30 minutes, single use) goes to
the new address. `Account.pending_email` shows the waiting address (only to the
account itself), with **Resend link** (`send_verification`, to that address only)
and **Cancel change** (`cancel_email_change`). A new request replaces the pending
one and withdraws unsent mail to the earlier address. Opening the link, on any
device, switches the address, marks it verified, revokes outstanding password-reset
codes (they went to the old address) and emails the old address a notice without the
new one. If another account took the address meanwhile, the link page reports it and
nothing changes. The open settings page picks up the change when Thiscord regains
focus. A completed password reset deletes the pending change and withdraws its
unsent link, so a change started before the reset (for example by someone who
briefly held a session) cannot be confirmed afterwards; a password *change* from
settings leaves it visible for the owner to cancel. The pending address and its
code hash live in `account_codes` (purpose `email`); migration
`20261107000000_identifier_changes` rolls back by discarding pending changes.

### Account deletion

Permanent deletion requires recent reauthentication and typing the username. It
deletes the profile, identities, sessions, codes, pending OAuth attempts and queued
email through foreign-key cascades. Database backups and already delivered email
have their own retention policy. Instance owners must transfer ownership, and guild
owners must transfer or delete their guilds first. Other memberships and role
assignments cascade on account deletion. See [permissions.md](permissions.md).
Authored chat content is retained with an anonymized Deleted account author label;
guild/channel deletion removes that channel's chat history. See [chat.md](chat.md).

## Email delivery with Resend

Set these values in ignored `backend/.env`, then restart the backend:

```dotenv
MAIL_MODE=resend
RESEND_API_KEY=re_xxxxxxxxx
RESEND_FROM=onboarding@thiscord.com.tr
```

Replace `re_xxxxxxxxx` with your real Resend API key locally. The backend uses the
official `resend-rs` SDK over HTTPS; the key never goes to the frontend. Verification
and password-reset messages are sent to the account's email address, with both HTML
and plain text. No provider response or message content is logged. Missing or
placeholder keys disable sending until configured and the backend is restarted.

The testing sender `onboarding@resend.dev` can only send to the email associated
with your Resend account. To send to other users, verify your domain in Resend and
set `RESEND_FROM="Thiscord <noreply@thiscord.com.tr>"` (or a sender on the domain you
verified). See [Resend's testing-domain restrictions](https://resend.com/docs/knowledge-base/403-error-resend-dev-domain).
Domain ownership alone does not configure the required DNS records.

On the VPS, edit `/etc/thiscord/backend.env`, not the checkout's `backend/.env`.
Keep exactly one `RESEND_FROM` entry: a later duplicate overrides the earlier
sender. Run `sudo systemctl restart thiscord` to load environment changes
(active calls rejoin automatically; see [restarts.md](restarts.md)). See [vps.md](vps.md).

The worker retries queued mail every five seconds until its 30-minute expiry.
Each outbox message uses a stable Resend idempotency key, including after a restart.
Messages are removed from the queue only after a successful send. API calls have a
15-second timeout and run without holding a database connection. Run one mail
worker per deployment until database claims/multi-worker delivery are added.
Use `MAIL_MODE=file` for offline development or `MAIL_MODE=smtp` for the SMTP option.

Set `PUBLIC_BACKEND_URL` to the origin users can reach, such as
`https://api.thiscord.com.tr`; the local default is `http://localhost:3000`.
Verification emails link to `/api/v1/account/verify-email?token=...` on that origin.
Password-reset emails link to `/api/v1/account/reset-password?token=...` on the same
origin. The backend serves the reset form itself, with no separate website bundle,
JavaScript, cookies or desktop installation required. A backend update enables
links in newly requested emails; previously delivered code-only emails still work
through the app. The form posts to the same path without a query string, uses the
shared reset operation, and retains account locking, bounded workers, rate limits
and session/voice revocation. Password validation or confirmation errors allow
retrying without consuming the code or echoing the password. Expired, replaced or
used links show a recovery message. Success asks the user to sign in again in Thiscord.
The backend never constructs links from untrusted request Host headers. HTTP is
allowed only for localhost development. Exclude query strings on both routes from
reverse-proxy logs. Both pages use no-store and no-referrer headers, block framing
and third-party resources; reset forms submit only to the same origin.
HEAD requests do not consume either link. **Resend email** on the verification
screen replaces any older code-only email.

### Verification links and link scanners

Mail gateways and link scanners fetch URLs in incoming mail. If such a fetch
verified the address, someone could register with another person's address at
such a provider and have the account verified without ever controlling the inbox.
The verification route (`/api/v1/account/verify-email`, used for first verification
and for confirming an email change) therefore consumes a token on `GET` only for a
real top-level browser navigation, judged by Fetch Metadata request headers:
`Sec-Fetch-Mode: navigate` and `Sec-Fetch-Dest: document`, each sent once, and no
`Sec-Purpose`, `Purpose` or `X-Moz` header mentioning `prefetch` or `prerender`.
`Sec-Fetch-User` and `Sec-Fetch-Site` are not checked, because links opened from a
mail app (`none`) and from webmail (`cross-site`, often through a redirector) differ.
Chrome/Edge 80+, Firefox 90+ and Safari 16.4+ send these headers
on such navigations, but only to HTTPS and localhost origins, which are the only
origins `PUBLIC_BACKEND_URL` allows. A person who clicks the link therefore lands
directly on **Email verified** or **Email address changed**, with no extra step.

Every other `GET` (no Fetch Metadata at all, as from plain HTTP fetchers and older
browsers, a subresource or frame load, or a prefetch/prerender) leaves the token
unused and returns a **Confirm your email address** page with one button (with
status 503 for a prefetch/prerender, such as Chrome preloading a link pasted into
its address bar, so the browser discards it and the real navigation verifies
directly). It posts
the token to the same path, and that `POST` performs the same operation as the
link, with the same result pages. The token is the only capability: the form needs
no cookie or session, so a cross-site submission can do nothing the link itself
could not. `HEAD` returns 204 and never consumes. Every response of the route uses
`Cache-Control: no-store`, `Referrer-Policy: no-referrer` and the account-page CSP
(`default-src 'none'`, inline styles only, `form-action 'self'`,
`frame-ancestors 'none'`, `base-uri 'none'`); consuming requests keep the per-address
rate limit.

This stops scanners that only fetch URLs. It does not stop scanners that open
links in a real browser engine (some sandbox "detonation" services do), or that
submit forms they find; those still verify an address they were delivered to. The
app's `verify_email` API command also still takes the token directly.

### Account mail limits

All account mail is queued in one place (`queue_mail` in `backend/src/auth/store.rs`).
Verification, email-change and reset messages are limited per recipient inbox,
whichever account, session or address asks: at most one message a minute and five
an hour (a fixed window started by the first message). That leaves room for a
first email, a resend or two and a password reset, while bounding how far one
account, or many, can fill someone's inbox or spend the provider quota on it.
Sub-address tags (`name+tag@`) and, for Gmail, dots and `googlemail.com` count as
the same inbox; other provider aliases and catch-all domains do not. Only a SHA-256
hash of the normalized address is stored (`mail_recipient_limits`), and the mail
worker drops entries once they no longer limit anything (after an hour).

A refused request changes nothing: earlier links and codes stay valid.
`send_verification`, `register` and `change_email` answer HTTP 429 with "An email
was just sent to this address. Wait a minute, then try again" or, after five in an
hour, "Too many emails were sent to this address. Try again later" (both
translated in Turkish); a refused registration or address change is rolled back.
`forgot_password` sends nothing and answers exactly as for an address without an
account, so its response reveals nothing, and a victim's still-valid reset code is
not replaced. The shared budget itself is observable: a reset email spends it only
for a verified account, so changing an address to an unused alias of that inbox
within the hour can show a 429. Registration already reveals whether an address
is taken, so this adds little. An accepted message withdraws the same account's
unsent message of the same kind instead of adding another. The notice sent to the
previous address after a confirmed email change is not limited.

`change_email` on `POST /api/v1/account` corrects the address of a pending account
only. It requires recent reauthentication (the in-place confirmation asks for it when
needed), validates the address like registration and
rejects one already in use (a concurrent race still fails as 409). It replaces the
verification code, so links already sent to the mistyped address stop working,
withdraws unsent mail to that address and emails a new link. Requests are limited
per address like registration. Verified addresses change through the confirmation
link described in [Changing username or email](#changing-username-or-email).

### Optional SMTP delivery

Set `MAIL_MODE=smtp`, `SMTP_HOST`, `SMTP_USERNAME`, `SMTP_PASSWORD` and `SMTP_FROM`
in ignored `backend/.env`, then restart the backend. SMTP uses TLS with certificate
validation on port 465. The worker retries a durable database outbox every five
seconds and drops messages once their 30-minute codes expire. Delivery is at least
once: a crash after send and before acknowledgement can duplicate an email. Run
one mail worker per deployment until database claims/multi-worker delivery are added.
File mode is deliberately a local development default, not an email provider.

## Google sign-in setup

Create a Google OAuth **Web application** client. Keep `GOOGLE_CLIENT_ID` and
`GOOGLE_CLIENT_SECRET` on the backend. Register the exact `GOOGLE_REDIRECT_URL`:

- Local: `http://localhost:3000/api/v1/account/google/callback`.
- Production: `https://thiscord.com.tr/api/v1/account/google/callback`.

In Google Cloud, open **Google Auth Platform > Clients** (or **APIs & Services >
Credentials**), select the Web application client whose ID matches the backend's
`GOOGLE_CLIENT_ID`, and add that URL under **Authorized redirect URIs**. The
consent screen's **Authorized domains** entry `thiscord.com.tr` does not register
a redirect URI. Authorized JavaScript origins are also a separate setting.

For `redirect_uri_mismatch`, compare the `redirect_uri` in Google's error details
with the selected client's registered URI and the running backend's
`GOOGLE_REDIRECT_URL`. Scheme, hostname, path, case and trailing slash must match
exactly. Production uses HTTPS, no `api.` subdomain and no trailing slash. Save
the console changes and start a fresh sign-in attempt. Restart the backend if
you change its environment; a console-only change does not require a client
release. Do not share the full authorization URL (it includes state and PKCE
parameters) or client secrets while troubleshooting. See
[Google's redirect URI requirements](https://developers.google.com/identity/protocols/oauth2/web-server#httprest).

Use a Web application OAuth client even for the installed desktop application:
Google returns to the backend, not directly to the desktop's ephemeral loopback
listener. Do not register that changing local port as Google's redirect URI.

Configure the consent screen/test users as required by your Google project.
Missing configuration produces a safe unavailable response; there is no fake
Google login. This implementation uses the [`openidconnect` crate](https://docs.rs/openidconnect/4.0.1/openidconnect/)
and [Google's OIDC flow](https://developers.google.com/identity/openid-connect/openid-connect).

### Attempt binding

`google_start` needs no session for `login` and returns both the Google URL and the
redemption ticket to its caller, who may be an attacker forwarding that genuine
Google link to someone else. Every attempt is therefore bound to the user agent
that started it, and the binding is checked before any identity is applied:

- **Desktop** (`start` with a loopback `callback`). The desktop binds an ephemeral
  `127.0.0.1` port with a random 43-character path before opening the system
  browser. Google returns to the backend's registered callback. Only after it has
  verified Google's response does the callback generate a fresh one-time
  256-bit completion secret, store its SHA-256 on the attempt, and redirect the
  browser to `<loopback>?completion=<secret>`. `start` never returns it, because
  it does not exist yet. A failed callback still notifies the bare loopback path,
  without a secret. The listener accepts only that exact path, optionally with
  exactly one `completion` parameter of 43 base64url characters (4 KiB, 2 s,
  single hit, five-minute timeout), answers with a `no-store` page that does not
  repeat the secret, and keeps the secret in memory until the sign-in flow takes
  it (`google_callback`); it is never persisted or logged. `google_complete` for
  such an attempt requires the ticket **and** the secret (hash comparison). The
  secret expires with the attempt and is single use, because a successful
  completion deletes the attempt. It is not a session or provider token and is
  useless without the ticket, which never enters a browser URL.
- **Browser** (`start` without `callback`: `/app`, `/admin`, browser preview).
  `google_start` sets the `__Host-thiscord_google` cookie holding a random 256-bit
  attempt secret and stores its hash (cookie attributes in
  [web.md](web.md#google-attempt-cookie)). The callback must present exactly that
  cookie before the attempt is processed. Without it, or with another attempt's,
  the callback answers `403` with a page saying the sign-in was not started in
  this browser, fails the attempt and never contacts Google; polling then reports
  the failure. A matching callback clears the cookie.

The callback only records the verified Google subject and email on the attempt.
Account creation, linking and reauthentication happen at a bound completion, so
someone who merely clicks a forwarded link changes nothing. A missing or wrong
completion secret fails without consuming the attempt, so its legitimate holder
can still finish it. Desktop clients released before this binding (0.1.63 and
earlier) send only the ticket: once the attempt is ready they receive HTTP 400
`validation_failed` "Check for an update first" instead of a session, which those
clients show after the Google step, translated in Turkish ("Önce güncellemeleri
kontrol et"), because their catalogs already contain it (their loopback listener
also shows the browser a blank 404, because it does not expect the parameter). Binding is enforced as soon as the backend is deployed;
there is no compatibility window. The migration discards in-flight attempts, and
database constraints require exactly one binding per attempt and a completion
secret on every ready loopback attempt.

Cancellation and five-minute expiry discard the attempt; late/replayed provider
callbacks cannot exchange it again. Cancelling after a completed identity
operation does not undo the operation.

Threat boundary: the binding stops a party that started an attempt from redeeming
someone else's Google consent (session theft for `login`, attaching a victim's
Google identity with `link`, or refreshing a stolen session with
`reauthenticate`). It does not protect against malware on the user's computer,
which can read loopback traffic and browser history (where the completion secret
appears, as the authorization code does), or against a browser that is already
compromised. A web page cannot read the secret: it travels only in the redirect to
`127.0.0.1` on the user's own machine, and the callback and loopback responses send
`Referrer-Policy: no-referrer`. Some browser setups cannot satisfy the cookie and
are refused rather than left unbound: a page opened on a different host than
`GOOGLE_REDIRECT_URL` (for example the `trunk serve` preview on `127.0.0.1:1420`
with a `localhost` redirect URL, see [web.md](web.md#local-development)), Safari on
plain HTTP, and installed home-screen web apps whose links open in a separate
browser with its own cookies (iOS); use the same browser, or the desktop app.

The backend uses PKCE S256, random state and nonce, Google's HTTPS discovery/JWKS,
and validates signature, issuer, audience, expiry, nonce, verified email and
`at_hash` when present. The authorization URL sends `prompt=select_account` and
no `max_age`. Provider access/refresh tokens are not persisted. Only the Google subject identifies
a linked account: an email collision fails, even if Google reports it verified.
Sign into the existing account, then explicitly link Google; the in-place confirmation
asks for the password first if needed, and the desktop app then starts the link with a
fresh loopback callback (confirming with Google replaced the earlier one).
Linking requires the account's email to be verified, checked when the attempt
starts ("Verify your email before linking Google") and again under the account
lock when it completes. Both checks, and the rule that an account has at most one
Google identity and a Google identity belongs to one account, run before the
recent-confirmation check, so a link that would fail anyway is refused plainly
("Connecting Google failed…") instead of asking the person to confirm first; the
settings page also hides **Connect Google** once Google is linked. Otherwise someone who registered with another person's
address could attach their own Google login and keep it after that person
recovers the account. Google login, account creation and reauthentication are
unaffected.

### In-place confirmation

Every action that needs recent reauthentication (password and login-method changes,
username/email changes, account deletion, guild ownership transfer and deletion,
instance-role changes) is refused by `store::recent` with `Failure::Reauthenticate`:
HTTP 403 `forbidden`, message "Confirm your identity to continue", and
`ApiError.reauthenticate = true` (omitted from the wire when false, so older clients
see an ordinary 403). The server refuses before changing anything, and only after
every check that a confirmation cannot fix: ownership, the target account being
verified and a member, revisions, input validation, a name or email already in use,
and the new owner's limits. Those fail with their own plain error and no flag, so
nobody is asked for a password for an action that would fail anyway.

The UI never asks ahead of time. `account_client::api_request` recognizes the flag and
awaits the prompt registered by `app/reauth.rs`: a stacked modal dialog that asks for
the current password, or offers **Confirm with Google** for linked accounts. Requests
that hit the flag while the dialog is open share its outcome. On success
(`reauthenticate` or a completed Google confirmation) the original request is sent
once more with the same body, so the action the person started just finishes; on
cancel it fails with "Identity not confirmed, so nothing was changed.", and drafts
(a typed new password, a new username or email, instance-role edits) stay in place
instead of being reloaded; the identity editors and confirmation dialogs report the
cancellation in the status bar, not as an error (a confirmation dialog closes). A
request is retried at most once; if the server still asks for confirmation (it
expired meanwhile), the action fails with "Your confirmation is no longer valid for
this change, so nothing was changed. Try again." and the person simply repeats it.

The retry runs only on the session that was refused, enforced by the server. A
desktop or admin token cannot change, but in the web client another tab can replace
the session cookie while the prompt is open. So the refusal names its session
(`ApiError.session`; session ids are not secret, they are listed among the
account's sessions), and the web client's retry sends it back in
`x-thiscord-retry-session` (`RETRY_SESSION_HEADER`). The cookie is resolved into the
request's bearer credential once, at the request boundary, and
`auth::retry_binding` compares that session with the named one before any handler
runs: a retry arriving on any other session (or naming an invalid one) gets 409
"This browser signed in again while you were confirming, so nothing was changed".
The check fails closed: when the current session cannot be looked up (database
unavailable) the retry gets 503 instead of reaching the handler; only a missing or
invalid credential passes on, and every handler refuses that itself.
The confirmation is bound the same way: the prompt receives the refused session
(`account_client::confirm_identity`), and both the password check (`reauthenticate`)
and the start of a Google confirmation (`google_start`, and its redemption) name it
in the same header. So if another tab replaced the cookie while the prompt was open,
the confirmation itself gets the 409 above and the replacement session is never
marked as recently confirmed (`backend/tests/accounts.rs` covers both the refused
and the matching case). A confirmation always applies to the session that sent it,
so a retry on a session that was not confirmed would also be refused again. Each opening of the
prompt is its own round: a password or Google check still in flight when the prompt
is cancelled is ignored and never confirms a later prompt.

Starting a Google link (`google_start`, purpose `link`) is rebuilt rather than resent:
on desktop, confirming with Google replaces the loopback callback, so the link starts
again with a freshly prepared one, bound to the refused session like any retry.
Linking checks recent reauthentication again when Google's answer is redeemed
(`google_complete`). If the confirmation lapsed while the person was at Google, the
attempt itself opens the prompt (not the generic request helper), so a Google
confirmation, which runs its own attempt with its own ticket, cannot make the link
look cancelled: once confirmed, the link attempt takes its ticket back and redeems
it again, bound to the refused session. The backend makes that possible: when only
the confirmation lapsed, `google::complete` rolls the link back and returns the
refusal with the attempt still ready (still bound to its browser cookie or loopback
secret and to its expiry), instead of failing the attempt as it does for other
refusals. A second refusal reports that nothing was
changed.
Every Google attempt has a sequence number that cancelling advances, so a start
still in flight when the person cancels releases its ticket (`google_cancel`)
instead of opening the browser. An attempt cleans up only what it owns: it releases
its own ticket (unless it was redeemed), clears the visible ticket and link only if
they are still its own, and stops the desktop loopback only while it is still the
newest attempt, so a cancelled or superseded attempt never disturbs a newer one.
A wrong password stays in
the dialog as "That password isn’t right. Try again." with the field cleared and
refocused. The backend answers a wrong password and an ended session with the same
401, so on a 401 the dialog asks for the current account (`AccountRequest::Current`):
if that is refused too, the session itself ended (signed out or revoked elsewhere),
and the dialog says "You’re signed out on this device, so this can’t be confirmed.
Sign in again, then try the change once more." instead of blaming the password, with
a **Sign in again** button in place of **Confirm and continue** that closes the
dialog (the change is not made) and clears this window's dead session, which
returns to the sign-in screen.
Passwords are only held in the dialog's signal until it closes.
When the dialog closes (confirmed or cancelled), focus returns to the control that
asked for it once that control is enabled again, even though the browser had
already moved focus into the dialog or dropped it while the action was busy. If
the finished action removed that control (an inline username or email editor
closes after saving), focus goes to the button that opened the editor.

### Confirming identity with Google

**Confirm with Google** (`google_start` with purpose `reauthenticate`) is how an
account without a password proves it is still its owner before changing login
methods, email or username, or deleting the account. It succeeds only when all
of these hold:

- the person completes a new Google sign-in, and the ID token Google returns was
  issued (`iat`) within the last five minutes, the same window as an attempt and
  as recent reauthentication, and at most 60 seconds ahead of the backend's clock
  (checked at the provider callback, when the token is verified);
- the attempt is bound to the browser or desktop app that started it (see
  [Attempt binding](#attempt-binding));
- the session that started it is still valid when it completes, and only that
  session is marked as recently reauthenticated;
- the Google account chosen is the one already linked to this Thiscord account.
  Any other Google account is refused with "Google confirmation failed. Choose
  the Google account that is linked to this Thiscord account and try again".

It does not check when Google last authenticated the person (for example, when
they last entered their Google password). OpenID Connect's `auth_time` claim
would say that, but Google sends it only when it is
requested through a separate claims setting, which this client does not use, and
Google does not document `max_age` or a `prompt` value that forces a new login.
An earlier version required `auth_time`, so every Google confirmation failed. The
owner accepted the resulting weakness: someone at a computer that is already
signed in to the linked Google account, with access to the Thiscord session, can
confirm without knowing any password. A stolen Thiscord session (its token) alone
still cannot: the thief would have to sign in to the linked Google account
themselves, and forwarding their attempt's Google link to the account's owner
fails because the attempt is bound to the thief's browser or app.

Each purpose reports its own failure text: login keeps "Google sign-in failed. If
the email already has an account, sign in there first and link Google", which
released clients translate; linking reports "Connecting Google failed. A Thiscord
account can have only one Google account, and a Google account can belong to only
one Thiscord account".
Clients released before these two texts existed show them in English, or the
generic "Check the information you entered." in Turkish.

## Session model and desktop storage

- Random 256-bit bearer tokens; only SHA-256 token hashes persist in PostgreSQL.
- Absolute expiry: 30 days. Idle expiry: seven days. Rotation does not extend either
  deadline; it happens on desktop restore and is also an explicit API operation.
- A consumed token cannot be reused; replay revokes that device's session, including
  its replacement token. Rotation is serialized. A lost rotation response requires
  signing in again. Do not reuse one device token across independent app instances.
- Voice permission refreshes revalidate the token already accepted at join/resume
  ingress. A rotated retained token closes the old voice connection and its bots
  without revoking the replacement session. HTTP requests and new socket
  handshakes still enforce replay revocation.
- If chat authentication fails and a bounded HTTP account check confirms 401,
  the client clears that session and returns to sign-in instead of retrying it
  forever. Network failures, rate limits and service failures remain retryable;
  a stale socket response cannot clear a newer login.
- Desktop startup with a saved token shows the loading splash, not the login form,
  while it rotates the session. Only a definitive refusal (401 or another client
  error except 404/405, `session_restore::refused`) shows the login form; a 401 also deletes the
  saved token. When the server cannot be reached (no or invalid answer, rate limit, 5xx, 404/405), or
  a rotation has no answer after 10 s (it is still awaited, never resent, since a
  resend could replay the rotated token), the app shows "Can't reach Thiscord.
  Retrying…" and retries after 2 s, doubling to one minute, with **Retry** and
  **Sign in with another account** (deletes the saved
  token and best-effort logs it out; a rotation that completes afterwards is
  logged out too).
- Up to 20 active devices. New logins evict the oldest when that limit is reached.
- Windows Credential Manager, macOS Keychain and Linux Secret Service store desktop
  tokens using Rust [`keyring`](https://docs.rs/keyring/3.6.3/keyring/). Linux requires
  an unlocked Secret Service (e.g. GNOME Keyring/KWallet) and a session D-Bus.
- macOS Keychain items trust the signing requirement of the build that created
  them. Reading one created under another requirement prompts for the login
  password; deleting, adding and in-place modification do not. On macOS the
  client therefore reads the token once, then deletes and re-adds the same item
  as the running build's own, so a single **Allow** suffices and later launches do
  not prompt. Releases keep one stable requirement (see
  [releases](releases.md#stable-macos-signing)), so updates read it silently. A
  denied read fails without retrying, like other credential-store failures.
- The `/app` web client receives its session only as an `HttpOnly`, `Secure`,
  `SameSite=Strict` `__Host-thiscord_session` cookie, issued only to origins in
  `ALLOWED_ORIGINS`; response bodies carry an empty token. See [web.md](web.md).
  The `/admin` dashboard and ordinary browser preview keep bearer tokens only in
  memory. There is no localStorage/plaintext or JavaScript-readable persistence.
  Credential-store failures are shown; the current window can continue
  without persistent storage. Store keys are scoped to the compiled backend URL.
- Logout tries server revocation and clears local credentials. If unreachable,
  the UI reports that server revocation was not confirmed.

Account APIs require HTTPS outside loopback development. Bearer headers are not
ambient cookies, so cross-origin forms cannot authenticate mutations. The web
client's session cookie is ambient, so the backend honors it only when the request
`Origin` is in `ALLOWED_ORIGINS`, or for GET/HEAD without `Origin`; otherwise the
request is anonymous, and an explicit bearer header always wins. CORS permits
only configured origins and the Authorization/Content-Type headers, without credentials.

Per-address rate limits (account API, email verification and browser password
reset) count the TCP peer, through one helper in `backend/src/client_ip.rs`. The
`CF-Connecting-IP` header names the client only when the peer is inside
`TRUSTED_PROXY_CIDRS` (comma-separated CIDRs read at startup; an invalid entry, a
`/0` or a range with host bits fails startup). A missing, repeated or malformed
header from such a peer counts against the proxy's own address, never against
header text. `X-Forwarded-For` and headers from any other peer are ignored. When
the variable is unset, clients behind a proxy share the proxy address's budget.
IPv4-mapped IPv6 peers count as IPv4. IPv6 clients count per /64, so a host cannot
gain budgets by rotating addresses inside its prefix; devices sharing one /64 share
a budget, like devices behind one IPv4 NAT. See [vps.md](vps.md) for production.

Argon2id uses the RustCrypto default v19 parameters (19 MiB, two iterations, one
lane), random salts and a maximum of four concurrent account blocking workers.
PostgreSQL rate counters survive restarts: 180 account requests/IP/minute, 30
sensitive operations/IP/minute, six registration/login/recovery attempts per
normalized identifier/minute, and six password reauthentications per account/minute
across all its sessions, so a stolen session cannot guess the password at the
per-address rates. Limits apply to successes and failures; HTTP 429
includes `Retry-After: 60`. Request bodies are limited to 16 KiB. Tokens and
password request types deliberately lack `Debug` implementations.

## API and checks

`POST /api/v1/account` takes the tagged `AccountRequest` from
`shared/src/account.rs`, such as `{"action":"current"}`, with
`Authorization: Bearer <token>` for authenticated actions. `AccountResponse` has a
`result` tag; failures use the shared `ApiError` with request ID. Responses are
`Cache-Control: no-store`. OAuth callback queries are excluded from request logs.

Run backend/shared tests in WSL with `--include-ignored` and a dedicated
`TEST_DATABASE_URL`. They create/drop only random schemas. Tests cover real
PostgreSQL migrations, credentials, verification/reset replay, browser reset links
and backup-code equivalence, verification links under each kind of request
(navigation, no Fetch Metadata, subresource, prefetch, HEAD, fallback form; for
first verification and email changes), per-inbox mail limits, linking only with a
verified email, reset cancelling a pending email change, validation, expiry/resend, session rotation,
expiry/revocation, reauthentication, throttling, deletion, callback cancellation
and OAuth failures. Signed offline OIDC fixtures exercise token validation;
the RSA fixture key is deliberately public and never used by the application.
`google_attempts_complete_only_where_they_started` drives the real callback with
that offline provider for all three purposes: desktop attempts cannot be redeemed
with the ticket alone or a wrong secret (and are not consumed), and succeed once
with the loopback's secret; browser callbacks without the attempt's own cookie are
refused and never become ready. A live Google sign-in still needs a manual check.

Native callback tests run in the desktop CI matrix. The optional
`credential_store_round_trip` test needs an unlocked OS store and uses a separate
test-only service entry, removed afterwards. Resend request construction and provider
failures are tested against a local mock, without sending real emails. Google consent,
live Resend/SMTP delivery and
desktop browser/credential prompts on each OS still need live acceptance checks
with the configured providers. Compilation does not establish macOS runtime behavior.

## Session checks and activity

Routine authorization rechecks the account and session under compatible `FOR SHARE`
locks for the action transaction, in account-then-session order. Credential/identity
changes, rotation, deletion and revocation retain exclusive account/session locking.
Token activity is read after the session lock is acquired so a concurrent rotation
cannot authorize a previously active token. Replay revocation still commits in its
own transaction even when the requesting action fails.

Successful authentication refreshes `last_seen_at` at most once per five minutes,
using an exclusive session lock only on that slow path (or for replay revocation).
Recent checks do not write activity timestamps. The seven-day idle cutoff therefore
uses coalesced activity and can expire a session up to five minutes earlier than
its last request; the absolute expiry is unchanged. Expired/revoked sessions are
never revived by an activity refresh.
