// whatsapp-helper links one WhatsApp number to RoomLog as a "linked device" (like WhatsApp
// Web) using whatsmeow, and gives RoomLog a small local HTTP API to send messages and polls.
// Replies, poll votes and reactions are passed back to RoomLog's webhook, signed.
//
// This uses WhatsApp unofficially: it is against WhatsApp's terms and the number can be
// banned. Use a dedicated number, never the church office's main one. See README.md.
package main

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"log"
	"net"
	"net/http"
	"os"
	"os/signal"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/mdp/qrterminal/v3"
	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/store"
	"go.mau.fi/whatsmeow/store/sqlstore"
	waLog "go.mau.fi/whatsmeow/util/log"
	_ "modernc.org/sqlite"
)

type config struct {
	dbPath        string // SQLite file holding the WhatsApp session, our poll records and undelivered events
	listen        string // address of the local HTTP API
	token         string // bearer token RoomLog must send to the API
	webhookURL    string // where events go; if empty they are printed instead
	webhookSecret string // HMAC key for signing webhook calls
	logLevel      string // whatsmeow's own log level
}

func env(name, def string) string {
	if v := strings.TrimSpace(os.Getenv(name)); v != "" {
		return v
	}
	return def
}

func loadConfig() (config, error) {
	c := config{
		dbPath:        env("WA_DB", "whatsapp.db"),
		listen:        env("WA_LISTEN", "127.0.0.1:8090"),
		token:         os.Getenv("WA_TOKEN"),
		webhookURL:    os.Getenv("WA_WEBHOOK_URL"),
		webhookSecret: os.Getenv("WA_WEBHOOK_SECRET"),
		logLevel:      env("WA_LOG_LEVEL", "WARN"),
	}
	host, _, err := net.SplitHostPort(c.listen)
	if err != nil {
		return c, fmt.Errorf("WA_LISTEN %q: %w", c.listen, err)
	}
	if c.token == "" {
		if ip := net.ParseIP(host); host != "localhost" && (ip == nil || !ip.IsLoopback()) {
			return c, errors.New("WA_TOKEN is required when WA_LISTEN is not a loopback address: anyone who can reach the API can send messages as this number")
		}
		log.Printf("warning: WA_TOKEN is not set; the API is open to anything on this machine")
	}
	if c.webhookURL != "" && c.webhookSecret == "" {
		return c, errors.New("WA_WEBHOOK_SECRET is required with WA_WEBHOOK_URL, so RoomLog can tell the calls are genuine")
	}
	return c, nil
}

// helper ties the WhatsApp client, our database and the event forwarder together.
type helper struct {
	cfg    config
	cli    *whatsmeow.Client
	db     *sql.DB
	events *forwarder

	mu sync.Mutex
	qr string // current pairing code while waiting to be linked

	sendMu   sync.Mutex
	lastSend time.Time

	fatal chan error // stops the process (e.g. logged out), so a supervisor restarts it
}

func main() {
	log.SetFlags(log.LstdFlags | log.Lmsgprefix)
	log.SetPrefix("whatsapp-helper: ")
	if err := run(); err != nil {
		log.Fatal(err)
	}
}

func run() error {
	cfg, err := loadConfig()
	if err != nil {
		return err
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	dsn := "file:" + cfg.dbPath + "?_pragma=foreign_keys(1)&_pragma=busy_timeout(5000)&_pragma=journal_mode(WAL)"
	db, err := sql.Open("sqlite", dsn)
	if err != nil {
		return err
	}
	defer db.Close()
	waLogger := waLog.Stdout("WhatsApp", cfg.logLevel, false)
	container := sqlstore.NewWithDB(db, "sqlite", waLogger.Sub("Store"))
	if err := container.Upgrade(ctx); err != nil {
		return fmt.Errorf("preparing database: %w", err)
	}
	if err := initPolls(ctx, db); err != nil {
		return fmt.Errorf("preparing database: %w", err)
	}
	if err := initEvents(ctx, db); err != nil {
		return fmt.Errorf("preparing database: %w", err)
	}
	device, err := container.GetFirstDevice(ctx)
	if err != nil {
		return err
	}
	// The name shown under "Linked devices" on the phone.
	store.SetOSInfo("RoomLog", [3]uint32{0, 1, 0})

	h := &helper{
		cfg:    cfg,
		cli:    whatsmeow.NewClient(device, waLogger.Sub("Client")),
		db:     db,
		events: newForwarder(cfg, db),
		fatal:  make(chan error, 1),
	}
	h.cli.AddEventHandler(h.onEvent)
	go h.events.run(ctx)

	srv := &http.Server{Addr: cfg.listen, Handler: h.routes(), ReadHeaderTimeout: 10 * time.Second}
	go func() {
		log.Printf("API listening on http://%s", cfg.listen)
		if err := srv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
			h.stop(fmt.Errorf("API server: %w", err))
		}
	}()

	if h.cli.Store.ID == nil {
		go h.pair(ctx)
	} else {
		log.Printf("connecting as +%s", h.cli.Store.ID.User)
		if err := h.cli.Connect(); err != nil {
			return fmt.Errorf("connecting to WhatsApp: %w", err)
		}
	}

	var result error
	select {
	case <-ctx.Done():
		log.Printf("shutting down")
	case result = <-h.fatal:
	}
	shutdownCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	_ = srv.Shutdown(shutdownCtx)
	h.cli.Disconnect() // undelivered events stay in the database for next time
	return result
}

func (h *helper) stop(err error) {
	select {
	case h.fatal <- err:
	default:
	}
}

// pair shows QR codes until someone scans one with the phone that owns the number.
// Each code lasts about 20 seconds; when WhatsApp runs out of codes we start again.
func (h *helper) pair(ctx context.Context) {
	for ctx.Err() == nil {
		qrCh, err := h.cli.GetQRChannel(ctx)
		if err != nil {
			h.stop(fmt.Errorf("starting pairing: %w", err))
			return
		}
		if err := h.cli.Connect(); err != nil {
			log.Printf("connecting to WhatsApp: %v; retrying in 10s", err)
			sleep(ctx, 10*time.Second)
			continue
		}
		for item := range qrCh {
			switch item.Event {
			case whatsmeow.QRChannelEventCode:
				h.setQR(item.Code)
				fmt.Println("\nLink RoomLog: on the phone with the RoomLog number, open WhatsApp >")
				fmt.Println("Settings > Linked devices > Link a device, and scan this code:")
				qrterminal.GenerateHalfBlock(item.Code, qrterminal.L, os.Stdout)
			case whatsmeow.QRChannelSuccess.Event:
				h.setQR("")
				log.Printf("linked to +%s", h.cli.Store.ID.User)
				return
			case whatsmeow.QRChannelTimeout.Event:
				h.setQR("")
				log.Printf("nobody scanned the code in time; showing new ones")
			case whatsmeow.QRChannelEventError:
				h.setQR("")
				log.Printf("pairing failed: %v", item.Error)
			default:
				h.setQR("")
				log.Printf("pairing stopped: %s", item.Event)
			}
		}
		h.cli.Disconnect()
		sleep(ctx, 2*time.Second)
	}
}

func (h *helper) setQR(code string) {
	h.mu.Lock()
	h.qr = code
	h.mu.Unlock()
}

func (h *helper) currentQR() string {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.qr
}

func sleep(ctx context.Context, d time.Duration) {
	select {
	case <-ctx.Done():
	case <-time.After(d):
	}
}
