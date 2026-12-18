package http

import (
	"bytes"
	"context"
	"image/jpeg"
	"io"
	"log/slog"
	"net/http"
	"sync"
	"time"

	"github.com/livekit/protocol/livekit"
)

const (
	// PreviewMax is the largest still accepted; the app sends 320x180 JPEGs of a few KB.
	PreviewMax = 64 << 10
	// PreviewWidth and PreviewHeight bound the picture a still may claim (twice what the app sends).
	PreviewWidth, PreviewHeight = 640, 360
	// PreviewTTL drops a still its sender stopped refreshing (it sends one a minute).
	PreviewTTL = 3 * time.Minute
)

// still is the latest screen picture someone streaming sent, for the room list of
// people outside the room. Memory only: lost on a restart, sent again within a minute.
type still struct {
	jpeg []byte
	at   time.Time
}

type stillKey struct{ code, identity string }

type previews struct {
	mu sync.Mutex
	m  map[stillKey]still
}

func (p *previews) put(code, identity string, jpeg []byte, now time.Time) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.m[stillKey{code, identity}] = still{jpeg, now}
}

// get returns a still that has not expired.
func (p *previews) get(code, identity string, now time.Time) ([]byte, bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	s, ok := p.m[stillKey{code, identity}]
	if !ok || now.Sub(s.at) > PreviewTTL {
		return nil, false
	}
	return s.jpeg, true
}

// keep drops code's stills from people not streaming in it any more (gone or
// stopped) and the expired ones, and returns when each remaining one arrived.
func (p *previews) keep(code string, streaming map[string]bool, now time.Time) map[string]time.Time {
	p.mu.Lock()
	defer p.mu.Unlock()
	at := map[string]time.Time{}
	for k, s := range p.m {
		if k.code != code {
			continue
		}
		if !streaming[k.identity] || now.Sub(s.at) > PreviewTTL {
			delete(p.m, k)
			continue
		}
		at[k.identity] = s.at
	}
	return at
}

// drop removes the stills of rooms not in live, and the expired ones.
func (p *previews) drop(live map[string]bool, now time.Time) {
	p.mu.Lock()
	defer p.mu.Unlock()
	for k, s := range p.m {
		if !live[k.code] || now.Sub(s.at) > PreviewTTL {
			delete(p.m, k)
		}
	}
}

// streams reports whether a LiveKit participant is sharing a screen.
func streams(p *livekit.ParticipantInfo) bool {
	for _, t := range p.Tracks {
		if t.Source == livekit.TrackSource_SCREEN_SHARE {
			return true
		}
	}
	return false
}

// previewPost stores the still of ?identity=, who must be in the room and streaming.
func (s *Server) previewPost(w http.ResponseWriter, r *http.Request) {
	code, ok := s.code(w, r)
	if !ok {
		return
	}
	identity := r.URL.Query().Get("identity")
	if identity == "" {
		writeErr(w, http.StatusBadRequest, "missing identity")
		return
	}
	b, err := io.ReadAll(http.MaxBytesReader(w, r.Body, PreviewMax))
	if err != nil {
		writeErr(w, http.StatusRequestEntityTooLarge, "preview too large")
		return
	}
	if http.DetectContentType(b) != "image/jpeg" {
		writeErr(w, http.StatusUnsupportedMediaType, "preview must be a JPEG")
		return
	}
	// Small bytes can still claim a huge picture, and every client outside the room decodes it.
	if cfg, err := jpeg.DecodeConfig(bytes.NewReader(b)); err != nil || cfg.Width > PreviewWidth || cfg.Height > PreviewHeight {
		writeErr(w, http.StatusUnsupportedMediaType, "preview must be a JPEG up to 640x360")
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 5*time.Second)
	defer cancel()
	res, err := s.lk.ListParticipants(ctx, &livekit.ListParticipantsRequest{Room: code})
	if err != nil {
		slog.Warn("preview: livekit list participants", "code", code, "err", err)
		writeErr(w, http.StatusServiceUnavailable, "livekit unavailable")
		return
	}
	for _, p := range res.Participants {
		if p.Identity == identity && streams(p) {
			s.previews.put(code, identity, b, time.Now())
			w.WriteHeader(http.StatusNoContent)
			return
		}
	}
	writeErr(w, http.StatusForbidden, "not streaming in this room")
}

func (s *Server) previewGet(w http.ResponseWriter, r *http.Request) {
	code, ok := s.code(w, r)
	if !ok {
		return
	}
	b, ok := s.previews.get(code, r.PathValue("identity"), time.Now())
	if !ok {
		writeErr(w, http.StatusNotFound, "no preview")
		return
	}
	w.Header().Set("Content-Type", "image/jpeg")
	w.Header().Set("Cache-Control", "no-store")
	w.Write(b)
}
