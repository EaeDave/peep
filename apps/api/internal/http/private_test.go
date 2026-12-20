package http

import (
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"regexp"
	"strings"
	"testing"
	"time"

	"github.com/livekit/protocol/auth"
	"github.com/livekit/protocol/livekit"
	"google.golang.org/protobuf/encoding/protojson"

	"peep/api/internal/chat"
)

// A private room: never listed, joined by link plus the server key (never by
// either alone), its pass opens only that room, rotating revokes the link,
// changing the key revokes every pass, an API restart keeps it, and Discord
// never hears its code.
func TestPrivateRoom(t *testing.T) {
	var discord []string
	hook := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		b, _ := io.ReadAll(r.Body)
		discord = append(discord, string(b))
		w.WriteHeader(204)
	}))
	defer hook.Close()
	chats, err := chat.New(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	slk := &sentLK{fakeLK: fakeLK{live: map[string]int64{}}}
	lk := &slk.fakeLK
	cfg := Config{APIKey: "k", APISecret: "secretsecretsecretsecretsecret12", InviteSecret: "inv", ServerName: "Casa", DiscordWebhookURL: hook.URL, AdminUser: "admin", AdminPassword: "pw"}
	s := New(cfg, newStore(t), slk, chats)
	s.rl = newLimiter(1000, time.Minute) // this test makes more requests than one IP may per minute
	h := s.Handler()

	w := request(h, "POST", "/rooms", "inv", `{"name":"Rafa","private":true}`)
	var created struct{ Code, Link, Pass string }
	json.Unmarshal(w.Body.Bytes(), &created)
	if w.Code != http.StatusCreated || created.Code == "" || created.Pass == "" || !regexp.MustCompile(`^[A-Za-z0-9_-]{22,64}$`).MatchString(created.Link) {
		t.Fatalf("create private: %d %s", w.Code, w.Body)
	}
	if len(discord) != 0 {
		t.Fatalf("private room announced: %v", discord)
	}
	if w := request(h, "POST", "/rooms", "inv", `{"name":"Rafa"}`); w.Code != http.StatusCreated || strings.Contains(w.Body.String(), "link") || strings.Contains(w.Body.String(), "pass") || len(discord) != 1 {
		t.Fatalf("open room: %d %s %v", w.Code, w.Body, discord)
	}
	if meta := parseMeta(lk.meta[created.Code]); !meta.Private {
		t.Fatalf("livekit room not created private: %q", lk.meta[created.Code])
	}
	lk.live["OPN-ROM"] = time.Now().Unix() // someone in an open room

	// Never in the public list; flagged in the admin one.
	if body := request(h, "GET", "/rooms", "inv", "").Body.String(); strings.Contains(body, created.Code) || !strings.Contains(body, "OPN-ROM") {
		t.Fatalf("list: %s", body)
	}
	if body := request(h, "GET", "/admin/rooms", s.signAdmin(time.Now().Add(time.Hour)), "").Body.String(); !strings.Contains(body, `"code":"`+created.Code+`","name":"","fixed":false,"private":true`) {
		t.Fatalf("admin list: %s", body)
	}

	invite := func(h http.Handler, link string) (int, string, string) {
		w := request(h, "POST", "/invites/"+link+"/join", "inv", `{"name":"Bia"}`)
		var b struct {
			Token, URL, Room, Pass, ServerName string
			Private                            bool
		}
		json.Unmarshal(w.Body.Bytes(), &b)
		if w.Code == http.StatusOK && (b.Token == "" || b.Room != created.Code || b.ServerName != "Casa" || !b.Private) {
			t.Fatalf("invite body: %s", w.Body)
		}
		return w.Code, b.Pass, w.Body.String()
	}
	// The link alone opens nothing: no key, or a wrong one, is 401 before the link is even read.
	for _, key := range []string{"", "errada"} {
		if w := request(h, "POST", "/invites/"+created.Link+"/join", key, `{"name":"Bia"}`); w.Code != http.StatusUnauthorized || strings.Contains(w.Body.String(), "token") {
			t.Errorf("join by link with key %q: %d %s, want 401", key, w.Code, w.Body)
		}
	}
	c, biaPass, _ := invite(h, created.Link)
	if c != http.StatusOK || biaPass == "" {
		t.Fatalf("join by link: %d", c)
	}

	// The pass works in its room only.
	room := "/rooms/" + created.Code
	for _, ok := range []struct{ method, path, body string }{
		{"POST", room + "/join", `{"name":"Bia"}`},
		{"GET", room, ""},
		{"GET", room + "/messages", ""},
		{"POST", room + "/messages", `{"name":"Bia","identity":"bia-1","text":"oi"}`},
	} {
		if w := request(h, ok.method, ok.path, biaPass, ok.body); w.Code >= 300 {
			t.Errorf("pass %s %s: %d %s", ok.method, ok.path, w.Code, w.Body)
		}
	}
	for _, no := range []struct{ method, path, body string }{
		{"GET", "/rooms", ""},
		{"POST", "/rooms", `{"name":"Bia"}`},
		{"POST", "/rooms/OPN-ROM/join", `{"name":"Bia"}`},
		{"GET", "/rooms/OPN-ROM/messages", ""},
		{"GET", "/admin/rooms", ""},
	} {
		if w := request(h, no.method, no.path, biaPass, no.body); w.Code != http.StatusUnauthorized {
			t.Errorf("pass %s %s: %d, want 401", no.method, no.path, w.Code)
		}
	}
	// Private from key holders too: the server key finds no such room.
	keyOff := []struct{ method, path, body string }{
		{"POST", room + "/join", `{"name":"Rafa"}`},
		{"GET", room, ""},
		{"POST", room + "/stats", `{}`},
		{"GET", room + "/messages", ""},
		{"POST", room + "/messages", `{"name":"Rafa","identity":"rafa-1","text":"oi"}`},
		{"POST", room + "/files?name=a.mp4", "0123"},
		{"POST", room + "/preview?identity=rafa-1", ""},
		{"GET", room + "/preview/rafa-1", ""},
		{"GET", room + "/link", ""},
		{"POST", room + "/link", ""},
	}
	for _, no := range keyOff {
		if w := request(h, no.method, no.path, "inv", no.body); w.Code != http.StatusNotFound || !strings.Contains(w.Body.String(), "room not found") {
			t.Errorf("server key %s %s: %d %s, want 404", no.method, no.path, w.Code, w.Body)
		}
	}
	if w := request(h, "GET", room, created.Pass, ""); w.Code != http.StatusOK {
		t.Errorf("creator's pass: %d", w.Code)
	}
	if w := request(h, "GET", room+"/link", created.Pass, ""); w.Code != http.StatusOK || !strings.Contains(w.Body.String(), created.Link) {
		t.Errorf("private room link by its pass: %d %s", w.Code, w.Body)
	}
	forged := strings.Replace(biaPass, created.Code, "OPN-ROM", 1)
	if w := request(h, "GET", "/rooms/OPN-ROM", forged, ""); w.Code != http.StatusUnauthorized {
		t.Errorf("pass edited to another room: %d", w.Code)
	}
	if expired := s.passBearer(created.Code, lk.live[created.Code], 0, time.Now().Add(-time.Second)); request(h, "GET", room, expired, "").Code != http.StatusUnauthorized {
		t.Error("expired pass accepted")
	}
	// A new server key revokes every pass at once.
	rekeyed := cfg
	rekeyed.InviteSecret = "nova"
	if w := request(New(rekeyed, newStore(t), slk, chats).Handler(), "GET", room, biaPass, ""); w.Code != http.StatusUnauthorized {
		t.Errorf("pass after the server key changed: %d", w.Code)
	}

	// Tampered and garbage links are just unknown.
	b := []byte(created.Link)
	b[len(b)-1] ^= 1
	for _, bad := range []string{string(b), "nada", strings.Repeat("A", 30), strings.Repeat("A", 64)} {
		if c, _, body := invite(h, bad); c != http.StatusNotFound || !strings.Contains(body, "link not found") {
			t.Errorf("link %q: %d %s", bad, c, body)
		}
	}
	if w := request(h, "POST", "/rooms/OPN-ROM/link", "inv", ""); w.Code != http.StatusNotFound {
		t.Errorf("rotate an open room: %d", w.Code)
	}

	// Rotate (the creator, by its pass): the old link and every old pass
	// die at once; the caller gets a new pass and the room hears the new link.
	w = request(h, "POST", room+"/link", created.Pass, "")
	var rotated struct{ Link, Pass string }
	json.Unmarshal(w.Body.Bytes(), &rotated)
	if w.Code != http.StatusOK || rotated.Link == "" || rotated.Link == created.Link || rotated.Pass == "" {
		t.Fatalf("rotate: %d %s", w.Code, w.Body)
	}
	if c, _, _ := invite(h, created.Link); c != http.StatusNotFound {
		t.Errorf("old link after rotate: %d", c)
	}
	for _, old := range []string{biaPass, created.Pass} {
		for _, p := range []struct{ method, path, body string }{
			{"POST", room + "/join", `{"name":"Bia"}`},
			{"GET", room + "/messages", ""},
			{"POST", room + "/link", ""},
		} {
			if w := request(h, p.method, p.path, old, p.body); w.Code != http.StatusUnauthorized {
				t.Errorf("old pass %s %s after rotate: %d, want 401", p.method, p.path, w.Code)
			}
		}
	}
	if w := request(h, "GET", room, rotated.Pass, ""); w.Code != http.StatusOK {
		t.Errorf("caller's new pass: %d", w.Code)
	}
	last := slk.sent[len(slk.sent)-1]
	if last.Room != created.Code || last.GetTopic() != LinkTopic || last.Kind != livekit.DataPacket_RELIABLE || string(last.Data) != `{"link":"`+rotated.Link+`"}` {
		t.Errorf("new link not sent to the room: %+v", last)
	}
	c, biaPass, _ = invite(h, rotated.Link) // an app inside re-joins through the new link
	if c != http.StatusOK || request(h, "GET", room, biaPass, "").Code != http.StatusOK {
		t.Errorf("re-join through the new link: %d", c)
	}

	// API restart: a fresh process over the same LiveKit keeps link and pass, and the revocation.
	h2 := New(cfg, newStore(t), slk, chats).Handler()
	if w := request(h2, "GET", room, "inv", ""); w.Code != http.StatusNotFound {
		t.Errorf("server key after restart: %d, want 404", w.Code)
	}
	if w := request(h2, "GET", room, biaPass, ""); w.Code != http.StatusOK {
		t.Errorf("pass after restart: %d", w.Code)
	}
	if w := request(h2, "GET", room, created.Pass, ""); w.Code != http.StatusUnauthorized {
		t.Errorf("revoked pass after restart: %d", w.Code)
	}
	if c, _, _ := invite(h2, rotated.Link); c != http.StatusOK {
		t.Errorf("link after restart: %d", c)
	}
	if body := request(h2, "GET", "/rooms", "inv", "").Body.String(); strings.Contains(body, created.Code) {
		t.Errorf("listed after restart: %s", body)
	}

	// The room ends (LiveKit dropped it); a new room reusing the code does not open with the old link.
	delete(lk.live, created.Code)
	if c, _, _ := invite(h2, rotated.Link); c != http.StatusNotFound {
		t.Errorf("link of a finished room: %d", c)
	}
	// Its code reused by a later room (private with the same gen, or open), after the store forgot it.
	lk.live[created.Code] = time.Now().Add(time.Hour).Unix()
	if c, _, _ := invite(h2, rotated.Link); c != http.StatusNotFound {
		t.Errorf("link opened a new room with the same code: %d", c)
	}
	for _, meta := range []string{lk.meta[created.Code], ""} {
		lk.meta[created.Code] = meta
		if w := request(New(cfg, newStore(t), slk, chats).Handler(), "GET", room, biaPass, ""); w.Code != http.StatusUnauthorized {
			t.Errorf("pass opened a new room (metadata %q) with the same code: %d", meta, w.Code)
		}
	}
	for _, m := range discord {
		if strings.Contains(m, created.Code) {
			t.Errorf("private code sent to Discord: %s", m)
		}
	}
	// A new code that LiveKit already runs (the store forgot it on a restart) is never handed out or overwritten.
	for _, private := range []bool{false, true} {
		if _, err := s.claim(context.Background(), "OPN-ROM", private); !errors.Is(err, errTaken) || lk.meta["OPN-ROM"] != "" {
			t.Errorf("claim of a live code (private %v): %v, metadata %q", private, err, lk.meta["OPN-ROM"])
		}
	}
	lk.down = true
	if w := request(New(cfg, newStore(t), slk, chats).Handler(), "POST", "/rooms", "inv", `{"name":"Rafa","private":true}`); w.Code != http.StatusServiceUnavailable { // own rate limit budget
		t.Errorf("create private with livekit down: %d", w.Code)
	}
}

// Open and fixed rooms have links too, and they also need the server key. A
// fixed room's link works even with nobody inside and dies with the fixed room;
// an open room's link dies with the room.
func TestOpenAndFixedRoomLinks(t *testing.T) {
	lk := &sentLK{fakeLK: fakeLK{live: map[string]int64{}}}
	chats, _ := chat.New(t.TempDir())
	store := newStore(t)
	h := New(Config{APIKey: "k", APISecret: "secretsecretsecretsecretsecret12", InviteSecret: "inv", ServerName: "Casa"}, store, lk, chats).Handler()
	fixed, err := store.AddFixed("Geral", time.Now())
	if err != nil {
		t.Fatal(err)
	}
	var created struct{ Code string }
	json.Unmarshal(request(h, "POST", "/rooms", "inv", `{"name":"Rafa"}`).Body.Bytes(), &created)
	lk.live[created.Code] = time.Now().Unix() // someone joined the open room

	linkOf := func(code string) string {
		w := request(h, "GET", "/rooms/"+code+"/link", "inv", "")
		var b struct{ Link string }
		json.Unmarshal(w.Body.Bytes(), &b)
		if w.Code != http.StatusOK || b.Link == "" {
			t.Fatalf("link of %s: %d %s", code, w.Code, w.Body)
		}
		return b.Link
	}
	for _, code := range []string{fixed.Code, created.Code} {
		link := linkOf(code)
		if linkOf(code) != link {
			t.Errorf("%s: link changed between two reads", code)
		}
		if w := request(h, "GET", "/rooms/"+code+"/link", "errada", ""); w.Code != http.StatusUnauthorized {
			t.Errorf("%s link with a wrong key: %d", code, w.Code)
		}
		for _, key := range []string{"", "errada"} {
			if w := request(h, "POST", "/invites/"+link+"/join", key, `{"name":"Bia"}`); w.Code != http.StatusUnauthorized {
				t.Errorf("%s join by link with key %q: %d, want 401", code, key, w.Code)
			}
		}
		w := request(h, "POST", "/invites/"+link+"/join", "inv", `{"name":"Bia"}`)
		var b struct {
			Token, Room, Pass string
			Private           bool
		}
		json.Unmarshal(w.Body.Bytes(), &b)
		if w.Code != http.StatusOK || b.Token == "" || b.Room != code || b.Private || b.Pass != "" {
			t.Errorf("%s join by link: %d %s", code, w.Code, w.Body)
		}
	}

	// The open room ends: its link is gone, and a later room with the same code does not open with it.
	openLink := linkOf(created.Code)
	delete(lk.live, created.Code)
	if w := request(h, "POST", "/invites/"+openLink+"/join", "inv", `{"name":"Bia"}`); w.Code != http.StatusNotFound {
		t.Errorf("link of a finished open room: %d", w.Code)
	}
	lk.live[created.Code] = time.Now().Add(time.Hour).Unix()
	if w := request(h, "POST", "/invites/"+openLink+"/join", "inv", `{"name":"Bia"}`); w.Code != http.StatusNotFound {
		t.Errorf("old link opened a new room with the same code: %d", w.Code)
	}

	// The fixed room is deleted: its link opens nothing.
	fixedLink := linkOf(fixed.Code)
	if _, err := store.RemoveFixed(fixed.Code); err != nil {
		t.Fatal(err)
	}
	if w := request(h, "POST", "/invites/"+fixedLink+"/join", "inv", `{"name":"Bia"}`); w.Code != http.StatusNotFound {
		t.Errorf("link of a deleted fixed room: %d", w.Code)
	}
}

// bodyHook runs fn when the handler starts reading the body, so a test can put
// another request in the middle of one.
type bodyHook struct {
	fn   func()
	body io.Reader
}

func (b *bodyHook) Read(p []byte) (int, error) {
	if b.fn != nil {
		b.fn()
		b.fn = nil
	}
	return b.body.Read(p)
}

// A link change landing while a join by the old link is being handled must not
// bring the revoked passes back, and that join gets no access.
func TestRotateDuringInviteJoin(t *testing.T) {
	lk := &sentLK{fakeLK: fakeLK{live: map[string]int64{}}}
	chats, _ := chat.New(t.TempDir())
	h := New(Config{APIKey: "k", APISecret: "secretsecretsecretsecretsecret12", InviteSecret: "inv"}, newStore(t), lk, chats).Handler()
	var created struct{ Code, Link, Pass string }
	json.Unmarshal(request(h, "POST", "/rooms", "inv", `{"name":"Rafa","private":true}`).Body.Bytes(), &created)
	room := "/rooms/" + created.Code

	var rotated int
	r := httptest.NewRequest("POST", "/invites/"+created.Link+"/join", &bodyHook{
		fn:   func() { rotated = request(h, "POST", room+"/link", created.Pass, "").Code },
		body: strings.NewReader(`{"name":"Bia"}`),
	})
	r.Header.Set("Authorization", "Bearer inv")
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if rotated != http.StatusOK {
		t.Fatalf("rotate in the middle: %d", rotated)
	}
	if w.Code != http.StatusNotFound || strings.Contains(w.Body.String(), "pass") {
		t.Errorf("join by the link revoked mid-request: %d %s", w.Code, w.Body)
	}
	if c := request(h, "GET", room, created.Pass, "").Code; c != http.StatusUnauthorized {
		t.Errorf("revoked pass valid again: %d", c)
	}
}

// The webhook of a private room posts nothing to Discord.
func TestPrivateRoomWebhookSilent(t *testing.T) {
	called := 0
	hook := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { called++; w.WriteHeader(204) }))
	defer hook.Close()
	cfg := Config{APIKey: "key", APISecret: "secretsecretsecretsecretsecret12", InviteSecret: "inv", DiscordWebhookURL: hook.URL}
	chats, _ := chat.New(t.TempDir())
	h := New(cfg, newStore(t), &fakeLK{}, chats).Handler()
	for _, ev := range []string{"participant_joined", "participant_left", "room_finished"} {
		event := &livekit.WebhookEvent{Id: ev, Event: ev, Room: &livekit.Room{Name: "PRV-ROM", Metadata: `{"private":true,"gen":0}`}, Participant: &livekit.ParticipantInfo{Identity: "bia-1", Name: "Bia"}}
		if c := sendWebhook(t, h, cfg, event); c != http.StatusNoContent {
			t.Fatalf("%s: %d", ev, c)
		}
	}
	if called != 0 {
		t.Fatalf("Discord called %d times for a private room", called)
	}
}

func sendWebhook(t *testing.T, h http.Handler, cfg Config, event *livekit.WebhookEvent) int {
	t.Helper()
	body, err := protojson.Marshal(event)
	if err != nil {
		t.Fatal(err)
	}
	hash := sha256.Sum256(body)
	jwt, err := auth.NewAccessToken(cfg.APIKey, cfg.APISecret).SetSha256(base64.StdEncoding.EncodeToString(hash[:])).ToJWT()
	if err != nil {
		t.Fatal(err)
	}
	r := httptest.NewRequest("POST", "/webhooks/livekit", strings.NewReader(string(body)))
	r.Header.Set("Authorization", jwt)
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	return w.Code
}
