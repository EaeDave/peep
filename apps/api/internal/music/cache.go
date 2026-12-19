package music

import (
	"encoding/json"
	"errors"
	"log/slog"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"
)

// audio is one song's Opus packets: complete (read from the cache) or still
// arriving (an upload in progress, played while it comes).
type audio struct {
	mu   sync.Mutex
	p    *parser
	done bool
	err  error
	by   string // identity uploading it
}

func (a *audio) feed(b []byte) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.p.feed(b)
}

// frame returns packet i; end means there will never be one (song over or upload refused).
func (a *audio) frame(i int) (f frame, ok, end bool) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if i < len(a.p.frames) {
		return a.p.frames[i], true, false
	}
	return frame{}, false, a.done || a.err != nil
}

// index is the first packet at or after ms.
func (a *audio) index(ms int64) int {
	a.mu.Lock()
	defer a.mu.Unlock()
	return sort.Search(len(a.p.frames), func(i int) bool { return a.p.frames[i].at >= ms })
}

var errReplaced = errors.New("replaced by the uploader's retry")

// cancel ends an unfinished upload so its uploader's retry can take its place.
func (a *audio) cancel(identity string) bool {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.by != identity || a.done || a.err != nil {
		return false
	}
	a.err = errReplaced
	return true
}

func (a *audio) failure() error {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.err
}

func (a *audio) count() int {
	a.mu.Lock()
	defer a.mu.Unlock()
	return len(a.p.frames)
}

func (a *audio) received() int64 {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.p.received()
}

func (a *audio) complete() bool {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.done
}

// Meta is what the cache keeps about a song besides its file.
type Meta struct {
	Title      string    `json:"title"`
	Channel    string    `json:"channel"`
	DurationMs int64     `json:"durationMs"`
	Thumbnail  string    `json:"thumbnail"`
	Uploader   string    `json:"uploader"` // name of who sent the file
	Size       int64     `json:"size"`
	Played     time.Time `json:"played"`
}

// cache keeps the WebM files as they were uploaded, keyed by YouTube video id, under
// a size cap: the song played longest ago goes first. Not safe for concurrent use
// (the Service's lock guards it). index.json is written by the sweep when dirty.
type cache struct {
	dir     string
	max     int64
	size    int64
	entries map[string]*Meta
	dirty   bool
}

func openCache(dir string, max int64) (*cache, error) {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, err
	}
	c := &cache{dir: dir, max: max, entries: map[string]*Meta{}}
	if b, err := os.ReadFile(c.index()); err == nil {
		if err := json.Unmarshal(b, &c.entries); err != nil {
			// The files can't be told apart without it: they go, as orphans.
			slog.Error("music: cache index unreadable, emptying the cache", "err", err)
			c.entries = map[string]*Meta{}
		}
	}
	for id, m := range c.entries {
		if st, err := os.Stat(c.path(id)); err != nil || !validID(id) {
			delete(c.entries, id)
		} else {
			m.Size = st.Size()
			c.size += m.Size
		}
	}
	// Files outside the index: an upload cut by a restart, or an eviction not saved.
	names, _ := os.ReadDir(dir)
	for _, n := range names {
		id, ok := strings.CutSuffix(n.Name(), ".webm")
		if n.Name() != "index.json" && (!ok || c.entries[id] == nil) {
			os.Remove(filepath.Join(dir, n.Name()))
		}
	}
	c.evict("")
	return c, c.save()
}

func (c *cache) index() string         { return filepath.Join(c.dir, "index.json") }
func (c *cache) path(id string) string { return filepath.Join(c.dir, id+".webm") }
func (c *cache) has(id string) bool    { return c.entries[id] != nil }

// put adds a file already written at path(id).
func (c *cache) put(id string, m Meta, now time.Time) {
	if old := c.entries[id]; old != nil {
		c.size -= old.Size
	}
	m.Played = now
	c.entries[id] = &m
	c.size += m.Size
	c.dirty = true
	c.evict(id)
}

func (c *cache) touch(id string, now time.Time) {
	if m := c.entries[id]; m != nil {
		m.Played = now
		c.dirty = true
	}
}

func (c *cache) remove(id string) {
	if m := c.entries[id]; m != nil {
		if err := os.Remove(c.path(id)); err != nil && !os.IsNotExist(err) {
			slog.Error("music: cache remove", "video", id, "err", err) // the next start deletes it as an orphan
		}
		c.size -= m.Size
		delete(c.entries, id)
		c.dirty = true
	}
}

// evict drops the least recently played songs until the cache fits; keep goes last
// (only when it alone is bigger than the cap).
func (c *cache) evict(keep string) {
	for c.size > c.max {
		old := ""
		for id, m := range c.entries {
			if id != keep && (old == "" || m.Played.Before(c.entries[old].Played)) {
				old = id
			}
		}
		if old == "" {
			old = keep
		}
		if !c.has(old) {
			return
		}
		c.remove(old)
	}
}

func (c *cache) save() error {
	b, _ := json.Marshal(c.entries)
	return writeFile(c.index(), b)
}

// writeFile replaces path atomically, synced first, so neither a crash nor a power
// loss leaves half a file.
func writeFile(path string, b []byte) error {
	tmp := path + ".tmp"
	f, err := os.OpenFile(tmp, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, 0o600)
	if err != nil {
		return err
	}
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
	return os.Rename(tmp, path)
}
