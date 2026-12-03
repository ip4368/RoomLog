# WhatsApp Business Platform (official) setup

RoomLog can send WhatsApp messages two ways, chosen per church under
**Settings → WhatsApp**:

* **Unofficial helper** — free, links a spare number like WhatsApp Web, can be
  banned (`whatsapp-helper/README.md`). Server operator setup, single church
  only.
* **WhatsApp Business Platform** — Meta's official Cloud API, described here.
  Your church registers its own number and Meta app; RoomLog just uses the
  credentials. It works self-hosted, when one server hosts many churches,
  and in a cluster, because nothing is shared between churches.

This guide takes about an hour, most of it waiting for Meta to approve three
message templates. You need: a Facebook account that can manage your church's
Meta Business account, a phone number for WhatsApp (see step 1), and RoomLog
reachable over public HTTPS at your church's address (Meta's webhook must be
able to call it).

## How it behaves, so the setup makes sense

Meta has no polls, and it divides messages into two kinds:

* **Within 24 hours** of someone's last message to your number (the customer
  service window), RoomLog may send free-form text and **reply buttons**.
  Approvals arrive as a message with **Approve / Decline** buttons.
* **Outside that window**, only pre-approved **template messages** may be
  sent, and Meta charges per template message (utility templates are the
  cheap category; the price depends on the recipient's country — see
  [Meta's pricing page](https://developers.facebook.com/docs/whatsapp/pricing)).
  Approvals arrive as a template with quick-reply buttons.

RoomLog picks the right kind automatically: it remembers when each person
last messaged your number (a button tap counts), sends free-form while the
window is open, and templates otherwise. Staff who regularly tap buttons
mostly stay in-window; organisers usually get one template with their
decision. Everything can always still be decided in RoomLog itself.

Only message people who opted in — RoomLog already does: staff tick
"Message me" and organisers tick "send me updates". Meta watches blocks and
reports (your number's quality rating); messaging strangers will get the
number restricted.

## 1. A number, a Meta app, and credentials

1. The number must be able to receive an SMS or voice call for verification.
   A number currently registered in the personal WhatsApp app can't be added
   until that account is removed, so most churches use a new SIM, a spare
   landline-capable VoIP number, or Meta's free test number while trying it
   out. The number is shown to recipients as your church, with the display
   name you set (Meta approves it).
2. In [Meta for Developers](https://developers.facebook.com/apps) create an
   app (type: Business), add the **WhatsApp** product, and connect (or
   create) your WhatsApp Business Account. Under **WhatsApp → API setup**
   you get a test number immediately; use **Add phone number** for your real
   one, then note its **Phone number ID** (a long number — not the phone
   number itself).
3. Make a permanent token: [Business Settings](https://business.facebook.com/settings)
   → **Users → System users** → add one (Admin), **Add assets** to give it
   your app and WhatsApp account, then **Generate new token** for the app
   with the `whatsapp_business_messaging` permission. (The temporary token on
   the API setup page lasts 24 hours — fine for a first test, useless after.)
   With a test number, recipients must first be added on the API setup page
   (up to five numbers) before Meta will deliver to them.
4. Note the app's **App secret** (app → Settings → Basic → Show).

For production sending Meta also requires a payment method on the WhatsApp
Business Account.

## 2. Create the three templates

In [WhatsApp Manager](https://business.facebook.com/wa/manage/message-templates)
create these, all category **Utility**, in one language (the examples use
English (UK), `en_GB`; whatever you choose must match RoomLog's **Template
language** setting exactly). Give Meta a sample value for `{{1}}` when asked,
e.g. `Approve booking #42: Choir practice (Main Hall, Tue 14 Dec 19:00)?`

| Template name | Body | Buttons (quick reply, this order) |
|---|---|---|
| `roomlog_notification` | `RoomLog update: {{1}} (sent by RoomLog)` | — |
| `roomlog_approval_request` | `Approval needed: {{1}} Tap a button to decide.` | `Approve`, `Decline` |
| `roomlog_manage_less_request` | `A request from your church: {{1}} Tap a button to answer.` | `Yes, that's fine`, `No, sorry` |

`{{1}}` is filled with the whole message RoomLog wanted to send, flattened
onto one line (template parameters can't contain newlines). Button order
matters: RoomLog tells Meta which button means which answer by position.
You can rename the templates if you prefer — just put the same names in
RoomLog's settings. Wait until all three show **Approved**.

## 3. Fill in RoomLog, then connect the webhook

1. In RoomLog, **Settings → WhatsApp**: choose **WhatsApp Business Platform
   (official)**, fill in the phone number ID, access token, app secret, and
   template language/names from above. Make up a **webhook verify token**
   (any secret of 8+ characters) — you'll type the same thing into Meta in a
   moment. Save (you can leave "Send WhatsApp messages" off for now). The
   page then checks your credentials with Meta and shows the number's name.
   Secrets are stored in your church's database (so they're in its backups
   too — encrypt replica copies with `REPLICA_KEY`) and are never shown
   again; the boxes just say "Saved". A data export includes them only when
   it includes staff passwords.
2. In your Meta app under **WhatsApp → Configuration**, edit the webhook:
   * Callback URL: `https://<your RoomLog address>/api/whatsapp/business/events`
     (hosted churches: your own address, e.g. `https://grace.rooms.example.org/api/whatsapp/business/events`)
   * Verify token: the one you just saved in RoomLog.
   * After it verifies, **subscribe to the `messages` field** (Webhook fields
     → Manage). Without the subscription, button taps never reach RoomLog.
3. Back in RoomLog, tick **Send WhatsApp messages**, set the country code and
   RoomLog's address, add your own number under **Your account → Message
   me**, and use **Send me a test message**. A first test outside the window
   arrives as the `roomlog_notification` template, which also proves that
   template works. Reply to it (anything) and you are in-window for a day.

## Switching connection later

Changing the choice under Settings → WhatsApp affects messages not yet sent.
Answers to messages already sent still arrive: RoomLog keeps accepting both
the helper's events and Meta's webhooks as long as the credentials are still
there, so an Approve sent by poll on Monday can still be tapped after you
switch to Meta on Tuesday. To retire the unofficial path properly, unlink
the number (Settings → WhatsApp) once nothing is waiting; to retire Meta,
tick **Remove the saved Meta secrets** when saving.

## When something doesn't arrive

**Settings → WhatsApp** shows recent messages with Meta's error text, and a
banner for problems that stop everything. A message Meta accepted but later
reports as undelivered is marked failed there (unless it was already
answered), and can be retried once the cause is fixed. The common ones:

| Error | Meaning |
|---|---|
| `190` | Access token rejected — expired temporary token, or the system user lost the asset. Generate a fresh permanent token. |
| `132001` / `132000` | Template missing or not approved in that language. Check name, language code and approval in WhatsApp Manager. Messages retry for a day, so approving the template is usually enough. |
| `131030` | Test number: recipient isn't on the API setup page's allowed list. |
| `131026` | Undeliverable — usually the number isn't on WhatsApp. |
| `131047` | Outside the 24-hour window. RoomLog notes this and retries with a template by itself; it should clear without you. |
| Nothing, but taps do nothing | The webhook field `messages` isn't subscribed, or the callback URL points at another church's address. Meta's configuration page has a **Test** button per field. |

Quality rating dropping (Settings shows it) means recipients are blocking or
reporting; send less, and only to people expecting it.

## For server operators

No operator setup is needed or possible beyond hosting RoomLog itself:
credentials are per church, entered by church admins, and the only
server-side knob is `WHATSAPP_BUSINESS_API_BASE` (default
`https://graph.facebook.com`), for tests or an outbound proxy — church
admins cannot change where RoomLog calls. The sender only ever sends for
churches this process serves (in a cluster: churches this node holds a lease
for). Churches with messages waiting to be retried are reopened every five
minutes; every church is checked once at startup and then hourly. Each church's Meta app points its webhook at that church's own
address, so button taps land in the right database.
