package music

import (
	"bufio"
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/livekit/protocol/livekit"
)

// --- a WebM like yt-dlp's, built by hand ---

func ebml(id uint64, parts ...[]byte) []byte {
	var idb []byte
	for v := id; v > 0; v >>= 8 {
		idb = append([]byte{byte(v)}, idb...)
	}
	body := bytes.Join(parts, nil)
	size := binary.BigEndian.AppendUint64(nil, uint64(len(body)))
	size[0] = 0x01 // 8-byte size
	return append(append(idb, size...), body...)
}

func num(v uint64) []byte { return binary.BigEndian.AppendUint64(nil, v) }

// opusWebM has one Opus track of 20 ms packets lasting ms.
func opusWebM(ms int) []byte {
	return webmWith("A_OPUS", "OpusHead\x01\x02", ms)
}

func webmWith(codec, priv string, ms int) []byte {
	seg := [][]byte{
		ebml(idInfo, ebml(idTimecodeScale, num(1_000_000))),
		ebml(idTracks, ebml(idTrackEntry, ebml(idTrackNumber, num(1)), ebml(idCodecID, []byte(codec)), ebml(idCodecPrivate, []byte(priv)))),
	}
	for c := 0; c < ms; c += 1000 {
		parts := [][]byte{ebml(idTimecode, num(uint64(c)))}
		for rel := 0; rel < 1000 && c+rel < ms; rel += 20 {
			// track 1, relative time, keyframe, CELT 20 ms packet
			parts = append(parts, ebml(idSimpleBlock, []byte{0x81, byte(rel >> 8), byte(rel), 0x80, 0xF8, 0xFF, 0xFE}))
		}
		seg = append(seg, ebml(idCluster, parts...))
	}
	return append(ebml(idEBML, ebml(idDocType, []byte("webm"))), ebml(idSegment, seg...)...)
}

// --- fakes ---

type fakeLK struct {
	mu     sync.Mutex
	people map[string][]*livekit.ParticipantInfo
}

func (f *fakeLK) ListParticipants(_ context.Context, r *livekit.ListParticipantsRequest) (*livekit.ListParticipantsResponse, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	return &livekit.ListParticipantsResponse{Participants: f.people[r.Room]}, nil
}

// set puts these identities (name = identity capitalized) in the room, and the bot.
func (f *fakeLK) set(code string, ids ...string) {
	f.mu.Lock()
	defer f.mu.Unlock()
	ps := []*livekit.ParticipantInfo{{Identity: "peep-music", Name: "Peep Music"}}
	for _, id := range ids {
		ps = append(ps, &livekit.ParticipantInfo{Identity: id, Name: strings.ToUpper(id[:1]) + id[1:strings.Index(id, "-")]})
	}
	f.people[code] = ps
}

type fakeBot struct {
	mu      sync.Mutex
	samples int
	closed  bool
}

func (b *fakeBot) WriteSample([]byte, time.Duration) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.samples++
	return nil
}

func (b *fakeBot) SendState([]byte) error { return nil }

func (b *fakeBot) Close() {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.closed = true
}

func (b *fakeBot) is(f func(*fakeBot) bool) bool {
	b.mu.Lock()
	defer b.mu.Unlock()
	return f(b)
}

type env struct {
	t  *testing.T
	s  *Service
	lk *fakeLK
	h  http.Handler
}

func newEnv(t *testing.T, dir string) *env {
	t.Helper()
	lk := &fakeLK{people: map[string][]*livekit.ParticipantInfo{}}
	connect := func(string, func(), func(bool)) (Bot, error) { return &fakeBot{}, nil }
	s, err := New(Config{DataDir: dir, InviteSecret: "inv", CacheBytes: 1 << 30, LiveKit: lk, Connect: connect})
	if err != nil {
		t.Fatal(err)
	}
	return &env{t: t, s: s, lk: lk, h: s.Handler()}
}

func (e *env) do(method, path string, body io.Reader) *httptest.ResponseRecorder {
	r := httptest.NewRequest(method, path, body)
	r.Header.Set("Authorization", "Bearer inv")
	w := httptest.NewRecorder()
	e.h.ServeHTTP(w, r)
	return w
}

func (e *env) cmd(code, action string, body map[string]any) *httptest.ResponseRecorder {
	b, _ := json.Marshal(body)
	return e.do("POST", "/music/rooms/"+code+"/"+action, bytes.NewReader(b))
}

// play asks for a song; need says whether the app must upload it.
func (e *env) play(code, identity, id string, ms int) (status int, need bool) {
	w := e.cmd(code, "play", map[string]any{"identity": identity, "videoId": id, "title": "Song " + id, "durationMs": ms})
	var res struct{ Need bool }
	json.Unmarshal(w.Body.Bytes(), &res)
	return w.Code, res.Need
}

func (e *env) put(code, identity, id string, body io.Reader) int {
	return e.do("PUT", "/music/files/"+id+"?room="+code+"&identity="+identity, body).Code
}

func (e *env) room(code string) (rm room) {
	e.s.mu.Lock()
	defer e.s.mu.Unlock()
	return *e.s.rooms[code]
}

// bot waits for the room's bot to be connected.
func (e *env) bot(code string) *fakeBot {
	e.t.Helper()
	var b Bot
	waitFor(e.t, "bot of "+code, func() bool { b = e.room(code).bot; return b != nil })
	return b.(*fakeBot)
}

func (e *env) notices() []string {
	var out []string
	for {
		select {
		case n := <-e.s.notices:
			out = append(out, n.text)
		default:
			return out
		}
	}
}

func waitFor(t *testing.T, what string, ok func() bool) {
	t.Helper()
	for deadline := time.Now().Add(3 * time.Second); !ok(); time.Sleep(5 * time.Millisecond) {
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %s", what)
		}
	}
}

const (
	gdn = "GDN-K22"
	lua = "luaLuaLua01"
	evi = "evidencias1"
)

// cached gets a song into the cache through the routes, as an app would.
func (e *env) cached(code, identity, id string, ms int) {
	e.t.Helper()
	if c, need := e.play(code, identity, id, ms); c != 200 || !need {
		e.t.Fatalf("play %s: %d need=%v", id, c, need)
	}
	if c := e.put(code, identity, id, bytes.NewReader(opusWebM(ms))); c != 204 {
		e.t.Fatalf("upload %s: %d", id, c)
	}
}

// --- tests ---

func TestWebMStreamed(t *testing.T) {
	file := opusWebM(3000)
	p := newParser(0)
	for i := 0; i < len(file); i += 7 { // arriving in small pieces, as an upload does
		if err := p.feed(file[i:min(i+7, len(file))]); err != nil {
			t.Fatal(err)
		}
	}
	if len(p.frames) != 150 || p.received() != 3000 || p.frames[50].at != 1000 || p.frames[0].dur != 20*time.Millisecond {
		t.Fatalf("frames %d received %d", len(p.frames), p.received())
	}
}

func TestCacheEvictsLeastRecentlyPlayed(t *testing.T) {
	dir := t.TempDir()
	c, err := openCache(dir, 250)
	if err != nil {
		t.Fatal(err)
	}
	t0 := time.Now()
	add := func(id string, at time.Time) {
		os.WriteFile(c.path(id), make([]byte, 100), 0o600)
		c.put(id, Meta{Size: 100}, at)
	}
	add("aaaaaaaaaaa", t0)
	add("bbbbbbbbbbb", t0.Add(time.Second))
	c.touch("aaaaaaaaaaa", t0.Add(2*time.Second)) // played again: b is now the oldest
	add("ccccccccccc", t0.Add(3*time.Second))
	if !c.has("aaaaaaaaaaa") || c.has("bbbbbbbbbbb") || !c.has("ccccccccccc") || c.size != 200 {
		t.Fatalf("after eviction: %v size %d", c.entries, c.size)
	}
	if _, err := os.Stat(c.path("bbbbbbbbbbb")); !os.IsNotExist(err) {
		t.Fatal("evicted file still on disk")
	}
	// A lower cap on the next start trims the cache too.
	if err := c.save(); err != nil { // the sweep's job in the service
		t.Fatal(err)
	}
	c, err = openCache(dir, 150)
	if err != nil {
		t.Fatal(err)
	}
	if c.has("aaaaaaaaaaa") || !c.has("ccccccccccc") || c.size != 100 {
		t.Fatalf("reopened with a lower cap: %v size %d", c.entries, c.size)
	}
}

// Only the room's people, with the server key, command the music.
func TestPresence(t *testing.T) {
	e := newEnv(t, t.TempDir())
	e.lk.set(gdn, "bia-1")
	r := httptest.NewRequest("POST", "/music/rooms/"+gdn+"/play", strings.NewReader(`{"identity":"bia-1"}`))
	r.Header.Set("Authorization", "Bearer wrong")
	w := httptest.NewRecorder()
	e.h.ServeHTTP(w, r)
	if w.Code != 401 {
		t.Fatalf("wrong key: %d", w.Code)
	}
	if c, _ := e.play(gdn, "intruso-9", lua, 3000); c != 403 {
		t.Fatalf("play from outside the room: %d", c)
	}
	if c := e.cmd(gdn, "stop", map[string]any{"identity": "intruso-9"}).Code; c != 403 {
		t.Fatalf("stop from outside the room: %d", c)
	}
	if c := e.put(gdn, "intruso-9", lua, bytes.NewReader(opusWebM(3000))); c != 403 {
		t.Fatalf("upload from outside the room: %d", c)
	}
	if c := e.do("GET", "/music/rooms/"+gdn+"?identity=intruso-9", nil).Code; c != 403 {
		t.Fatalf("state from outside the room: %d", c)
	}
	if c := e.do("GET", "/music/rooms/"+gdn+"?identity=bia-1", nil).Code; c != 200 {
		t.Fatalf("state: %d", c)
	}
	if c, _ := e.play(gdn, "bia-1", lua, 0); c != 422 {
		t.Fatalf("live stream: %d", c)
	}
	if c, _ := e.play(gdn, "bia-1", lua, 16*60*1000); c != 422 {
		t.Fatalf("over 15 min: %d", c)
	}
}

func TestUploadChecks(t *testing.T) {
	e := newEnv(t, t.TempDir())
	e.lk.set(gdn, "bia-1", "leo-3")
	if c, need := e.play(gdn, "bia-1", lua, 3000); c != 200 || !need {
		t.Fatalf("play: %d need=%v", c, need)
	}
	for name, file := range map[string][]byte{
		"not a WebM":      []byte("<html>certainly not audio</html>"),
		"Vorbis":          webmWith("A_VORBIS", "\x02", 3000),
		"another length":  opusWebM(10000),
		"only the header": opusWebM(3000)[:80],
	} {
		if c := e.put(gdn, "bia-1", lua, bytes.NewReader(file)); c != 400 {
			t.Errorf("%s: %d", name, c)
		}
	}
	if e.s.cache.has(lua) {
		t.Fatal("a refused file was cached")
	}
	if c := e.put(gdn, "bia-1", lua, bytes.NewReader(opusWebM(3000))); c != 204 {
		t.Fatalf("real file: %d", c)
	}
	if !e.s.cache.has(lua) || e.s.cache.entries[lua].Uploader != "Bia" {
		t.Fatalf("not cached: %+v", e.s.cache.entries)
	}
	if c := e.put(gdn, "bia-1", lua, bytes.NewReader(opusWebM(3000))); c != 409 {
		t.Fatalf("second upload: %d", c)
	}
	// Played again: straight from the cache.
	if c, need := e.play(gdn, "leo-3", lua, 3000); c != 200 || need {
		t.Fatalf("cached song: %d need=%v", c, need)
	}
	// 10 uploads a minute per person (Bia already used 6).
	for i := range 4 {
		if c := e.put(gdn, "bia-1", lua, bytes.NewReader(nil)); c == 429 {
			t.Fatalf("limited at upload %d", 7+i)
		}
	}
	if c := e.put(gdn, "bia-1", lua, bytes.NewReader(nil)); c != 429 {
		t.Fatalf("11th upload in a minute: %d", c)
	}
}

// Two rooms asking for the same song download it once; both play it while it arrives,
// each its own queue.
func TestDedupeAndTwoRooms(t *testing.T) {
	const jog = "AAA-AAA"
	e := newEnv(t, t.TempDir())
	e.lk.set(gdn, "bia-1")
	e.lk.set(jog, "leo-3")
	if _, need := e.play(gdn, "bia-1", lua, 3000); !need {
		t.Fatal("first request not asked to upload")
	}
	if _, need := e.play(jog, "leo-3", lua, 3000); need {
		t.Fatal("same song asked twice")
	}
	e.cached(jog, "leo-3", evi, 3000)

	file := opusWebM(3000)
	pr, pw := io.Pipe()
	done := make(chan int)
	go func() { done <- e.put(gdn, "bia-1", lua, pr) }()
	pw.Write(file[:len(file)/2])
	waitFor(t, "room A playing the arriving song", func() bool {
		cur := e.room(gdn).Current
		return cur != nil && cur.VideoID == lua
	})
	if c := e.put(jog, "leo-3", lua, bytes.NewReader(file)); c != 409 {
		t.Fatalf("upload during another: %d", c)
	}
	if cur, q := e.room(jog).Current, e.room(jog).Queue; cur == nil || cur.VideoID != evi || len(q) != 1 || q[0].VideoID != lua {
		t.Fatalf("room B: %+v %+v", cur, q)
	}
	pw.Write(file[len(file)/2:])
	pw.Close()
	if c := <-done; c != 204 {
		t.Fatalf("upload: %d", c)
	}
	e.bot(gdn)
	e.bot(jog)
}

func TestResumeFromSavedState(t *testing.T) {
	dir := t.TempDir()
	e := newEnv(t, dir)
	e.lk.set(gdn, "bia-1")
	e.cached(gdn, "bia-1", lua, 60000)
	e.play(gdn, "bia-1", evi, 3000) // queued, waiting for its file
	e.bot(gdn)
	e.cmd(gdn, "seek", map[string]any{"identity": "bia-1", "positionMs": 42000})
	waitFor(t, "playing from 42 s", func() bool { rm := e.room(gdn); return rm.live && rm.PosMs >= 42000 })
	e.s.sweep(context.Background(), time.Now())

	// The process restarts: the room comes back at the same second.
	e2 := newEnv(t, dir)
	e2.lk.set(gdn, "bia-1")
	rm := e2.room(gdn)
	if rm.Current == nil || rm.Current.VideoID != lua || rm.PosMs < 42000 || rm.PosMs > 43000 || rm.Paused || !rm.reconnecting || rm.audio == nil {
		t.Fatalf("resumed: %+v at %d", rm.Current, rm.PosMs)
	}
	if len(rm.Queue) != 1 || rm.Queue[0].VideoID != evi {
		t.Fatalf("queue lost: %+v", rm.Queue)
	}
	e2.s.sweep(context.Background(), time.Now())
	b := e2.bot(gdn)
	waitFor(t, "audio after the restart", func() bool { return b.is(func(b *fakeBot) bool { return b.samples > 0 }) })
	if e2.room(gdn).reconnecting {
		t.Fatal("still reconnecting with the bot in")
	}
}

func TestBotLeaves(t *testing.T) {
	t.Run("stop", func(t *testing.T) {
		e := newEnv(t, t.TempDir())
		e.lk.set(gdn, "bia-1")
		e.cached(gdn, "bia-1", lua, 60000)
		b := e.bot(gdn)
		e.notices()
		if c := e.cmd(gdn, "stop", map[string]any{"identity": "bia-1"}).Code; c != 204 {
			t.Fatal(c)
		}
		waitFor(t, "bot out", func() bool { return b.is(func(b *fakeBot) bool { return b.closed }) })
		if rm := e.room(gdn); rm.active() || !rm.Stopped || rm.bot != nil {
			t.Fatalf("after stop: %+v", rm)
		}
		if n := e.notices(); len(n) != 1 || n[0] != "Bia parou a música" {
			t.Fatalf("notices %q", n)
		}
	})
	t.Run("everyone left", func(t *testing.T) {
		e := newEnv(t, t.TempDir())
		e.lk.set(gdn, "bia-1")
		e.cached(gdn, "bia-1", lua, 60000)
		b := e.bot(gdn)
		e.lk.set(gdn)
		e.s.sweep(context.Background(), time.Now())
		waitFor(t, "bot out", func() bool { return b.is(func(b *fakeBot) bool { return b.closed }) })
		if rm := e.room(gdn); rm.active() {
			t.Fatal("queue kept with nobody in the room")
		}
	})
	t.Run("queue over for 2 min", func(t *testing.T) {
		e := newEnv(t, t.TempDir())
		e.lk.set(gdn, "bia-1")
		e.cached(gdn, "bia-1", lua, 200)
		b := e.bot(gdn)
		waitFor(t, "song over", func() bool { return e.room(gdn).Current == nil })
		e.s.sweep(context.Background(), time.Now().Add(idleLimit-time.Second))
		if b.is(func(b *fakeBot) bool { return b.closed }) {
			t.Fatal("left before 2 min")
		}
		e.s.sweep(context.Background(), time.Now().Add(idleLimit+time.Second))
		waitFor(t, "bot out", func() bool { return b.is(func(b *fakeBot) bool { return b.closed }) })
	})
}

func TestPlayAloneAfterStop(t *testing.T) {
	e := newEnv(t, t.TempDir())
	e.lk.set(gdn, "bia-1", "leo-3")
	e.cached(gdn, "bia-1", lua, 60000)
	if c := e.cmd(gdn, "seek", map[string]any{"identity": "bia-1", "positionMs": 30000}).Code; c != 204 {
		t.Fatalf("seek: %d", c)
	}
	old := e.bot(gdn)
	e.cmd(gdn, "stop", map[string]any{"identity": "bia-1"})
	if c, need := e.play(gdn, "leo-3", "", 0); c != 200 || need {
		t.Fatalf("play alone: %d need=%v", c, need)
	}
	rm := e.room(gdn)
	if rm.Current == nil || rm.Current.VideoID != lua || rm.PosMs != 0 || rm.Stopped || rm.Current.RequestedBy != "Leo" {
		t.Fatalf("after /play alone: %+v at %d", rm.Current, rm.PosMs)
	}
	waitFor(t, "a new bot", func() bool { b := e.room(gdn).bot; return b != nil && b != Bot(old) })

	// And /play alone on a pause resumes it where it was.
	e.cmd(gdn, "pause", map[string]any{"identity": "leo-3"})
	at := e.room(gdn).PosMs
	e.play(gdn, "leo-3", "", 0)
	// The player may already have restarted, at the next 20 ms packet.
	if rm := e.room(gdn); rm.Paused || rm.PosMs < at || rm.PosMs > at+1000 {
		t.Fatalf("resume: paused=%v %d, paused at %d", rm.Paused, rm.PosMs, at)
	}
}

// A song whose file never comes leaves the queue after 30 s with a line in the chat;
// one whose requester left leaves quietly.
func TestWaitingSongs(t *testing.T) {
	e := newEnv(t, t.TempDir())
	e.lk.set(gdn, "bia-1", "leo-3")
	e.play(gdn, "bia-1", lua, 3000)
	e.play(gdn, "leo-3", evi, 3000)
	e.lk.set(gdn, "bia-1")
	e.notices()
	e.s.sweep(context.Background(), time.Now())
	if q := e.room(gdn).Queue; len(q) != 1 || q[0].VideoID != lua {
		t.Fatalf("queue after Leo left: %+v", q)
	}
	if n := e.notices(); len(n) != 0 {
		t.Fatalf("leaving made noise: %q", n)
	}
	e.s.sweep(context.Background(), time.Now().Add(waitLimit+time.Second))
	if q := e.room(gdn).Queue; len(q) != 0 {
		t.Fatalf("still waiting: %+v", q)
	}
	if n := e.notices(); len(n) != 1 || n[0] != fmt.Sprintf("Não deu para baixar Song %s", lua) {
		t.Fatalf("notices %q", n)
	}
}

// Only a song a later one was played ahead of goes back to the top when it arrives;
// the others keep the order they were asked in.
func TestArrivalKeepsQueueOrder(t *testing.T) {
	const jog, b1, b2, b3 = "AAA-AAA", "bbbbbbbbbb1", "bbbbbbbbbb2", "bbbbbbbbbb3"
	e := newEnv(t, t.TempDir())
	e.lk.set(gdn, "bia-1")
	e.lk.set(jog, "leo-3")
	e.cached(jog, "leo-3", evi, 3000)
	e.cached(gdn, "bia-1", lua, 60000) // playing all along
	order := func() (ids []string) {
		for _, q := range e.room(gdn).Queue {
			ids = append(ids, q.VideoID)
		}
		return ids
	}
	upload := func(id string) {
		t.Helper()
		if c := e.put(gdn, "bia-1", id, bytes.NewReader(opusWebM(3000))); c != 204 {
			t.Fatalf("upload %s: %d", id, c)
		}
	}
	e.play(gdn, "bia-1", evi, 3000) // in the cache
	e.play(gdn, "bia-1", b1, 3000)  // to be sent
	upload(b1)
	if got := order(); !slices.Equal(got, []string{evi, b1}) {
		t.Fatalf("an arriving song jumped the queue: %v", got)
	}

	for range 2 {
		e.cmd(gdn, "remove", map[string]any{"identity": "bia-1", "index": 0})
	}
	e.play(gdn, "bia-1", b2, 3000)
	e.play(gdn, "bia-1", b3, 3000)
	e.play(gdn, "bia-1", evi, 3000)
	if c := e.cmd(gdn, "skip", map[string]any{"identity": "bia-1"}).Code; c != 204 {
		t.Fatalf("skip: %d", c)
	}
	if cur := e.room(gdn).Current; cur == nil || cur.VideoID != evi {
		t.Fatalf("skip played %+v, not the ready song", cur)
	}
	upload(b3) // both were passed over: the one that arrives goes first
	if got := order(); !slices.Equal(got, []string{b3, b2}) {
		t.Fatalf("late song not back on top: %v", got)
	}
}

// A file can't pile packets on one instant (a burst and a memory blowup) or overflow the clock.
func TestWebMRefusesPiledPackets(t *testing.T) {
	head := webmWith("A_OPUS", "OpusHead\x01\x02", 0)
	blk := func(rel int) []byte {
		return ebml(idSimpleBlock, []byte{0x81, byte(rel >> 8), byte(rel), 0x80, 0xF8, 0xFF, 0xFE})
	}
	short := func(rel int) []byte { // CELT 2.5 ms
		return ebml(idSimpleBlock, []byte{0x81, byte(rel >> 8), byte(rel), 0x80, 0x80, 0xFF, 0xFE})
	}
	cluster := func(tc uint64, blocks ...[]byte) []byte {
		return ebml(idCluster, append([][]byte{ebml(idTimecode, num(tc))}, blocks...)...)
	}
	parse := func(body []byte) (*parser, error) {
		p := newParser(0)
		return p, p.feed(append(slices.Clone(head), body...))
	}
	for name, c := range map[string]struct {
		body []byte
		ok   bool
	}{
		"back to back":       {cluster(0, blk(0), blk(20), blk(39)), true},
		"one instant":        {cluster(0, blk(0), blk(0)), false},
		"overlapping":        {cluster(0, blk(0), blk(10)), false},
		"faster than time":   {cluster(0, short(0), short(1), short(2), short(3)), false},
		"2.5 ms in order":    {cluster(0, short(0), short(2), short(5), short(7)), true},
		"far past the limit": {cluster(1<<62, blk(0)), false},
	} {
		if _, err := parse(c.body); (err == nil) != c.ok {
			t.Errorf("%s: %v", name, err)
		}
	}
	p, err := parse(nil)
	if err != nil {
		t.Fatal(err)
	}
	p.frames = make([]frame, maxFrames) // a whole song of 2.5 ms packets
	if err := p.feed(cluster(1000, blk(0))); err == nil {
		t.Fatal("a packet past the most a song can have was accepted")
	}
}

// An upload that stalls is cut at the deadline, freeing the song; the declared size is
// not allocated before the data comes.
func TestUploadDeadline(t *testing.T) {
	old := uploadTime
	uploadTime = time.Second
	t.Cleanup(func() { uploadTime = old })
	e := newEnv(t, t.TempDir())
	e.lk.set(gdn, "bia-1")
	if _, need := e.play(gdn, "bia-1", lua, 3000); !need {
		t.Fatal("not asked to upload")
	}
	srv := httptest.NewServer(e.h)
	defer srv.Close()
	conn, err := net.Dial("tcp", srv.Listener.Addr().String())
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	file := opusWebM(3000)
	fmt.Fprintf(conn, "PUT /music/files/%s?room=%s&identity=bia-1 HTTP/1.1\r\nHost: peep\r\nAuthorization: Bearer inv\r\nContent-Length: %d\r\n\r\n", lua, gdn, maxFile)
	conn.Write(file[:len(file)/2])
	waitFor(t, "upload begun", func() bool {
		e.s.mu.Lock()
		a := e.s.incoming[lua]
		e.s.mu.Unlock()
		if a == nil || a.count() == 0 {
			return false
		}
		a.mu.Lock()
		defer a.mu.Unlock()
		if cap(a.p.buf) > 1<<20 {
			t.Fatalf("allocated %d bytes up front", cap(a.p.buf))
		}
		return true
	})
	conn.SetReadDeadline(time.Now().Add(5 * time.Second))
	res, err := http.ReadResponse(bufio.NewReader(conn), nil)
	if err != nil || res.StatusCode != http.StatusRequestTimeout {
		t.Fatalf("stalled upload: %v %v", res, err)
	}
	e.s.mu.Lock()
	busy := e.s.incoming[lua] != nil
	e.s.mu.Unlock()
	if busy {
		t.Fatal("the song is still held by the stalled upload")
	}
}

// Caps: 20 /play a minute per person, 50 songs per queue, 2 uploads at once per person;
// a search is learned only once its file checks out.
func TestCaps(t *testing.T) {
	const b1, b2 = "bbbbbbbbbb1", "bbbbbbbbbb2"
	e := newEnv(t, t.TempDir())
	e.lk.set(gdn, "bia-1", "leo-3", "ana-5")
	n := 0
	ask := func(who string, times int, want int) {
		t.Helper()
		for range times {
			if c, _ := e.play(gdn, who, fmt.Sprintf("song%07d", n), 3000); c != want {
				t.Fatalf("%s play %d: %d, want %d", who, n, c, want)
			}
			n++
		}
	}
	ask("bia-1", playsPerMinute, 200)
	ask("bia-1", 1, http.StatusTooManyRequests)
	ask("leo-3", playsPerMinute, 200)
	ask("ana-5", maxQueue-2*playsPerMinute, 200)
	ask("ana-5", 1, http.StatusConflict)
	if q := e.room(gdn).Queue; len(q) != maxQueue {
		t.Fatalf("queue of %d", len(q))
	}

	e2 := newEnv(t, t.TempDir())
	e2.lk.set(gdn, "bia-1")
	e2.cmd(gdn, "play", map[string]any{"identity": "bia-1", "videoId": lua, "title": "Lua", "durationMs": 3000, "query": "Lua"})
	chosen := func() []string {
		e2.s.mu.Lock()
		defer e2.s.mu.Unlock()
		return e2.s.ranked("lua")
	}
	if got := chosen(); len(got) != 0 {
		t.Fatalf("search learned before its file: %v", got)
	}
	if c := e2.put(gdn, "bia-1", lua, bytes.NewReader(opusWebM(3000))); c != 204 {
		t.Fatalf("upload: %d", c)
	}
	if got := chosen(); !slices.Equal(got, []string{lua}) {
		t.Fatalf("search not learned: %v", got)
	}

	for _, id := range []string{evi, b1, b2} {
		e2.play(gdn, "bia-1", id, 3000)
	}
	done := make(chan int, 2)
	var pipes []*io.PipeWriter
	for _, id := range []string{evi, b1} {
		pr, pw := io.Pipe()
		pipes = append(pipes, pw)
		go func() { done <- e2.put(gdn, "bia-1", id, pr) }()
		pw.Write(opusWebM(3000)[:100]) // returns once the upload is reading
	}
	if c := e2.put(gdn, "bia-1", b2, bytes.NewReader(opusWebM(3000))); c != http.StatusTooManyRequests {
		t.Fatalf("third upload at once: %d", c)
	}
	for _, pw := range pipes {
		pw.CloseWithError(errors.New("connection cut"))
	}
	for range pipes {
		if c := <-done; c != http.StatusRequestTimeout {
			t.Fatalf("cut upload: %d", c)
		}
	}
}

// A queued song that leaves the cache waits for a new upload instead of failing, and
// "baixar de novo" asks whoever pressed it for the file.
func TestSongLeavingTheCacheIsAskedAgain(t *testing.T) {
	e := newEnv(t, t.TempDir())
	e.lk.set(gdn, "bia-1", "leo-3")
	e.cached(gdn, "bia-1", lua, 60000)
	e.cached(gdn, "bia-1", evi, 3000) // queued behind it, ready
	ctx := context.Background()
	e.s.sweep(ctx, time.Now())
	e.s.mu.Lock()
	e.s.cache.remove(evi) // evicted while queued
	e.s.mu.Unlock()
	later := time.Now().Add(waitLimit + time.Second)
	e.s.sweep(ctx, later)
	if q := e.room(gdn).Queue; len(q) != 1 || q[0].VideoID != evi || !q[0].Added.Equal(later) {
		t.Fatalf("queue after the eviction: %+v", q)
	}
	if c, need := e.play(gdn, "leo-3", evi, 3000); c != 200 || !need {
		t.Fatalf("next request of it: %d need=%v", c, need)
	}
	if c := e.put(gdn, "leo-3", evi, bytes.NewReader(opusWebM(3000))); c != 204 {
		t.Fatalf("upload again: %d", c)
	}

	w := e.cmd(gdn, "redownload", map[string]any{"identity": "bia-1", "videoId": evi})
	var res struct{ Need bool }
	json.Unmarshal(w.Body.Bytes(), &res)
	e.s.mu.Lock()
	still := e.s.cache.has(evi)
	e.s.mu.Unlock()
	if w.Code != 200 || !res.Need || still {
		t.Fatalf("redownload: %d %s cached=%v", w.Code, w.Body, still)
	}
	if c := e.cmd(gdn, "redownload", map[string]any{"identity": "bia-1", "videoId": "zzzzzzzzzzz"}).Code; c != 404 {
		t.Fatalf("redownload of a song not in the room: %d", c)
	}
}

// The uploader sending again (a Wi-Fi blip) replaces its own upload in progress and the
// room keeps the song; someone else's upload in the meantime is still refused.
func TestUploadRetryReplacesOwn(t *testing.T) {
	e := newEnv(t, t.TempDir())
	e.lk.set(gdn, "bia-1", "leo-3")
	if _, need := e.play(gdn, "bia-1", lua, 3000); !need {
		t.Fatal("not asked to upload")
	}
	file := opusWebM(3000)
	pr, pw := io.Pipe()
	done := make(chan int, 1)
	go func() { done <- e.put(gdn, "bia-1", lua, pr) }()
	pw.Write(file[:len(file)/2])
	waitFor(t, "playing the arriving song", func() bool {
		cur := e.room(gdn).Current
		return cur != nil && cur.VideoID == lua
	})
	if c := e.put(gdn, "leo-3", lua, bytes.NewReader(file)); c != 409 {
		t.Fatalf("someone else's upload meanwhile: %d", c)
	}
	if c := e.put(gdn, "bia-1", lua, bytes.NewReader(file)); c != 204 {
		t.Fatalf("the uploader's retry: %d", c)
	}
	e.s.mu.Lock()
	cached := e.s.cache.has(lua)
	e.s.mu.Unlock()
	if cur := e.room(gdn).Current; cur == nil || cur.VideoID != lua || !cached {
		t.Fatalf("after the retry: playing %+v cached=%v", cur, cached)
	}
	pw.CloseWithError(errors.New("wifi gone"))
	if c := <-done; c == 204 {
		t.Fatal("the replaced upload also succeeded")
	}
	if cur := e.room(gdn).Current; cur == nil || cur.VideoID != lua {
		t.Fatalf("the cut upload dropped the song: %+v", cur)
	}
}

// /play alone after /stop says which song to send when the last one left the cache.
func TestPlayAloneAsksForTheLastSong(t *testing.T) {
	e := newEnv(t, t.TempDir())
	e.lk.set(gdn, "bia-1")
	e.cached(gdn, "bia-1", lua, 60000)
	e.cmd(gdn, "stop", map[string]any{"identity": "bia-1"})
	e.s.mu.Lock()
	e.s.cache.remove(lua)
	e.s.mu.Unlock()
	w := e.cmd(gdn, "play", map[string]any{"identity": "bia-1"})
	var res struct {
		Need    bool
		VideoID string `json:"videoId"`
	}
	json.Unmarshal(w.Body.Bytes(), &res)
	if w.Code != 200 || !res.Need || res.VideoID != lua {
		t.Fatalf("/play alone: %d %s", w.Code, w.Body)
	}
	if c := e.put(gdn, "bia-1", lua, bytes.NewReader(opusWebM(60000))); c != 204 {
		t.Fatalf("upload: %d", c)
	}
}
