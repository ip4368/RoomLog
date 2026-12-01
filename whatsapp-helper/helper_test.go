package main

import (
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/types"
)

func TestNormalizePhone(t *testing.T) {
	good := map[string]string{
		"+44 7700 900123":     "447700900123",
		"0044-7700-900123":    "447700900123",
		"(+1) 555.010.9999":   "15550109999",
		"+852 9123 4567":      "85291234567",
		"  +447700900123  ":   "447700900123",
		"+44 (0)7700 900123":  "447700900123",
		"0044 (0)7700 900123": "447700900123",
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
	f := newForwarder(config{webhookURL: srv.URL, webhookSecret: secret}, nil)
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
	f := newForwarder(config{webhookURL: srv.URL, webhookSecret: "x"}, nil)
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

func eventsDB(t *testing.T) *sql.DB {
	t.Helper()
	db, err := sql.Open("sqlite", "file:"+filepath.Join(t.TempDir(), "t.db")+"?_pragma=busy_timeout(5000)")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { db.Close() })
	if err := initEvents(context.Background(), db); err != nil {
		t.Fatal(err)
	}
	return db
}

func storedEvents(t *testing.T, db *sql.DB) int {
	t.Helper()
	var n int
	if err := db.QueryRow(`SELECT COUNT(*) FROM roomlog_events`).Scan(&n); err != nil {
		t.Fatal(err)
	}
	return n
}

// A fake RoomLog that answers each call with the next status in line (then 200), and
// remembers the event types it accepted.
type fakeRoomLog struct {
	mu       sync.Mutex
	statuses []int
	got      []string
}

func (s *fakeRoomLog) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	body, _ := io.ReadAll(r.Body)
	s.mu.Lock()
	defer s.mu.Unlock()
	code := http.StatusOK
	if len(s.statuses) > 0 {
		code, s.statuses = s.statuses[0], s.statuses[1:]
	}
	if code == http.StatusOK {
		s.got = append(s.got, string(body))
	}
	w.WriteHeader(code)
}

func (s *fakeRoomLog) accepted() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	var types []string
	for _, b := range s.got {
		var e struct{ Type string }
		_ = json.Unmarshal([]byte(b), &e)
		types = append(types, e.Type)
	}
	return strings.Join(types, ",")
}

// RoomLog being down for a while must not lose votes, or deliver them out of order.
func TestEventsWaitOutAnOutageInOrder(t *testing.T) {
	db := eventsDB(t)
	fake := &fakeRoomLog{statuses: []int{503, 503, 500, 401}}
	srv := httptest.NewServer(fake)
	defer srv.Close()
	f := newForwarder(config{webhookURL: srv.URL, webhookSecret: "x"}, db)
	f.firstDelay = time.Millisecond
	for _, typ := range []string{"a", "b", "c"} {
		f.send(event{"type": typ})
	}
	f.deliverAll(context.Background())
	if got := fake.accepted(); got != "a,b,c" {
		t.Errorf("RoomLog got %q, want a,b,c", got)
	}
	if n := storedEvents(t, db); n != 0 {
		t.Errorf("%d events left after delivery", n)
	}
}

// An event RoomLog calls malformed can never succeed; it must not hold up the rest.
func TestMalformedEventIsDroppedNotRetried(t *testing.T) {
	db := eventsDB(t)
	fake := &fakeRoomLog{statuses: []int{400}}
	srv := httptest.NewServer(fake)
	defer srv.Close()
	f := newForwarder(config{webhookURL: srv.URL, webhookSecret: "x"}, db)
	f.firstDelay = time.Millisecond
	f.send(event{"type": "bad"})
	f.send(event{"type": "good"})
	f.deliverAll(context.Background())
	if got := fake.accepted(); got != "good" {
		t.Errorf("RoomLog got %q, want good", got)
	}
}

// Events stored while RoomLog was unreachable are delivered by the next run, e.g. after
// the helper restarts.
func TestEventsSurviveARestart(t *testing.T) {
	db := eventsDB(t)
	down := httptest.NewServer(http.NotFoundHandler())
	down.Close() // nothing listening
	f := newForwarder(config{webhookURL: down.URL, webhookSecret: "x"}, db)
	f.send(event{"type": "poll_vote"})
	ctx, cancel := context.WithTimeout(context.Background(), 50*time.Millisecond)
	f.deliverAll(ctx)
	cancel()
	if n := storedEvents(t, db); n != 1 {
		t.Fatalf("%d events stored while RoomLog was down, want 1", n)
	}
	fake := &fakeRoomLog{}
	up := httptest.NewServer(fake)
	defer up.Close()
	newForwarder(config{webhookURL: up.URL, webhookSecret: "x"}, db).deliverAll(context.Background())
	if got := fake.accepted(); got != "poll_vote" {
		t.Errorf("after restart RoomLog got %q, want poll_vote", got)
	}
}

// RoomLog gives up on a message after a 400, so that must mean the address is wrong,
// not that WhatsApp was briefly unreachable.
func TestResolveFailureStatus(t *testing.T) {
	for _, c := range []struct {
		err  error
		want int
	}{
		{errors.New("+447700900123 is not on WhatsApp"), http.StatusBadRequest},
		{lookupError{fmt.Errorf("checking +447700900123: %w", context.DeadlineExceeded)}, http.StatusBadGateway},
	} {
		w := httptest.NewRecorder()
		failResolve(w, c.err)
		if w.Code != c.want {
			t.Errorf("%v: status %d, want %d", c.err, w.Code, c.want)
		}
	}
}
