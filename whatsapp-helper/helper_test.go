package main

import (
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"testing"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/types"
)

func TestNormalizePhone(t *testing.T) {
	good := map[string]string{
		"+44 7700 900123":   "447700900123",
		"0044-7700-900123":  "447700900123",
		"(+1) 555.010.9999": "15550109999",
		"+852 9123 4567":    "85291234567",
		"  +447700900123  ": "447700900123",
	}
	for in, want := range good {
		got, err := normalizePhone(in)
		if err != nil || got != want {
			t.Errorf("normalizePhone(%q) = %q, %v; want %q", in, got, err, want)
		}
	}
	for _, in := range []string{"07700 900123", "", "+44 7700 abc", "+0 1234567", "+12", "+1234567890123456", "44+7700900123", "++447700900123"} {
		if got, err := normalizePhone(in); err == nil {
			t.Errorf("normalizePhone(%q) = %q; want an error", in, got)
		}
	}
}

// Votes carry SHA-256 hashes of the option text; check ours match whatsmeow's.
func TestPollRoundTrip(t *testing.T) {
	db, err := sql.Open("sqlite", "file:"+filepath.Join(t.TempDir(), "t.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	ctx := context.Background()
	if err := initPolls(ctx, db); err != nil {
		t.Fatal(err)
	}
	opts := []string{"Approve", "Decline"}
	chat := types.NewJID("447700900123", types.DefaultUserServer)
	if err := savePoll(ctx, db, "MSG1", chat, "booking:42", "Approve booking #42?", opts); err != nil {
		t.Fatal(err)
	}
	p, err := loadPoll(ctx, db, "MSG1")
	if err != nil || p == nil {
		t.Fatalf("loadPoll: %v, %v", p, err)
	}
	if p.ref != "booking:42" {
		t.Errorf("ref = %q", p.ref)
	}
	for i, h := range whatsmeow.HashPollOptions(opts) {
		if got := p.byHash[hex.EncodeToString(h)]; got != opts[i] {
			t.Errorf("hash of %q maps to %q", opts[i], got)
		}
	}
	if p, err := loadPoll(ctx, db, "nope"); p != nil || err != nil {
		t.Errorf("unknown poll: %v, %v", p, err)
	}
}

func TestWebhookSignature(t *testing.T) {
	const secret = "s3cret"
	var gotBody []byte
	var gotTS, gotSig string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		gotBody, _ = io.ReadAll(r.Body)
		gotTS, gotSig = r.Header.Get("X-RoomLog-Timestamp"), r.Header.Get("X-RoomLog-Signature")
	}))
	defer srv.Close()
	f := newForwarder(config{webhookURL: srv.URL, webhookSecret: secret})
	if err := f.post(context.Background(), []byte(`{"type":"poll_vote"}`)); err != nil {
		t.Fatal(err)
	}
	mac := hmac.New(sha256.New, []byte(secret))
	mac.Write([]byte(gotTS + "." + string(gotBody)))
	if want := "sha256=" + hex.EncodeToString(mac.Sum(nil)); gotSig != want {
		t.Errorf("signature %q, want %q", gotSig, want)
	}
}

func TestWebhookErrorStatusIsFailure(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusInternalServerError)
	}))
	defer srv.Close()
	f := newForwarder(config{webhookURL: srv.URL, webhookSecret: "x"})
	if err := f.post(context.Background(), []byte(`{}`)); err == nil {
		t.Error("a 500 from RoomLog should count as not delivered")
	}
}

func TestConfigRequiresTokenOffLoopback(t *testing.T) {
	t.Setenv("WA_LISTEN", "0.0.0.0:8090")
	t.Setenv("WA_TOKEN", "")
	if _, err := loadConfig(); err == nil {
		t.Error("listening publicly without a token should be refused")
	}
	t.Setenv("WA_LISTEN", "127.0.0.1:8090")
	t.Setenv("WA_WEBHOOK_URL", "http://127.0.0.1:8080/hook")
	t.Setenv("WA_WEBHOOK_SECRET", "")
	if _, err := loadConfig(); err == nil {
		t.Error("a webhook without a secret should be refused")
	}
}
