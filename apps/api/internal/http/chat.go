package http

import (
	"context"
	"crypto/subtle"
	"encoding/json"
	"errors"
	"log/slog"
	"mime"
	"net/http"
	"time"
	"unicode/utf8"

	"github.com/livekit/protocol/livekit"

	"peep/api/internal/chat"
	"peep/api/internal/token"
)

// ChatTopic is the LiveKit data topic clients listen on for new messages.
const ChatTopic = "chat"

func (s *Server) chatHistory(w http.ResponseWriter, r *http.Request) {
	code, ok := s.code(w, r)
	if !ok {
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"messages": s.chat.History(code)})
}

// chatPost stores a message and pushes it to everyone in the room (sender included).
func (s *Server) chatPost(w http.ResponseWriter, r *http.Request) {
	code, ok := s.code(w, r)
	if !ok {
		return
	}
	var b struct{ Name, Identity, Text, File string }
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 16<<10)).Decode(&b); err != nil {
		writeErr(w, http.StatusBadRequest, "invalid json")
		return
	}
	name, err := token.CleanName(b.Name)
	if err != nil {
		writeErr(w, http.StatusBadRequest, err.Error())
		return
	}
	// peep-music and its name are reserved: only the Peep Music's notices (musicNotice) speak as it.
	if name == token.MusicName {
		writeErr(w, http.StatusBadRequest, "invalid name")
		return
	}
	if b.Identity == "" || len(b.Identity) > 64 || !utf8.ValidString(b.Identity) || b.Identity == token.MusicIdentity {
		writeErr(w, http.StatusBadRequest, "invalid identity")
		return
	}
	text, err := chat.CleanText(b.Text)
	if err != nil {
		writeErr(w, http.StatusBadRequest, err.Error())
		return
	}
	m, err := s.chat.Post(code, name, b.Identity, text, b.File, time.Now())
	if err != nil {
		writeErr(w, http.StatusBadRequest, err.Error())
		return
	}
	s.pushChat(r.Context(), code, m)
	writeJSON(w, http.StatusCreated, m)
}

// fromMusic: the request carries MUSIC_SECRET.
func (s *Server) fromMusic(r *http.Request) bool {
	return s.cfg.MusicSecret != "" && subtle.ConstantTimeCompare([]byte(r.Header.Get("Authorization")), []byte("Bearer "+s.cfg.MusicSecret)) == 1
}

// musicNotice stores and pushes a line of the Peep Music ("Tocando Lua, pedida por Davi").
// Guarded by MUSIC_SECRET, which only the Peep Music service holds.
func (s *Server) musicNotice(w http.ResponseWriter, r *http.Request) {
	if !s.fromMusic(r) {
		writeErr(w, http.StatusUnauthorized, "invalid music secret")
		return
	}
	code, ok := s.code(w, r)
	if !ok {
		return
	}
	var b struct{ Text string }
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 4<<10)).Decode(&b); err != nil {
		writeErr(w, http.StatusBadRequest, "invalid json")
		return
	}
	text, err := chat.CleanText(b.Text)
	if err != nil {
		writeErr(w, http.StatusBadRequest, err.Error())
		return
	}
	m, err := s.chat.Post(code, token.MusicName, token.MusicIdentity, text, "", time.Now())
	if err != nil {
		writeErr(w, http.StatusBadRequest, err.Error())
		return
	}
	s.pushChat(r.Context(), code, m)
	writeJSON(w, http.StatusCreated, m)
}

// pushChat sends a stored message to everyone in the room.
func (s *Server) pushChat(ctx context.Context, code string, m chat.Message) {
	data, _ := json.Marshal(m)
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	topic := ChatTopic
	if _, err := s.lk.SendData(ctx, &livekit.SendDataRequest{Room: code, Data: data, Kind: livekit.DataPacket_RELIABLE, Topic: &topic}); err != nil {
		// Stored anyway: clients reload the history when they (re)connect.
		slog.Warn("chat: livekit send data", "code", code, "err", err)
	}
}

// chatUpload stores the raw body (an image or video, Content-Type required);
// the client then posts a message referencing the returned file id.
func (s *Server) chatUpload(w http.ResponseWriter, r *http.Request) {
	code, ok := s.code(w, r)
	if !ok {
		return
	}
	typ, _, _ := mime.ParseMediaType(r.Header.Get("Content-Type"))
	if !chat.Allowed[typ] {
		writeErr(w, http.StatusUnsupportedMediaType, chat.ErrBadType.Error())
		return
	}
	if r.ContentLength > chat.MaxFile {
		writeErr(w, http.StatusRequestEntityTooLarge, chat.ErrTooLarge.Error())
		return
	}
	f, err := s.chat.Upload(code, r.URL.Query().Get("name"), typ, r.Body)
	switch {
	case err == nil:
		slog.Info("chat upload", "code", code, "type", typ, "size", f.Size)
		writeJSON(w, http.StatusCreated, f)
	case errors.Is(err, chat.ErrTooLarge), errors.Is(err, chat.ErrRoomFull):
		writeErr(w, http.StatusRequestEntityTooLarge, err.Error())
	case errors.Is(err, chat.ErrEmpty):
		writeErr(w, http.StatusBadRequest, err.Error())
	default:
		slog.Error("chat upload", "code", code, "err", err)
		writeErr(w, http.StatusInternalServerError, "upload failed")
	}
}

// chatFile serves an upload (Range supported, so videos seek without a full download).
func (s *Server) chatFile(w http.ResponseWriter, r *http.Request) {
	fh, f, err := s.chat.Open(r.PathValue("id"))
	if err != nil {
		writeErr(w, http.StatusNotFound, "file not found")
		return
	}
	defer fh.Close()
	st, err := fh.Stat()
	if err != nil {
		writeErr(w, http.StatusNotFound, "file not found")
		return
	}
	h := w.Header()
	h.Set("Content-Type", f.Type)
	h.Set("X-Content-Type-Options", "nosniff")
	h.Set("Content-Security-Policy", "default-src 'none'; sandbox")
	// ?download: <a download> is ignored cross-origin (site ≠ API), so the server asks for it.
	disp := "inline"
	if r.URL.Query().Has("download") {
		disp = "attachment"
	}
	h.Set("Content-Disposition", mime.FormatMediaType(disp, map[string]string{"filename": f.Name}))
	h.Set("Cache-Control", "private, max-age=86400, immutable")
	http.ServeContent(w, r, "", st.ModTime(), fh)
}
