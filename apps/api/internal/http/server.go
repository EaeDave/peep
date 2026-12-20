// Package http wires routes, auth, CORS and rate limiting for room-api.
package http

import (
	"context"
	"crypto/subtle"
	"encoding/json"
	"errors"
	"log/slog"
	"net"
	"net/http"
	"strings"
	"sync"
	"time"

	"github.com/livekit/protocol/livekit"
	"github.com/twitchtv/twirp"

	"peep/api/internal/chat"
	"peep/api/internal/rooms"
	"peep/api/internal/token"
)

type Config struct {
	APIKey, APISecret string
	InviteSecret      string
	PublicWSURL       string
	// ServerName is shown by clients in the room list; empty means "use the host".
	ServerName     string
	AllowedOrigins []string
	// Admin panel; disabled (routes absent) unless both are set.
	AdminUser, AdminPassword string
	DiscordWebhookURL        string
	// MusicURL is where clients reach the Peep Music (announced in GET /rooms);
	// MusicSecret lets it post its chat lines. Both empty: no music on this server.
	MusicURL, MusicSecret string
}

// LiveKit is the subset of lksdk.RoomServiceClient the API uses (fakeable in tests).
type LiveKit interface {
	ListRooms(context.Context, *livekit.ListRoomsRequest) (*livekit.ListRoomsResponse, error)
	CreateRoom(context.Context, *livekit.CreateRoomRequest) (*livekit.Room, error)
	UpdateRoomMetadata(context.Context, *livekit.UpdateRoomMetadataRequest) (*livekit.Room, error)
	ListParticipants(context.Context, *livekit.ListParticipantsRequest) (*livekit.ListParticipantsResponse, error)
	DeleteRoom(context.Context, *livekit.DeleteRoomRequest) (*livekit.DeleteRoomResponse, error)
	RemoveParticipant(context.Context, *livekit.RoomParticipantIdentity) (*livekit.RemoveParticipantResponse, error)
	SendData(context.Context, *livekit.SendDataRequest) (*livekit.SendDataResponse, error)
}

type Server struct {
	cfg     Config
	store   *rooms.Store
	lk      LiveKit
	rl      *limiter
	loginRL *limiter
	discord discordEvents
	chat    *chat.Store
	chatRL  *limiter
	// changedRL caps POST /rooms/{code}/changed per room+identity (5 calls per 1.5 s window).
	changedRL *limiter
	// changedIPRL bounds the LiveKit lookups /changed makes per IP; its own bucket so list polling behind one NAT cannot starve it.
	changedIPRL *limiter
	previews    *previews
	events      *events
}

func New(cfg Config, store *rooms.Store, lk LiveKit, chats *chat.Store) *Server {
	return &Server{cfg: cfg, store: store, lk: lk, chat: chats, rl: newLimiter(30, time.Minute), loginRL: newLimiter(5, time.Minute), chatRL: newLimiter(120, time.Minute), changedRL: newLimiter(5, 1500*time.Millisecond), changedIPRL: newLimiter(120, time.Minute), previews: &previews{m: map[stillKey]still{}}, events: newEvents()}
}

func (s *Server) Handler() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /healthz", func(w http.ResponseWriter, _ *http.Request) { w.Write([]byte("ok")) })
	mux.HandleFunc("POST /webhooks/livekit", s.livekitWebhook)
	mux.Handle("GET /rooms", s.auth(s.listRooms))
	mux.Handle("GET /rooms/events", s.auth(s.roomEvents))
	mux.Handle("POST /rooms", s.auth(s.createRoom))
	mux.Handle("POST /rooms/{code}/join", s.roomAuth(s.joinRoom))
	mux.Handle("GET /rooms/{code}", s.roomAuth(s.getRoom))
	mux.Handle("POST /rooms/{code}/stats", s.roomAuth(s.roomStats))
	mux.Handle("POST /rooms/{code}/changed", s.roomAuth(s.roomChanged))
	mux.Handle("GET /rooms/{code}/messages", s.roomAuth(s.chatHistory))
	mux.Handle("POST /rooms/{code}/messages", s.roomAuth(s.chatPost))
	mux.Handle("POST /rooms/{code}/files", s.roomAuth(s.chatUpload))
	mux.Handle("POST /rooms/{code}/preview", s.roomAuth(s.previewPost))
	mux.Handle("GET /rooms/{code}/preview/{identity}", s.roomAuth(s.previewGet))
	mux.Handle("GET /rooms/{code}/link", s.roomAuth(s.roomLink))
	mux.Handle("POST /rooms/{code}/link", s.roomAuth(s.rotateLink))
	// The link only takes a key holder straight into its room.
	mux.Handle("POST /invites/{link}/join", s.auth(s.inviteJoin))
	// No auth: <img>/<video> can't send headers; the 128-bit id is the capability.
	mux.HandleFunc("GET /files/{id}", s.chatFile)
	if s.cfg.MusicSecret != "" {
		mux.HandleFunc("POST /internal/rooms/{code}/notice", s.musicNotice)
	}
	if s.adminEnabled() {
		mux.HandleFunc("POST /admin/login", s.adminLogin)
		mux.Handle("GET /admin/rooms", s.adminAuth(s.adminRooms))
		mux.Handle("POST /admin/rooms", s.adminAuth(s.adminCreateFixed))
		mux.Handle("PATCH /admin/rooms/{code}", s.adminAuth(s.adminRenameFixed))
		mux.Handle("DELETE /admin/rooms/{code}", s.adminAuth(s.adminDeleteFixed))
		mux.Handle("POST /admin/rooms/{code}/close", s.adminAuth(s.adminClose))
		mux.Handle("POST /admin/rooms/{code}/kick", s.adminAuth(s.adminKick))
	}
	return s.cors(s.rateLimit(mux))
}

// --- handlers ---

type nameBody struct {
	Name    string `json:"name"`
	Private bool   `json:"private"`
}

func readName(w http.ResponseWriter, r *http.Request) (string, bool) {
	b, ok := readBody(w, r)
	return b.Name, ok
}

// readBody decodes {"name","private"} and cleans the name.
func readBody(w http.ResponseWriter, r *http.Request) (nameBody, bool) {
	var b nameBody
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1<<10)).Decode(&b); err != nil {
		writeErr(w, http.StatusBadRequest, "invalid json")
		return b, false
	}
	name, err := token.CleanName(b.Name)
	if err != nil {
		writeErr(w, http.StatusBadRequest, err.Error())
		return b, false
	}
	b.Name = name
	return b, true
}

// listRooms shows who is where to anyone holding the invite secret, private rooms excepted.
func (s *Server) listRooms(w http.ResponseWriter, r *http.Request) {
	out, err := s.collectRooms(r.Context())
	if err != nil {
		slog.Warn("list rooms: livekit", "err", err)
		writeErr(w, http.StatusBadGateway, "livekit unavailable")
		return
	}
	public := out[:0]
	for _, rm := range out {
		if rm.Private {
			continue
		}
		rm.CreatedAt = time.Time{}
		for j := range rm.People {
			rm.People[j].JoinedAt = time.Time{}
		}
		public = append(public, rm)
	}
	res := map[string]any{"name": s.cfg.ServerName, "rooms": public}
	if s.cfg.MusicURL != "" {
		res["music"] = s.cfg.MusicURL
	}
	writeJSON(w, http.StatusOK, res)
}

func (s *Server) createRoom(w http.ResponseWriter, r *http.Request) {
	b, ok := readBody(w, r)
	if !ok {
		return
	}
	var code string
	var exp time.Time
	var rm *livekit.Room
	for range 5 {
		code, exp = s.store.Create(time.Now())
		var err error
		if rm, err = s.claim(r.Context(), code, b.Private); err == nil {
			break
		}
		s.store.Delete(code) // left for code() to adopt from LiveKit with its real state
		if !errors.Is(err, errTaken) {
			slog.Warn("create room: livekit", "err", err)
			writeErr(w, http.StatusServiceUnavailable, "livekit unavailable")
			return
		}
		code = ""
	}
	if code == "" {
		writeErr(w, http.StatusServiceUnavailable, "no free room code")
		return
	}
	res := map[string]any{"code": code, "expiresAt": exp.UTC().Format(time.RFC3339)}
	if b.Private {
		// Never announced: the code would let any key holder in.
		s.store.SetPrivate(code, rm.CreationTime, 0, time.Now())
		res["link"] = s.link(code, rm.CreationTime, 0)
		// The key alone does not open a private room: its routes take this pass.
		res["pass"] = s.passBearer(code, rm.CreationTime, 0, time.Now().Add(PassTTL))
		slog.Info("private room created", "code", code)
	} else {
		slog.Info("room created", "code", code)
		s.events.signal()
		if err := s.notifyDiscord(r.Context(), "🟢 "+b.Name+" criou a sala "+code+"."); err != nil {
			slog.Warn("room created: discord", "err", err)
		}
	}
	writeJSON(w, http.StatusCreated, res)
}

// code resolves the path code. Unknown codes are looked up in LiveKit: after an
// API restart the in-memory store is empty while rooms keep running there.
func (s *Server) code(w http.ResponseWriter, r *http.Request) (string, bool) {
	code, ok := rooms.Normalize(r.PathValue("code"))
	if !ok {
		writeErr(w, http.StatusNotFound, "room not found")
		return "", false
	}
	now := time.Now()
	if s.store.Exists(code, now) {
		return code, true
	}
	ctx, cancel := context.WithTimeout(r.Context(), 5*time.Second)
	defer cancel()
	res, err := s.lk.ListRooms(ctx, &livekit.ListRoomsRequest{Names: []string{code}})
	if err != nil {
		slog.Warn("recover room: livekit", "code", code, "err", err)
		writeErr(w, http.StatusServiceUnavailable, "livekit unavailable")
		return "", false
	}
	if len(res.Rooms) == 0 {
		writeErr(w, http.StatusNotFound, "room not found")
		return "", false
	}
	if meta := parseMeta(res.Rooms[0].Metadata); meta.Private {
		s.store.SetPrivate(code, res.Rooms[0].CreationTime, meta.Gen, now)
	} else {
		s.store.Adopt(code, time.Unix(res.Rooms[0].CreationTime, 0), now)
	}
	slog.Info("room recovered from livekit", "code", code)
	return code, true
}

func (s *Server) joinRoom(w http.ResponseWriter, r *http.Request) {
	code, ok := s.code(w, r)
	if !ok {
		return
	}
	name, ok := readName(w, r)
	if !ok {
		return
	}
	jwt, err := token.Issue(s.cfg.APIKey, s.cfg.APISecret, code, name)
	if err != nil {
		slog.Error("issue token", "err", err)
		writeErr(w, http.StatusInternalServerError, "token error")
		return
	}
	slog.Info("join", "code", code)
	writeJSON(w, http.StatusOK, map[string]any{"token": jwt, "url": s.cfg.PublicWSURL, "room": code})
}

func (s *Server) getRoom(w http.ResponseWriter, r *http.Request) {
	code, ok := s.code(w, r)
	if !ok {
		return
	}
	n := 0
	ctx, cancel := context.WithTimeout(r.Context(), 3*time.Second)
	defer cancel()
	res, err := s.lk.ListParticipants(ctx, &livekit.ListParticipantsRequest{Room: code})
	var te twirp.Error
	if errors.As(err, &te) && te.Code() == twirp.NotFound {
		// not live: nobody in it
	} else if err != nil {
		slog.Warn("livekit list participants", "err", err)
	} else {
		for _, p := range res.Participants {
			if p.Identity != token.MusicIdentity { // the bot is not a person
				n++
			}
		}
	}
	writeJSON(w, http.StatusOK, map[string]any{"exists": true, "participants": n})
}

// roomStats logs a client's periodic WebRTC quality sample (diagnostics only;
// nothing is stored). Read them with: docker logs <room-api> | grep '"stats"'.
func (s *Server) roomStats(w http.ResponseWriter, r *http.Request) {
	code, ok := s.code(w, r)
	if !ok {
		return
	}
	var sample map[string]any
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 8<<10)).Decode(&sample); err != nil {
		writeErr(w, http.StatusBadRequest, "invalid json")
		return
	}
	slog.Info("stats", "code", code, "sample", sample)
	w.WriteHeader(http.StatusNoContent)
}

// SweepLoop expires codes every interval using LiveKit's live room list.
func (s *Server) SweepLoop(ctx context.Context, every time.Duration) {
	t := time.NewTicker(every)
	defer t.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-t.C:
		}
		s.rl.prune(time.Now())
		s.loginRL.prune(time.Now())
		s.chatRL.prune(time.Now())
		s.changedRL.prune(time.Now())
		s.changedIPRL.prune(time.Now())
		s.sweep(ctx)
	}
}

func (s *Server) sweep(ctx context.Context) {
	lctx, cancel := context.WithTimeout(ctx, 10*time.Second)
	res, err := s.lk.ListRooms(lctx, &livekit.ListRoomsRequest{})
	cancel()
	if err != nil {
		// Without LiveKit's view we can't tell empty rooms apart; only skip this round.
		slog.Warn("sweep: livekit list rooms", "err", err)
		return
	}
	live := make(map[string]bool, len(res.Rooms))
	for _, rm := range res.Rooms {
		live[rm.Name] = true
	}
	s.previews.drop(live, time.Now())
	private := s.store.Private()
	for _, code := range s.store.Sweep(time.Now(), live) {
		slog.Info("sweep", "code", code)
		s.chat.Delete(code)
		if !live[code] && !private[code] {
			if err := s.notifyDiscord(ctx, "🔴 Sala "+code+" encerrada (código expirado sem sala ativa)."); err != nil {
				slog.Warn("sweep: discord", "err", err)
			}
		}
	}
	// A fixed room outlives its calls but its chat does not: LiveKit drops the
	// room empty_timeout after the last person leaves, like a temporary one.
	for _, f := range s.store.Fixed() {
		if !live[f.Code] {
			s.chat.Delete(f.Code)
		}
	}
}

// --- middleware ---

func (s *Server) auth(h http.HandlerFunc) http.Handler {
	want := []byte("Bearer " + s.cfg.InviteSecret)
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if subtle.ConstantTimeCompare([]byte(r.Header.Get("Authorization")), want) != 1 {
			writeErr(w, http.StatusUnauthorized, "invalid invite secret")
			return
		}
		h(w, r)
	})
}

func (s *Server) cors(h http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if o := r.Header.Get("Origin"); o != "" {
			for _, a := range s.cfg.AllowedOrigins {
				if o == a {
					w.Header().Set("Access-Control-Allow-Origin", o)
					w.Header().Set("Access-Control-Allow-Headers", "Authorization, Content-Type")
					w.Header().Set("Access-Control-Allow-Methods", "GET, POST, PATCH, DELETE, OPTIONS")
					w.Header().Set("Access-Control-Max-Age", "600")
					w.Header().Add("Vary", "Origin")
					break
				}
			}
		}
		if r.Method == http.MethodOptions {
			w.WriteHeader(http.StatusNoContent)
			return
		}
		h.ServeHTTP(w, r)
	})
}

func (s *Server) rateLimit(h http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		p, now := r.URL.Path, time.Now()
		var l *limiter
		switch {
		// /internal: the Peep Music's lines all come from one address; only with its secret.
		case p == "/healthz" || p == "/webhooks/livekit" || strings.HasPrefix(p, "/files/") || strings.HasPrefix(p, "/internal/") && s.fromMusic(r):
		case r.Method == http.MethodGet && (p == "/rooms" || p == "/rooms/events"):
			l = s.chatRL // clients poll the list every 5 s and hold the event stream; that must not eat the join/create budget
		case strings.HasSuffix(p, "/messages") || strings.HasSuffix(p, "/files"):
			l = s.chatRL // chatting needs more than the join/create budget
		case r.Method == http.MethodPost && strings.HasSuffix(p, "/changed"):
			l = s.changedIPRL
		case strings.Contains(p, "/preview"):
			l = s.chatRL // a still a minute per streamer, fetched by everyone outside the room
		default:
			l = s.rl
		}
		if l != nil && !l.allow(clientIP(r), now) {
			writeErr(w, http.StatusTooManyRequests, "rate limited")
			return
		}
		h.ServeHTTP(w, r)
	})
}

// clientIP trusts the right-most X-Forwarded-For entry (appended by Traefik).
func clientIP(r *http.Request) string {
	if xff := r.Header.Get("X-Forwarded-For"); xff != "" {
		parts := strings.Split(xff, ",")
		return strings.TrimSpace(parts[len(parts)-1])
	}
	host, _, err := net.SplitHostPort(r.RemoteAddr)
	if err != nil {
		return r.RemoteAddr
	}
	return host
}

// limiter is a fixed-window counter per IP.
type limiter struct {
	mu     sync.Mutex
	max    int
	window time.Duration
	m      map[string]*bucket
}

type bucket struct {
	start time.Time
	n     int
}

func newLimiter(max int, window time.Duration) *limiter {
	return &limiter{max: max, window: window, m: map[string]*bucket{}}
}

func (l *limiter) allow(ip string, now time.Time) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	b := l.m[ip]
	if b == nil || now.Sub(b.start) >= l.window {
		b = &bucket{start: now}
		l.m[ip] = b
	}
	b.n++
	return b.n <= l.max
}

func (l *limiter) prune(now time.Time) {
	l.mu.Lock()
	defer l.mu.Unlock()
	for ip, b := range l.m {
		if now.Sub(b.start) >= l.window {
			delete(l.m, ip)
		}
	}
}

// --- helpers ---

func writeJSON(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	json.NewEncoder(w).Encode(v)
}

func writeErr(w http.ResponseWriter, status int, msg string) {
	writeJSON(w, status, map[string]string{"error": msg})
}
