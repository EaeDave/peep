package music

import (
	"crypto/subtle"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"strings"
	"time"
	"unicode"

	"peep/api/internal/rooms"
)

// Handler serves the routes of the music contract. MUSIC_URL may be a path of the
// API's domain (api.DOMINIO/music): the prefix is accepted whether or not the proxy strips it.
func (s *Service) Handler() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /healthz", func(w http.ResponseWriter, _ *http.Request) { w.Write([]byte("ok")) })
	mux.Handle("GET /search", s.auth(s.search))
	mux.Handle("GET /rooms/{code}", s.auth(s.getState))
	mux.Handle("POST /rooms/{code}/{action}", s.auth(s.command))
	mux.Handle("PUT /files/{videoId}", s.auth(s.upload))
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if p, ok := strings.CutPrefix(r.URL.Path, "/music"); ok && strings.HasPrefix(p, "/") {
			r.URL.Path, r.URL.RawPath = p, ""
		}
		mux.ServeHTTP(w, r)
	})
}

func (s *Service) auth(h http.HandlerFunc) http.Handler {
	want := []byte("Bearer " + s.cfg.InviteSecret)
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if subtle.ConstantTimeCompare([]byte(r.Header.Get("Authorization")), want) != 1 {
			writeErr(w, http.StatusUnauthorized, "invalid invite secret")
			return
		}
		h(w, r)
	})
}

func (s *Service) search(w http.ResponseWriter, r *http.Request) {
	cached := []string{}
	s.mu.Lock()
	for _, id := range strings.Split(r.URL.Query().Get("ids"), ",") {
		if validID(id) && s.cache.has(id) {
			cached = append(cached, id)
		}
	}
	ranked := s.ranked(r.URL.Query().Get("q"))
	s.mu.Unlock()
	writeJSON(w, http.StatusOK, map[string]any{"cached": cached, "ranked": ranked})
}

// getState is the room's state for someone in it (?identity=).
func (s *Service) getState(w http.ResponseWriter, r *http.Request) {
	code, ok := rooms.Normalize(r.PathValue("code"))
	if !ok {
		writeErr(w, http.StatusNotFound, "room not found")
		return
	}
	if _, ok := s.present(w, r, code, r.URL.Query().Get("identity")); !ok {
		return
	}
	s.mu.Lock()
	rm := s.rooms[code]
	if rm == nil {
		rm = newRoom(code)
	}
	st := s.state(rm, time.Now())
	s.mu.Unlock()
	writeJSON(w, http.StatusOK, st)
}

type command struct {
	Identity   string `json:"identity"`
	VideoID    string `json:"videoId"`
	Title      string `json:"title"`
	Channel    string `json:"channel"`
	DurationMs int64  `json:"durationMs"`
	Thumbnail  string `json:"thumbnail"`
	Query      string `json:"query"`
	PositionMs int64  `json:"positionMs"`
	Index      int    `json:"index"`
}

// present answers 502/403 unless identity is in the room; it gives the person's name.
func (s *Service) present(w http.ResponseWriter, r *http.Request, code, identity string) (string, bool) {
	members, err := s.members(r.Context(), code)
	if err != nil {
		slog.Warn("music: livekit list participants", "code", code, "err", err)
		writeErr(w, http.StatusBadGateway, "livekit unavailable")
		return "", false
	}
	name, here := members[identity]
	if !here || identity == "" {
		writeErr(w, http.StatusForbidden, "not in the room")
		return "", false
	}
	if name == "" {
		name = identity
	}
	return name, true
}

// command runs a room command from someone who is in the room right now.
func (s *Service) command(w http.ResponseWriter, r *http.Request) {
	code, ok := rooms.Normalize(r.PathValue("code"))
	if !ok {
		writeErr(w, http.StatusNotFound, "room not found")
		return
	}
	var c command
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 8<<10)).Decode(&c); err != nil || c.Identity == "" {
		writeErr(w, http.StatusBadRequest, "invalid json")
		return
	}
	action := r.PathValue("action")
	if action == "play" && c.VideoID != "" {
		if !validID(c.VideoID) {
			writeErr(w, http.StatusBadRequest, "invalid video id")
			return
		}
		// 0 is a live stream.
		if c.DurationMs <= 0 || c.DurationMs > maxDuration {
			writeErr(w, http.StatusUnprocessableEntity, "live streams and songs over 15 minutes are refused")
			return
		}
	}
	name, ok := s.present(w, r, code, c.Identity)
	if !ok {
		return
	}
	now := time.Now()
	s.mu.Lock()
	defer s.mu.Unlock()
	rm := s.rooms[code]
	if rm == nil {
		// Only /play keeps a new room; like a room the bot left, it is forgotten if nothing plays.
		rm = newRoom(code)
		rm.left = now
		if action == "play" {
			s.rooms[code] = rm
		}
	}
	switch action {
	case "play", "resume":
		if action == "play" && !allow(s.plays, c.Identity, playsPerMinute, now) {
			writeErr(w, http.StatusTooManyRequests, "too many requests")
			return
		}
		need, id := false, c.VideoID
		if c.VideoID == "" || action == "resume" {
			need, id = s.playAlone(rm, name, c.Identity, now)
		} else {
			if len(rm.Queue) >= maxQueue {
				writeErr(w, http.StatusConflict, "queue full")
				return
			}
			title := clean(c.Title, 200)
			if title == "" {
				title = c.VideoID
			}
			thumb := clean(c.Thumbnail, 500)
			if !strings.HasPrefix(thumb, "https://") {
				thumb = ""
			}
			t := &Track{VideoID: c.VideoID, Title: title, Channel: clean(c.Channel, 100), DurationMs: c.DurationMs,
				Thumbnail: thumb, RequestedBy: name, Identity: c.Identity, Added: now}
			if s.cache.has(c.VideoID) {
				s.choose(c.Query, c.VideoID)
			} else {
				t.Query = c.Query // learned only once the file checks out
			}
			need = s.enqueue(rm, t, now)
		}
		res := map[string]any{"need": need}
		if need {
			res["videoId"] = id // /play alone: the app learns which song to send
		}
		writeJSON(w, http.StatusOK, res)
		return
	case "pause":
		if rm.Current != nil && !rm.Paused {
			s.pause(rm, now)
			s.notice(code, name+" pausou")
		}
	case "skip":
		if rm.Current != nil {
			s.notice(code, name+" pulou "+rm.Current.Title)
			s.next(rm, now)
		}
	case "stop":
		if rm.active() || rm.bot != nil {
			s.notice(code, name+" parou a música")
			s.leave(rm, now, true)
		}
	case "seek":
		s.seek(rm, c.PositionMs)
	case "failed":
		s.failed(rm, c.VideoID)
	case "remove":
		if c.Index < 0 || c.Index >= len(rm.Queue) {
			writeErr(w, http.StatusNotFound, "not in the queue")
			return
		}
		rm.Queue = append(rm.Queue[:c.Index], rm.Queue[c.Index+1:]...)
		s.changed(rm)
	case "redownload":
		// The room's own song only; whoever asked sends it again, the queued copies wait for it.
		if s.wanted(code, c.VideoID) == nil {
			writeErr(w, http.StatusNotFound, "not in the room's queue")
			return
		}
		id := c.VideoID
		s.cache.remove(id)
		need := s.incoming[id] == nil
		if need {
			s.asked[id] = now
		}
		for _, other := range s.rooms {
			for _, t := range other.Queue {
				if t.VideoID == id {
					t.Added, t.ready = now, false
				}
			}
		}
		writeJSON(w, http.StatusOK, map[string]bool{"need": need})
		return
	default:
		writeErr(w, http.StatusNotFound, "unknown command")
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

var errDuration = errors.New("duration differs from the video's")

// upload receives a song's WebM (Opus) as yt-dlp saved it. Rooms waiting for it start
// playing as soon as its first packets arrive; the cache keeps it once it all checks out.
func (s *Service) upload(w http.ResponseWriter, r *http.Request) {
	id := r.PathValue("videoId")
	code, ok := rooms.Normalize(r.URL.Query().Get("room"))
	identity := r.URL.Query().Get("identity")
	if !validID(id) || !ok || identity == "" {
		writeErr(w, http.StatusBadRequest, "invalid video, room or identity")
		return
	}
	// Charged after the presence check, so nobody can use up someone else's uploads.
	name, ok := s.present(w, r, code, identity)
	if !ok {
		return
	}
	s.mu.Lock()
	if !allow(s.uploads, identity, uploadsPerMinute, time.Now()) {
		s.mu.Unlock()
		writeErr(w, http.StatusTooManyRequests, "too many uploads")
		return
	}
	t := s.wanted(code, id)
	old := s.incoming[id]
	all, own := s.uploading(identity)
	if old != nil && old.by == identity {
		all, own = all-1, own-1 // a retry takes the place of its own upload
	}
	switch {
	case t == nil:
		s.mu.Unlock()
		writeErr(w, http.StatusNotFound, "not in the room's queue")
		return
	case all >= maxUploads || own >= uploadsEach:
		s.mu.Unlock()
		writeErr(w, http.StatusTooManyRequests, "too many uploads at once")
		return
	case s.cache.has(id) || old != nil && !old.cancel(identity):
		s.mu.Unlock()
		writeErr(w, http.StatusConflict, "already here")
		return
	}
	size := 0
	if r.ContentLength > 0 && r.ContentLength <= maxFile {
		size = int(r.ContentLength)
	}
	a := &audio{p: newParser(size), by: identity}
	s.incoming[id] = a
	if old != nil {
		// The uploader's own retry (a Wi-Fi blip): rooms playing the cut upload wait
		// at their position for this one.
		now := time.Now()
		for _, rm := range s.rooms {
			if rm.audio == old {
				rm.PosMs, rm.live = s.pos(rm, now), false
				rm.audio = a
				rm.gen++
				s.wakeup(rm)
				s.changed(rm)
			}
		}
	}
	meta := Meta{Title: t.Title, Channel: t.Channel, DurationMs: t.DurationMs, Thumbnail: t.Thumbnail, Uploader: name}
	s.mu.Unlock()

	if err := s.receive(w, r, id, a, t.DurationMs); err != nil {
		slog.Info("music: upload refused", "video", id, "err", err)
		s.reject(id, a, err, time.Now())
		var tooBig *http.MaxBytesError
		if errors.Is(err, errNotOpus) || errors.Is(err, errDuration) || errors.As(err, &tooBig) {
			writeErr(w, http.StatusBadRequest, "not the video's WebM Opus audio")
		} else {
			// Cut, stalled or too slow: the file may be fine, send it again.
			writeErr(w, http.StatusRequestTimeout, "upload interrupted")
		}
		return
	}
	a.mu.Lock()
	data := a.p.buf
	a.mu.Unlock()
	path := s.cache.path(id)
	err := writeFile(path, data)
	s.mu.Lock()
	delete(s.incoming, id)
	delete(s.asked, id)
	if err == nil {
		meta.Size = int64(len(data))
		s.cache.put(id, meta, time.Now())
		s.chosen(id)
	}
	s.mu.Unlock()
	if err != nil {
		// Rooms already playing it keep it in memory; the next /play asks again.
		slog.Error("music: cache write", "video", id, "err", err)
		writeErr(w, http.StatusInternalServerError, "could not store")
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// uploadTime is the most one upload may take; past it the song is free for another.
var uploadTime = 3 * time.Minute

var errSlow = errors.New("upload took too long")

// receive parses the body as it comes, checking it is Opus and the length the video has.
func (s *Service) receive(w http.ResponseWriter, r *http.Request, id string, a *audio, want int64) error {
	body := http.MaxBytesReader(w, r.Body, maxFile)
	rc := http.NewResponseController(w)
	deadline := time.Now().Add(uploadTime)
	buf := make([]byte, 32<<10)
	announced := false
	for {
		if time.Now().After(deadline) {
			return errSlow
		}
		// A stalled upload frees the song for another after 30 s, a slow one at the deadline.
		until := time.Now().Add(30 * time.Second)
		if until.After(deadline) {
			until = deadline
		}
		rc.SetReadDeadline(until)
		n, err := body.Read(buf)
		if e := a.failure(); e != nil {
			return e // replaced by its uploader's retry
		}
		if n > 0 {
			if e := a.feed(buf[:n]); e != nil {
				return e
			}
			if a.received() > min(want, maxDuration)+tolerance {
				return errDuration
			}
			if !announced && a.count() > 0 {
				announced = true
				s.arrived(id, time.Now())
			}
		}
		if err == io.EOF {
			break
		}
		if err != nil {
			return err
		}
	}
	if got := a.received(); a.count() == 0 || got < want-tolerance {
		return errDuration
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.err != nil {
		return a.err
	}
	a.done = true
	return nil
}

// validID accepts a YouTube video id (it also names the cache file).
func validID(id string) bool {
	if len(id) != 11 {
		return false
	}
	for _, c := range id {
		if !(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9' || c == '-' || c == '_') {
			return false
		}
	}
	return true
}

// clean keeps text fit for a chat line: no control characters, at most max runes.
func clean(t string, max int) string {
	t = strings.TrimSpace(strings.Map(func(r rune) rune {
		if unicode.IsControl(r) {
			return -1
		}
		return r
	}, strings.ToValidUTF8(t, "")))
	if r := []rune(t); len(r) > max {
		t = string(r[:max])
	}
	return t
}

func writeJSON(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	json.NewEncoder(w).Encode(v)
}

func writeErr(w http.ResponseWriter, status int, msg string) {
	writeJSON(w, status, map[string]string{"error": msg})
}
