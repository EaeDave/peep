// Package music is the Peep Music: one bot per room playing the room's queue to
// everyone. The server never talks to YouTube (it blocks servers): the requester's
// app downloads each song and uploads it, and the server keeps it in a size-capped
// cache and sends its Opus packets as they are, without transcoding.
package music

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/livekit/protocol/livekit"
	"github.com/twitchtv/twirp"

	"peep/api/internal/rooms"
	"peep/api/internal/token"
)

const (
	// Topic is the LiveKit data topic of the room's music state.
	Topic            = "peep.music"
	maxFile          = 32 << 20       // bytes of one upload
	maxDuration      = 15 * 60 * 1000 // ms
	tolerance        = 3000           // ms between the informed and the real duration
	waitLimit        = 30 * time.Second
	idleLimit        = 2 * time.Minute
	uploadsPerMinute = 10
	playsPerMinute   = 20 // per identity
	maxQueue         = 50 // per room
	maxUploads       = 8  // at once, every room together (each up to maxFile in memory)
	uploadsEach      = 2  // at once, per identity
	maxChoices       = 20000
	forgetRoom       = 12 * time.Hour // a room the bot left is forgotten after this
)

// LiveKit is the part of the room service the Peep Music uses (fakeable in tests).
type LiveKit interface {
	ListParticipants(context.Context, *livekit.ListParticipantsRequest) (*livekit.ListParticipantsResponse, error)
}

// Bot is the Peep Music connected to one room.
type Bot interface {
	WriteSample(data []byte, d time.Duration) error
	SendState(data []byte) error
	Close()
}

// Connect joins room code as the Peep Music. gone is called when LiveKit drops it;
// reconnecting while it tries to get back on its own.
type Connect func(code string, gone func(), reconnecting func(bool)) (Bot, error)

type Config struct {
	DataDir      string
	InviteSecret string
	CacheBytes   int64
	// RoomAPIURL and MusicSecret reach the room-api for the chat lines.
	RoomAPIURL, MusicSecret string
	LiveKit                 LiveKit
	Connect                 Connect
}

type Track struct {
	VideoID     string    `json:"videoId"`
	Title       string    `json:"title"`
	Channel     string    `json:"channel"`
	DurationMs  int64     `json:"durationMs"`
	Thumbnail   string    `json:"thumbnail"`
	RequestedBy string    `json:"requestedBy"`
	Identity    string    `json:"identity"`
	Added       time.Time `json:"added"`

	// Saved with the room, left out of the state the apps get (see state).
	Delayed bool   `json:"delayed,omitempty"` // next() played a later song because this one was not here: it goes first when it arrives
	Query   string `json:"query,omitempty"`   // the search it came from, remembered once its file checks out

	ready bool // the sweep saw it ready; not ready again (evicted, redownload) restarts its wait
}

// public is the track as the apps see it.
func (t Track) public() Track {
	t.Delayed, t.Query = false, ""
	return t
}

// room is one room's music. The exported fields are what survives a restart.
type room struct {
	Code    string   `json:"code"`
	Current *Track   `json:"current,omitempty"`
	PosMs   int64    `json:"posMs"`
	Paused  bool     `json:"paused"`
	Queue   []*Track `json:"queue"`
	Last    *Track   `json:"last,omitempty"`
	Stopped bool     `json:"stopped"`

	audio        *audio
	live         bool      // packets are flowing: the position advances from at
	at           time.Time // when PosMs was true
	gen          int       // bumped when what the player must do changes
	bot          Bot
	connecting   bool
	reconnecting bool
	idle         time.Time // the queue ran out
	left         time.Time
	wake, notify chan struct{}
}

func newRoom(code string) *room {
	return &room{Code: code, wake: make(chan struct{}, 1), notify: make(chan struct{}, 1)}
}

func (rm *room) active() bool { return rm.Current != nil || len(rm.Queue) > 0 }

type window struct {
	start time.Time
	n     int
}

type notice struct{ code, text string }

type Service struct {
	cfg      Config
	dir      string
	mu       sync.Mutex
	cache    *cache
	rooms    map[string]*room
	incoming map[string]*audio // uploads in progress, by video id
	asked    map[string]time.Time
	uploads  map[string]*window // per identity
	plays    map[string]*window // per identity
	choices  map[string]map[string]int
	notices  chan notice

	choicesDirty, savedEmpty bool
	closed                   bool // shutting down: no new bots
}

// New opens the cache under DataDir/music and takes back the rooms that were
// playing when the previous process stopped.
func New(cfg Config) (*Service, error) {
	dir := filepath.Join(cfg.DataDir, "music")
	c, err := openCache(filepath.Join(dir, "cache"), cfg.CacheBytes)
	if err != nil {
		return nil, err
	}
	s := &Service{cfg: cfg, dir: dir, cache: c, rooms: map[string]*room{}, incoming: map[string]*audio{},
		asked: map[string]time.Time{}, uploads: map[string]*window{}, plays: map[string]*window{}, choices: map[string]map[string]int{},
		notices: make(chan notice, 256)}
	if b, err := os.ReadFile(filepath.Join(dir, "choices.json")); err == nil {
		if err := json.Unmarshal(b, &s.choices); err != nil {
			slog.Error("music: choices.json unreadable, starting empty", "err", err)
			s.choices = map[string]map[string]int{}
		}
	}
	var saved []*room
	if b, err := os.ReadFile(filepath.Join(dir, "state.json")); err == nil {
		if err := json.Unmarshal(b, &saved); err != nil {
			slog.Error("music: state.json unreadable, no room resumed", "err", err)
		}
	}
	now := time.Now()
	for _, rm := range saved {
		code, ok := rooms.Normalize(rm.Code)
		if !ok || !rm.active() {
			continue
		}
		r := newRoom(code)
		r.Current, r.PosMs, r.Paused, r.Queue, r.Last = rm.Current, rm.PosMs, rm.Paused, rm.Queue, rm.Last
		r.reconnecting = true
		if r.Current != nil {
			if r.audio = s.load(r.Current.VideoID); r.audio == nil {
				r.Queue, r.Current, r.PosMs = append([]*Track{r.Current}, r.Queue...), nil, 0
			}
		}
		for _, t := range r.Queue {
			t.Added = now // uploads cut by the restart get their 30 s again
		}
		s.rooms[code] = r
	}
	return s, nil
}

// ready: the song can play now, from the cache or from an upload that has begun.
func (s *Service) ready(id string) bool {
	return s.cache.has(id) || (s.incoming[id] != nil && s.incoming[id].count() > 0)
}

// load gives the song's packets, or nil when it is not here (a broken file leaves the cache).
func (s *Service) load(id string) *audio {
	if a := s.incoming[id]; a != nil {
		return a
	}
	if !s.cache.has(id) {
		return nil
	}
	b, err := os.ReadFile(s.cache.path(id))
	p := newParser(0)
	if err == nil {
		err = p.feed(b)
	}
	if err != nil || len(p.frames) == 0 {
		slog.Warn("music: cached file unreadable", "video", id, "err", err)
		s.cache.remove(id)
		return nil
	}
	return &audio{p: p, done: true}
}

func (s *Service) notice(code, text string) {
	select {
	case s.notices <- notice{code, text}:
	default:
		slog.Warn("music: notice dropped", "code", code)
	}
}

func (s *Service) wakeup(rm *room) {
	select {
	case rm.wake <- struct{}{}:
	default:
	}
}

func (s *Service) changed(rm *room) {
	select {
	case rm.notify <- struct{}{}:
	default:
	}
}

// pos is the current song's position at now, in ms.
func (s *Service) pos(rm *room, now time.Time) int64 {
	p := rm.PosMs
	if rm.live && !rm.Paused {
		p += now.Sub(rm.at).Milliseconds()
	}
	if rm.audio != nil {
		p = min(p, rm.audio.received())
	}
	return max(p, 0)
}

// enqueue adds t to the room's queue (playing it now if nothing plays) and says
// whether the requester's app must upload the file.
func (s *Service) enqueue(rm *room, t *Track, now time.Time) bool {
	id := t.VideoID
	rm.Stopped = false
	s.cache.touch(id, now) // queued: not the one to evict
	// Two requests at once (here or in another room) download once.
	need := !s.ready(id) && s.incoming[id] == nil && now.Sub(s.asked[id]) > waitLimit
	if need {
		s.asked[id] = now
	}
	rm.Queue = append(rm.Queue, t)
	if rm.Current == nil {
		s.next(rm, now)
	} else {
		s.notice(rm.Code, fmt.Sprintf("%s entrou na fila (%dº)", t.Title, len(rm.Queue)))
	}
	s.ensureBot(rm)
	s.changed(rm)
	return need
}

// next starts the first song of the queue that can play; the waiting ones keep their place.
// shortcut: load reads and parses the cached file under s.mu (up to 32 MB, once per song); move it out of the lock if songs start stalling other rooms.
func (s *Service) next(rm *room, now time.Time) {
	if rm.Current != nil {
		rm.Last = rm.Current
	}
	rm.Current, rm.audio, rm.PosMs, rm.Paused, rm.live = nil, nil, 0, false, false
	rm.gen++
	for i, t := range rm.Queue {
		if !s.ready(t.VideoID) {
			continue
		}
		if a := s.load(t.VideoID); a != nil {
			for _, late := range rm.Queue[:i] {
				late.Delayed = true
			}
			rm.Queue = slices.Delete(rm.Queue, i, i+1)
			rm.Current, rm.audio = t, a
			s.cache.touch(t.VideoID, now)
			s.notice(rm.Code, fmt.Sprintf("Tocando %s, pedida por %s", t.Title, t.RequestedBy))
			break
		}
	}
	rm.idle = time.Time{}
	if !rm.active() {
		rm.idle = now
	}
	s.wakeup(rm)
	s.changed(rm)
}

// leave takes the bot out of the room; the last song is kept for a /play alone.
func (s *Service) leave(rm *room, now time.Time, stopped bool) {
	if rm.Current != nil {
		rm.Last = rm.Current
	}
	rm.Current, rm.audio, rm.Queue = nil, nil, nil
	rm.PosMs, rm.Paused, rm.live, rm.reconnecting = 0, false, false, false
	rm.Stopped, rm.left = stopped, now
	rm.gen++
	if b := rm.bot; b != nil {
		rm.bot = nil
		final, _ := json.Marshal(s.state(rm, now))
		go func() {
			b.SendState(final)
			// shortcut: the reliable packet is only queued; closing at once dropped it. 500 ms
			// covers a healthy link; the apps also clear the card when the bot leaves.
			time.Sleep(500 * time.Millisecond)
			b.Close()
		}()
	}
	s.wakeup(rm)
	slog.Info("music: bot left", "code", rm.Code, "stopped", stopped)
}

func (s *Service) pause(rm *room, now time.Time) {
	rm.PosMs, rm.live, rm.Paused = s.pos(rm, now), false, true
	rm.gen++
	s.wakeup(rm)
	s.changed(rm)
}

func (s *Service) resume(rm *room) {
	rm.Paused = false
	rm.gen++
	s.wakeup(rm)
	s.changed(rm)
}

// playAlone is /play without a song: resumes a pause, or after /stop (or the bot
// leaving) plays the last song from the start.
func (s *Service) playAlone(rm *room, name, identity string, now time.Time) (need bool, id string) {
	switch {
	case rm.Current != nil:
		if rm.Paused {
			s.resume(rm)
		}
	case len(rm.Queue) == 0 && rm.Last != nil:
		l := rm.Last
		t := Track{VideoID: l.VideoID, Title: l.Title, Channel: l.Channel, DurationMs: l.DurationMs, Thumbnail: l.Thumbnail,
			RequestedBy: name, Identity: identity, Added: now}
		return s.enqueue(rm, &t, now), t.VideoID
	}
	return false, ""
}

func (s *Service) seek(rm *room, ms int64) {
	if rm.Current == nil {
		return
	}
	limit := rm.Current.DurationMs
	if rm.audio != nil && !rm.audio.complete() {
		limit = rm.audio.received() // the first play of a song: only what has arrived
	}
	rm.PosMs, rm.live = max(0, min(ms, limit)), false
	rm.gen++
	s.wakeup(rm)
	s.changed(rm)
}

// failed drops the room's waiting copies of a song nobody could download.
func (s *Service) failed(rm *room, id string) {
	delete(s.asked, id)
	title := ""
	rm.Queue = slices.DeleteFunc(rm.Queue, func(t *Track) bool {
		if t.VideoID == id && !s.ready(id) {
			title = t.Title
			return true
		}
		return false
	})
	if title != "" {
		s.notice(rm.Code, "Não deu para baixar "+title)
		s.changed(rm)
	}
}

// arrived: an upload has its first packets. A song a later one was played ahead of
// goes back to the top; the others keep their place. Nothing playing: it plays now.
func (s *Service) arrived(id string, now time.Time) {
	s.mu.Lock()
	defer s.mu.Unlock()
	for _, rm := range s.rooms {
		i := slices.IndexFunc(rm.Queue, func(t *Track) bool { return t.VideoID == id })
		if i < 0 {
			continue
		}
		if t := rm.Queue[i]; t.Delayed {
			t.Delayed = false
			rm.Queue = slices.Insert(slices.Delete(rm.Queue, i, i+1), 0, t)
		}
		if rm.Current == nil {
			s.next(rm, now)
		}
		s.changed(rm)
	}
}

// reject drops a refused upload: whoever was playing it goes back to waiting for a new one.
func (s *Service) reject(id string, a *audio, err error, now time.Time) {
	s.mu.Lock()
	defer s.mu.Unlock()
	a.mu.Lock()
	a.err = err
	a.mu.Unlock()
	if s.incoming[id] == a {
		delete(s.incoming, id)
	}
	for _, rm := range s.rooms {
		for _, t := range rm.Queue {
			if t.VideoID == id {
				t.Added = now // the app downloads again once: give it its time
			}
		}
		if rm.audio == a {
			t := rm.Current
			t.Added = now
			rm.Current = nil
			rm.Queue = append([]*Track{t}, rm.Queue...)
			s.next(rm, now)
		}
	}
}

// wanted is the room's song with id (playing or queued), the one an upload must match.
func (s *Service) wanted(code, id string) *Track {
	rm := s.rooms[code]
	if rm == nil {
		return nil
	}
	if rm.Current != nil && rm.Current.VideoID == id {
		return rm.Current
	}
	for _, t := range rm.Queue {
		if t.VideoID == id {
			return t
		}
	}
	return nil
}

// allow counts one more use of key in m and says whether it fits limit per minute.
func allow(m map[string]*window, key string, limit int, now time.Time) bool {
	w := m[key]
	if w == nil || now.Sub(w.start) >= time.Minute {
		w = &window{start: now}
		m[key] = w
	}
	w.n++
	return w.n <= limit
}

// uploading counts the uploads in progress, all and identity's.
func (s *Service) uploading(identity string) (all, own int) {
	for _, a := range s.incoming {
		if a.by == identity {
			own++
		}
	}
	return len(s.incoming), own
}

// chosen records the searches of every request for id, now that its file checked out.
func (s *Service) chosen(id string) {
	rec := func(t *Track) {
		if t != nil && t.VideoID == id && t.Query != "" {
			s.choose(t.Query, id)
			t.Query = ""
		}
	}
	for _, rm := range s.rooms {
		rec(rm.Current)
		for _, t := range rm.Queue {
			rec(t)
		}
	}
}

func normQuery(q string) string {
	q = strings.ToLower(strings.Join(strings.Fields(q), " "))
	if r := []rune(q); len(r) > 200 {
		q = string(r[:200])
	}
	return q
}

// choose remembers that a search ended in this video.
func (s *Service) choose(query, id string) {
	q := normQuery(query)
	if q == "" {
		return
	}
	if s.choices[q] == nil {
		// shortcut: past maxChoices searches new ones are not learned; prune by age if that starts to matter.
		if len(s.choices) >= maxChoices {
			return
		}
		s.choices[q] = map[string]int{}
	}
	s.choices[q][id]++
	s.choicesDirty = true
}

// ranked is what people chose for this search, most chosen first.
func (s *Service) ranked(query string) []string {
	m := s.choices[normQuery(query)]
	out := make([]string, 0, len(m))
	for id := range m {
		out = append(out, id)
	}
	sort.Slice(out, func(a, b int) bool {
		if m[out[a]] != m[out[b]] {
			return m[out[a]] > m[out[b]]
		}
		return out[a] < out[b]
	})
	return out
}

// members maps who is in the room (the bot excepted) to their names. A room
// LiveKit does not know is empty.
func (s *Service) members(ctx context.Context, code string) (map[string]string, error) {
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	res, err := s.cfg.LiveKit.ListParticipants(ctx, &livekit.ListParticipantsRequest{Room: code})
	var te twirp.Error
	if errors.As(err, &te) && te.Code() == twirp.NotFound {
		return map[string]string{}, nil
	}
	if err != nil {
		return nil, err
	}
	out := map[string]string{}
	for _, p := range res.Participants {
		if p.Identity != token.MusicIdentity {
			out[p.Identity] = p.Name
		}
	}
	return out, nil
}

// sweep runs every second: the leave rules, the 30 s wait, reconnecting, and the
// state saved to disk.
func (s *Service) sweep(ctx context.Context, now time.Time) {
	s.mu.Lock()
	var codes []string
	for code, rm := range s.rooms {
		if rm.active() || rm.bot != nil || rm.connecting {
			codes = append(codes, code)
		} else if !rm.left.IsZero() && now.Sub(rm.left) > forgetRoom {
			delete(s.rooms, code)
		}
	}
	s.mu.Unlock()
	people := make(map[string]map[string]string, len(codes))
	for _, code := range codes {
		ms, err := s.members(ctx, code)
		if err != nil {
			slog.Warn("music: livekit list participants", "code", code, "err", err)
			continue
		}
		people[code] = ms
	}

	s.mu.Lock()
	for _, code := range codes {
		rm, ms := s.rooms[code], people[code]
		if rm == nil {
			continue
		}
		if ms != nil && len(ms) == 0 {
			s.leave(rm, now, false) // nobody left to listen
			continue
		}
		n := len(rm.Queue)
		rm.Queue = slices.DeleteFunc(rm.Queue, func(t *Track) bool {
			if s.ready(t.VideoID) {
				t.ready = true
				return false
			}
			if t.ready {
				t.ready, t.Added = false, now // left the cache while queued: the next /play of it gets need:true
				return false
			}
			if _, here := ms[t.Identity]; ms != nil && !here {
				if s.incoming[t.VideoID] == nil {
					delete(s.asked, t.VideoID) // nobody is sending it: the next request asks again
				}
				return true // the requester left before sending: dropped quietly
			}
			if now.Sub(t.Added) > waitLimit {
				s.notice(code, "Não deu para baixar "+t.Title)
				return true
			}
			return false
		})
		if len(rm.Queue) != n {
			s.changed(rm)
		}
		if rm.Current == nil && slices.ContainsFunc(rm.Queue, func(t *Track) bool { return s.ready(t.VideoID) }) {
			s.next(rm, now)
		}
		if !rm.active() && rm.bot != nil {
			if rm.idle.IsZero() {
				rm.idle = now
			}
			if now.Sub(rm.idle) >= idleLimit {
				s.leave(rm, now, false)
			}
		}
		if rm.active() && rm.bot == nil && ms != nil {
			s.ensureBot(rm)
		}
	}
	for _, m := range []map[string]*window{s.uploads, s.plays} {
		for id, w := range m {
			if now.Sub(w.start) >= time.Minute {
				delete(m, id)
			}
		}
	}
	for id, at := range s.asked {
		if now.Sub(at) > waitLimit {
			delete(s.asked, id) // past the wait it counts as not asked anyway
		}
	}
	var saved []room
	for _, rm := range s.rooms {
		if rm.active() {
			cp := *rm
			cp.PosMs = s.pos(rm, now)
			saved = append(saved, cp)
		}
	}
	var states, choices, index []byte
	empty := len(saved) == 0
	if !empty || !s.savedEmpty {
		states, _ = json.Marshal(saved)
	}
	if s.choicesDirty {
		choices, _ = json.Marshal(s.choices)
		s.choicesDirty = false
	}
	if s.cache.dirty {
		index, _ = json.Marshal(s.cache.entries)
		s.cache.dirty = false
	}
	s.mu.Unlock()

	if states != nil {
		err := writeFile(filepath.Join(s.dir, "state.json"), states)
		if err != nil {
			slog.Error("music: save state", "err", err)
		}
		s.mu.Lock()
		s.savedEmpty = empty && err == nil // a failed write is retried next second
		s.mu.Unlock()
	}
	if choices != nil {
		if err := writeFile(filepath.Join(s.dir, "choices.json"), choices); err != nil {
			slog.Error("music: save choices", "err", err)
			s.mu.Lock()
			s.choicesDirty = true
			s.mu.Unlock()
		}
	}
	if index != nil {
		if err := writeFile(s.cache.index(), index); err != nil {
			slog.Error("music: save cache index", "err", err)
			s.mu.Lock()
			s.cache.dirty = true
			s.mu.Unlock()
		}
	}
}

type playing struct {
	Track
	PositionMs int64 `json:"positionMs"`
	AtMs       int64 `json:"atMs"`
	Paused     bool  `json:"paused"`
	ReceivedMs int64 `json:"receivedMs"`
}

type queued struct {
	Track
	Status string `json:"status"`
}

type state struct {
	Current      *playing `json:"current"`
	Queue        []queued `json:"queue"`
	Stopped      bool     `json:"stopped"`
	Reconnecting bool     `json:"reconnecting"`
}

func (s *Service) state(rm *room, now time.Time) state {
	st := state{Queue: []queued{}, Stopped: rm.Stopped, Reconnecting: rm.reconnecting}
	if t := rm.Current; t != nil {
		recv := t.DurationMs
		if rm.audio != nil && !rm.audio.complete() {
			recv = rm.audio.received()
		}
		st.Current = &playing{Track: t.public(), PositionMs: s.pos(rm, now), AtMs: now.UnixMilli(), Paused: rm.Paused, ReceivedMs: recv}
	}
	for _, t := range rm.Queue {
		q := queued{Track: t.public(), Status: "waiting"}
		if s.ready(t.VideoID) {
			q.Status = "ready"
		}
		st.Queue = append(st.Queue, q)
	}
	return st
}
