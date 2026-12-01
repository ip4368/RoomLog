package main

import (
	"context"
	"crypto/subtle"
	"encoding/json"
	"errors"
	"fmt"
	"math/rand/v2"
	"net/http"
	"strings"
	"time"
	"unicode/utf8"

	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/types"
	"rsc.io/qr"
)

// Messages are spaced out so RoomLog never sends a burst; bursts of identical messages are
// one of the things that get unofficial numbers banned.
const minSendGap = 2 * time.Second

func (h *helper) routes() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /status", h.status)
	mux.HandleFunc("GET /qr.png", h.qrPNG)
	mux.HandleFunc("POST /send/text", h.sendText)
	mux.HandleFunc("POST /send/poll", h.sendPoll)
	mux.HandleFunc("GET /groups", h.groups)
	mux.HandleFunc("POST /logout", h.logout)
	return h.auth(mux)
}

func (h *helper) auth(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if h.cfg.token != "" {
			got := strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")
			if subtle.ConstantTimeCompare([]byte(got), []byte(h.cfg.token)) != 1 {
				fail(w, http.StatusUnauthorized, "missing or wrong token")
				return
			}
		}
		r.Body = http.MaxBytesReader(w, r.Body, 64<<10)
		next.ServeHTTP(w, r)
	})
}

func reply(w http.ResponseWriter, code int, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(code)
	_ = json.NewEncoder(w).Encode(v)
}

func fail(w http.ResponseWriter, code int, msg string) {
	reply(w, code, map[string]string{"error": msg})
}

func decode(w http.ResponseWriter, r *http.Request, v any) bool {
	dec := json.NewDecoder(r.Body)
	dec.DisallowUnknownFields()
	if err := dec.Decode(v); err != nil {
		fail(w, http.StatusBadRequest, "bad JSON: "+err.Error())
		return false
	}
	return true
}

func (h *helper) status(w http.ResponseWriter, r *http.Request) {
	out := map[string]any{
		"linked":    h.cli.Store.ID != nil,
		"connected": h.cli.IsConnected(),
		"logged_in": h.cli.IsLoggedIn(),
	}
	if id := h.cli.Store.ID; id != nil {
		out["phone"] = id.User
	}
	if qr := h.currentQR(); qr != "" {
		out["qr"] = qr // render this as a QR code to link without terminal access
	}
	reply(w, http.StatusOK, out)
}

// qrPNG is the current pairing code as an image, so RoomLog's Settings page can show it.
func (h *helper) qrPNG(w http.ResponseWriter, r *http.Request) {
	code := h.currentQR()
	if code == "" {
		fail(w, http.StatusNotFound, "no code to scan: already linked, or still starting")
		return
	}
	img, err := qr.Encode(code, qr.M)
	if err != nil {
		fail(w, http.StatusInternalServerError, err.Error())
		return
	}
	img.Scale = 6
	w.Header().Set("Content-Type", "image/png")
	w.Header().Set("Cache-Control", "no-store")
	_, _ = w.Write(img.PNG())
}

// ready checks we can send right now.
func (h *helper) ready(w http.ResponseWriter) bool {
	if h.cli.Store.ID == nil {
		fail(w, http.StatusServiceUnavailable, "not linked yet: scan the QR code first")
		return false
	}
	if !h.cli.IsLoggedIn() {
		fail(w, http.StatusServiceUnavailable, "not connected to WhatsApp right now")
		return false
	}
	return true
}

type textIn struct {
	To   string `json:"to"`
	Text string `json:"text"`
}

func (h *helper) sendText(w http.ResponseWriter, r *http.Request) {
	var in textIn
	if !decode(w, r, &in) || !h.ready(w) {
		return
	}
	text := strings.TrimSpace(in.Text)
	if text == "" || utf8.RuneCountInString(text) > 4096 {
		fail(w, http.StatusBadRequest, "text must be 1–4096 characters")
		return
	}
	to, err := h.resolve(r.Context(), in.To)
	if err != nil {
		fail(w, http.StatusBadRequest, err.Error())
		return
	}
	id, err := h.send(r.Context(), to, &waE2E.Message{Conversation: &text})
	if err != nil {
		fail(w, http.StatusBadGateway, "sending failed: "+err.Error())
		return
	}
	reply(w, http.StatusOK, map[string]string{"id": id, "to": to.String()})
}

type pollIn struct {
	To       string   `json:"to"`
	Question string   `json:"question"`
	Options  []string `json:"options"`
	// Ref is RoomLog's own reference (e.g. "booking:42"), handed back with every vote.
	Ref string `json:"ref"`
}

func (h *helper) sendPoll(w http.ResponseWriter, r *http.Request) {
	var in pollIn
	if !decode(w, r, &in) || !h.ready(w) {
		return
	}
	question := strings.TrimSpace(in.Question)
	if question == "" || utf8.RuneCountInString(question) > 255 {
		fail(w, http.StatusBadRequest, "question must be 1–255 characters")
		return
	}
	// Votes arrive as hashes of the option text, so options must be distinct to tell apart.
	if len(in.Options) < 2 || len(in.Options) > 12 {
		fail(w, http.StatusBadRequest, "a poll needs 2–12 options")
		return
	}
	seen := map[string]bool{}
	options := make([]string, len(in.Options))
	for i, o := range in.Options {
		o = strings.TrimSpace(o)
		if o == "" || utf8.RuneCountInString(o) > 100 || seen[o] {
			fail(w, http.StatusBadRequest, "options must be distinct and 1–100 characters")
			return
		}
		seen[o] = true
		options[i] = o
	}
	to, err := h.resolve(r.Context(), in.To)
	if err != nil {
		fail(w, http.StatusBadRequest, err.Error())
		return
	}
	// One choice only: approvals are either/or.
	id, err := h.send(r.Context(), to, h.cli.BuildPollCreation(question, options, 1))
	if err != nil {
		fail(w, http.StatusBadGateway, "sending failed: "+err.Error())
		return
	}
	if err := savePoll(r.Context(), h.db, id, to, strings.TrimSpace(in.Ref), question, options); err != nil {
		// The poll went out, but votes on it can't be matched up; say so rather than hide it.
		fail(w, http.StatusInternalServerError, "poll sent as "+id+" but not recorded: "+err.Error())
		return
	}
	reply(w, http.StatusOK, map[string]string{"id": id, "to": to.String()})
}

func (h *helper) groups(w http.ResponseWriter, r *http.Request) {
	if !h.ready(w) {
		return
	}
	gs, err := h.cli.GetJoinedGroups(r.Context())
	if err != nil {
		fail(w, http.StatusBadGateway, err.Error())
		return
	}
	out := make([]map[string]string, 0, len(gs))
	for _, g := range gs {
		out = append(out, map[string]string{"jid": g.JID.String(), "name": g.Name})
	}
	reply(w, http.StatusOK, out)
}

// logout unlinks this server from the number. The process then exits so it comes back
// showing a fresh QR code.
func (h *helper) logout(w http.ResponseWriter, r *http.Request) {
	if h.cli.Store.ID == nil {
		fail(w, http.StatusConflict, "not linked")
		return
	}
	if err := h.cli.Logout(r.Context()); err != nil {
		fail(w, http.StatusBadGateway, err.Error())
		return
	}
	reply(w, http.StatusOK, map[string]bool{"logged_out": true})
	h.stop(errors.New("unlinked via /logout; restart to link again"))
}

func (h *helper) send(ctx context.Context, to types.JID, msg *waE2E.Message) (string, error) {
	h.sendMu.Lock()
	defer h.sendMu.Unlock()
	wait := time.Until(h.lastSend.Add(minSendGap + time.Duration(rand.Int64N(int64(time.Second)))))
	if wait > 0 {
		select {
		case <-ctx.Done():
			return "", ctx.Err()
		case <-time.After(wait):
		}
	}
	resp, err := h.cli.SendMessage(ctx, to, msg)
	h.lastSend = time.Now()
	if err != nil {
		return "", err
	}
	return resp.ID, nil
}

// resolve turns "+44 7700 900123" (or a group JID from /groups) into a WhatsApp address,
// checking the number is actually on WhatsApp.
func (h *helper) resolve(ctx context.Context, to string) (types.JID, error) {
	to = strings.TrimSpace(to)
	if strings.Contains(to, "@") {
		jid, err := types.ParseJID(to)
		if err != nil || (jid.Server != types.GroupServer && jid.Server != types.DefaultUserServer) {
			return types.JID{}, fmt.Errorf("%q is not a phone number or group", to)
		}
		return jid, nil
	}
	digits, err := normalizePhone(to)
	if err != nil {
		return types.JID{}, err
	}
	res, err := h.cli.IsOnWhatsApp(ctx, []string{"+" + digits})
	if err != nil {
		return types.JID{}, fmt.Errorf("checking +%s: %w", digits, err)
	}
	if len(res) == 0 || !res[0].IsIn {
		return types.JID{}, fmt.Errorf("+%s is not on WhatsApp", digits)
	}
	return res[0].JID, nil
}

// normalizePhone accepts international numbers written the usual ways: "+44 7700 900123",
// "0044-7700-900123", "(+1) 555.010.9999". Local numbers ("07700 900123") are refused,
// because the country can't be guessed here.
func normalizePhone(s string) (string, error) {
	var b strings.Builder
	plus := false
	for i, r := range s {
		switch {
		case r >= '0' && r <= '9':
			b.WriteRune(r)
		case r == '+' && b.Len() == 0 && !plus:
			plus = true
		case r == ' ' || r == '-' || r == '.' || r == '(' || r == ')':
		default:
			return "", fmt.Errorf("%q has an unexpected character at position %d", s, i+1)
		}
	}
	d := b.String()
	if !plus {
		if !strings.HasPrefix(d, "00") {
			return "", fmt.Errorf("%q needs its country code, e.g. +44 7700 900123", s)
		}
		d = d[2:]
	}
	if len(d) < 7 || len(d) > 15 || d[0] == '0' {
		return "", fmt.Errorf("%q is not a valid international number", s)
	}
	return d, nil
}
