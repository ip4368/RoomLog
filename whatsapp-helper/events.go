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

	if r := msg.GetReactionMessage(); r != nil {
		// An empty emoji means the reaction was removed.
		h.events.send(base.with(event{"type": "reaction", "id": info.ID, "target_id": r.GetKey().GetID(), "emoji": r.GetText()}))
		return
	}

	text := msg.GetConversation()
	quoted := ""
	if ext := msg.GetExtendedTextMessage(); ext != nil {
		text = ext.GetText()
		quoted = ext.GetContextInfo().GetStanzaID()
	}
	if text == "" {
		return // pictures, voice notes, stickers…: not something RoomLog can act on
	}
	h.events.send(base.with(event{"type": "message", "id": info.ID, "text": text, "reply_to": quoted}))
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

func initPolls(ctx context.Context, db *sql.DB) error {
	_, err := db.ExecContext(ctx, `CREATE TABLE IF NOT EXISTS roomlog_polls (
		message_id TEXT PRIMARY KEY,
		chat       TEXT NOT NULL,
		ref        TEXT NOT NULL DEFAULT '',
		question   TEXT NOT NULL,
		options    TEXT NOT NULL,
		created_at TEXT NOT NULL
	)`)
	return err
}

func savePoll(ctx context.Context, db *sql.DB, id string, chat types.JID, ref, question string, options []string) error {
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

// forwarder delivers events one at a time, in order (a changed vote must not overtake the
// first one), retrying for a while if RoomLog is down.
type forwarder struct {
	cfg    config
	queue  chan []byte
	client *http.Client
}

func newForwarder(cfg config) *forwarder {
	// RoomLog runs next to the helper: never send its events through an HTTP
	// proxy from the environment (Docker often sets one), which couldn't reach it.
	transport := http.DefaultTransport.(*http.Transport).Clone()
	transport.Proxy = nil
	return &forwarder{cfg: cfg, queue: make(chan []byte, 1000), client: &http.Client{Timeout: 10 * time.Second, Transport: transport}}
}

func (f *forwarder) send(e event) {
	e["at"] = time.Now().UTC().Format(time.RFC3339)
	body, err := json.Marshal(e)
	if err != nil {
		log.Printf("can't encode event: %v", err)
		return
	}
	if f.cfg.webhookURL == "" {
		fmt.Printf("EVENT %s\n", body) // no RoomLog to tell: show it (handy while testing)
		return
	}
	select {
	case f.queue <- body:
	default:
		log.Printf("event queue full, dropping: %s", body)
	}
}

func (f *forwarder) run(ctx context.Context) {
	for {
		select {
		case <-ctx.Done():
			return
		case body := <-f.queue:
			f.deliver(ctx, body)
		}
	}
}

// drain makes a last attempt at whatever is still queued when shutting down.
func (f *forwarder) drain(ctx context.Context) {
	for {
		select {
		case body := <-f.queue:
			if err := f.post(ctx, body); err != nil {
				log.Printf("undelivered at shutdown: %s", body)
			}
		default:
			return
		}
	}
}

func (f *forwarder) deliver(ctx context.Context, body []byte) {
	delay := time.Second
	for attempt := 1; ; attempt++ {
		err := f.post(ctx, body)
		if err == nil {
			return
		}
		if attempt == 6 || ctx.Err() != nil {
			// Logged in full so nothing is silently lost; RoomLog can be told by hand.
			log.Printf("giving up delivering event after %d tries (%v): %s", attempt, err, body)
			return
		}
		log.Printf("delivering event failed (%v); retrying in %s", err, delay)
		sleep(ctx, delay)
		delay *= 2
	}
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
		return fmt.Errorf("RoomLog answered %s", resp.Status)
	}
	return nil
}
