package http

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/livekit/protocol/livekit"

	"peep/api/internal/chat"
)

// The list announces the Peep Music and never shows it as a person; its lines reach the
// chat only with MUSIC_SECRET, and nobody else can speak as it.
func TestMusicInRoomAPI(t *testing.T) {
	store := newStore(t)
	code, _ := store.Create(time.Now())
	chats, err := chat.New(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	lk := &sentLK{fakeLK: fakeLK{
		live: map[string]int64{code: time.Now().Unix()},
		people: map[string][]*livekit.ParticipantInfo{code: {
			{Identity: "peep-music", Name: "Peep Music"},
			{Identity: "bia-1", Name: "Bia"},
		}},
	}}
	cfg := Config{APIKey: "key", APISecret: "secretsecretsecretsecretsecret12", InviteSecret: "inv", MusicURL: "https://api.x/music", MusicSecret: "ms"}
	h := New(cfg, store, lk, chats).Handler()

	var got struct {
		Music string
		Rooms []struct{ People []struct{ Identity string } }
	}
	w := request(h, "GET", "/rooms", "inv", "")
	json.Unmarshal(w.Body.Bytes(), &got)
	if got.Music != "https://api.x/music" || len(got.Rooms) != 1 || len(got.Rooms[0].People) != 1 || got.Rooms[0].People[0].Identity != "bia-1" {
		t.Fatalf("list: %s", w.Body)
	}
	if w := request(New(Config{InviteSecret: "inv"}, store, lk, chats).Handler(), "GET", "/rooms", "inv", ""); strings.Contains(w.Body.String(), "music") {
		t.Fatalf("music announced without MUSIC_URL: %s", w.Body)
	}

	if w := request(h, "POST", "/internal/rooms/"+code+"/notice", "inv", `{"text":"Tocando Lua, pedida por Bia"}`); w.Code != http.StatusUnauthorized {
		t.Fatalf("notice with the invite secret: %d", w.Code)
	}
	if w := request(h, "POST", "/internal/rooms/"+code+"/notice", "ms", `{"text":"Tocando Lua, pedida por Bia"}`); w.Code != http.StatusCreated {
		t.Fatalf("notice: %d %s", w.Code, w.Body)
	}
	hist := chats.History(code)
	if len(hist) != 1 || hist[0].Author != "Peep Music" || hist[0].Identity != "peep-music" || hist[0].Text != "Tocando Lua, pedida por Bia" {
		t.Fatalf("history: %+v", hist)
	}
	if len(lk.sent) != 1 || lk.sent[0].GetTopic() != ChatTopic {
		t.Fatalf("notice not pushed: %+v", lk.sent)
	}
	if w := request(h, "POST", "/rooms/"+code+"/messages", "inv", `{"name":"Peep Music","identity":"peep-music","text":"oi"}`); w.Code != http.StatusBadRequest {
		t.Fatalf("a person posted as the Peep Music: %d", w.Code)
	}
	if w := request(h, "POST", "/rooms/"+code+"/messages", "inv", `{"name":"Peep Music","identity":"bia-1","text":"oi"}`); w.Code != http.StatusBadRequest {
		t.Fatalf("a person posted with the Peep Music's name: %d", w.Code)
	}

	// The room's count leaves the bot out; a room not live has nobody.
	var room struct{ Participants int }
	w = request(h, "GET", "/rooms/"+code, "inv", "")
	if json.Unmarshal(w.Body.Bytes(), &room); w.Code != 200 || room.Participants != 1 {
		t.Fatalf("room: %d %s", w.Code, w.Body)
	}
	empty, _ := store.Create(time.Now())
	w = request(h, "GET", "/rooms/"+empty, "inv", "")
	if json.Unmarshal(w.Body.Bytes(), &room); w.Code != 200 || room.Participants != 0 {
		t.Fatalf("empty room: %d %s", w.Code, w.Body)
	}

	// The Peep Music's lines skip the per-address limit; without its secret they don't.
	for i := range 40 {
		if w := request(h, "POST", "/internal/rooms/"+code+"/notice", "ms", `{"text":"linha"}`); w.Code != http.StatusCreated {
			t.Fatalf("notice %d: %d", i, w.Code)
		}
	}
	limited := false
	for range 40 {
		limited = limited || request(h, "POST", "/internal/rooms/"+code+"/notice", "wrong", `{"text":"x"}`).Code == http.StatusTooManyRequests
	}
	if !limited {
		t.Fatal("notices without the secret are not rate limited")
	}
}

// The Peep Music entering or leaving a room is not posted to Discord.
func TestMusicWebhookSilent(t *testing.T) {
	called := 0
	hook := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { called++; w.WriteHeader(204) }))
	defer hook.Close()
	cfg := Config{APIKey: "key", APISecret: "secretsecretsecretsecretsecret12", InviteSecret: "inv", DiscordWebhookURL: hook.URL}
	chats, _ := chat.New(t.TempDir())
	h := New(cfg, newStore(t), &fakeLK{}, chats).Handler()
	for _, ev := range []string{"participant_joined", "participant_left"} {
		event := &livekit.WebhookEvent{Id: ev, Event: ev, Room: &livekit.Room{Name: "GDN-K22"}, Participant: &livekit.ParticipantInfo{Identity: "peep-music", Name: "Peep Music"}}
		if c := sendWebhook(t, h, cfg, event); c != http.StatusNoContent {
			t.Fatalf("%s: %d", ev, c)
		}
	}
	if called != 0 {
		t.Fatalf("Discord called %d times for the Peep Music", called)
	}
}
