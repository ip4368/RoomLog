# Sub-processors: [Operator trading name] (hosted RoomLog)

> **Template.** Have a qualified lawyer review it for your country before you use it. Replace
> every [placeholder] and delete the notes in *italics*.

Last updated: [date]

These are the companies we use to process churches' personal data, under section 7 of the data
processing agreement (`dpa.md`). We give at least [30] days' notice before adding or replacing
one, by email to each church's data-protection contact and by updating this page. A church can
object within that time (DPA, section 7.3).

## Current sub-processors

| Sub-processor | What it does for us | What it sees | Where | Safeguards |
|---|---|---|---|---|
| **[Hosting provider]**, [address] | Runs the servers RoomLog runs on, and their disks | Everything in every church's database, as stored on its servers' disks, and all traffic to and from them. Its staff have no reason to look, and its contract forbids it except to provide its service | [Region] ([data centre location]) | Contract under Art. 28 ([link to its DPA]). [Disks encrypted at rest.] |
| **[Storage provider]**, [address] | Keeps the continuous copies (replicas) of each church's database, used to recover from failures | Complete copies of every church's database: the newest 10 of each, plus one a day for 30 days. [Encrypted by RoomLog before upload (AES-256-GCM); the provider can't read them.] *or* [Encrypted at rest by the provider.] | [Region] | Contract under Art. 28 ([link to its DPA]). Bucket not public; RoomLog's key can only reach that bucket |

*If the same company does both, list it once with both roles.*

*Add a row for anything else that can see church data, for example a load balancer or proxy
that ends HTTPS outside your own servers ([Hosting provider]'s load balancer, or a DDoS
protection service), an external backup service, or a payment provider if it receives church
data. A service that ends HTTPS sees every request and page in clear, so it is a
sub-processor.*

## Not sub-processors

These are involved in running the service but don't process churches' personal data:

* **Let's Encrypt** (Internet Security Research Group, USA) issues the HTTPS certificates,
  through Caddy. It sees only **host names**: the service's address and each church's address
  (for example `grace.[Base domain]`), and a certificate request from our server. Certificates
  are published in public Certificate Transparency logs, so **each church's address becomes
  public** when it gets a certificate. [With a single wildcard certificate, only
  `*.[Base domain]` is published.] No personal data is sent.
* **[DNS provider]** answers look-ups for our domain. It sees host names and the addresses of
  the computers looking them up, not church data. *[If you use the DNS challenge for a wildcard
  certificate, it also holds an API token, which gives no access to church data.]*
* **No email provider.** RoomLog doesn't send email. Organisers keep a private link; staff
  draft messages in their own email or phone.
* **No analytics, advertising, font or script providers.** RoomLog's pages load nothing from
  anywhere else.
* **No WhatsApp or Meta.** RoomLog's WhatsApp integrations (the unofficial helper, or the
  church's own WhatsApp Business Platform account) only work on a self-hosted server with one
  church. They are never part of the hosted service. (The unofficial helper isn't suitable
  where a church must show it complies with GDPR.)

*Our own email provider ([provider]) handles the messages churches send to [Contact email]. It
processes them for us as controller, under the platform privacy notice. Ask churches not to
send their people's personal data in support emails. If support regularly involves church
data, list the provider above.*

## Changes

| Date | Change |
|---|---|
| [date] | First version |
