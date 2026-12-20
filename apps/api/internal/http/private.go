package http

import (
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/json"
	"errors"
	"log/slog"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/livekit/protocol/livekit"

	"peep/api/internal/rooms"
	"peep/api/internal/token"
)

// Every room has a link, and every link needs the server key too: it only
// takes a key holder straight into that room. A live room's link is code +
// HMAC(code, LiveKit creation time, gen); a private room keeps that state in
// LiveKit from its creation, so it survives an API restart with nothing stored
// here. Bumping gen revokes a private link; a new room with a reused code gets a
// new creation time, so old links never open it. A fixed room's link signs
// creation time 0 and gen 0: it lasts as long as the fixed room.
const (
	// PrivateGrace keeps an empty private room (and its link) alive this long.
	PrivateGrace = 10 * time.Minute
	// PassTTL bounds a room pass; key holders re-join through the link.
	PassTTL = 24 * time.Hour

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
func (s *Server) link(code string, created int64, gen int) string {
	raw := strings.Replace(code, "-", "", 1)
	return base64.RawURLEncoding.EncodeToString(append([]byte(raw), s.linkSig(code, created, gen)...))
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

// passPayload is what a room pass signs: "<code>.<created>.<gen>.<exp>".
func passPayload(code string, created int64, gen int, exp time.Time) string {
	return code + "." + strconv.FormatInt(created, 10) + "." + strconv.Itoa(gen) + "." + strconv.FormatInt(exp.Unix(), 10)
}

// passSig also signs the invite secret: changing the server key revokes every pass.
func (s *Server) passSig(payload string) string {
	m := hmac.New(sha256.New, s.key("pass"))
	m.Write([]byte(s.cfg.InviteSecret + "\x00" + payload))
	return base64.RawURLEncoding.EncodeToString(m.Sum(nil))
}

// passBearer lets a key holder who came through the link into the room-scoped
// routes of one private room (code + LiveKit creation time) until exp, while
// the link generation is gen. Only handed out to requests carrying the key.
func (s *Server) passBearer(code string, created int64, gen int, exp time.Time) string {
	p := passPayload(code, created, gen, exp)
	return "pass." + p + "." + s.passSig(p)
}

type pass struct {
	code    string
	created int64
	gen     int
}

// parsePass checks a room pass's signature and expiry.
func (s *Server) parsePass(bearer string, now time.Time) (pass, bool) {
	parts := strings.Split(bearer, ".")
	if len(parts) != 6 || parts[0] != "pass" {
		return pass{}, false
	}
	created, err1 := strconv.ParseInt(parts[2], 10, 64)
	gen, err2 := strconv.Atoi(parts[3])
	exp, err3 := strconv.ParseInt(parts[4], 10, 64)
	if err1 != nil || err2 != nil || err3 != nil || now.Unix() >= exp ||
		!hmac.Equal([]byte(parts[5]), []byte(s.passSig(strings.Join(parts[1:5], ".")))) {
		return pass{}, false
	}
	return pass{parts[1], created, gen}, true
}

// roomAuth accepts a pass of the path's private room, or the invite secret for
// a room that is not private (a private one stays hidden from the key alone: 404).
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
		p, ok := s.parsePass(bearer, time.Now())
		code, valid := rooms.Normalize(r.PathValue("code"))
		if !ok || !valid || code != p.code {
			writeErr(w, http.StatusUnauthorized, "invalid invite secret")
			return
		}
		if _, ok := s.code(w, r); !ok { // after a restart, adopts created/gen from LiveKit
			return
		}
		// Same room (not a later one reusing the code) and the link not changed since.
		if created, gen, private := s.store.PrivateState(code); !private || created != p.created || gen != p.gen {
			writeErr(w, http.StatusUnauthorized, "room pass revoked")
			return
		}
		h(w, r)
	})
}

var errTaken = errors.New("code already live in livekit")

// claim makes sure code is not a room LiveKit already runs (the store forgets
// them on a restart) and, for a private room, creates it in LiveKit now so it
// outlives an API restart and the gap before anyone joins.
func (s *Server) claim(ctx context.Context, code string, private bool) (*livekit.Room, error) {
	rm, err := s.liveRoom(ctx, code)
	if err != nil {
		return nil, err
	}
	if rm != nil {
		return nil, errTaken
	}
	if !private {
		return nil, nil
	}
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	grace := uint32(PrivateGrace / time.Second)
	rm, err = s.lk.CreateRoom(ctx, &livekit.CreateRoomRequest{Name: code, EmptyTimeout: grace, DepartureTimeout: grace, Metadata: roomMeta{Private: true}.String()})
	if err != nil {
		return nil, err
	}
	// CreateRoom returns a room someone opened since the check above instead of a new one.
	if rm.NumParticipants > 0 {
		return nil, errTaken
	}
	return rm, nil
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

// linkOf is the current link of code's room; "" when it is neither fixed nor live.
func (s *Server) linkOf(ctx context.Context, code string) (string, error) {
	if s.store.IsFixed(code) {
		return s.link(code, 0, 0), nil
	}
	rm, err := s.liveRoom(ctx, code)
	if err != nil || rm == nil {
		return "", err
	}
	return s.link(code, rm.CreationTime, parseMeta(rm.Metadata).Gen), nil
}

// roomLink answers the link Convidar copies, for any room.
func (s *Server) roomLink(w http.ResponseWriter, r *http.Request) {
	code, ok := s.code(w, r)
	if !ok {
		return
	}
	link, err := s.linkOf(r.Context(), code)
	if err != nil {
		slog.Warn("room link: livekit", "err", err)
		writeErr(w, http.StatusServiceUnavailable, "livekit unavailable")
		return
	}
	if link == "" {
		writeErr(w, http.StatusNotFound, "room not found")
		return
	}
	writeJSON(w, http.StatusOK, map[string]string{"link": link})
}

// inviteJoin takes a key holder through a valid link into its room; a private
// room also hands back the pass its room-scoped routes need.
func (s *Server) inviteJoin(w http.ResponseWriter, r *http.Request) {
	code, sig, ok := linkCode(r.PathValue("link"))
	if !ok {
		writeErr(w, http.StatusNotFound, "link not found")
		return
	}
	if s.store.IsFixed(code) {
		if !hmac.Equal(sig, s.linkSig(code, 0, 0)) {
			writeErr(w, http.StatusNotFound, "link not found")
			return
		}
		if name, ok := readName(w, r); ok {
			s.issueJoin(w, code, name, nil)
		}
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
	if !hmac.Equal(sig, s.linkSig(code, rm.CreationTime, meta.Gen)) {
		writeErr(w, http.StatusNotFound, "link not found")
		return
	}
	// Read before the generation check below, so a rotation during the read is caught.
	name, ok := readName(w, r)
	if !ok {
		return
	}
	now := time.Now()
	if !meta.Private {
		if !s.store.Exists(code, now) {
			s.store.Adopt(code, time.Unix(rm.CreationTime, 0), now)
		}
		s.issueJoin(w, code, name, nil)
		return
	}
	// The link changed while this request ran: it no longer opens the room.
	if s.store.SetPrivate(code, rm.CreationTime, meta.Gen, now) != meta.Gen {
		writeErr(w, http.StatusNotFound, "link not found")
		return
	}
	s.issueJoin(w, code, name, map[string]any{"pass": s.passBearer(code, rm.CreationTime, meta.Gen, now.Add(PassTTL)), "private": true})
}

// issueJoin answers a join by link with the LiveKit token, plus extra fields.
func (s *Server) issueJoin(w http.ResponseWriter, code, name string, extra map[string]any) {
	jwt, err := token.Issue(s.cfg.APIKey, s.cfg.APISecret, code, name)
	if err != nil {
		slog.Error("issue token", "err", err)
		writeErr(w, http.StatusInternalServerError, "token error")
		return
	}
	slog.Info("join by link", "code", code)
	res := map[string]any{"token": jwt, "url": s.cfg.PublicWSURL, "room": code, "serverName": s.cfg.ServerName, "private": false}
	for k, v := range extra {
		res[k] = v
	}
	writeJSON(w, http.StatusOK, res)
}

// LinkTopic is the LiveKit data topic that tells a private room its new link.
const LinkTopic = "peep.link"

// rotateLink revokes a private room's link and every pass at once.
// Nobody is kicked from the call: the caller gets a new pass, and the room
// gets the new link over LinkTopic so the apps inside re-join through it.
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
	if created, _, _ := s.store.PrivateState(code); rm != nil && rm.CreationTime == created {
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
	s.store.SetPrivate(code, rm.CreationTime, meta.Gen, time.Now())
	link := s.link(code, rm.CreationTime, meta.Gen)
	data, _ := json.Marshal(map[string]string{"link": link})
	topic := LinkTopic
	if _, err := s.lk.SendData(ctx, &livekit.SendDataRequest{Room: code, Data: data, Kind: livekit.DataPacket_RELIABLE, Topic: &topic}); err != nil {
		// The link already changed: whoever missed it gets 401 and needs the new link shared again.
		slog.Warn("rotate link: livekit send data", "code", code, "err", err)
	}
	slog.Info("link rotated", "code", code)
	s.events.signal()
	writeJSON(w, http.StatusOK, map[string]string{"link": link, "pass": s.passBearer(code, rm.CreationTime, meta.Gen, time.Now().Add(PassTTL))})
}
