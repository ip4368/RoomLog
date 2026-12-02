package main

import (
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net/http"
	"strconv"
	"time"

	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
)

// onEvent turns what WhatsApp tells us into the few events RoomLog cares about.
func (h *helper) onEvent(raw any) {
	switch evt := raw.(type) {
	case *events.Message:
		h.onMessage(evt)
	case *events.Connected:
		log.Printf("connected to WhatsApp")
		if id := h.cli.Store.ID; id != nil {
			h.events.send(event{"type": "connected", "phone": id.User})
		}
	case *events.Disconnected:
		log.Printf("disconnected from WhatsApp; reconnecting")
	case *events.TemporaryBan:
		// A warning shot: WhatsApp has blocked this number for a while. Slow down.
		log.Printf("WhatsApp temporarily banned this number: %s", evt)
		h.events.send(event{"type": "temporary_ban", "reason": evt.String(), "expires_in_seconds": int(evt.Expire.Seconds())})
	case *events.LoggedOut:
		// Unlinked from the phone, or banned. The session is gone; exit so we restart with a new QR.
		log.Printf("logged out by WhatsApp (reason: %s)", evt.Reason)
		h.events.send(event{"type": "logged_out", "reason": evt.Reason.String()})
		h.stop(errors.New("logged out; restart to link again"))
	case *events.StreamReplaced:
		h.stop(errors.New("another copy of this helper connected with the same session; stopping this one"))
	case *events.ClientOutdated:
		h.stop(errors.New("WhatsApp says this client is outdated: update whatsmeow (go get -u go.mau.fi/whatsmeow) and rebuild"))
	}
}

func (h *helper) onMessage(evt *events.Message) {
	info := evt.Info
	if info.IsFromMe || info.Chat.Server == types.BroadcastServer {
		return
	}
	ctx := context.Background()
	base := event{
		"chat":         info.Chat.ToNonAD().String(),
		"sender":       info.Sender.ToNonAD().String(),
		"sender_phone": h.phoneOf(ctx, info.Sender, info.SenderAlt),
		"sender_name":  info.PushName, // the name they set in WhatsApp; not proof of identity
		"is_group":     info.IsGroup,
		"sent_at":      info.Timestamp.UTC().Format(time.RFC3339),
	}
	msg := evt.Message

	if pu := msg.GetPollUpdateMessage(); pu != nil {
		pollID := pu.GetPollCreationMessageKey().GetID()
		poll, err := loadPoll(ctx, h.db, pollID)
		if err != nil {
			log.Printf("vote on poll %s: %v", pollID, err)
			return
		}
		if poll == nil {
			return // a poll RoomLog didn't send
		}
		vote, err := h.cli.DecryptPollVote(ctx, evt)
		if err != nil {
			log.Printf("can't read vote on poll %s: %v", pollID, err)
			return
		}
		chosen := []string{}
		for _, hash := range vote.GetSelectedOptions() {
			if name, ok := poll.byHash[hex.EncodeToString(hash)]; ok {
				chosen = append(chosen, name)
			}
		}
		// An empty list means they took their vote back.
		h.events.send(base.with(event{"type": "poll_vote", "id": info.ID, "poll_id": pollID, "ref": poll.ref, "options": chosen}))
		return
	}

	// Reactions and ordinary chat text: RoomLog acts only on poll votes, so
	// don't collect or forward message contents it would only discard
	// (data minimisation — see docs/privacy/). Revisit together with a
	// RoomLog feature that actually uses them.
	_ = base
	return
}

// phoneOf finds the phone number behind a sender. WhatsApp increasingly addresses people by
// an anonymous "LID" instead; whatsmeow learns the mapping as messages arrive.
func (h *helper) phoneOf(ctx context.Context, jid, alt types.JID) string {
	switch {
	case jid.Server == types.DefaultUserServer:
		return jid.User
	case alt.Server == types.DefaultUserServer:
		return alt.User
	case jid.Server == types.HiddenUserServer:
		if pn, err := h.cli.Store.LIDs.GetPNForLID(ctx, jid); err == nil && !pn.IsEmpty() {
			return pn.User
		}
	}
	return ""
}

// --- Polls we sent, so votes (which only carry hashes) can be turned back into options. ---

// Polls only need to outlive RoomLog's outbox (90 days there); votes on
// older polls can no longer be matched, so don't keep them (or their
// question text, which names people/events) around forever.
const pollKeepDays = 90

func prunePolls(ctx context.Context, db *sql.DB) {
	cutoff := time.Now().UTC().AddDate(0, 0, -pollKeepDays).Format(time.RFC3339)
	if _, err := db.ExecContext(ctx, `DELETE FROM roomlog_polls WHERE created_at < ?`, cutoff); err != nil {
		log.Printf("pruning old polls: %v", err)
	}
}

func initPolls(ctx context.Context, db *sql.DB) error {
	_, err := db.ExecContext(ctx, `CREATE TABLE IF NOT EXISTS roomlog_polls (
		message_id TEXT PRIMARY KEY,
		chat       TEXT NOT NULL,
		ref        TEXT NOT NULL DEFAULT '',
		question   TEXT NOT NULL,
		options    TEXT NOT NULL,
		created_at TEXT NOT NULL
	)`)
	if err == nil {
		prunePolls(ctx, db)
	}
	return err
}

func savePoll(ctx context.Context, db *sql.DB, id string, chat types.JID, ref, question string, options []string) error {
	prunePolls(ctx, db)
	opts, _ := json.Marshal(options)
	_, err := db.ExecContext(ctx,
		`INSERT INTO roomlog_polls(message_id, chat, ref, question, options, created_at) VALUES (?, ?, ?, ?, ?, ?)`,
		id, chat.String(), ref, question, string(opts), time.Now().UTC().Format(time.RFC3339))
	return err
}

type poll struct {
	ref    string
	byHash map[string]string // hex SHA-256 of option text → option text
}

func loadPoll(ctx context.Context, db *sql.DB, id string) (*poll, error) {
	var ref, opts string
	err := db.QueryRowContext(ctx, `SELECT ref, options FROM roomlog_polls WHERE message_id = ?`, id).Scan(&ref, &opts)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	} else if err != nil {
		return nil, err
	}
	var options []string
	if err := json.Unmarshal([]byte(opts), &options); err != nil {
		return nil, err
	}
	p := &poll{ref: ref, byHash: map[string]string{}}
	for _, o := range options {
		sum := sha256.Sum256([]byte(o))
		p.byHash[hex.EncodeToString(sum[:])] = o
	}
	return p, nil
}

// --- Passing events on to RoomLog. ---

type event map[string]any

func (e event) with(more event) event {
	out := event{}
	for k, v := range e {
		out[k] = v
	}
	for k, v := range more {
		out[k] = v
	}
	return out
}

// forwarder delivers events to RoomLog one at a time, in order (a changed vote must not
// overtake the first one). Events are kept in the database until RoomLog has them, so
// votes survive RoomLog being down, being updated, or the helper restarting.
type forwarder struct {
	cfg    config
	db     *sql.DB
	wake   chan struct{}
	client *http.Client
	// firstDelay is the first wait after a failed delivery; it doubles up to maxRetryDelay.
	firstDelay time.Duration
}

// maxRetryDelay caps the wait between attempts while RoomLog is unreachable.
const maxRetryDelay = 5 * time.Minute

func initEvents(ctx context.Context, db *sql.DB) error {
	_, err := db.ExecContext(ctx, `CREATE TABLE IF NOT EXISTS roomlog_events (
		id         INTEGER PRIMARY KEY AUTOINCREMENT,
		body       TEXT NOT NULL,
		created_at TEXT NOT NULL
	)`)
	return err
}

func newForwarder(cfg config, db *sql.DB) *forwarder {
	// RoomLog runs next to the helper: never send its events through an HTTP
	// proxy from the environment (Docker often sets one), which couldn't reach it.
	transport := http.DefaultTransport.(*http.Transport).Clone()
	transport.Proxy = nil
	return &forwarder{cfg: cfg, db: db, wake: make(chan struct{}, 1), firstDelay: time.Second,
		client: &http.Client{Timeout: 10 * time.Second, Transport: transport}}
}

func (f *forwarder) send(e event) {
	e["at"] = time.Now().UTC().Format(time.RFC3339)
	body, err := json.Marshal(e)
	if err != nil {
		log.Printf("can't encode event: %v", err)
		return
	}
	if f.cfg.webhookURL == "" {
		// No RoomLog to tell (testing): name the kind only — bodies carry
		// phone numbers and message text, which don't belong in logs.
		fmt.Printf("EVENT type=%v\n", e["type"])
		return
	}
	if _, err := f.db.Exec(`INSERT INTO roomlog_events(body, created_at) VALUES (?, ?)`,
		string(body), time.Now().UTC().Format(time.RFC3339)); err != nil {
		log.Printf("can't store event type=%v, dropping it (%v)", e["type"], err)
		return
	}
	select {
	case f.wake <- struct{}{}:
	default: // already woken
	}
}

func (f *forwarder) run(ctx context.Context) {
	if f.cfg.webhookURL == "" {
		return
	}
	for {
		f.deliverAll(ctx) // also picks up whatever was left from before a restart
		select {
		case <-ctx.Done():
			return
		case <-f.wake:
		case <-time.After(time.Minute): // in case a wake-up was missed
		}
	}
}

// deliverAll sends stored events oldest first until none are left. If RoomLog can't take
// one, it waits and tries the same event again (never skipping ahead), backing off up to
// maxRetryDelay. Only an event RoomLog says is malformed is dropped.
func (f *forwarder) deliverAll(ctx context.Context) {
	delay := f.firstDelay
	for ctx.Err() == nil {
		var id int64
		var body string
		err := f.db.QueryRowContext(ctx, `SELECT id, body FROM roomlog_events ORDER BY id LIMIT 1`).Scan(&id, &body)
		if errors.Is(err, sql.ErrNoRows) {
			return
		}
		if err != nil {
			log.Printf("reading stored events: %v; retrying in %s", err, delay)
		} else if err = f.post(ctx, []byte(body)); err == nil || permanent(err) {
			if err != nil {
				log.Printf("RoomLog refused event %d for good, dropping it (%v)", id, err)
			}
			if _, err := f.db.ExecContext(ctx, `DELETE FROM roomlog_events WHERE id = ?`, id); err != nil {
				log.Printf("forgetting a delivered event: %v", err)
				sleep(ctx, delay)
			}
			delay = f.firstDelay
			continue
		} else {
			log.Printf("delivering event failed (%v); retrying in %s", err, delay)
		}
		sleep(ctx, delay)
		delay = min(delay*2, maxRetryDelay)
	}
}

// statusError is RoomLog answering with something other than success.
type statusError struct {
	code   int
	status string
}

func (e statusError) Error() string { return "RoomLog answered " + e.status }

// permanent reports whether retrying can't help: RoomLog found the event malformed.
// Everything else (RoomLog down, a 5xx, a wrong secret or WhatsApp switched off in
// RoomLog, both fixable by an admin) is retried, so no vote is lost meanwhile.
func permanent(err error) bool {
	var se statusError
	return errors.As(err, &se) && (se.code == http.StatusBadRequest || se.code == http.StatusRequestEntityTooLarge ||
		se.code == http.StatusUnprocessableEntity)
}

// post signs the call so RoomLog can check it came from us and isn't a replay:
// X-RoomLog-Signature is "sha256=" + hex HMAC-SHA256 of "<timestamp>.<body>".
func (f *forwarder) post(ctx context.Context, body []byte) error {
	ts := strconv.FormatInt(time.Now().Unix(), 10)
	mac := hmac.New(sha256.New, []byte(f.cfg.webhookSecret))
	mac.Write([]byte(ts + "."))
	mac.Write(body)
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, f.cfg.webhookURL, bytes.NewReader(body))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("X-RoomLog-Timestamp", ts)
	req.Header.Set("X-RoomLog-Signature", "sha256="+hex.EncodeToString(mac.Sum(nil)))
	resp, err := f.client.Do(req)
	if err != nil {
		return err
	}
	resp.Body.Close()
	if resp.StatusCode >= 300 {
		return statusError{resp.StatusCode, resp.Status}
	}
	return nil
}
