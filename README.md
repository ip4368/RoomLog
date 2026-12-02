# RoomLog: church rooms, AV equipment & loans

A small self-hosted service for a church office and AV team:

* One place for **room bookings**. Anyone can see what's already booked and request a room;
  the church office approves. Approving *is* recording it, so the calendar can't fall behind
  and the room can't be double-booked by accident.
* Record **what equipment lives in each room**.
* Record **church events** (regular or one-off) and the **minimum equipment each needs to stay in its room**.
* Give external **event organisers a form** to request a loan. The system works out
  whether the gear can be lent **without affecting regular church users**, and
  **which room to collect each item from**.
* If there isn't enough, it tells the AV lead **which regular group to ask** (and
  their point of contact) to manage with less on specific dates, and drafts the message.

It is a single Rust binary (axum + SQLite) with an installable PWA frontend built in.

## Quick start

```sh
cargo build --release

# Optional: load sample rooms, equipment, groups and events to try it out
DATABASE_PATH=roomlog.db ./target/release/roomlog seed-demo

ADMIN_PASSWORD='choose-a-good-password' DATABASE_PATH=roomlog.db ./target/release/roomlog
# → http://localhost:8080
```

After logging in, set your church's **time zone** under **Settings** (it offers your
browser's). Until you do, RoomLog uses the server's, which on most servers and in containers is UTC.

### Running it on a server

* **Docker, with HTTPS:** `deploy/docker-compose.yml` runs RoomLog behind
  [Caddy](https://caddyserver.com/), which gets the certificate for you. Point your domain at
  the server, then in `deploy/` create a `.env` file with `DOMAIN=rooms.example.org` and
  `ADMIN_PASSWORD=...` and run `docker compose up -d`. The database lives in the
  `roomlog-data` volume. Run admin commands with
  `docker compose exec roomlog roomlog reset-password admin`.
* **Docker on its own:** `docker build -t roomlog .`, then
  `docker run -p 8080:8080 -v roomlog-data:/data -e ADMIN_PASSWORD=... roomlog`.
* **systemd, no containers:** see the instructions at the top of `deploy/roomlog.service`.

| Environment variable | Default        | Meaning                                                       |
|----------------------|----------------|---------------------------------------------------------------|
| `ADMIN_PASSWORD`     | *(first run)*  | Creates the first staff account, `admin`, with this password (min 8 chars). Ignored once accounts exist. |
| `DATABASE_PATH`      | `roomlog.db`   | SQLite file. Back this file up (it's the whole system). Before a new version upgrades it, a copy of the old file is saved next to it as `<file>.v<N>-backup-<time>`. |
| `BIND`               | `0.0.0.0:8080` | Listen address                                                |
| `COOKIE_SECURE`      | off (on when hosting many) | Set to `1` when served over HTTPS (recommended)   |
| `REQUIRE_ADMIN_2FA`  | off            | `1`: admins must turn on two-factor sign-in before they can do anything else |
| `OPERATOR_NAME`, `OPERATOR_PRIVACY_URL`, `OPERATOR_TERMS_URL`, `OPERATOR_DPA_URL` | *(unset)* | Who runs the service, and links to their privacy notice, terms and data processing agreement (templates in `docs/legal/`). Shown in each church's privacy notice and, when hosting many, at sign-up |
| `OPERATOR_TERMS_VERSION` | `2026-12` | The "Version" line of those terms and agreement. When it changes, each hosted church's admins are asked to accept the new version |
| `TRUST_PROXY`        | `auto`         | Whose `X-Forwarded-For` to believe when working out a visitor's address (for rate limits). `auto`: only from the same machine or a private network, i.e. your own reverse proxy. `always` or `never` to override. |
| `LOG_FORMAT`         | text           | `json` for one JSON object per line. Logs hold coarse addresses and church names, not people's details; the Compose files rotate them (30 MB at most), and `deploy/roomlog.service` says how to limit the journal |
| `RUST_LOG`           | `info`         | Log detail, e.g. `debug` or `roomlog=debug,info`              |

### Hosting many churches

One RoomLog server can also host many churches, e.g. for a diocese or network, or as a service.
Each church gets its own address (`grace.rooms.example.org`) and its own database file; churches
never see each other's data. A church's file is the same as a self-hosted `roomlog.db`, so a church
can move between a shared server and its own in either direction.

Set `DATA_DIR` (instead of `DATABASE_PATH`) and `BASE_DOMAIN`:

```sh
export DATA_DIR=/var/lib/roomlog BASE_DOMAIN=rooms.example.org
roomlog church create grace "Grace Church"           # asks for the `admin` password
roomlog church import hope ./roomlog.db "Hope Chapel"  # bring in a self-hosted church
roomlog                                              # serve them all
```

For local testing, `BASE_DOMAIN=roomlog.localhost` works without DNS: browsers send
`grace.roomlog.localhost` to your own machine.

| Environment variable | Default  | Meaning |
|----------------------|----------|---------|
| `DATA_DIR`           | *(unset)* | Where the churches live: `control.db` (the list of churches), `churches/<id>.db`, `backups/` (copies made before upgrades, newest two per church, at most 30 days) and `trash/` (copies of deleted churches, 30 days) |
| `BASE_DOMAIN`        | *(required)* | Churches are at `<address>.BASE_DOMAIN`. `BASE_DOMAIN` itself shows sign-up or a short notice |
| `SIGNUP`             | `closed` | `open` lets anyone create a church at `https://BASE_DOMAIN` (limited per visitor). Otherwise use `roomlog church create` |
| `MAX_OPEN_CHURCHES`  | `10000`  | Databases kept open at once; idle ones beyond this are closed (and reopened when needed). Each open church uses about 230 KB and 3 open files; RoomLog raises its open-file limit as far as the system allows, and keeps fewer open if that isn't enough. Above about 20,000 per process, opening churches gets slow |

Commands (all safe while the server is running):

* `roomlog church list`, `church create <address> <name> [--demo] [--time-zone <zone>]`,
  `church import <address> <file> <name>`, `church suspend|resume <address>`,
  `church delete <address> --yes` (a copy stays in `trash/`, and in `REPLICA_URL`, for 30 days;
  then RoomLog removes them).
* `roomlog church contacts`: each church's data-protection contact and the terms it accepted,
  e.g. to tell them all about a breach (`docs/data-protection/breach-runbook.md`).
* `roomlog backup <file> --church <address>`; likewise `reset-password` and `seed-demo`.
* `roomlog migrate-all [--sample <n>] [--jobs <n>]`: churches are upgraded when they're next
  used after a new release; this does it for all of them now (or a random sample first).

Each church's admins can download all of its data (Settings → *The church's data*), and close
the church (Settings → *Close this church*): it stops at once, can be reopened by the operator
(`church resume`) for 30 days, and is then deleted with all its copies. When anyone can sign up,
churches accept the operator's terms and give a data-protection contact; set `OPERATOR_*` above
and see `docs/legal/` and `docs/data-protection/` for what the operator needs in place.

With Docker: `deploy/multi/` has a Compose file and a Caddyfile that gets each church's
certificate on its first visit. That suits tens of churches; for more, use a wildcard
certificate (see the comments in that Caddyfile).

### Running a cluster

For more churches than one server should hold (roughly 10,000 in use at once per server process),
or to keep going when a server fails, run RoomLog as a cluster. It's the same binary in three roles:

| Role | Run | Does |
|---|---|---|
| Control service | `roomlog control` (one) | Keeps the list of churches and which node serves each. No church data |
| Node | `roomlog node` (two or more) | Serves the churches it's given |
| Router | `roomlog router` (one or more, behind your HTTPS proxy or load balancer) | Sends each request to the right node |

Every church is served by exactly one node. Nodes copy every change to `REPLICA_URL`, which is
also how churches move: the next node starts from the newest copy.

* **A node fails:** after 15 seconds without hearing from it, its churches go to the other nodes,
  which carry on from the newest copies. Up to the last few seconds of changes can be lost (see
  "Continuous copies").
* **Moving a church** (`cluster move`, or `cluster drain <node>` before maintenance): it pauses for
  a second or two; requests made meanwhile wait, then succeed. Nothing is lost.
* **The control service is down:** nothing moves, and churches keep working for reading. After 10
  seconds nodes refuse changes until it's back, because a node can't tell a control service that's
  down from being cut off itself (in which case its churches may already be elsewhere). Its list
  is copied to `REPLICA_URL` too, so it can be restarted anywhere.
* Keep nodes and the control service on a private network: only routers should be reachable from
  outside. Traffic between them is plain HTTP and carries church data, so the network must be
  private and encrypted: one cloud VPC, or a WireGuard (or Tailscale) mesh between servers in
  different places. Encrypt the servers' disks too, as most clouds do by default.

```sh
# Everywhere:
export CLUSTER_SECRET=<the same random string, 24+ characters> CONTROL_URL=http://10.0.0.2:7070
export REPLICA_URL=s3://my-bucket/roomlog AWS_ACCESS_KEY_ID=... AWS_SECRET_ACCESS_KEY=...
export BASE_DOMAIN=rooms.example.org

DATA_DIR=/var/lib/roomlog roomlog control                                       # on 10.0.0.2
NODE_ID=node1 NODE_ADDR=http://10.0.0.5:8080 DATA_DIR=/var/lib/roomlog roomlog node  # on each node
roomlog router                                                                  # behind Caddy

roomlog cluster create grace "Grace Church"
roomlog cluster nodes; roomlog cluster list
roomlog cluster contacts             # each church's data-protection contact
```

`tools/cluster-demo.sh` runs a whole cluster on one machine and checks all of the above, including
killing a node, freezing one, and stopping the control service.

| Environment variable | Used by | Meaning |
|---|---|---|
| `CLUSTER_SECRET` | all | Shared secret for talking to the control service |
| `CONTROL_URL` | nodes, routers, `cluster` commands | e.g. `http://10.0.0.2:7070` |
| `NODE_ID` | nodes | Unique name (defaults to the host name) |
| `NODE_ADDR` | nodes | How routers reach this node, e.g. `http://10.0.0.5:8080` |
| `DATA_DIR` | control, nodes | The control service's list; a node's working copies |
| `REPLICA_URL` | nodes (required), control | See "Continuous copies" |
| `BASE_DOMAIN`, `SIGNUP`, `MAX_OPEN_CHURCHES` | nodes, routers | As when hosting many churches on one server |

### Backups

The database file is the whole system. `roomlog backup <new-file>` writes a consistent copy,
even while RoomLog is running (e.g. from cron:
`DATABASE_PATH=/var/lib/roomlog/roomlog.db roomlog backup /backups/roomlog-$(date +%F).db`;
with Docker: `docker compose exec roomlog roomlog backup /data/backup.db`). Keep copies off the
server. To restore, stop RoomLog and put the copy in place of the database file. When RoomLog
stops normally it folds its write-ahead log back into the file, so a stopped database is a single
file you can just copy.

`roomlog check-database <file>` checks that a file is an undamaged RoomLog database this version
can use, without changing it. Importing a church runs the same check.

### Continuous copies (replication)

Set `REPLICA_URL` and RoomLog copies the database somewhere else a couple of seconds after every
change: to S3 or an S3-compatible service (Backblaze B2, Cloudflare R2, MinIO, ...), or to a
directory such as a mounted network drive. Each copy is a complete database, so you can go back to
any of them. It works the same whether you host one church or many.

```sh
export REPLICA_URL=s3://my-bucket/roomlog AWS_ACCESS_KEY_ID=... AWS_SECRET_ACCESS_KEY=...
# S3-compatible services also need S3_ENDPOINT, e.g. https://<account>.r2.cloudflarestorage.com
roomlog replicate-all            # first copy of everything (also happens on first start)
roomlog snapshots                # list the copies (add --church <address> when hosting many)
roomlog restore old.db --at "2026-11-20 14:00"   # the newest copy at or before then (UTC)
roomlog restore-drill            # prove the newest copy restores (e.g. weekly from cron)
```

* Copies are made once a church has been quiet for 2 seconds, or at most 10 seconds after its
  first unsaved change, so losing the server loses at most the last few seconds. Stopping RoomLog
  normally copies everything first, and so do admin commands that change something.
* **If the database file is missing when RoomLog starts** (or, when hosting many, when a church is
  first used), it restores the newest copy automatically. A new server with an empty disk and the
  same `REPLICA_URL` picks up where the old one left off.
* RoomLog keeps the newest 10 copies of each church, plus the newest of each day for 30 days.
  A deleted church's copies are removed 30 days after it's deleted (at once for a church that
  closed itself, as it already had 30 days to change its mind).
* **Encrypt the copies** with `REPLICA_KEY` (`openssl rand -hex 32`): each is sealed with
  AES-256-GCM before it leaves the server, so the storage provider can't read it. Keep the key
  safe, and somewhere other than the copies: without it they can't be restored. Older,
  unencrypted copies still restore.
* **Restoring brings back nothing that was erased:** RoomLog keeps a list of what people deleted
  (no details, just which rows), and `restore` applies it to the older copy.
* A copy nobody has restored is a guess. `roomlog restore-drill` fetches the newest copy into a
  scratch directory, checks it, upgrades it as this version would, and compares its contents with
  the live database, which it only reads. It exits non-zero if anything fails, so cron can alert.
* The bucket must exist already. Give RoomLog's key permission to list, read, write and delete in
  it, and nothing else.

| Environment variable | Default | Meaning |
|----------------------|---------|---------|
| `REPLICA_URL`        | *(off)* | `s3://<bucket>/<prefix>` or `file:///<absolute path>` |
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN` | | S3 credentials |
| `S3_REGION`          | `us-east-1` | Required when hosting many churches or a cluster, to a UK or EU region (e.g. `eu-west-2`), so you know where church data is kept |
| `REPLICA_KEY`        | *(off)* | 64 hex characters: encrypts the copies |
| `S3_ENDPOINT`        | AWS     | For S3-compatible services (uses path-style addresses) |
| `REPLICA_JOBS`       | `4`     | Copies made at the same time |

### Health checks and limits

* `GET /healthz` answers `ok` while the process is up; `GET /readyz` also checks the database.
  `roomlog healthcheck` does the same from the command line (the Docker image uses it).
* To slow down password guessing and spam, each address gets 10 login attempts and then one
  every 30 seconds. Each username gets 10 failed logins, then one a minute, from anywhere. Each
  address can send 5 public loan or booking requests, then one every 6 minutes, and a generous
  number of availability checks. Over the limit, people see "please wait" and how long.

> **Upgrading from Quippy:** the project was renamed. If `DATABASE_PATH` isn't set and only
> the old `quippy.db` exists, RoomLog keeps using it (and says so at startup); rename the file to
> `roomlog.db` when convenient. The shared password is replaced by individual staff accounts:
> on first start your existing `ADMIN_PASSWORD` becomes the `admin` account's password. Log in
> as `admin` and add everyone else under **Users**.

> **Going back to a release from before equipment kinds:** that upgrade drops the old
> `category` column. With RoomLog stopped, `python3 tools/downgrade_v3_to_v2.py roomlog.db`
> restores the version 2 layout (each model's category becomes its top-level kind). It refuses
> if any request or need asks for "any of a kind", since version 2 can't express that.

### Staff accounts

Each staff member has their own login. Roles decide what they can change (everyone logged in can
see everything, and edit rooms, groups and church events):

| Role            | Can                                                  |
|-----------------|------------------------------------------------------|
| **Admin**       | Manage staff accounts and settings, and everything below |
| **Room bookings** | Approve, decline and manage room bookings          |
| **AV & loans**  | Equipment, stock, equipment loans and "manage with less" agreements |

The name of whoever approves or declines a request is recorded on it.

**People control their own information** (see `docs/gdpr-plan.md`):

* **Organisers**, on each request's status page: see the details held, **correct** them,
  **download** them, or **delete** them (the request becomes "Booking #12" from "Removed", and
  the link stops working; the room and equipment record stays). For a booking that's still to
  happen, or equipment not yet collected, deleting cancels it; equipment that's out can be
  deleted once it's back. The home page downloads or forgets every request saved on that device.
* **Staff**, under Settings → *Your account*: correct their name and email, **download** their
  data, or **delete** their account (requests they decided then show "Former staff member").
  The last admin can't.
* **Pausing** (keeping someone's details but not using them, e.g. while a correction is checked
  or for a legal claim) is done by an admin on request, under Settings → Data requests: staff then
  see "Paused at the organiser's request" instead of the details, and can't decide or change the
  request until it's resumed. An admin can turn off a staff member's login under Users.

Each download says who holds the data, why, who sees it, how long it's kept and what the person
can do about it. Locked out? Run
`roomlog reset-password <username>` on the server (it reads the new password from stdin; it also
turns two-factor sign-in off).

**Privacy and security, for admins** (Settings):

* **Data protection:** the church's contact for privacy questions, and how long details are kept.
  Organisers' details are removed **12 months** after a request ends (declined, cancelled,
  returned, or its last date), leaving a depersonalised room and equipment record; the activity
  log is kept 12 months. RoomLog does this itself each day. The church's **privacy notice**, built
  from these settings, is at `/privacy` and linked from every form.
* **Data requests:** find everything held about someone (by email, phone or name), download it
  for them, erase it, pause it, or put it on hold so the clean-up keeps it (e.g. for a dispute).
  `roomlog person find|export|erase` does the same from the server. See
  `docs/data-protection/rights-requests.md`.
* **Activity:** who signed in, changed accounts or settings, exported data or acted on requests,
  with coarse addresses (the last part removed).
* **Two-factor sign-in** with an authenticator app, and recovery codes, under *Your account*,
  where staff also see and sign out their devices. Turning it off, or making new recovery codes,
  needs the password and a code. Sessions end after 7 days unused, and the database keeps only a
  hash of each session's token, so a copy of it can't be used to log in.
* Wherever RoomLog asks for your password again (downloading the database, deleting your
  account, closing a church, changing two-factor sign-in), wrong guesses count against the same
  limits as failed logins.
* Phone numbers and emails are shown only to staff whose role needs them: room-booking
  organisers' to Room bookings; loan organisers' and groups' to AV & loans (admins see all). Church events can hide their name on the
  public calendar.

### WhatsApp messages (optional, self-hosted only)

RoomLog can tell staff about new requests on WhatsApp and let them **approve or decline from
WhatsApp**, keep organisers posted, and ask a regular group's contact to manage with less.
It's only offered when RoomLog hosts one church; the `WHATSAPP_*` settings are ignored when
hosting many. Nothing depends on it: everything can still be decided in RoomLog.

There are two ways to connect, and the operator chooses one. Everything else (who gets what,
retries, what an answer does) is the same.

| | **WhatsApp Business Platform** (official) | **WhatsApp helper** (unofficial) |
|---|---|---|
| How | Meta's Cloud API, under the church's own Meta business account | The small service in `whatsapp-helper/` links a number the way WhatsApp Web does |
| Cost | Meta charges per template message (most messages RoomLog starts); see Meta's pricing | Free |
| Risk | None: it's how businesses are meant to use WhatsApp | Breaks WhatsApp's terms; the number can be **banned** |
| Questions | Reply buttons (Approve / Decline) | Polls |
| Starting a conversation | Only with templates approved in WhatsApp Manager (see below) | Any message |
| Data protection | Meta processes messages for the church under its business terms | No agreement with Meta: not suitable where a church must show GDPR compliance |

`WHATSAPP_PROVIDER` (`cloud`, `helper` or `off`) chooses; without it, whichever is set up is
used (setting up both without choosing is refused).

#### The WhatsApp Business Platform

You need a Meta business account, an app with the **WhatsApp** product, and a phone number
added to it (a number used with the WhatsApp app can't be used for both). RoomLog must be
reachable over HTTPS from the internet, so Meta can call its webhook.

1. In WhatsApp Manager, create two templates, category **Utility**, in your language. RoomLog
   fills in `{{1}}` with the message on one line, ending with its link. Template wording is up
   to you, but Meta refuses templates that start or end with a variable.
   * `roomlog_message`: body e.g. *"Message from RoomLog: {{1}} (This is an automated message.)"*
   * `roomlog_question`: body e.g. *"Question from RoomLog: {{1}} Please answer below."*, with
     two **quick reply** buttons. The first means yes (it's sent as "Approve" or "Yes, that's
     fine"), the second no; e.g. "Yes" and "No".
2. Create a **system user** in Business Settings with the app and the WhatsApp account
   assigned, and generate a token for it with `whatsapp_business_messaging` (a permanent token,
   not the 24-hour one on the API setup page).
3. Add to `deploy/.env` and restart RoomLog:

   ```sh
   WHATSAPP_CLOUD_PHONE_NUMBER_ID=...  # WhatsApp → API setup: the number's id (not the number)
   WHATSAPP_CLOUD_ACCESS_TOKEN=...     # the system user's token
   WHATSAPP_CLOUD_APP_SECRET=...       # App settings → Basic → App secret (signs Meta's calls)
   WHATSAPP_CLOUD_VERIFY_TOKEN=...     # random, at least 16 characters: openssl rand -hex 24
   # Optional:
   WHATSAPP_CLOUD_TEMPLATE_MESSAGE=roomlog_message
   WHATSAPP_CLOUD_TEMPLATE_QUESTION=roomlog_question
   WHATSAPP_CLOUD_TEMPLATE_LANGUAGE=en  # the templates' language code, e.g. en_GB
   WHATSAPP_CLOUD_API_VERSION=v23.0     # the Graph API version
   ```

4. In the app's **WhatsApp → Configuration**, set the callback URL to
   `https://<your RoomLog address>/api/whatsapp/events` and the verify token to
   `WHATSAPP_CLOUD_VERIFY_TOKEN`, then subscribe to the **messages** field.
5. As an admin, open **Settings → WhatsApp**: it shows the business name and the number's
   quality rating. Tick **Send WhatsApp messages**, set the country code and RoomLog's address,
   and send yourself a test message (it uses the message template).

WhatsApp only allows free-form messages within 24 hours of the person last writing to the
number. RoomLog knows that window is open when they answered one of its questions in the last
day (e.g. the "✅ Approved" confirmation after pressing Approve); everything else goes as a
template. Meta tells RoomLog when it couldn't deliver a message it had accepted; that message
then shows as failed in **Settings → WhatsApp**.

#### The WhatsApp helper (unofficial)

> **This is an unofficial connection.** It links a WhatsApp number to RoomLog the way WhatsApp
> Web does. It breaks WhatsApp's terms, and WhatsApp can ban the number. Use a **dedicated
> number** (a cheap SIM), never the office's main one.

**Setting it up** with Docker: add three lines to `deploy/.env`, start the helper too, then link
the number from the web page.

```sh
WHATSAPP_HELPER_URL=http://whatsapp:8090
WHATSAPP_HELPER_TOKEN=...        # random, e.g. openssl rand -hex 24
WHATSAPP_WEBHOOK_SECRET=...      # another random value, at least 16 characters
```

```sh
docker compose --profile whatsapp up -d
```

Without Docker, run the helper next to RoomLog (see `whatsapp-helper/README.md`) with
`WA_TOKEN` = `WHATSAPP_HELPER_TOKEN`, `WA_WEBHOOK_SECRET` = `WHATSAPP_WEBHOOK_SECRET` and
`WA_WEBHOOK_URL=http://127.0.0.1:8080/api/whatsapp/events`.

Then, as an admin, open **Settings → WhatsApp**: scan the code with the phone that has the
dedicated number (WhatsApp → Settings → Linked devices → Link a device), tick **Send WhatsApp
messages**, set the country code (so numbers like 07700 900123 work) and RoomLog's address
(for links), and send yourself a test message.

**Who gets what:**

| When | Who | What |
|------|-----|------|
| A room booking request comes in | Staff with **Room bookings** who opted in | A summary and link, plus an Approve/Decline question if no dates clash |
| A loan request comes in | Staff with **AV & loans** who opted in | A summary and link, plus a question if everything can be lent as asked |
| A request is approved, declined or cancelled by staff | The organiser, if they ticked "send me updates" on the form | The decision, any message to them, and their status link |
| The AV team clicks **Ask on WhatsApp** under *Who to ask* | The group's contact | The drafted message, then a Yes/No question. "Yes" records the reductions, as **Agreed** does |

Staff opt in under **Settings → Your account** (their number and "Message me"), or an admin
does it under **Users**. A vote runs exactly the same checks as the buttons in RoomLog, and is
recorded as e.g. "Olive Office (WhatsApp)". A question (a poll, or buttons) goes to one person
in a private chat, so only they can answer it (with the Business Platform, RoomLog also checks
the answer came from that number); if their account has since been disabled or lost the role,
the vote is refused. Votes on something already decided change nothing (the voter is told who decided).
Nor do votes on a request that was edited, or decided and moved back to pending, since the question
went out, or on one that was deleted: the voter is asked to decide in RoomLog instead.
Requests that need judgement (clashes, shortages) only get a link, never a question.

Messages wait in the database until WhatsApp (or the helper) has taken them, so nothing is lost
while it's down; they're retried for up to a day. **Settings → WhatsApp** shows the connection
(for the helper, whether the number is linked and connected), problems WhatsApp reported, and
recent messages with their answers.

Put it behind HTTPS (e.g. Caddy, or a Cloudflare Tunnel) if it's reachable from the internet.
Browsers only offer to install the PWA, and only enable the service worker, over
HTTPS or on `localhost`.

## Using it

**Set up (once):** go to `/admin/login`, log in as `admin`, add staff under **Users**, then:

1. **Rooms**: e.g. Main Hall, Youth Room, Chapel, AV Store. Untick *can be booked online*
   for store rooms, and add a capacity and description for the rest.
2. **Equipment**: the models you own (e.g. "Shure SM58"), grouped into **kinds** that can nest
   (e.g. Microphones › Vocal mic › Wired vocal mic). People can ask for "any" of a kind and the
   AV team picks the model; untick *requestable* for headings like Cables, where models aren't
   interchangeable. Untick *lendable* for installed equipment.
3. **Stock**: a grid of how many of each model live in each room, with subtotals per kind.
4. **Groups**: regular users and their point of contact.
5. **Church events**: e.g. "Sunday Morning Service, Main Hall, every Sunday 08:30–12:30,
   needs 5 × any wired vocal mic, 4 × DI box…". Events can be one-off, every N weeks, or the
   nth/last weekday of the month.

### Room bookings

**Organisers** use `/rooms` (the calendar, below) to see what's already booked, then `/book`
to ask for a room, or just drag across a free time on the calendar to start a request for it:
date and exact times (any start and end; include set-up and pack-down), optionally repeating
weekly, every N weeks or monthly (up to a year), the equipment they'd like to use from that
room, and whether they'd like AV help. **Check availability** shows any clashes date by date
before they submit. They get a private status link showing the decision and any message.

**The church office** (`Bookings`, with a pending count) opens a request and sees:

* whether the room is free on every date, or exactly which dates clash and with what;
* other pending requests for the same room and time (whichever is approved first gets it);
* whether the equipment it needs would leave an already approved loan short.

Then **Approve**, **Approve, skipping the clashing dates**, **Approve anyway** (deliberate
double-booking) or **Decline**, with a message to the organiser. Approval re-checks clashes
at the moment it's saved. An approved booking becomes a church event linked to the request,
so it shows on the schedule, its equipment is kept in the room, single dates can be cancelled,
and repeat hirers can be linked to a group so the AV team knows who to ask about equipment.
Bookings that arrive by phone or email go in through **+ New booking** (*Save & approve*).

The public calendar shows church events by name and external bookings as "Booked", unless the
organiser ticked *show the event name*. Pending requests aren't shown.

### The calendar

Staff have **Calendar** (`/admin/calendar`); the public get the same calendar at `/rooms`.
Its views:

* **Day**: rooms side by side, hour by hour, with a line at the current time. The daily sheet
  for the office or caretaker (it prints).
* **Week**: rooms down the side, days across, each cell with a bar of the day's busy times.
  The quickest way to compare rooms and spot a free evening.
* **Room**: one room's week, a day per column, for "when is the hall free?".
* **Month**: what's on each day, for planning ahead (dots on a phone).
* **List**: day by day; the default on phones.

Each room has its own colour, used everywhere it appears (dots on a phone's month view), and
the calendar uses the whole window: the hours stretch to fill the screen.

Drag across free time in the Day or Room view (or tap it) to book it. You're warned if the
time overlaps something. **Find a free time** lists free slots of a given length across rooms,
by number of people, time of day and days of the week, each with a *Book* button.
Rooms can be hidden or shown (double-click to show just one); the view and hidden rooms are
remembered on the device. Keys: ←/→ move, T today, D/W/R/M/L change view.

Staff also see (the fill shows what kind of entry it is: solid for church events, light for
bookings):

* **pending requests** drawn where they would go (hatched), outlined in red when they clash
  with something already booked and marked when they compete with another request;
* **cancelled dates**, struck through with the reason;
* **equipment loans** going out, out, and due back (overdue in red).

Click an entry for details and a link to the booking or loan. Staff can also cancel or restore
a single date of an event from there. Each of these can be switched off, and store rooms start
hidden.

### Equipment loans

**When an organiser gets in touch:** send them the link from *Settings* (`/request`).
They pick dates and equipment, can check availability straight away, and submit.
They get a private status link. Once the loan is approved, that page shows
which room to collect each item from. They never see group contact details.

**Reviewing a request** (`Loans` → click one):

* **Availability & where to collect**: per item, how many can be lent and from which rooms.
* **Who to ask** (only if short): each group whose event would need to manage with less,
  with the exact date, item and quantity (e.g. "SM58: 5 → 3"), their contact details,
  and *Copy message* / *Text* / email links with a drafted request.
  When they agree, click **Agreed** and the plan recalculates. The agreement is stored
  against that occurrence only, and is released automatically if the loan is
  declined, cancelled or returned. With WhatsApp on, **Ask on WhatsApp** sends the message
  and a Yes/No question; their "Yes" is recorded the same way.
* **Models to hand out**: the suggested models and rooms for each item. For "any of a kind"
  requests you can swap models, rooms and quantities; the server checks that every unit is
  owned by that room and matches something requested.
* **Approve & reserve** fixes the allocation (or **Approve partial loan** to lend fewer than
  requested), then **Mark collected** → **Mark returned**. If a room can't spare what you chose,
  you're warned and must confirm before church events in that room are left short.

Other tools: **Quick check** (ad-hoc "can we lend X on these dates?"), **Schedule**
(upcoming church events with the equipment each needs, cancel a single date such as school
holidays, see what's out on loan).

## How availability is worked out

**Rooms:** a room holds one thing at a time. A request clashes with any church event or
approved booking in that room that overlaps it, to the minute: 10:00–12:00 and 12:00–14:00
don't clash, and overnight bookings are checked across midnight. Saving a church event that
overlaps something still works (it may be intended), but staff are shown the clashing dates.

**Equipment:**

* A loan occupies its equipment from **pickup** until **return + turnaround buffer**
  (Settings, default 12 h). Gear that's collected but overdue stays occupied until it's marked returned.
* Only church events that **overlap that window** matter, so a Tuesday–Thursday loan
  ignores Sunday's needs.
* Each room's events are covered **only from that room's own stock**.
* Requests and event needs name either a model or "any" of a kind. For each room and each
  node of the equipment tree: `headroom = min over the window of (free stock below it − event
  needs at or below it)`. Overlapping events in the same room add up. Because kinds nest,
  checking every node this way is exact.
* A request is spread over rooms with a small max-flow: exact models first, then the most
  specific kinds, from the rooms with the most spare first (fewest pickups). "Any" only draws
  on lendable models. See `docs/equipment-kinds.md`.
* If short, the engine picks the room/groups that cover the shortfall while asking the fewest
  people, biggest users first, and states exactly what each would have to drop to.
  Anything that can't be covered even if every group agreed is reported separately
  (not enough owned, or out on another loan).
* Pending requests don't reserve anything. The request page warns you about other
  pending requests competing for the same gear. Approved loans are re-checked
  when you open them, so if a new church event clashes later you get a warning.

## Development

```sh
cargo test          # engine, recurrence and end-to-end API tests
# Use a separate demo database so your real roomlog.db is never touched (or upgraded)
DATABASE_PATH=demo.db cargo run -- seed-demo && DATABASE_PATH=demo.db ADMIN_PASSWORD=devpassword cargo run
```

* `src/engine.rs`: pure equipment availability/allocation/negotiation logic over the kind tree (unit-tested)
* `src/clash.rs`: pure room clash detection (unit-tested)
* `src/recurrence.rs`: expands recurring events into occurrences
* `src/db.rs`: SQLite schema, migrations (`PRAGMA user_version`) and snapshot loading
* `src/auth.rs`: staff accounts, roles and sessions
* `src/limits.rs`: rate limits on login and the public forms
* `src/tenancy.rs`: which church a request is for; one database per church in multi-church mode
* `src/platform.rs`: the main domain in multi-church mode (sign-up)
* `src/cli.rs`: configuration from the environment, and the admin commands
* `src/replica.rs`: continuous copies to S3 or a directory, and restoring them
* `src/cluster/`: the control service, nodes and routers
* `src/bookings.rs`: room booking API (staff + public)
* `src/api.rs`: the rest of the JSON API (admin + public)
* `docs/room-booking.md`: why bookings work the way they do
* `docs/equipment-kinds.md`: equipment kinds (the tree) and how availability works over it
* `static/`: the PWA (vanilla JS, no build step), embedded into the binary at compile time
* `deploy/`, `Dockerfile`: Docker Compose with Caddy (one church, or many in `deploy/multi/`), and a systemd unit
* `docs/scaling-and-deployment.md`: the plan for hosting many churches while keeping self-hosting simple
