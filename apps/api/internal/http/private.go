package http

import (
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/json"
	"log/slog"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/livekit/protocol/livekit"

	"peep/api/internal/rooms"
	"peep/api/internal/token"
)

// A private room lives in LiveKit from its creation, so its state survives an
// API restart with nothing stored here: the metadata says it is private and
// which link generation is valid; the link is code + HMAC(code, LiveKit
// creation time, gen). Bumping gen revokes the link; a new room with a reused
// code gets a new creation time, so old links never open it.
const (
	// PrivateGrace keeps an empty private room (and its link) alive this long.
	PrivateGrace = 10 * time.Minute
	// GuestTTL bounds a guest bearer; guests re-join through the link.
	GuestTTL = 24 * time.Hour

	linkMAC = 16 // bytes: 128 bits nobody can guess without the server secret
)

type roomMeta struct {
	Private bool `json:"private"`
	Gen     int  `json:"gen"`
}

func parseMeta(s string) (m roomMeta) {
	json.Unmarshal([]byte(s), &m) // not ours (or empty): an open room
	return m
}

func (m roomMeta) String() string {
	b, _ := json.Marshal(m)
	return string(b)
}

// key derives a purpose-bound HMAC key from the LiveKit secret, like adminKey.
func (s *Server) key(purpose string) []byte {
	m := hmac.New(sha256.New, []byte(s.cfg.APISecret))
	m.Write([]byte("peep-" + purpose + "\x00"))
	return m.Sum(nil)
}

func (s *Server) linkSig(code string, created int64, gen int) []byte {
	m := hmac.New(sha256.New, s.key("link"))
	m.Write([]byte(code + "\x00" + strconv.FormatInt(created, 10) + "\x00" + strconv.Itoa(gen)))
	return m.Sum(nil)[:linkMAC]
}

// link encodes the code without its hyphen plus the signature: 30 URL-safe characters.
func (s *Server) link(rm *livekit.Room, gen int) string {
	raw := strings.Replace(rm.Name, "-", "", 1)
	return base64.RawURLEncoding.EncodeToString(append([]byte(raw), s.linkSig(rm.Name, rm.CreationTime, gen)...))
}

// linkCode extracts the room code from a link without checking its signature.
func linkCode(link string) (string, []byte, bool) {
	b, err := base64.RawURLEncoding.DecodeString(link)
	if err != nil || len(b) != 6+linkMAC {
		return "", nil, false
	}
	code, ok := rooms.Normalize(string(b[:6]))
	return code, b[6:], ok
}

func (s *Server) guestSig(code, exp string) string {
	m := hmac.New(sha256.New, s.key("guest"))
	m.Write([]byte(code + "\x00" + exp))
	return base64.RawURLEncoding.EncodeToString(m.Sum(nil))
}

// guestBearer lets its holder into code's room-scoped routes until exp.
func (s *Server) guestBearer(code string, exp time.Time) string {
	e := strconv.FormatInt(exp.Unix(), 10)
	return "guest." + code + "." + e + "." + s.guestSig(code, e)
}

// guestCode returns the room a valid, unexpired guest bearer is for.
func (s *Server) guestCode(bearer string, now time.Time) (string, bool) {
	parts := strings.Split(bearer, ".")
	if len(parts) != 4 || parts[0] != "guest" {
		return "", false
	}
	exp, err := strconv.ParseInt(parts[2], 10, 64)
	if err != nil || now.Unix() >= exp || !hmac.Equal([]byte(parts[3]), []byte(s.guestSig(parts[1], parts[2]))) {
		return "", false
	}
	return parts[1], true
}

// roomAuth accepts a guest bearer of the path's room, or the invite secret for
// a room that is not private (a private one stays hidden from key holders: 404).
func (s *Server) roomAuth(h http.HandlerFunc) http.Handler {
	want := []byte("Bearer " + s.cfg.InviteSecret)
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		got := r.Header.Get("Authorization")
		if subtle.ConstantTimeCompare([]byte(got), want) == 1 {
			// code() adopts the room after a restart, marking it private from LiveKit.
			code, ok := s.code(w, r)
			if !ok {
				return
			}
			if s.store.IsPrivate(code) {
				writeErr(w, http.StatusNotFound, "room not found")
				return
			}
			h(w, r)
			return
		}
		bearer, _ := strings.CutPrefix(got, "Bearer ")
		guest, ok := s.guestCode(bearer, time.Now())
		code, valid := rooms.Normalize(r.PathValue("code"))
		if !ok || !valid || code != guest {
			writeErr(w, http.StatusUnauthorized, "invalid invite secret")
			return
		}
		h(w, r)
	})
}

// createPrivate creates code's LiveKit room now (so it outlives an API restart
// and the gap before anyone joins) and returns its first link.
func (s *Server) createPrivate(ctx context.Context, code string) (string, error) {
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	grace := uint32(PrivateGrace / time.Second)
	rm, err := s.lk.CreateRoom(ctx, &livekit.CreateRoomRequest{Name: code, EmptyTimeout: grace, DepartureTimeout: grace, Metadata: roomMeta{Private: true}.String()})
	if err != nil {
		return "", err
	}
	return s.link(rm, 0), nil
}

// liveRoom returns code's LiveKit room, nil when it is not live.
func (s *Server) liveRoom(ctx context.Context, code string) (*livekit.Room, error) {
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	res, err := s.lk.ListRooms(ctx, &livekit.ListRoomsRequest{Names: []string{code}})
	if err != nil || len(res.Rooms) == 0 {
		return nil, err
	}
	return res.Rooms[0], nil
}

// inviteJoin lets anyone holding a valid link into that one private room.
func (s *Server) inviteJoin(w http.ResponseWriter, r *http.Request) {
	code, sig, ok := linkCode(r.PathValue("link"))
	if !ok {
		writeErr(w, http.StatusNotFound, "link not found")
		return
	}
	rm, err := s.liveRoom(r.Context(), code)
	if err != nil {
		slog.Warn("invite: livekit", "err", err)
		writeErr(w, http.StatusServiceUnavailable, "livekit unavailable")
		return
	}
	if rm == nil {
		writeErr(w, http.StatusNotFound, "link not found")
		return
	}
	meta := parseMeta(rm.Metadata)
	if !meta.Private || !hmac.Equal(sig, s.linkSig(code, rm.CreationTime, meta.Gen)) {
		writeErr(w, http.StatusNotFound, "link not found")
		return
	}
	name, ok := readName(w, r)
	if !ok {
		return
	}
	now := time.Now()
	s.store.Adopt(code, time.Unix(rm.CreationTime, 0), now)
	s.store.MarkPrivate(code)
	jwt, err := token.Issue(s.cfg.APIKey, s.cfg.APISecret, code, name)
	if err != nil {
		slog.Error("issue token", "err", err)
		writeErr(w, http.StatusInternalServerError, "token error")
		return
	}
	slog.Info("join by link", "code", code)
	writeJSON(w, http.StatusOK, map[string]any{
		"token": jwt, "url": s.cfg.PublicWSURL, "room": code,
		"guest": s.guestBearer(code, now.Add(GuestTTL)), "serverName": s.cfg.ServerName, "private": true,
	})
}

// rotateLink revokes a private room's link at once (nobody inside is kicked)
// and returns the new one.
func (s *Server) rotateLink(w http.ResponseWriter, r *http.Request) {
	code, ok := s.code(w, r)
	if !ok {
		return
	}
	rm, err := s.liveRoom(r.Context(), code)
	if err != nil {
		slog.Warn("rotate link: livekit", "err", err)
		writeErr(w, http.StatusServiceUnavailable, "livekit unavailable")
		return
	}
	meta := roomMeta{}
	if rm != nil {
		meta = parseMeta(rm.Metadata)
	}
	if !meta.Private {
		writeErr(w, http.StatusNotFound, "room not found")
		return
	}
	meta.Gen++
	ctx, cancel := context.WithTimeout(r.Context(), 5*time.Second)
	defer cancel()
	if _, err := s.lk.UpdateRoomMetadata(ctx, &livekit.UpdateRoomMetadataRequest{Room: code, Metadata: meta.String()}); err != nil {
		slog.Warn("rotate link: livekit", "err", err)
		writeErr(w, http.StatusServiceUnavailable, "livekit unavailable")
		return
	}
	slog.Info("link rotated", "code", code)
	writeJSON(w, http.StatusOK, map[string]string{"link": s.link(rm, meta.Gen)})
}
