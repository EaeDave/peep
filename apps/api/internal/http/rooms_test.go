package http

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/livekit/protocol/livekit"

	"peep/api/internal/chat"
)

type listed struct {
	Name  string
	Rooms []struct {
		Code, Name string
		Fixed      bool
		People     []struct {
			Identity, Name, Emoji, Watching string
			Mic, Camera, Screen             bool
		}
	}
}

func request(h http.Handler, method, path, bearer, body string) *httptest.ResponseRecorder {
	r := httptest.NewRequest(method, path, strings.NewReader(body))
	r.Header.Set("Authorization", "Bearer "+bearer)
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	return w
}

// The list needs the invite secret and shows fixed rooms first (even empty),
// then the live temporary ones, oldest first, with who is in each.
func TestListRooms(t *testing.T) {
	store := newStore(t)
	now := time.Now()
	geral, _ := store.AddFixed("Geral", now)
	jogos, _ := store.AddFixed("Jogos", now)
	track := func(src livekit.TrackSource, muted bool) *livekit.TrackInfo {
		return &livekit.TrackInfo{Source: src, Muted: muted}
	}
	lk := &fakeLK{
		live: map[string]int64{
			"GDN-K22":  now.Add(-time.Hour).Unix(),
			"AAA-AAA":  now.Add(-2 * time.Hour).Unix(),
			jogos.Code: now.Add(-time.Minute).Unix(),
		},
		people: map[string][]*livekit.ParticipantInfo{
			"GDN-K22": {
				{Identity: "bia-2", Name: "Bia", JoinedAt: now.Unix(), Attributes: map[string]string{"emoji": "🦊"}, Tracks: []*livekit.TrackInfo{track(livekit.TrackSource_MICROPHONE, true), track(livekit.TrackSource_SCREEN_SHARE, false)}},
				{Identity: "rafa-1", Name: "Rafa", JoinedAt: now.Add(-time.Minute).Unix(), Attributes: map[string]string{"emoji": strings.Repeat("x", 17), "assistindo": "bia-2"}, Tracks: []*livekit.TrackInfo{track(livekit.TrackSource_MICROPHONE, false), track(livekit.TrackSource_CAMERA, true)}},
			},
			jogos.Code: {{Identity: "leo-3", Name: "Leo", JoinedAt: now.Unix(), Attributes: map[string]string{"assistindo": strings.Repeat("x", 500)}}},
		},
	}
	h := New(Config{APIKey: "k", APISecret: "secretsecretsecretsecretsecret12", InviteSecret: "inv", ServerName: "Casa"}, store, lk, nil).Handler()

	if w := request(h, "GET", "/rooms", "wrong", ""); w.Code != http.StatusUnauthorized {
		t.Fatalf("wrong secret: %d", w.Code)
	}
	w := request(h, "GET", "/rooms", "inv", "")
	if w.Code != http.StatusOK {
		t.Fatalf("list: %d %s", w.Code, w.Body)
	}
	body := w.Body.String()
	var got listed
	if err := json.Unmarshal([]byte(body), &got); err != nil {
		t.Fatal(err)
	}
	if got.Name != "Casa" {
		t.Errorf("server name %q", got.Name)
	}
	if len(got.Rooms) != 4 {
		t.Fatalf("rooms: %s", body)
	}
	for i, want := range []struct {
		code, name string
		fixed      bool
		people     int
	}{{geral.Code, "Geral", true, 0}, {jogos.Code, "Jogos", true, 1}, {"AAA-AAA", "", false, 0}, {"GDN-K22", "", false, 2}} {
		r := got.Rooms[i]
		if r.Code != want.code || r.Name != want.name || r.Fixed != want.fixed || len(r.People) != want.people {
			t.Errorf("room %d = %+v, want %+v", i, r, want)
		}
	}
	if !strings.Contains(body, `"people":[]`) {
		t.Errorf("empty room without people array: %s", body)
	}
	if strings.Contains(body, "createdAt") || strings.Contains(body, "joinedAt") {
		t.Errorf("admin-only times in the public list: %s", body)
	}
	// Sorted by join time; muted mic/camera are off, a screen share is always on.
	rafa, bia := got.Rooms[3].People[0], got.Rooms[3].People[1]
	// The emoji attribute travels with each person; text too long to be an emoji does not.
	// So does whose screen each one watches: the Início counts the viewers.
	if rafa.Identity != "rafa-1" || rafa.Name != "Rafa" || !rafa.Mic || rafa.Camera || rafa.Screen || rafa.Emoji != "" || rafa.Watching != "bia-2" {
		t.Errorf("rafa: %+v", rafa)
	}
	if bia.Identity != "bia-2" || bia.Mic || bia.Camera || !bia.Screen || bia.Emoji != "🦊" || bia.Watching != "" {
		t.Errorf("bia: %+v", bia)
	}
	// Watching nobody's share in the room is dropped.
	if leo := got.Rooms[1].People[0]; leo.Watching != "" {
		t.Errorf("leo: %+v", leo)
	}

	// Polling every 5 s must leave the 30/min join/create budget alone.
	for range 40 {
		if w := request(h, "GET", "/rooms", "inv", ""); w.Code != http.StatusOK {
			t.Fatalf("poll: %d", w.Code)
		}
	}
	if c := join(h, "GDN-K22"); c != http.StatusOK {
		t.Errorf("join after polling: %d", c)
	}

	lk.down = true
	if w := request(h, "GET", "/rooms", "inv", ""); w.Code != http.StatusBadGateway {
		t.Errorf("livekit down: %d", w.Code)
	}
}

// People who joined in the same second keep one order: the apps name a
// temporary room after them.
func TestListRoomsSameSecondOrder(t *testing.T) {
	now := time.Now()
	people := []*livekit.ParticipantInfo{
		{Identity: "leo-1", Name: "Léo", JoinedAt: now.Unix()},
		{Identity: "bia-2", Name: "Bia", JoinedAt: now.Unix()},
		{Identity: "caio-3", Name: "Caio", JoinedAt: now.Unix()},
	}
	lk := &fakeLK{live: map[string]int64{"GDN-K22": now.Unix()}, people: map[string][]*livekit.ParticipantInfo{"GDN-K22": people}}
	h := New(Config{APIKey: "k", APISecret: "secretsecretsecretsecretsecret12", InviteSecret: "inv"}, newStore(t), lk, nil).Handler()
	for range 20 {
		var got listed
		if err := json.Unmarshal(request(h, "GET", "/rooms", "inv", "").Body.Bytes(), &got); err != nil {
			t.Fatal(err)
		}
		var names []string
		for _, p := range got.Rooms[0].People {
			names = append(names, p.Name)
		}
		if strings.Join(names, ",") != "Bia,Caio,Léo" {
			t.Fatalf("order %v", names)
		}
		lk.people["GDN-K22"] = []*livekit.ParticipantInfo{people[2], people[0], people[1]}
	}
}

// Admin creates, closes and deletes fixed rooms; the chat dies with each call,
// the room only when deleted.
func TestFixedRoomLifecycle(t *testing.T) {
	store := newStore(t)
	chats, err := chat.New(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	lk := &fakeLK{live: map[string]int64{}}
	s := New(Config{APIKey: "k", APISecret: "secretsecretsecretsecretsecret12", InviteSecret: "inv", AdminUser: "admin", AdminPassword: "pw"}, store, lk, chats)
	h := s.Handler()
	admin := s.signAdmin(time.Now().Add(time.Hour))

	if w := request(h, "POST", "/admin/rooms", "inv", `{"name":"Geral"}`); w.Code != http.StatusUnauthorized {
		t.Fatalf("create without admin: %d", w.Code)
	}
	w := request(h, "POST", "/admin/rooms", admin, `{"name":" Geral "}`)
	var room struct{ Code, Name string }
	json.Unmarshal(w.Body.Bytes(), &room)
	if w.Code != http.StatusCreated || room.Name != "Geral" || room.Code == "" {
		t.Fatalf("create: %d %s", w.Code, w.Body)
	}
	if w := request(h, "POST", "/admin/rooms", admin, `{"name":"geral"}`); w.Code != http.StatusConflict {
		t.Errorf("duplicate name: %d", w.Code)
	}
	if w := request(h, "POST", "/admin/rooms", admin, `{"name":"  "}`); w.Code != http.StatusBadRequest {
		t.Errorf("blank name: %d", w.Code)
	}
	listedCodes := func() []string {
		var got listed
		w := request(h, "GET", "/rooms", "inv", "")
		if err := json.Unmarshal(w.Body.Bytes(), &got); w.Code != http.StatusOK || err != nil {
			t.Fatalf("list: %d %v", w.Code, err)
		}
		var codes []string
		for _, r := range got.Rooms {
			codes = append(codes, r.Code)
		}
		return codes
	}
	post := func() {
		t.Helper()
		if _, err := chats.Post(room.Code, "Rafa", "rafa-1", "oi", "", time.Now()); err != nil {
			t.Fatal(err)
		}
	}

	// Nobody is in it, so LiveKit does not know the room: joining still works.
	if c := join(h, room.Code); c != http.StatusOK {
		t.Fatalf("join empty fixed room: %d", c)
	}

	// The chat lasts while the call is live in LiveKit and goes when it ends.
	post()
	lk.live[room.Code] = time.Now().Unix()
	s.sweep(context.Background())
	if len(chats.History(room.Code)) != 1 {
		t.Fatal("sweep deleted the chat of a live fixed room")
	}
	delete(lk.live, room.Code)
	s.sweep(context.Background())
	if len(chats.History(room.Code)) != 0 {
		t.Fatal("chat of an emptied fixed room kept")
	}

	// Close: everyone out, chat gone, room stays.
	post()
	if w := request(h, "POST", "/admin/rooms/"+room.Code+"/close", admin, ""); w.Code != http.StatusNoContent {
		t.Fatalf("close: %d", w.Code)
	}
	if len(lk.deleted) != 1 || len(chats.History(room.Code)) != 0 {
		t.Fatalf("close: deleted %v, chat %v", lk.deleted, chats.History(room.Code))
	}
	if got := listedCodes(); len(got) != 1 || got[0] != room.Code {
		t.Fatalf("closed fixed room left the list: %v", got)
	}

	// Rename: new name under the same rules, same code; only fixed rooms have one.
	other := request(h, "POST", "/admin/rooms", admin, `{"name":"Jogos"}`)
	var jogos struct{ Code string }
	json.Unmarshal(other.Body.Bytes(), &jogos)
	if w := request(h, "PATCH", "/admin/rooms/"+room.Code, "inv", `{"name":"Papo"}`); w.Code != http.StatusUnauthorized {
		t.Errorf("rename without admin: %d", w.Code)
	}
	w = request(h, "PATCH", "/admin/rooms/"+room.Code, admin, `{"name":" Papo "}`)
	var renamed struct{ Code, Name string }
	json.Unmarshal(w.Body.Bytes(), &renamed)
	if w.Code != http.StatusOK || renamed.Name != "Papo" || renamed.Code != room.Code {
		t.Fatalf("rename: %d %s", w.Code, w.Body)
	}
	if got := store.Fixed(); got[0].Name != "Papo" || got[0].Code != room.Code {
		t.Errorf("rename not stored: %+v", got)
	}
	if w := request(h, "PATCH", "/admin/rooms/"+room.Code, admin, `{"name":"JOGOS"}`); w.Code != http.StatusConflict {
		t.Errorf("rename to a taken name: %d", w.Code)
	}
	if w := request(h, "PATCH", "/admin/rooms/"+room.Code, admin, `{"name":""}`); w.Code != http.StatusBadRequest {
		t.Errorf("rename to a blank name: %d", w.Code)
	}
	temp, _ := store.Create(time.Now())
	if w := request(h, "PATCH", "/admin/rooms/"+temp, admin, `{"name":"Outra"}`); w.Code != http.StatusNotFound {
		t.Errorf("rename of a temporary room: %d", w.Code)
	}
	store.Delete(temp)
	if ok, err := store.RemoveFixed(jogos.Code); !ok || err != nil {
		t.Fatalf("remove second room: %v %v", ok, err)
	}

	// Delete: same, and the room is gone for good.
	post()
	if w := request(h, "DELETE", "/admin/rooms/"+room.Code, admin, ""); w.Code != http.StatusNoContent {
		t.Fatalf("delete: %d", w.Code)
	}
	if len(lk.deleted) != 2 || len(chats.History(room.Code)) != 0 {
		t.Fatalf("delete: deleted %v, chat %v", lk.deleted, chats.History(room.Code))
	}
	if got := listedCodes(); len(got) != 0 {
		t.Fatalf("deleted room still listed: %v", got)
	}
	if c := join(h, room.Code); c != http.StatusNotFound {
		t.Errorf("join deleted room: %d", c)
	}
	if w := request(h, "DELETE", "/admin/rooms/"+room.Code, admin, ""); w.Code != http.StatusNotFound {
		t.Errorf("delete twice: %d", w.Code)
	}
	code, _ := store.Create(time.Now())
	if w := request(h, "DELETE", "/admin/rooms/"+code, admin, ""); w.Code != http.StatusNotFound || !store.Exists(code, time.Now()) {
		t.Errorf("delete of a temporary room: %d", w.Code)
	}
}
