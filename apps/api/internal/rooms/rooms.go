// Package rooms generates short room codes and keeps them in memory with a TTL.
// Fixed rooms are the exception: named, persisted to a JSON file, never expired.
package rooms

import (
	"crypto/rand"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"math/big"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"time"
	"unicode"
	"unicode/utf8"
)

const (
	Alphabet = "ABCDEFGHJKMNPQRSTUVWXYZ23456789"
	MaxAge   = 12 * time.Hour
	// EmptyGrace mirrors LiveKit's room.empty_timeout: a code whose room is not
	// live in LiveKit for this long is dropped (also covers codes never joined).
	EmptyGrace = 5 * time.Minute

	fixedFile = "fixed-rooms.json"
)

var (
	ErrBadName   = errors.New("room name must be 1-32 characters without control characters")
	ErrNameTaken = errors.New("room name already in use")
)

// Normalize uppercases, strips spaces/hyphens and returns "XXX-XXX", or false.
func Normalize(in string) (string, bool) {
	var b strings.Builder
	for _, r := range strings.ToUpper(in) {
		switch {
		case r == '-' || r == ' ':
			continue
		case strings.ContainsRune(Alphabet, r):
			b.WriteRune(r)
		default:
			return "", false
		}
	}
	s := b.String()
	if len(s) != 6 {
		return "", false
	}
	return s[:3] + "-" + s[3:], true
}

func newCode() string {
	b := make([]byte, 6)
	n := big.NewInt(int64(len(Alphabet)))
	for i := range b {
		v, err := rand.Int(rand.Reader, n)
		if err != nil {
			panic(err) // crypto/rand never fails on supported platforms
		}
		b[i] = Alphabet[v.Int64()]
	}
	return string(b[:3]) + "-" + string(b[3:])
}

type entry struct {
	createdAt, lastSeen time.Time
	private             bool
	// A private room's LiveKit creation time and link generation: guest bearers must match both.
	lkCreated int64
	gen       int
}

// Fixed is a named room that always exists: it never expires and Sweep skips it.
type Fixed struct {
	Code      string    `json:"code"`
	Name      string    `json:"name"`
	CreatedAt time.Time `json:"createdAt"`
}

// Store maps code → timestamps, plus the fixed rooms. Safe for concurrent use.
type Store struct {
	mu    sync.Mutex
	m     map[string]entry
	dir   string
	fixed []Fixed // creation order; never in m
}

// NewStore loads the fixed rooms saved in dir (a missing file means none).
func NewStore(dir string) (*Store, error) {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, err
	}
	s := &Store{m: map[string]entry{}, dir: dir}
	b, err := os.ReadFile(filepath.Join(dir, fixedFile))
	if errors.Is(err, fs.ErrNotExist) {
		return s, nil
	}
	if err != nil {
		return nil, err
	}
	if err := json.Unmarshal(b, &s.fixed); err != nil {
		return nil, fmt.Errorf("%s: %w", fixedFile, err)
	}
	return s, nil
}

// newCode returns a code no temporary or fixed room uses. Caller holds mu.
func (s *Store) newCode() string {
	for {
		c := newCode()
		if _, taken := s.m[c]; !taken && s.fixedIndex(c) < 0 {
			return c
		}
	}
}

func (s *Store) fixedIndex(code string) int {
	return slices.IndexFunc(s.fixed, func(f Fixed) bool { return f.Code == code })
}

// IsFixed reports whether code is a fixed room.
func (s *Store) IsFixed(code string) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.fixedIndex(code) >= 0
}

// saveFixed replaces the file atomically (temp file + rename). Caller holds mu.
func (s *Store) saveFixed(list []Fixed) error {
	b, err := json.MarshalIndent(list, "", "  ")
	if err != nil {
		return err
	}
	f, err := os.CreateTemp(s.dir, fixedFile+".*")
	if err != nil {
		return err
	}
	defer os.Remove(f.Name()) // already renamed away on success
	_, err = f.Write(b)
	if err == nil {
		err = f.Sync()
	}
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	if err != nil {
		return err
	}
	return os.Rename(f.Name(), filepath.Join(s.dir, fixedFile))
}

// fixedName trims name and checks the rules: 1-32 characters, no control ones.
func fixedName(name string) (string, error) {
	name = strings.TrimSpace(name)
	n := utf8.RuneCountInString(name)
	if n < 1 || n > 32 || !utf8.ValidString(name) || strings.IndexFunc(name, unicode.IsControl) >= 0 {
		return "", ErrBadName
	}
	return name, nil
}

// AddFixed creates and persists a fixed room. The name is trimmed and must be
// 1-32 characters, unique ignoring case.
func (s *Store) AddFixed(name string, now time.Time) (Fixed, error) {
	name, err := fixedName(name)
	if err != nil {
		return Fixed{}, err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	for _, f := range s.fixed {
		if strings.EqualFold(f.Name, name) {
			return Fixed{}, ErrNameTaken
		}
	}
	f := Fixed{Code: s.newCode(), Name: name, CreatedAt: now.UTC().Truncate(time.Second)}
	next := append(s.fixed, f)
	if err := s.saveFixed(next); err != nil {
		return Fixed{}, err
	}
	s.fixed = next
	return f, nil
}

// RenameFixed changes and persists a fixed room's name under AddFixed's rules;
// false when code is not one. The room may keep its own name in another case.
func (s *Store) RenameFixed(code, name string) (Fixed, bool, error) {
	name, err := fixedName(name)
	if err != nil {
		return Fixed{}, false, err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	i := s.fixedIndex(code)
	if i < 0 {
		return Fixed{}, false, nil
	}
	for j, f := range s.fixed {
		if j != i && strings.EqualFold(f.Name, name) {
			return Fixed{}, false, ErrNameTaken
		}
	}
	next := slices.Clone(s.fixed)
	next[i].Name = name
	if err := s.saveFixed(next); err != nil {
		return Fixed{}, false, err
	}
	s.fixed = next
	return next[i], true, nil
}

// RemoveFixed deletes a fixed room for good; false when code is not one.
func (s *Store) RemoveFixed(code string) (bool, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	i := s.fixedIndex(code)
	if i < 0 {
		return false, nil
	}
	next := slices.Delete(slices.Clone(s.fixed), i, i+1)
	if err := s.saveFixed(next); err != nil {
		return false, err
	}
	s.fixed = next
	return true, nil
}

// Fixed returns the fixed rooms in creation order.
func (s *Store) Fixed() []Fixed {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.fixed)
}

// Create registers a fresh unique code and returns it with its expiry.
func (s *Store) Create(now time.Time) (string, time.Time) {
	s.mu.Lock()
	defer s.mu.Unlock()
	c := s.newCode()
	s.m[c] = entry{createdAt: now, lastSeen: now}
	return c, now.Add(MaxAge)
}

// Exists reports whether code is registered (fixed rooms always are) and
// touches lastSeen.
func (s *Store) Exists(code string, now time.Time) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	e, ok := s.m[code]
	if ok {
		e.lastSeen = now
		s.m[code] = e
	}
	return ok || s.fixedIndex(code) >= 0
}

// CreatedAt returns when code was created, if it is registered.
func (s *Store) CreatedAt(code string) (time.Time, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	e, ok := s.m[code]
	return e.createdAt, ok
}

// Delete invalidates code immediately (admin closed the room). Fixed rooms stay.
func (s *Store) Delete(code string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	delete(s.m, code)
}

// SetPrivate registers code (if unknown, like Adopt) as a private room (never
// announced) and records which LiveKit room and link generation its guests
// belong to. For the same LiveKit room the generation only goes up: a stale
// read racing a link change cannot bring revoked bearers back. Returns the
// generation now recorded.
func (s *Store) SetPrivate(code string, lkCreated int64, gen int, now time.Time) int {
	s.mu.Lock()
	defer s.mu.Unlock()
	e, ok := s.m[code]
	if !ok {
		e = entry{createdAt: time.Unix(lkCreated, 0), lastSeen: now}
	}
	if !e.private || e.lkCreated != lkCreated || gen > e.gen {
		e.gen = gen
	}
	e.private, e.lkCreated = true, lkCreated
	s.m[code] = e
	return e.gen
}

// PrivateState returns what SetPrivate recorded; false when code is not a private room.
func (s *Store) PrivateState(code string) (lkCreated int64, gen int, ok bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	e := s.m[code]
	return e.lkCreated, e.gen, e.private
}

// IsPrivate reports whether code is a registered private room.
func (s *Store) IsPrivate(code string) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.m[code].private
}

// Private returns the registered private codes.
func (s *Store) Private() map[string]bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	out := map[string]bool{}
	for c, e := range s.m {
		if e.private {
			out[c] = true
		}
	}
	return out
}

// Adopt registers a code that is live in LiveKit but unknown here (lost on an
// API restart). createdAt comes from LiveKit, so MaxAge still applies.
func (s *Store) Adopt(code string, createdAt, now time.Time) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if _, ok := s.m[code]; !ok {
		s.m[code] = entry{createdAt: createdAt, lastSeen: now}
	}
}

// Sweep drops codes older than MaxAge or absent from live for longer than
// EmptyGrace. live holds room names currently present in LiveKit.
func (s *Store) Sweep(now time.Time, live map[string]bool) (removed []string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	for c, e := range s.m {
		if live[c] {
			e.lastSeen = now
			s.m[c] = e
		}
		if now.Sub(e.createdAt) > MaxAge || now.Sub(e.lastSeen) > EmptyGrace {
			delete(s.m, c)
			removed = append(removed, c)
		}
	}
	return removed
}
