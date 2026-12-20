package http

import (
	"bufio"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/livekit/protocol/auth"
	"github.com/livekit/protocol/livekit"
)

func openEvents(t *testing.T, url string) (*http.Response, *bufio.Reader) {
	t.Helper()
	req, _ := http.NewRequest("GET", url+"/rooms/events", nil)
	req.Header.Set("Authorization", "Bearer inv")
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { res.Body.Close() })
	return res, bufio.NewReader(res.Body)
}

// nextBlock reads one SSE block (up to the blank line), failing after 2 s.
func nextBlock(t *testing.T, r *bufio.Reader) string {
	t.Helper()
	got := make(chan string, 1)
	go func() {
		var b strings.Builder
		for {
			line, err := r.ReadString('\n')
			if err != nil || line == "\n" {
				got <- b.String()
				return
			}
			b.WriteString(line)
		}
	}()
	select {
	case s := <-got:
		return s
	case <-time.After(2 * time.Second):
		t.Fatal("no event")
		return ""
	}
}

// A webhook or a new room reaches every open stream as one "changed".
func TestRoomEventsChanged(t *testing.T) {
	cfg := Config{APIKey: "key", APISecret: "secretsecretsecretsecretsecret12", InviteSecret: "inv"}
	srv := New(cfg, newStore(t), &fakeLK{}, nil)
	srv.events.coalesce = 10 * time.Millisecond
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close) // after the streams close: Close waits for active requests

	if w := request(srv.Handler(), "GET", "/rooms/events", "wrong", ""); w.Code != http.StatusUnauthorized {
		t.Fatalf("wrong secret: %d", w.Code)
	}
	res, r := openEvents(t, ts.URL)
	if res.StatusCode != 200 || res.Header.Get("Content-Type") != "text/event-stream" {
		t.Fatalf("open: %d %s", res.StatusCode, res.Header.Get("Content-Type"))
	}
	_, other := openEvents(t, ts.URL)

	body, _ := json.Marshal(map[string]any{"id": "e1", "event": "participant_joined", "room": map[string]string{"name": "GDN-K22"}, "participant": map[string]string{"name": "Rafa", "identity": "rafa-1"}})
	hash := sha256.Sum256(body)
	jwt, err := auth.NewAccessToken(cfg.APIKey, cfg.APISecret).SetSha256(base64.StdEncoding.EncodeToString(hash[:])).ToJWT()
	if err != nil {
		t.Fatal(err)
	}
	req, _ := http.NewRequest("POST", ts.URL+"/webhooks/livekit", strings.NewReader(string(body)))
	req.Header.Set("Authorization", jwt)
	wh, err := http.DefaultClient.Do(req)
	if err != nil || wh.StatusCode != http.StatusNoContent {
		t.Fatalf("webhook: %v %v", err, wh)
	}
	wh.Body.Close()
	for _, r := range []*bufio.Reader{r, other} {
		if b := nextBlock(t, r); b != "event: changed\ndata:\n" {
			t.Fatalf("after webhook: %q", b)
		}
	}

	if w := request(srv.Handler(), "POST", "/rooms", "inv", `{"name":"Rafa"}`); w.Code != http.StatusCreated {
		t.Fatalf("create: %d %s", w.Code, w.Body)
	}
	if b := nextBlock(t, r); b != "event: changed\ndata:\n" {
		t.Fatalf("after create: %q", b)
	}
}

func TestRoomEventsPing(t *testing.T) {
	srv := New(Config{InviteSecret: "inv"}, newStore(t), &fakeLK{}, nil)
	srv.events.ping = 20 * time.Millisecond
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close) // after the streams close: Close waits for active requests
	_, r := openEvents(t, ts.URL)
	if b := nextBlock(t, r); b != ": ping\n" {
		t.Fatalf("ping: %q", b)
	}
}

// At most events.max streams stay open; closing one frees its slot.
func TestRoomEventsCap(t *testing.T) {
	srv := New(Config{InviteSecret: "inv"}, newStore(t), &fakeLK{}, nil)
	srv.events.max = 3
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close) // after the streams close: Close waits for active requests
	var first *http.Response
	for i := range srv.events.max {
		res, _ := openEvents(t, ts.URL)
		if res.StatusCode != 200 {
			t.Fatalf("stream %d: %d", i, res.StatusCode)
		}
		if i == 0 {
			first = res
		}
	}
	if res, _ := openEvents(t, ts.URL); res.StatusCode != http.StatusTooManyRequests {
		t.Fatalf("over the cap: %d", res.StatusCode)
	}
	first.Body.Close()
	deadline := time.Now().Add(2 * time.Second)
	for {
		res, _ := openEvents(t, ts.URL)
		if res.StatusCode == 200 {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("slot not freed: %d", res.StatusCode)
		}
		time.Sleep(10 * time.Millisecond)
	}
}

// POST /rooms/{code}/changed: key required, identity must be in the room,
// limited per identity, and one accepted call is one "changed" on the stream.
func TestRoomChanged(t *testing.T) {
	lk := &fakeLK{
		live:   map[string]int64{"GDN-K22": time.Now().Unix()},
		people: map[string][]*livekit.ParticipantInfo{"GDN-K22": {{Identity: "rafa-1", Name: "Rafa"}}},
	}
	srv := New(Config{InviteSecret: "inv"}, newStore(t), lk, nil)
	srv.events.coalesce = 10 * time.Millisecond
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)
	h := srv.Handler()
	_, r := openEvents(t, ts.URL)

	if w := request(h, "POST", "/rooms/GDN-K22/changed?identity=rafa-1", "wrong", ""); w.Code != http.StatusUnauthorized {
		t.Fatalf("wrong secret: %d", w.Code)
	}
	if w := request(h, "POST", "/rooms/GDN-K22/changed?identity=bia-2", "inv", ""); w.Code != http.StatusForbidden {
		t.Fatalf("not in room: %d", w.Code)
	}
	// Past the coalesce window: a stray signal from the 401/403 would be its own block, caught below.
	time.Sleep(50 * time.Millisecond)
	if w := request(h, "POST", "/rooms/GDN-K22/changed?identity=rafa-1", "inv", ""); w.Code != http.StatusNoContent {
		t.Fatalf("changed: %d %s", w.Code, w.Body)
	}
	if b := nextBlock(t, r); b != "event: changed\ndata:\n" {
		t.Fatalf("after changed: %q", b)
	}
	// Exactly one event: the next block is the ping, not a second "changed".
	got := make(chan string, 1)
	go func() { line, _ := r.ReadString('\n'); got <- line }()
	select {
	case l := <-got:
		t.Fatalf("second event: %q", l)
	case <-time.After(100 * time.Millisecond):
	}

	codes := map[int]int{}
	for range 6 {
		codes[request(h, "POST", "/rooms/GDN-K22/changed?identity=rafa-1", "inv", "").Code]++
	}
	if codes[http.StatusTooManyRequests] == 0 {
		t.Fatalf("no limit after a burst: %v", codes)
	}
}
