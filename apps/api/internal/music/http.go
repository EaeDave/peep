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

func (s *Service) getState(w http.ResponseWriter, r *http.Request) {
	code, ok := rooms.Normalize(r.PathValue("code"))
	if !ok {
		writeErr(w, http.StatusNotFound, "room not found")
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
	members, err := s.members(r.Context(), code)
	if err != nil {
		slog.Warn("music: livekit list participants", "code", code, "err", err)
		writeErr(w, http.StatusBadGateway, "livekit unavailable")
		return
	}
	name, here := members[c.Identity]
	if !here {
		writeErr(w, http.StatusForbidden, "not in the room")
		return
	}
	if name == "" {
		name = c.Identity
	}
	now := time.Now()
	s.mu.Lock()
	defer s.mu.Unlock()
	rm := s.room(code)
	switch action {
	case "play":
		need := false
		if c.VideoID == "" {
			need = s.playAlone(rm, name, c.Identity, now)
		} else {
			title := clean(c.Title, 200)
			if title == "" {
				title = c.VideoID
			}
			thumb := clean(c.Thumbnail, 500)
			if !strings.HasPrefix(thumb, "https://") {
				thumb = ""
			}
			s.choose(c.Query, c.VideoID)
			need = s.enqueue(rm, &Track{VideoID: c.VideoID, Title: title, Channel: clean(c.Channel, 100), DurationMs: c.DurationMs,
				Thumbnail: thumb, RequestedBy: name, Identity: c.Identity, Added: now}, now)
		}
		writeJSON(w, http.StatusOK, map[string]bool{"need": need})
		return
	case "resume":
		s.playAlone(rm, name, c.Identity, now)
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
		if !validID(c.VideoID) {
			writeErr(w, http.StatusBadRequest, "invalid video id")
			return
		}
		s.cache.remove(c.VideoID)
		delete(s.asked, c.VideoID)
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
	now := time.Now()
	s.mu.Lock()
	allowed := s.allowUpload(identity, now)
	s.mu.Unlock()
	if !allowed {
		writeErr(w, http.StatusTooManyRequests, "too many uploads")
		return
	}
	members, err := s.members(r.Context(), code)
	if err != nil {
		writeErr(w, http.StatusBadGateway, "livekit unavailable")
		return
	}
	name, here := members[identity]
	if !here {
		writeErr(w, http.StatusForbidden, "not in the room")
		return
	}
	s.mu.Lock()
	t := s.wanted(code, id)
	switch {
	case t == nil:
		s.mu.Unlock()
		writeErr(w, http.StatusNotFound, "not in the room's queue")
		return
	case s.cache.has(id) || s.incoming[id] != nil:
		s.mu.Unlock()
		writeErr(w, http.StatusConflict, "already here")
		return
	}
	size := 0
	if r.ContentLength > 0 && r.ContentLength <= maxFile {
		size = int(r.ContentLength)
	}
	a := &audio{p: newParser(size)}
	s.incoming[id] = a
	meta := Meta{Title: t.Title, Channel: t.Channel, DurationMs: t.DurationMs, Thumbnail: t.Thumbnail, Uploader: name}
	s.mu.Unlock()

	if err := s.receive(w, r, id, a, t.DurationMs); err != nil {
		slog.Info("music: upload refused", "video", id, "err", err)
		s.reject(id, a, err, time.Now())
		writeErr(w, http.StatusBadRequest, "not the video's WebM Opus audio")
		return
	}
	a.mu.Lock()
	data := a.p.buf
	a.mu.Unlock()
	path := s.cache.path(id)
	err = writeFile(path, data)
	s.mu.Lock()
	delete(s.incoming, id)
	delete(s.asked, id)
	if err == nil {
		meta.Size = int64(len(data))
		s.cache.put(id, meta, time.Now())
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

// receive parses the body as it comes, checking it is Opus and the length the video has.
func (s *Service) receive(w http.ResponseWriter, r *http.Request, id string, a *audio, want int64) error {
	body := http.MaxBytesReader(w, r.Body, maxFile)
	rc := http.NewResponseController(w)
	buf := make([]byte, 32<<10)
	announced := false
	for {
		rc.SetReadDeadline(time.Now().Add(30 * time.Second)) // a stalled upload frees the song for another
		n, err := body.Read(buf)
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
	a.done = true
	a.mu.Unlock()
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
