package http

import (
	"context"
	"log/slog"
	"net/http"
	"slices"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/livekit/protocol/livekit"
)

// events tells every open GET /rooms/events stream that the room list changed.
// No data travels: the apps fetch GET /rooms, which already hides private rooms.
type events struct {
	mu      sync.Mutex
	subs    map[chan struct{}]struct{}
	pending bool
	// max caps open streams (each holds a goroutine and a socket). No per-IP cap:
	// behind Cloudflare a whole city can share one edge address, and the key is required anyway.
	max int
	// coalesce joins a burst of signals (a webhook per track) into one event.
	coalesce, ping time.Duration
}

func newEvents() *events {
	return &events{subs: map[chan struct{}]struct{}{}, max: 500, coalesce: 200 * time.Millisecond, ping: 25 * time.Second}
}

// signal schedules one "changed" for every stream within the coalesce window.
func (e *events) signal() {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.pending {
		return
	}
	e.pending = true
	time.AfterFunc(e.coalesce, func() {
		e.mu.Lock()
		defer e.mu.Unlock()
		e.pending = false
		for ch := range e.subs {
			select {
			case ch <- struct{}{}:
			default: // one already waiting says the same thing
			}
		}
	})
}

func (e *events) subscribe() (chan struct{}, bool) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if len(e.subs) >= e.max {
		return nil, false
	}
	ch := make(chan struct{}, 1)
	e.subs[ch] = struct{}{}
	return ch, true
}

func (e *events) unsubscribe(ch chan struct{}) {
	e.mu.Lock()
	defer e.mu.Unlock()
	delete(e.subs, ch)
}

// roomEvents streams "event: changed" whenever the room list changes, plus a
// ": ping" comment every 25 s so proxies (Cloudflare cuts at 100 s) keep it open.
func (s *Server) roomEvents(w http.ResponseWriter, r *http.Request) {
	ch, ok := s.events.subscribe()
	if !ok {
		writeErr(w, http.StatusTooManyRequests, "too many event streams")
		return
	}
	defer s.events.unsubscribe(ch)
	rc := http.NewResponseController(w)
	rc.SetWriteDeadline(time.Time{}) // a long-lived stream must outlive any server WriteTimeout
	h := w.Header()
	h.Set("Content-Type", "text/event-stream")
	h.Set("Cache-Control", "no-cache")
	h.Set("X-Accel-Buffering", "no")
	w.WriteHeader(http.StatusOK)
	if rc.Flush() != nil {
		return
	}
	t := time.NewTicker(s.events.ping)
	defer t.Stop()
	for {
		var msg string
		select {
		case <-r.Context().Done():
			return
		case <-ch:
			// "data:" makes browsers' EventSource dispatch it too; the app only reads the event line.
			msg = "event: changed\ndata:\n\n"
		case <-t.C:
			msg = ": ping\n\n"
		}
		if _, err := w.Write([]byte(msg)); err != nil || rc.Flush() != nil {
			return
		}
	}
}

// roomChanged lets an app announce a change LiveKit sends no webhook for (mic,
// deafen, camera mute) so other rooms see it now instead of on the 5 s poll.
// ?identity= must be in the room, so the key alone cannot flood every stream.
func (s *Server) roomChanged(w http.ResponseWriter, r *http.Request) {
	code, ok := s.code(w, r)
	if !ok {
		return
	}
	identity := r.URL.Query().Get("identity")
	if identity == "" || len(identity) > 64 || !utf8.ValidString(identity) {
		writeErr(w, http.StatusBadRequest, "invalid identity")
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 5*time.Second)
	defer cancel()
	res, err := s.lk.ListParticipants(ctx, &livekit.ListParticipantsRequest{Room: code})
	if err != nil {
		slog.Warn("changed: livekit list participants", "code", code, "err", err)
		writeErr(w, http.StatusServiceUnavailable, "livekit unavailable")
		return
	}
	if !slices.ContainsFunc(res.Participants, func(p *livekit.ParticipantInfo) bool { return p.Identity == identity }) {
		writeErr(w, http.StatusForbidden, "not in this room")
		return
	}
	if !s.changedRL.allow(code+"/"+identity, time.Now()) {
		writeErr(w, http.StatusTooManyRequests, "rate limited")
		return
	}
	// Private rooms are not listed, like in the webhook: nothing to announce.
	if !s.store.IsPrivate(code) {
		s.events.signal()
	}
	w.WriteHeader(http.StatusNoContent)
}
