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
	"sort"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/livekit/protocol/livekit"

	"peep/api/internal/rooms"
	"peep/api/internal/token"
)

// AdminTTL is how long an admin login lasts. Tokens are stateless (HMAC), so a
// restart keeps them valid; changing ADMIN_PASSWORD revokes them all.
const AdminTTL = 8 * time.Hour

// adminKey signs admin tokens. Derived from the password and the LiveKit secret
// so it never needs its own env var.
func (s *Server) adminKey() []byte {
	m := hmac.New(sha256.New, []byte(s.cfg.APISecret))
	m.Write([]byte("peep-admin\x00" + s.cfg.AdminUser + "\x00" + s.cfg.AdminPassword))
	return m.Sum(nil)
}

func (s *Server) signAdmin(exp time.Time) string {
	e := strconv.FormatInt(exp.Unix(), 10)
	m := hmac.New(sha256.New, s.adminKey())
	m.Write([]byte(e))
	return e + "." + base64.RawURLEncoding.EncodeToString(m.Sum(nil))
}

func (s *Server) validAdmin(tok string, now time.Time) bool {
	e, _, ok := strings.Cut(tok, ".")
	if !ok {
		return false
	}
	exp, err := strconv.ParseInt(e, 10, 64)
	if err != nil || now.Unix() >= exp {
		return false
	}
	return hmac.Equal([]byte(tok), []byte(s.signAdmin(time.Unix(exp, 0))))
}

func (s *Server) adminEnabled() bool { return s.cfg.AdminUser != "" && s.cfg.AdminPassword != "" }

func (s *Server) adminAuth(h http.HandlerFunc) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		tok, _ := strings.CutPrefix(r.Header.Get("Authorization"), "Bearer ")
		if !s.validAdmin(tok, time.Now()) {
			writeErr(w, http.StatusUnauthorized, "admin session expired")
			return
		}
		h(w, r)
	})
}

func (s *Server) adminLogin(w http.ResponseWriter, r *http.Request) {
	if !s.loginRL.allow(clientIP(r), time.Now()) {
		writeErr(w, http.StatusTooManyRequests, "rate limited")
		return
	}
	var b struct{ User, Password string }
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1024)).Decode(&b); err != nil {
		writeErr(w, http.StatusBadRequest, "invalid json")
		return
	}
	// Both compared in constant time, always both, so timing reveals nothing.
	u := subtle.ConstantTimeCompare([]byte(b.User), []byte(s.cfg.AdminUser))
	p := subtle.ConstantTimeCompare([]byte(b.Password), []byte(s.cfg.AdminPassword))
	if u&p != 1 {
		slog.Warn("admin login failed", "ip", clientIP(r))
		writeErr(w, http.StatusUnauthorized, "invalid credentials")
		return
	}
	exp := time.Now().Add(AdminTTL)
	slog.Info("admin login", "ip", clientIP(r))
	writeJSON(w, http.StatusOK, map[string]any{"token": s.signAdmin(exp), "expiresAt": exp.UTC()})
}

// roomPerson and roomInfo serve both room lists. The times are for the admin
// panel: GET /rooms zeroes them, which omits them from its JSON.
type roomPerson struct {
	Identity string    `json:"identity"`
	Name     string    `json:"name"`
	JoinedAt time.Time `json:"joinedAt,omitzero"`
	Mic      bool      `json:"mic"`
	Camera   bool      `json:"camera"`
	Screen   bool      `json:"screen"`
	// Deafened is the app's "ensurdecido" attribute: the person turned their sound off.
	Deafened bool `json:"deafened,omitempty"`
	// Emoji is the app's "emoji" attribute, drawn over the person's color in every app.
	Emoji string `json:"emoji,omitempty"`
	// Watching is the app's "assistindo" attribute: whose screen the person watches,
	// kept only when it names someone in the room sharing one.
	Watching string `json:"watching,omitempty"`
	// Preview is when the latest still of the shared screen arrived; absent without one.
	Preview string `json:"preview,omitempty"`
}

type roomInfo struct {
	Code      string       `json:"code"`
	Name      string       `json:"name"`
	Fixed     bool         `json:"fixed"`
	Private   bool         `json:"private,omitempty"`
	CreatedAt time.Time    `json:"createdAt,omitzero"`
	People    []roomPerson `json:"people"`
}

// collectRooms returns every fixed room in creation order (even when empty),
// then LiveKit's other live rooms, oldest first, each with its participants.
// Only the fixed rooms are stored; everything else comes from LiveKit.
func (s *Server) collectRooms(ctx context.Context) ([]roomInfo, error) {
	ctx, cancel := context.WithTimeout(ctx, 8*time.Second)
	defer cancel()
	res, err := s.lk.ListRooms(ctx, &livekit.ListRoomsRequest{})
	if err != nil {
		return nil, err
	}
	fixed := s.store.Fixed()
	out := make([]roomInfo, len(fixed), len(fixed)+len(res.Rooms))
	at := make(map[string]int, len(fixed))
	for i, f := range fixed {
		out[i] = roomInfo{Code: f.Code, Name: f.Name, Fixed: true, CreatedAt: f.CreatedAt, People: []roomPerson{}}
		at[f.Code] = i
	}
	for _, rm := range res.Rooms {
		i, ok := at[rm.Name]
		if !ok {
			i = len(out)
			out = append(out, roomInfo{Code: rm.Name, Private: parseMeta(rm.Metadata).Private, CreatedAt: time.Unix(rm.CreationTime, 0).UTC(), People: []roomPerson{}})
			if t, ok := s.store.CreatedAt(rm.Name); ok {
				out[i].CreatedAt = t.UTC()
			}
		}
		ps, err := s.lk.ListParticipants(ctx, &livekit.ListParticipantsRequest{Room: rm.Name})
		if err != nil {
			slog.Warn("rooms: livekit list participants", "room", rm.Name, "err", err)
			continue
		}
		streaming := map[string]bool{}
		for _, p := range ps.Participants {
			streaming[p.Identity] = streams(p)
		}
		stills := s.previews.keep(rm.Name, streaming, time.Now())
		people := out[i].People
		for _, p := range ps.Participants {
			if p.Identity == token.MusicIdentity {
				continue // a bot, not a person: never listed nor counted
			}
			rp := roomPerson{Identity: p.Identity, Name: p.Name, JoinedAt: time.Unix(p.JoinedAt, 0).UTC(), Deafened: p.Attributes["ensurdecido"] == "1", Emoji: emoji(p.Attributes["emoji"])}
			// Any participant writes its own attributes: only a real share passes on.
			if w := p.Attributes["assistindo"]; streaming[w] {
				rp.Watching = w
			}
			for _, t := range p.Tracks {
				on := !t.Muted
				switch t.Source {
				case livekit.TrackSource_MICROPHONE:
					rp.Mic = rp.Mic || on
				case livekit.TrackSource_CAMERA:
					rp.Camera = rp.Camera || on
				case livekit.TrackSource_SCREEN_SHARE:
					rp.Screen = true
				}
			}
			if at, ok := stills[p.Identity]; ok {
				rp.Preview = at.UTC().Format(time.RFC3339Nano)
			}
			people = append(people, rp)
		}
		// Identity breaks ties (JoinedAt is in seconds): the apps name a temporary room after its
		// first people, so the order must not flip between two lists.
		sort.Slice(people, func(a, b int) bool {
			if !people[a].JoinedAt.Equal(people[b].JoinedAt) {
				return people[a].JoinedAt.Before(people[b].JoinedAt)
			}
			return people[a].Identity < people[b].Identity
		})
		out[i].People = people
	}
	live := make(map[string]bool, len(res.Rooms))
	for _, rm := range res.Rooms {
		live[rm.Name] = true
	}
	s.previews.drop(live, time.Now())
	temp := out[len(fixed):]
	sort.Slice(temp, func(a, b int) bool { return temp[a].CreatedAt.Before(temp[b].CreatedAt) })
	return out, nil
}

// emoji passes on what a participant set as its emoji, dropped when it is too
// long to be one: any participant writes its own attributes.
func emoji(attr string) string {
	attr = strings.TrimSpace(attr)
	if utf8.RuneCountInString(attr) > maxEmojiRunes {
		return ""
	}
	return attr
}

// maxEmojiRunes fits the longest emoji sequences (families, flags with tags).
const maxEmojiRunes = 16

// adminRooms lists the rooms with their creation and join times.
func (s *Server) adminRooms(w http.ResponseWriter, r *http.Request) {
	out, err := s.collectRooms(r.Context())
	if err != nil {
		slog.Warn("admin: livekit list rooms", "err", err)
		writeErr(w, http.StatusBadGateway, "livekit unavailable")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"rooms": out})
}

// adminCreateFixed adds a named room that always exists.
func (s *Server) adminCreateFixed(w http.ResponseWriter, r *http.Request) {
	var b nameBody
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1<<10)).Decode(&b); err != nil {
		writeErr(w, http.StatusBadRequest, "invalid json")
		return
	}
	f, err := s.store.AddFixed(b.Name, time.Now())
	switch {
	case errors.Is(err, rooms.ErrBadName):
		writeErr(w, http.StatusBadRequest, err.Error())
		return
	case errors.Is(err, rooms.ErrNameTaken):
		writeErr(w, http.StatusConflict, err.Error())
		return
	case err != nil:
		slog.Error("admin: save fixed rooms", "err", err)
		writeErr(w, http.StatusInternalServerError, "could not save room")
		return
	}
	slog.Info("admin created fixed room", "code", f.Code, "name", f.Name, "ip", clientIP(r))
	s.events.signal()
	writeJSON(w, http.StatusCreated, map[string]string{"code": f.Code, "name": f.Name})
}

// adminRenameFixed changes a fixed room's name; its code and its call stay.
func (s *Server) adminRenameFixed(w http.ResponseWriter, r *http.Request) {
	code, ok := adminCode(w, r)
	if !ok {
		return
	}
	var b nameBody
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1<<10)).Decode(&b); err != nil {
		writeErr(w, http.StatusBadRequest, "invalid json")
		return
	}
	f, found, err := s.store.RenameFixed(code, b.Name)
	switch {
	case errors.Is(err, rooms.ErrBadName):
		writeErr(w, http.StatusBadRequest, err.Error())
		return
	case errors.Is(err, rooms.ErrNameTaken):
		writeErr(w, http.StatusConflict, err.Error())
		return
	case err != nil:
		slog.Error("admin: save fixed rooms", "err", err)
		writeErr(w, http.StatusInternalServerError, "could not save room")
		return
	case !found:
		writeErr(w, http.StatusNotFound, "room not found")
		return
	}
	slog.Info("admin renamed fixed room", "code", f.Code, "name", f.Name, "ip", clientIP(r))
	s.events.signal()
	writeJSON(w, http.StatusOK, map[string]string{"code": f.Code, "name": f.Name})
}

// adminDeleteFixed removes a fixed room for good, then closes it like any other.
func (s *Server) adminDeleteFixed(w http.ResponseWriter, r *http.Request) {
	code, ok := adminCode(w, r)
	if !ok {
		return
	}
	removed, err := s.store.RemoveFixed(code)
	if err != nil {
		slog.Error("admin: save fixed rooms", "err", err)
		writeErr(w, http.StatusInternalServerError, "could not delete room")
		return
	}
	if !removed {
		writeErr(w, http.StatusNotFound, "room not found")
		return
	}
	slog.Info("admin deleted fixed room", "code", code, "ip", clientIP(r))
	s.adminClose(w, r)
}

// adminCode only normalizes: the room may be live in LiveKit even when the
// in-memory code was lost (API restart).
func adminCode(w http.ResponseWriter, r *http.Request) (string, bool) {
	code, ok := rooms.Normalize(r.PathValue("code"))
	if !ok {
		writeErr(w, http.StatusNotFound, "room not found")
	}
	return code, ok
}

// adminClose disconnects everyone, deletes the chat and invalidates the code
// (a fixed room keeps its code: store.Delete does not touch it).
func (s *Server) adminClose(w http.ResponseWriter, r *http.Request) {
	code, ok := adminCode(w, r)
	if !ok {
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 8*time.Second)
	defer cancel()
	s.store.Delete(code)
	s.chat.Delete(code)
	if _, err := s.lk.DeleteRoom(ctx, &livekit.DeleteRoomRequest{Room: code}); err != nil {
		slog.Warn("admin: delete room", "code", code, "err", err)
	}
	slog.Info("admin closed room", "code", code, "ip", clientIP(r))
	s.events.signal()
	w.WriteHeader(http.StatusNoContent)
}

// adminKick removes one participant; they can rejoin while the code is valid.
func (s *Server) adminKick(w http.ResponseWriter, r *http.Request) {
	code, ok := adminCode(w, r)
	if !ok {
		return
	}
	var b struct{ Identity string }
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1024)).Decode(&b); err != nil || b.Identity == "" {
		writeErr(w, http.StatusBadRequest, "identity required")
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 8*time.Second)
	defer cancel()
	if _, err := s.lk.RemoveParticipant(ctx, &livekit.RoomParticipantIdentity{Room: code, Identity: b.Identity}); err != nil {
		slog.Warn("admin: remove participant", "code", code, "err", err)
		writeErr(w, http.StatusNotFound, "participant not found")
		return
	}
	slog.Info("admin removed participant", "code", code, "identity", b.Identity, "ip", clientIP(r))
	w.WriteHeader(http.StatusNoContent)
}
