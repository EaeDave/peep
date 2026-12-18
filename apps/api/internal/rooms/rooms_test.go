package rooms

import (
	"errors"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
	"time"
)

func TestNormalize(t *testing.T) {
	cases := map[string]string{
		"KJ7-29F":  "KJ7-29F",
		"kj729f":   "KJ7-29F",
		" kj7 29f": "KJ7-29F",
		"KJ7-29":   "", // short
		"KJ7-29FF": "", // long
		"KJ0-29F":  "", // ambiguous 0
		"KJ1-29F":  "", // ambiguous 1
		"KJI-29F":  "", // ambiguous I
		"KJ7_29F":  "", // junk
	}
	for in, want := range cases {
		got, ok := Normalize(in)
		if ok != (want != "") || got != want {
			t.Errorf("Normalize(%q) = %q,%v want %q", in, got, ok, want)
		}
	}
}

func newStore(t *testing.T, dir string) *Store {
	t.Helper()
	s, err := NewStore(dir)
	if err != nil {
		t.Fatal(err)
	}
	return s
}

func TestCreateFormatAndRoundTrip(t *testing.T) {
	re := regexp.MustCompile(`^[` + Alphabet + `]{3}-[` + Alphabet + `]{3}$`)
	s := newStore(t, t.TempDir())
	now := time.Now()
	for range 1000 {
		c, exp := s.Create(now)
		if !re.MatchString(c) {
			t.Fatalf("bad code %q", c)
		}
		if n, _ := Normalize(c); n != c {
			t.Fatalf("code %q not stable under Normalize", c)
		}
		if !exp.Equal(now.Add(MaxAge)) {
			t.Fatalf("expiry %v", exp)
		}
	}
	if len(s.m) != 1000 {
		t.Fatalf("collisions not avoided: %d", len(s.m))
	}
}

// Fixed rooms are named, persisted in creation order and immune to expiry.
func TestFixedRooms(t *testing.T) {
	dir := t.TempDir()
	s := newStore(t, dir)
	t0 := time.Now()
	geral, err := s.AddFixed("  Geral ", t0)
	if err != nil || geral.Name != "Geral" {
		t.Fatalf("add: %+v %v", geral, err)
	}
	if n, ok := Normalize(geral.Code); !ok || n != geral.Code {
		t.Fatalf("bad code %q", geral.Code)
	}
	jogos, err := s.AddFixed("Jogos", t0)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := s.AddFixed("gERAL", t0); !errors.Is(err, ErrNameTaken) {
		t.Errorf("duplicate ignoring case: %v", err)
	}
	for _, bad := range []string{"", "   ", strings.Repeat("ã", 33), "a\nb"} {
		if _, err := s.AddFixed(bad, t0); !errors.Is(err, ErrBadName) {
			t.Errorf("name %q: %v", bad, err)
		}
	}
	if _, err := s.AddFixed(strings.Repeat("ã", 32), t0); err != nil {
		t.Errorf("32 characters rejected: %v", err)
	}

	// Never joined, long past every limit: still there.
	late := t0.Add(MaxAge + time.Hour)
	if removed := s.Sweep(late, nil); len(removed) != 0 {
		t.Fatalf("sweep removed fixed rooms: %v", removed)
	}
	if !s.Exists(geral.Code, late) {
		t.Fatal("fixed room does not exist")
	}
	s.Delete(geral.Code) // admin close / room_finished must not remove it
	if !s.Exists(geral.Code, late) {
		t.Fatal("Delete removed a fixed room")
	}

	// A new process loading the same dir sees the same rooms, same order.
	s = newStore(t, dir)
	if got := s.Fixed(); len(got) != 3 || got[0].Code != geral.Code || got[0].Name != "Geral" || got[1].Code != jogos.Code {
		t.Fatalf("reloaded: %+v", got)
	}
	// Rename: same rules as a new name, and the room keeps its code and place.
	if f, ok, err := s.RenameFixed(geral.Code, " gERAL 2 "); !ok || err != nil || f.Name != "gERAL 2" || f.Code != geral.Code {
		t.Fatalf("rename: %+v %v %v", f, ok, err)
	}
	if _, ok, err := s.RenameFixed(geral.Code, "geral 2"); !ok || err != nil {
		t.Errorf("rename to own name in another case: %v %v", ok, err)
	}
	if _, _, err := s.RenameFixed(geral.Code, "jogos"); !errors.Is(err, ErrNameTaken) {
		t.Errorf("rename to a taken name: %v", err)
	}
	if _, _, err := s.RenameFixed(geral.Code, " "); !errors.Is(err, ErrBadName) {
		t.Errorf("rename to a blank name: %v", err)
	}
	if _, ok, err := s.RenameFixed("ZZZ-ZZZ", "Outra"); ok || err != nil {
		t.Errorf("rename of an unknown room: %v %v", ok, err)
	}
	if got := newStore(t, dir).Fixed(); len(got) != 3 || got[0].Code != geral.Code || got[0].Name != "geral 2" {
		t.Fatalf("rename not persisted: %+v", got)
	}
	if ok, err := s.RemoveFixed(geral.Code); !ok || err != nil {
		t.Fatalf("remove: %v %v", ok, err)
	}
	if ok, _ := s.RemoveFixed(geral.Code); ok {
		t.Error("removed twice")
	}
	if s.Exists(geral.Code, late) {
		t.Error("removed room still exists")
	}
	if got := newStore(t, dir).Fixed(); len(got) != 2 || got[0].Code != jogos.Code {
		t.Fatalf("removal not persisted: %+v", got)
	}
	if left, _ := filepath.Glob(filepath.Join(dir, "*")); len(left) != 1 {
		t.Errorf("temp files left behind: %v", left)
	}
}

func TestSweep(t *testing.T) {
	s := newStore(t, t.TempDir())
	t0 := time.Now()
	live, _ := s.Create(t0)
	idle, _ := s.Create(t0)

	// within grace: both kept
	if removed := s.Sweep(t0.Add(EmptyGrace-time.Second), nil); len(removed) != 0 {
		t.Fatalf("removed %v within grace", removed)
	}
	// past grace: only the room LiveKit reports as live survives
	if removed := s.Sweep(t0.Add(EmptyGrace+time.Second), map[string]bool{live: true}); len(removed) != 1 || removed[0] != idle {
		t.Fatalf("removed %v, want idle code %s", removed, idle)
	}
	if s.Exists(idle, t0) || !s.Exists(live, t0) {
		t.Fatal("wrong code swept")
	}
	// hard 12h cap even if still live
	if removed := s.Sweep(t0.Add(MaxAge+time.Second), map[string]bool{live: true}); len(removed) != 1 || removed[0] != live {
		t.Fatalf("max age not enforced")
	}
}

// SetPrivate registers an unknown code and, for the same LiveKit room, never
// lowers the link generation; a new room under the same code starts over.
func TestSetPrivate(t *testing.T) {
	s := newStore(t, t.TempDir())
	now := time.Now()
	if got := s.SetPrivate("PRV-ROM", 100, 2, now); got != 2 {
		t.Fatalf("register: gen %d", got)
	}
	if created, gen, ok := s.PrivateState("PRV-ROM"); !ok || created != 100 || gen != 2 || !s.Exists("PRV-ROM", now) {
		t.Fatalf("not registered as private: %d %d %v", created, gen, ok)
	}
	if got := s.SetPrivate("PRV-ROM", 100, 1, now); got != 2 {
		t.Errorf("stale generation lowered it to %d", got)
	}
	if got := s.SetPrivate("PRV-ROM", 100, 3, now); got != 3 {
		t.Errorf("newer generation: %d", got)
	}
	if got := s.SetPrivate("PRV-ROM", 200, 0, now); got != 0 {
		t.Errorf("new room with the same code kept gen %d", got)
	}
}
