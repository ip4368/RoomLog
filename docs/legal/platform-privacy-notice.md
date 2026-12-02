# Privacy notice: [Operator trading name] (hosted RoomLog)

> **Template.** Have a qualified lawyer review it for your country before you use it. Replace
> every [placeholder] and delete the notes in *italics*.

Last updated: [date]

This notice is about the personal data **we** decide how to use as the provider of RoomLog at
[Service address]: the details of the people who sign up and run church accounts, and the
technical data our servers handle.

**If you booked a room, asked to borrow equipment, or are a contact for a church group,** your
details belong to that church, not to us. See the church's own privacy notice: every church on
RoomLog has one at `https://<church address>.[Base domain]/privacy`, linked from its booking
forms, status pages, calendar and login page. Ask the church about your data; it can see,
correct and delete it. We only store and process it for the church, under a data processing
agreement. See "Church visitors" below.

## Who we are

[Operator legal name], [Operator address], [Country]. [Company or charity number.]
Email: [Contact email]. [Data protection officer, if appointed: name, email.]

[Our representative in the [EU / UK] under Article 27: [EU or UK representative under Art. 27,
if needed: name, address, email].]

*Remove whichever of these doesn't apply:* We are subject to the UK GDPR and the Data
Protection Act 2018. *or* We are subject to the EU GDPR and [Country]'s data protection law.
If we offer the service to churches in both the UK and the EU, both apply.

## What we collect, why, and on what basis

| What | Where it comes from | Why | Lawful basis | How long |
|---|---|---|---|---|
| **Sign-up details:** church name, its address on RoomLog, your name, username, email, password and time zone | You, when you sign up | To create the church and its first admin account, and to run our agreement with the church | Contract with the church (Art. 6(1)(b)), and our legitimate interest in knowing who we have an agreement with (Art. 6(1)(f)) | Your account is stored in the church's own database, which the church controls; it stays until you or the church delete it, or the church closes. See "After a church closes" for what we keep |
| **Record of acceptance:** which version of the terms and data processing agreement was accepted, by whom and when | The app, at sign-up and when terms change | To show what was agreed | Legitimate interests (Art. 6(1)(f)), and our legal obligations (Art. 6(1)(c)) | [6 years] after the church's account is deleted |
| **Data-protection contact email**, and other contact details churches give us | The church's admins, in Settings → Data protection or by email | To tell churches about security incidents, changes to the terms, changes of sub-processor and other things that matter | Contract (Art. 6(1)(b)) and legal obligation (Art. 6(1)(c): we must tell churches about breaches) | Until the church changes it or is deleted |
| **Messages you send us** (support, questions, complaints) | You | To answer you and keep a record | Legitimate interests (Art. 6(1)(f)) | [2 years] after the matter is closed |
| **IP addresses** for rate limits | Your browser, on every request | To slow down password guessing, spam on the public forms and mass sign-ups | Legitimate interests (Art. 6(1)(f)): keeping the service and churches' data secure | Held in memory only, for as long as the limit lasts (minutes), and lost when the server restarts. Only written to a log when someone goes over a limit, with the last part removed |
| **Server logs:** time, church address, what failed or was refused, and the IP address with the last part removed | Our servers | To keep the service running, find faults and investigate attacks | Legitimate interests (Art. 6(1)(f)) | [14 days] *(set the journal or Docker log limits to match: see `deploy/`)* |
| [**Billing details:** name, billing address, invoices, payment status] | [You, and [payment provider]] | [To charge fees] | [Contract (Art. 6(1)(b)); legal obligation for accounting records (Art. 6(1)(c))] | [As tax law requires: [6 years in the UK / period in [Country]]] |

The truncated IP address keeps only the network, for example `203.0.113.0` instead of
`203.0.113.42` (for IPv6, the last 80 bits are removed).

We don't use your details for marketing, we don't sell them, and we don't make decisions about
you by automated means. We don't rely on consent for any of this.

You have to give the sign-up details to create a church. Without them we can't set one up.

## Cookies and similar

The sign-up page sets no cookies. A church's pages set one cookie when a staff member logs in:
the session cookie, which is strictly necessary to keep them logged in. The church's public
pages keep, in your browser's local storage, the links to requests you made from that device and
your calendar preferences, so you can find them again. Nothing is sent to anyone else, and you
can clear them from the page ("Forget on this device") or from your browser.

We use no analytics, advertising, tracking, fonts or scripts from anywhere else. So there is
no cookie banner: none is needed for strictly necessary storage under the UK's PECR or the EU's
ePrivacy rules.

## Who else sees it

* **[Hosting provider]** runs our servers in [Region], and **[Storage provider]** keeps copies
  of the data in [Region], for recovery. They act on our instructions. See `subprocessors.md`.
* **[Email provider]** handles our email.
* [**[Payment provider]** handles payments.]
* Our professional advisers (lawyers, accountants), under confidentiality, when needed.
* Police, courts or regulators, only where the law requires us to.
* Someone who takes over the service, if that happens. We would tell churches first.

## Where it is kept

In [Region]. The UK and the EU each currently recognise the other as giving adequate
protection. If any of our providers transfers data elsewhere, we use the safeguards the law
requires ([the UK IDTA or Addendum, or the EU Standard Contractual Clauses]); ask us for a copy.

## How we keep it safe

Passwords are hashed with Argon2. Logins can use two-factor sign-in. Everything travels over
HTTPS. Each church has its own database. Access to our servers is limited to the people who run
them, who are bound by confidentiality. More detail is in Annex 2 of the data processing
agreement.

## After a church closes

A church that closes is suspended at once and deleted after 30 days. Its database, including
the admin accounts, and every copy of it are deleted within 30 days after that. We then keep
only the church's name, address, when it was created and deleted, and the record of acceptance
(above), [and billing records].

## Your rights

You can ask us to:

* give you a copy of your personal data, and tell you how we use it (access);
* correct it;
* delete it;
* limit how we use it while something is sorted out (restriction);
* give it to you, or another organisation, in a machine-readable file (portability);
* stop using it where we rely on our legitimate interests (objection).

Most of this you can do yourself: staff can see, correct, download, pause or delete their own
account under Settings → Your account in their church's RoomLog.

Write to [Contact email]. We'll reply within one month. We may need to check who you are first.
Some rights have exceptions; if one applies, we'll explain.

If the request is about a church's data (for example a booking you made), we'll pass it to the
church within 5 working days and tell you we have. The church decides and answers.

## Complaints

Please talk to us first at [Contact email]. You can also complain to a data protection
authority:

* **UK:** the Information Commissioner's Office, ico.org.uk, 0303 123 1113.
* **EU/EEA:** the authority in the country where you live or work, or where you think the
  problem happened. Ours is [Supervisory authority], [address, website].

## Church visitors

When you use a church's RoomLog pages (its calendar, booking form, loan request form or status
page), **the church** is responsible for your details. It decides what to collect, why and for
how long. RoomLog generates a privacy notice for each church at `/privacy`, which the church
can replace with its own. It explains what the church collects, why, who sees it, how long it's
kept (personal details on requests are removed 12 months after the request ends, unless the
church sets a different period) and how to use your rights. Your request's status page lets you
see, correct, download, pause and delete your details yourself.

We store and process that data only on the church's instructions. If you write to us about it,
we'll pass your message to the church.

## Changes

We'll update this notice when how we use personal data changes, and change the date at the top.
We'll tell church admins about changes that matter.
