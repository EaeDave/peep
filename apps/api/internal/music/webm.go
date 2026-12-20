package music

import (
	"bytes"
	"encoding/binary"
	"errors"
	"math/bits"
	"time"
)

// EBML element IDs (marker bits included, as written in the file).
const (
	idEBML          = 0x1A45DFA3
	idDocType       = 0x4282
	idSegment       = 0x18538067
	idInfo          = 0x1549A966
	idTimecodeScale = 0x2AD7B1
	idTracks        = 0x1654AE6B
	idTrackEntry    = 0xAE
	idTrackNumber   = 0xD7
	idCodecID       = 0x86
	idCodecPrivate  = 0x63A2
	idCluster       = 0x1F43B675
	idTimecode      = 0xE7
	idSimpleBlock   = 0xA3
	idBlockGroup    = 0xA0
	idBlock         = 0xA1
)

var errNotOpus = errors.New("not a WebM with Opus audio")

// maxFrames is the most packets a song within the limits can have (2.5 ms each).
const maxFrames = (maxDuration + tolerance) * 2 / 5

// frame is one Opus packet, sent as is.
type frame struct {
	at   int64 // ms from the start
	dur  time.Duration
	data []byte
}

// parser reads a WebM as it arrives and keeps its Opus packets. Only Segment and
// Cluster are entered without waiting for their end (their size may be unknown, and
// playback starts while the upload goes on); every other element is read whole.
type parser struct {
	buf     []byte
	pos     int
	webm    bool   // EBML header with DocType webm seen
	track   uint64 // the Opus track; 0 until Tracks is read
	scale   int64  // ns per timecode unit
	cluster int64
	frames  []frame
	end     time.Duration // where the packets so far end on the timeline
}

// newParser expects about size bytes; the buffer grows past 1 MB only as data arrives.
func newParser(size int) *parser {
	return &parser{buf: make([]byte, 0, min(size, 1<<20)), scale: 1_000_000}
}

// feed appends b and parses every element that is now complete.
func (p *parser) feed(b []byte) error {
	p.buf = append(p.buf, b...)
	for {
		id, size, n, unknown := header(p.buf[p.pos:])
		if n == 0 {
			return nil
		}
		if n < 0 || (!p.webm && id != idEBML) {
			return errNotOpus
		}
		if id == idSegment || id == idCluster {
			p.pos += n
			continue
		}
		if unknown || size > uint64(len(p.buf))+maxFile {
			return errNotOpus
		}
		end := p.pos + n + int(size)
		if end > len(p.buf) {
			return nil
		}
		if err := p.element(id, p.buf[p.pos+n:end]); err != nil {
			return err
		}
		p.pos = end
	}
}

func (p *parser) element(id uint64, body []byte) error {
	switch id {
	case idEBML:
		return each(body, func(id uint64, v []byte) error {
			if id == idDocType {
				p.webm = string(bytes.TrimRight(v, "\x00")) == "webm"
			}
			return nil
		})
	case idInfo:
		return each(body, func(id uint64, v []byte) error {
			if id == idTimecodeScale {
				if p.scale = int64(uintBE(v)); p.scale <= 0 || p.scale > 1_000_000_000 {
					return errNotOpus
				}
			}
			return nil
		})
	case idTracks:
		err := each(body, func(id uint64, v []byte) error {
			if id != idTrackEntry || p.track != 0 {
				return nil
			}
			var num uint64
			var codec, priv []byte
			err := each(v, func(id uint64, v []byte) error {
				switch id {
				case idTrackNumber:
					num = uintBE(v)
				case idCodecID:
					codec = v
				case idCodecPrivate:
					priv = v
				}
				return nil
			})
			if err == nil && string(codec) == "A_OPUS" && bytes.HasPrefix(priv, []byte("OpusHead")) {
				p.track = num
			}
			return err
		})
		if err == nil && p.track == 0 {
			err = errNotOpus
		}
		return err
	case idTimecode:
		p.cluster = int64(uintBE(body))
	case idSimpleBlock:
		return p.block(body)
	case idBlockGroup:
		return each(body, func(id uint64, v []byte) error {
			if id == idBlock {
				return p.block(v)
			}
			return nil
		})
	}
	return nil
}

func (p *parser) block(b []byte) error {
	if p.track == 0 {
		return errNotOpus
	}
	num, n := vint(b, false)
	if n <= 0 || len(b) < n+4 {
		return errNotOpus
	}
	if num != p.track {
		return nil
	}
	// shortcut: laced blocks are refused (YouTube's WebM has one packet per block); parse lacing if a source uses it.
	if b[n+2]&0x06 != 0 {
		return errNotOpus
	}
	data := b[n+3:]
	dur := opusDuration(data)
	// Bounded before scaling, so the product can't overflow: past the limits is refused anyway.
	tc := p.cluster + int64(int16(binary.BigEndian.Uint16(b[n:])))
	if dur == 0 || tc < 0 || tc > (maxDuration+tolerance)*1_000_000/p.scale || len(p.frames) >= maxFrames {
		return errNotOpus
	}
	at := tc * p.scale / 1_000_000
	// Each packet starts where the ones before end (2 ms of rounding allowed, not adding
	// up): a file can't pile packets on one instant and burst them out.
	start := time.Duration(at) * time.Millisecond
	if len(p.frames) > 0 && start < p.end-2*time.Millisecond {
		return errNotOpus
	}
	p.end = max(p.end, start) + dur
	p.frames = append(p.frames, frame{at: at, dur: dur, data: data})
	return nil
}

// received is how much audio has arrived, in ms.
func (p *parser) received() int64 {
	if len(p.frames) == 0 {
		return 0
	}
	f := p.frames[len(p.frames)-1]
	return f.at + f.dur.Milliseconds()
}

// opusDuration reads a packet's length from its TOC byte (RFC 6716 3.1); 0 if invalid.
func opusDuration(pkt []byte) time.Duration {
	if len(pkt) == 0 {
		return 0
	}
	c := pkt[0] >> 3
	var one time.Duration
	switch {
	case c < 12: // SILK
		one = [4]time.Duration{10, 20, 40, 60}[c&3] * time.Millisecond
	case c < 16: // hybrid
		one = [2]time.Duration{10, 20}[c&1] * time.Millisecond
	default: // CELT
		one = [4]time.Duration{2500, 5000, 10000, 20000}[c&3] * time.Microsecond
	}
	n := 1
	switch pkt[0] & 3 {
	case 1, 2:
		n = 2
	case 3:
		if len(pkt) < 2 {
			return 0
		}
		n = int(pkt[1] & 0x3f)
	}
	if d := one * time.Duration(n); d <= 120*time.Millisecond {
		return d
	}
	return 0
}

// each calls f for every child element of a master element's body.
func each(b []byte, f func(id uint64, body []byte) error) error {
	for len(b) > 0 {
		id, size, n, unknown := header(b)
		if n <= 0 || unknown || size > uint64(len(b)-n) {
			return errNotOpus
		}
		if err := f(id, b[n:n+int(size)]); err != nil {
			return err
		}
		b = b[n+int(size):]
	}
	return nil
}

// header reads an element's ID and size. n = 0: incomplete; n < 0: invalid.
func header(b []byte) (id, size uint64, n int, unknown bool) {
	id, a := vint(b, true)
	if a <= 0 {
		return 0, 0, a, false
	}
	size, c := vint(b[a:], false)
	if c <= 0 {
		return 0, 0, c, false
	}
	return id, size, a + c, size == 1<<(7*c)-1
}

// vint reads an EBML variable-length integer, keeping the length marker for IDs.
func vint(b []byte, id bool) (uint64, int) {
	if len(b) == 0 {
		return 0, 0
	}
	l := bits.LeadingZeros8(b[0]) + 1
	if l > 8 || (id && l > 4) {
		return 0, -1
	}
	if len(b) < l {
		return 0, 0
	}
	v := uint64(b[0])
	if !id {
		v &= 0xFF >> l
	}
	for _, c := range b[1:l] {
		v = v<<8 | uint64(c)
	}
	return v, l
}

func uintBE(b []byte) uint64 {
	var v uint64
	for _, c := range b {
		v = v<<8 | uint64(c)
	}
	return v
}
