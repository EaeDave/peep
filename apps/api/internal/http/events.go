package http

import (
	"net/http"
	"sync"
	"time"
)

// Caps on open GET /rooms/events streams: each holds a goroutine and a socket.
const (
	eventsPerIP = 8
	eventsTotal = 500
)

// events tells every open GET /rooms/events stream that the room list changed.
// No data travels: the apps fetch GET /rooms, which already hides private rooms.
type events struct {
	mu      sync.Mutex
	subs    map[chan struct{}]string // stream -> client IP
	perIP   map[string]int
	pending bool
	// coalesce joins a burst of signals (a webhook per track) into one event.
	coalesce, ping time.Duration
}

func newEvents() *events {
	return &events{subs: map[chan struct{}]string{}, perIP: map[string]int{}, coalesce: 200 * time.Millisecond, ping: 25 * time.Second}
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

func (e *events) subscribe(ip string) (chan struct{}, bool) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if len(e.subs) >= eventsTotal || e.perIP[ip] >= eventsPerIP {
		return nil, false
	}
	ch := make(chan struct{}, 1)
	e.subs[ch] = ip
	e.perIP[ip]++
	return ch, true
}

func (e *events) unsubscribe(ch chan struct{}) {
	e.mu.Lock()
	defer e.mu.Unlock()
	ip := e.subs[ch]
	delete(e.subs, ch)
	if e.perIP[ip]--; e.perIP[ip] <= 0 {
		delete(e.perIP, ip)
	}
}

// roomEvents streams "event: changed" whenever the room list changes, plus a
// ": ping" comment every 25 s so proxies (Cloudflare cuts at 100 s) keep it open.
func (s *Server) roomEvents(w http.ResponseWriter, r *http.Request) {
	ch, ok := s.events.subscribe(clientIP(r))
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
