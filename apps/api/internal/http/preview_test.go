package http

import (
	"bytes"
	"encoding/json"
	"image"
	"image/jpeg"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/livekit/protocol/livekit"
)

// A real JPEG of w×h, padded with zeros after its end to n bytes (decoders stop at EOI).
func jpegSized(t *testing.T, w, h, n int) []byte {
	t.Helper()
	var buf bytes.Buffer
	if err := jpeg.Encode(&buf, image.NewGray(image.Rect(0, 0, w, h)), nil); err != nil {
		t.Fatal(err)
	}
	if buf.Len() < n {
		buf.Write(make([]byte, n-buf.Len()))
	}
	return buf.Bytes()
}

func postPreview(h http.Handler, code, identity string, body []byte) int {
	r := httptest.NewRequest("POST", "/rooms/"+code+"/preview?identity="+identity, bytes.NewReader(body))
	r.Header.Set("Authorization", "Bearer inv")
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	return w.Code
}

// previewOf is the "preview" stamp GET /rooms shows for identity in code.
func previewOf(t *testing.T, h http.Handler, code, identity string) string {
	t.Helper()
	w := request(h, "GET", "/rooms", "inv", "")
	var got struct {
		Rooms []struct {
			Code   string
			People []struct{ Identity, Preview string }
		}
	}
	if err := json.Unmarshal(w.Body.Bytes(), &got); err != nil {
		t.Fatal(err)
	}
	for _, r := range got.Rooms {
		for _, p := range r.People {
			if r.Code == code && p.Identity == identity {
				return p.Preview
			}
		}
	}
	return ""
}

func TestPreview(t *testing.T) {
	now := time.Now()
	screen := []*livekit.TrackInfo{{Source: livekit.TrackSource_SCREEN_SHARE}}
	lk := &fakeLK{
		live: map[string]int64{"GDN-K22": now.Unix()},
		people: map[string][]*livekit.ParticipantInfo{
			"GDN-K22": {
				{Identity: "bia-2", Name: "Bia", Tracks: screen},
				{Identity: "rafa-1", Name: "Rafa"},
			},
		},
	}
	h := New(Config{APIKey: "k", APISecret: "secretsecretsecretsecretsecret12", InviteSecret: "inv"}, newStore(t), lk, nil).Handler()

	if w := request(h, "POST", "/rooms/GDN-K22/preview?identity=bia-2", "wrong", string(jpegSized(t, 320, 180, 100))); w.Code != http.StatusUnauthorized {
		t.Errorf("wrong secret: %d", w.Code)
	}
	if c := postPreview(h, "GDN-K22", "bia-2", jpegSized(t, 320, 180, PreviewMax+1)); c != http.StatusRequestEntityTooLarge {
		t.Errorf("too large: %d", c)
	}
	if c := postPreview(h, "GDN-K22", "bia-2", []byte("\x89PNG\r\n\x1a\n0000")); c != http.StatusUnsupportedMediaType {
		t.Errorf("png: %d", c)
	}
	if c := postPreview(h, "GDN-K22", "bia-2", jpegSized(t, 641, 10, 100)); c != http.StatusUnsupportedMediaType {
		t.Errorf("huge picture: %d", c)
	}
	if c := postPreview(h, "GDN-K22", "rafa-1", jpegSized(t, 320, 180, 100)); c != http.StatusForbidden {
		t.Errorf("not streaming: %d", c)
	}
	if c := postPreview(h, "GDN-K22", "zeca-9", jpegSized(t, 320, 180, 100)); c != http.StatusForbidden {
		t.Errorf("not in the room: %d", c)
	}
	if previewOf(t, h, "GDN-K22", "bia-2") != "" {
		t.Error("a refused still shows in the list")
	}

	still := jpegSized(t, 320, 180, PreviewMax)
	still[len(still)-1] = 42
	if c := postPreview(h, "GDN-K22", "bia-2", still); c != http.StatusNoContent {
		t.Fatalf("streaming: %d", c)
	}
	stamp := previewOf(t, h, "GDN-K22", "bia-2")
	if _, err := time.Parse(time.RFC3339Nano, stamp); err != nil {
		t.Errorf("preview stamp %q: %v", stamp, err)
	}
	if previewOf(t, h, "GDN-K22", "rafa-1") != "" {
		t.Error("someone without a still has a preview")
	}
	w := request(h, "GET", "/rooms/GDN-K22/preview/bia-2", "inv", "")
	if w.Code != http.StatusOK || !bytes.Equal(w.Body.Bytes(), still) {
		t.Fatalf("get: %d, %d bytes", w.Code, w.Body.Len())
	}
	if w.Header().Get("Cache-Control") != "no-store" || w.Header().Get("Content-Type") != "image/jpeg" {
		t.Errorf("headers %v", w.Header())
	}
	if w := request(h, "GET", "/rooms/GDN-K22/preview/bia-2", "wrong", ""); w.Code != http.StatusUnauthorized {
		t.Errorf("get with the wrong secret: %d", w.Code)
	}

	// Bia stops streaming: the next look at LiveKit drops her still.
	lk.people["GDN-K22"][0].Tracks = nil
	if previewOf(t, h, "GDN-K22", "bia-2") != "" {
		t.Error("still kept after the stream stopped")
	}
	if w := request(h, "GET", "/rooms/GDN-K22/preview/bia-2", "inv", ""); w.Code != http.StatusNotFound {
		t.Errorf("get after stopping: %d", w.Code)
	}
}

func TestPreviewExpires(t *testing.T) {
	p := &previews{m: map[stillKey]still{}}
	now := time.Now()
	p.put("GDN-K22", "bia-2", jpegSized(t, 320, 180, 10), now.Add(-PreviewTTL+time.Second))
	p.put("GDN-K22", "leo-3", jpegSized(t, 320, 180, 10), now.Add(-PreviewTTL-time.Second))
	if _, ok := p.get("GDN-K22", "bia-2", now); !ok {
		t.Error("a fresh still expired")
	}
	if _, ok := p.get("GDN-K22", "leo-3", now); ok {
		t.Error("a still without updates for 3 min is still served")
	}
	at := p.keep("GDN-K22", map[string]bool{"bia-2": true, "leo-3": true}, now)
	if _, ok := at["leo-3"]; ok || len(at) != 1 {
		t.Errorf("listed %v", at)
	}
	// A room that ended takes its stills along.
	p.drop(map[string]bool{}, now)
	if _, ok := p.get("GDN-K22", "bia-2", now); ok {
		t.Error("still of an ended room kept")
	}
}
