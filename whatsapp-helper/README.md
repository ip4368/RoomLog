# WhatsApp helper (experimental)

A small service that links **one WhatsApp number** to RoomLog, the way WhatsApp Web does, so
RoomLog can send messages and **polls** (e.g. "Approve booking #42? ○ Approve ○ Decline") and
hear back about votes, replies and reactions. It is written in Go on top of
[whatsmeow](https://github.com/tulir/whatsmeow), because there is no comparable Rust library.

> **This is not an official WhatsApp integration.** Using it breaks WhatsApp's terms, and
> WhatsApp can ban the number at any time. It's free; the official WhatsApp Business Platform
> charges per message.
>
> * Use a **dedicated number** (a cheap SIM is fine), **never the church office's main one**.
>   A banned number loses its chats and its place in WhatsApp groups.
> * Keep volume low and only message people who know the number (ideally have it saved).
> * Nothing in RoomLog should *depend* on it: approvals must keep working in the app.
> * `whatsapp.db` holds the session. Anyone with that file can read and send messages as the
>   number, so protect it like a password.

## Status

RoomLog uses it for WhatsApp notifications and approvals, as one of two connections a church
can choose (the other is Meta's official WhatsApp Business Platform, `docs/whatsapp-business.md`,
which needs no helper): see "WhatsApp messages" in the main README for setting it up with RoomLog
(`docker compose --profile whatsapp up -d`), then choose **Unofficial helper** and link the
number from RoomLog's **Settings → WhatsApp**. You can also run it on its own, as below, to try
it out: with no `WA_WEBHOOK_URL`, events are printed as `EVENT {...}` lines.

## Try it

You need Go 1.27+, a spare number with WhatsApp on a phone, and a second phone to vote from.

```sh
cd whatsapp-helper
go run .
```

1. A QR code appears in the terminal. On the phone with the spare number, open WhatsApp →
   **Settings → Linked devices → Link a device** and scan it. It shows up as "RoomLog".
2. Send a poll to the second phone (international format, with country code):

   ```sh
   curl -s localhost:8090/send/poll -d '{
     "to": "+44 7700 900123",
     "question": "Approve booking #42: Hall, Sat 14 Dec 10:00–12:00 (Youth group)?",
     "options": ["Approve", "Decline"],
     "ref": "booking:42"
   }'
   ```

3. Vote on the second phone. The terminal shows:

   ```
   EVENT {"type":"poll_vote","ref":"booking:42","options":["Approve"],"sender_phone":"447700900123",...}
   ```

   Change the vote, react with 👍, or reply to the poll with text to see the other events.

To post into a WhatsApp group instead (e.g. the AV team's), add the spare number to the
group, find the group's id with `curl -s localhost:8090/groups`, and use it as `"to"`.

## Settings

| Variable            | Default          | Meaning |
|---------------------|------------------|---------|
| `WA_DB`             | `whatsapp.db`    | SQLite file for the session and the polls sent |
| `WA_LISTEN`         | `127.0.0.1:8090` | Address of the API |
| `WA_TOKEN`          | *(unset)*        | If set, API calls need `Authorization: Bearer <token>`. **Required** unless `WA_LISTEN` is a loopback address |
| `WA_WEBHOOK_URL`    | *(unset)*        | Where events are POSTed. If unset, they're printed |
| `WA_WEBHOOK_SECRET` | *(unset)*        | Key for signing webhook calls; required with `WA_WEBHOOK_URL` |
| `WA_LOG_LEVEL`      | `WARN`           | whatsmeow's log detail (`DEBUG`, `INFO`, `WARN`, `ERROR`) |

## API

All bodies are JSON. Errors come back as `{"error": "..."}`. Sends are spaced at least 2
seconds apart (plus a little randomness), so a batch of messages takes a while.

A `400` means the request itself is wrong (bad JSON, an invalid number, a number not on
WhatsApp) and retrying won't help. `502` (WhatsApp didn't answer, or sending failed) and `503`
(not linked or not connected yet) are worth retrying later; RoomLog does both of these.

| Call | Body | Returns |
|------|------|---------|
| `GET /status` | | `linked`, `connected`, `logged_in`, `phone`; `qr` while waiting to be linked |
| `GET /qr.png` | | The current pairing code as an image (404 once linked) |
| `POST /send/text` | `to`, `text` | `id` (the WhatsApp message id), `to` |
| `POST /send/poll` | `to`, `question`, `options` (2–12, distinct), `ref` (optional, yours) | `id`, `to` |
| `GET /groups` | | `[{jid, name}]` for groups the number is in |
| `POST /logout` | | Unlinks the number; the helper then exits |

`to` is an international phone number (`+44 7700 900123`, `0044…`) or a group `jid` from
`/groups`. Local numbers like `07700 900123` are refused, because the country can't be guessed.

## Events

Every event has `type` and `at`. Message events also have `chat`, `sender`, `sender_phone`,
`sender_name` (the name they chose in WhatsApp, **not proof of who they are**), `is_group` and
`sent_at`.

| `type` | Extra fields | Notes |
|--------|--------------|-------|
| `poll_vote` | `poll_id`, `ref`, `options` | Sent again whenever someone changes their vote; `options: []` means they withdrew it. Only for polls this helper sent |
| `message` | `id`, `text`, `reply_to` | `reply_to` is the id of the message they replied to, if any |
| `reaction` | `id`, `target_id`, `emoji` | `emoji: ""` means the reaction was removed |
| `connected` | `phone` | |
| `temporary_ban` | `reason`, `expires_in_seconds` | WhatsApp's warning shot. Stop sending for a while |
| `logged_out` | `reason` | Unlinked from the phone, or banned. The helper exits and needs linking again |

`sender_phone` can be empty: WhatsApp increasingly hides numbers behind an anonymous id,
and the helper only knows the number once WhatsApp has told it. `chat` and `sender` are always
set; the trial run should show how often the number is missing in practice.

### Webhook signature

Events are stored in the helper's database and POSTed one at a time, in order. If RoomLog is
down, or answers with an error, the helper keeps trying the same event (waiting up to 5 minutes
between tries) before moving on, so nothing is lost while RoomLog is restarted or updated, and
undelivered events survive a helper restart. Only an event RoomLog rejects as malformed (400,
413 or 422) is dropped, with a log line. An event can arrive more than once (if RoomLog handled it
but its answer didn't get back), so handle repeats harmlessly. Each call carries:

* `X-RoomLog-Timestamp`: Unix seconds
* `X-RoomLog-Signature`: `sha256=` + hex HMAC-SHA256 of `<timestamp>.<body>` keyed with
  `WA_WEBHOOK_SECRET`

Check the signature, and reject timestamps more than a few minutes old.

## Things to know

* **The phone must come online now and then.** If the phone that owns the number is offline
  for about two weeks, WhatsApp unlinks the helper and the QR code must be scanned again.
* **It will break occasionally.** When WhatsApp changes its protocol, the helper stops working
  until whatsmeow is updated: `go get -u go.mau.fi/whatsmeow && go mod tidy`, then rebuild. The
  helper exits with a message saying so if WhatsApp reports it outdated.
* **Votes are matched by option text.** WhatsApp sends a hash of the chosen option's text, so
  options in one poll must differ, and the helper keeps each poll it sent in `whatsapp.db`.
* **Only one copy per number.** If two helpers run with the same session, WhatsApp
  disconnects one; that one exits.
