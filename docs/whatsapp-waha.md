# WhatsApp alerts via WAHA (unofficial, opt-in)

Status: spike. Off by default. Single-church deployments only.

RoomLog can send WhatsApp messages through a self-hosted
[WAHA](https://github.com/devlikeapro/waha) sidecar on its GOWS engine.
WAHA pairs as a WhatsApp linked device (like WhatsApp Web) on a spare
church number. There are no per-message fees.

> **Read this first.** This is not Meta's official WhatsApp Business
> Platform. Automating a normal WhatsApp account this way is against
> WhatsApp's terms, and the number can be restricted or banned without
> warning and without a real appeal. Use a spare prepaid SIM and a cheap
> phone kept for pairing. Never use the church's main published number
> and never use a volunteer's personal number. RoomLog keeps working in
> the browser if WhatsApp dies: the database, not WhatsApp, is the record.

## What it does

* **New-request alerts.** When the public forms create a room booking or
  an equipment loan, staff with the matching role (Room bookings or
  AV & loans, admins included) and a saved WhatsApp phone get a short
  alert with a link back to the request in the console.
* **Equipment asks.** On a pending loan that is short, "Who to ask" gains
  a **WhatsApp ask** button per date. The group's point of contact gets
  one message and replies **YES** or **NO** (quoting the message). YES
  records exactly what the console's "Agreed" button records; NO is
  noted and changes nothing. RoomLog replies to confirm either way.
* Nothing else. Nobody approves a booking or a loan from WhatsApp:
  those decisions need the clash and shortfall checks the console shows.

Replies are matched by the quoted message. A bare YES or NO also works
when that person has exactly one pending ask; with several, RoomLog asks
them to quote the right one. Group chats are ignored. Duplicate webhook
deliveries are ignored. Asks expire when the loan leaves `pending`, and a
late YES then changes nothing.

Only people who agreed to WhatsApp contact should have numbers saved.
Removing a staff member's phone (Users) or a group contact's phone stops
future messages to them.

## Requirements

* A single-church RoomLog (no `DATA_DIR`, no cluster). With many
  churches, `WAHA_URL` is logged and ignored.
* Docker for WAHA, or your own WAHA install reachable by RoomLog.
* A spare SIM in a phone with WhatsApp, kept by someone who can re-scan
  a QR code when the session drops. The phone must open WhatsApp from
  time to time or linked devices are signed out.
* Phone numbers in international format everywhere (`+447700900123`).
  Staff numbers are validated on save; group contact numbers are checked
  when an ask is sent.

## Quick start (Docker Compose)

In `deploy/.env`, next to `DOMAIN`, set real secrets and turn it on:

```ini
WAHA_URL=http://waha:3000
WAHA_API_KEY=<long random string>
WHATSAPP_WEBHOOK_SECRET=<another long random string>
WHATSAPP_PUBLIC_BASE_URL=https://rooms.example.org
WAHA_DASHBOARD_USERNAME=waha
WAHA_DASHBOARD_PASSWORD=<long random string>
```

Then:

```sh
cd deploy
docker compose --profile whatsapp up -d
docker compose logs -f roomlog waha   # RoomLog creates the WAHA session on start
```

Pair the spare number. WAHA only listens on the server's loopback, so
tunnel in from your own machine and open the dashboard:

```sh
ssh -L 3000:localhost:3000 <server>
# then http://localhost:3000 in a browser
```

In the dashboard, start session `default` if it is not running and scan
its QR code with the spare phone (WhatsApp → Linked devices). Check
**Settings → WhatsApp (WAHA)** in RoomLog: the session should read
`WORKING`.

Finally, in RoomLog: save a WhatsApp phone on each staff account that
should get alerts (Users), and set each regular group's contact phone in
international format (Groups). Send a test public loan request, then use
**WhatsApp ask** on its "Who to ask" card and reply YES from the
contact's phone.

RoomLog creates the WAHA session on first start with a webhook pointing
at `WHATSAPP_WEBHOOK_URL` (inside Compose, `http://roomlog:8080/...`).
If a session already exists with the wrong webhook, fix it in the WAHA
dashboard or delete it and restart RoomLog. The Compose file also sets
WAHA's global webhook env vars, so a dashboard-created session delivers
events too.

## Without Compose

Run WAHA next to a normal RoomLog and point RoomLog at it:

```sh
docker run -d --name waha --restart unless-stopped -p 127.0.0.1:3000:3000 \
  -v waha-sessions:/app/.sessions \
  -e WHATSAPP_DEFAULT_ENGINE=GOWS \
  -e WAHA_API_KEY=<long random string> \
  -e WHATSAPP_HOOK_URL=http://host.docker.internal:8080/api/whatsapp/webhook \
  -e WHATSAPP_HOOK_EVENTS=message,session.status \
  -e "WHATSAPP_HOOK_CUSTOM_HEADERS=X-RoomLog-WhatsApp-Secret:<webhook secret>" \
  devlikeapro/waha

WAHA_URL=http://127.0.0.1:3000 WAHA_API_KEY=<same key> \
WHATSAPP_WEBHOOK_SECRET=<webhook secret> \
WHATSAPP_PUBLIC_BASE_URL=https://rooms.example.org \
ADMIN_PASSWORD=... ./roomlog
```

WAHA must be able to reach RoomLog's webhook URL. Two processes on one
host need the host address (above), not `127.0.0.1` from inside the
WAHA container.

## Configuration

| Environment variable | Default | Meaning |
|---|---|---|
| `WAHA_URL` | *(off)* | WAHA base URL. Setting it turns WhatsApp on (single-church only) |
| `WAHA_API_KEY` | empty | Sent as `X-Api-Key`; must match WAHA's key |
| `WAHA_SESSION` | `default` | WAHA session (one WhatsApp number) |
| `WHATSAPP_WEBHOOK_SECRET` | empty | Required `X-RoomLog-WhatsApp-Secret` webhook header. Empty refuses every webhook |
| `WHATSAPP_WEBHOOK_URL` | unset | Where WAHA delivers events; used when RoomLog creates the session |
| `WHATSAPP_PUBLIC_BASE_URL` | empty | Public origin for console links in alerts; empty sends paths only |
| `WAHA_PROXY` | unset | WAHA session proxy (`host:port`) when the server reaches the internet only through an HTTP proxy |

Outbound texts queue in `whatsapp_outbox` inside the church database in
the same transaction as the request that caused them. A background
thread drains the queue every two seconds, retries a failed send up to
five times with backoff, then marks it `failed`. Settings shows queued
and failed counts; admins can inspect `GET /api/whatsapp/outbox` and
force a round with `POST /api/whatsapp/flush`.

## Staying safe

* Keep port 3000 private. The dashboard, Swagger and API can send as the
  church and read its chats. Loopback plus an SSH tunnel is the model;
  never put WAHA behind the public Caddy site.
* Treat the `waha-sessions` volume as account keys, because it is:
  back it up with the database, keep both off public shares, and delete
  the linked device from the phone if a server is retired.
* Keep the WhatsApp number boring: no unrelated chats on it, because
  WAHA (and anyone with its API key) can read them.
* Change every `roomlog-change-me` default in the Compose file before
  pairing a real number.

## When it breaks

* **Session `SCAN_QR_CODE` or `FAILED`** (Settings → WhatsApp): open the
  dashboard and pair again. Queued messages send once it is `WORKING`.
* **Alerts stop but RoomLog is fine:** check `docker compose logs waha`
  and the outbox's `last_error`. A WhatsApp update sometimes needs a
  newer WAHA image: back up `waha-sessions`, `docker compose pull waha`,
  restart, and send a test before relying on it again.
* **Number banned or restricted:** there is no fix RoomLog can apply.
  Delete the WAHA session, pair a new spare SIM, and tell volunteers the
  sender number changed. Pending asks from the old number should be
  re-sent from the loan page.
* **YES did nothing:** the loan must still be pending, the reply must
  come from the contact's own number, and with several pending asks it
  must quote the right message. The loan page shows each ask's status.

