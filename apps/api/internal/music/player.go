package music

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"log/slog"
	"net/http"
	"net/url"
	"time"

	"github.com/livekit/protocol/livekit"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/webrtc/v4"
	"github.com/pion/webrtc/v4/pkg/media"

	"peep/api/internal/token"
)

// Run sweeps every second and posts the chat lines until ctx ends; then it saves
// the state and takes the bots out, so the next process resumes where this stopped.
func (s *Service) Run(ctx context.Context) {
	go s.postNotices(ctx)
	t := time.NewTicker(time.Second)
	defer t.Stop()
	for {
		s.sweep(ctx, time.Now())
		select {
		case <-ctx.Done():
			s.mu.Lock()
			s.closed = true // bots still connecting close themselves
			s.mu.Unlock()
			s.sweep(context.Background(), time.Now())
			var bots []Bot
			s.mu.Lock()
			for _, rm := range s.rooms {
				if rm.bot != nil {
					bots = append(bots, rm.bot)
				}
			}
			s.mu.Unlock()
			for _, b := range bots {
				b.Close() // outside the lock: its disconnect callback takes it
			}
			return
		case <-t.C:
		}
	}
}

// ensureBot connects the room's bot unless it is there or on its way.
func (s *Service) ensureBot(rm *room) {
	if rm.bot != nil || rm.connecting || s.closed {
		return
	}
	rm.connecting = true
	go func() {
		var self Bot
		dropped := false // gone before this goroutine recorded the bot
		gone := func() {
			s.mu.Lock()
			defer s.mu.Unlock()
			if self == nil {
				dropped = true
				return
			}
			if rm.bot == self {
				rm.PosMs, rm.live = s.pos(rm, time.Now()), false
				rm.bot, rm.reconnecting = nil, true // sweep connects again while people are in the room
				rm.gen++
				s.wakeup(rm)
				slog.Warn("music: bot dropped by livekit", "code", rm.Code)
			}
		}
		reconnecting := func(on bool) {
			s.mu.Lock()
			defer s.mu.Unlock()
			if self != nil && rm.bot == self {
				rm.reconnecting = on
				s.changed(rm)
			}
		}
		b, err := s.cfg.Connect(rm.Code, gone, reconnecting)
		s.mu.Lock()
		defer s.mu.Unlock()
		rm.connecting = false
		if err != nil {
			slog.Warn("music: bot connect", "code", rm.Code, "err", err)
			return
		}
		if dropped || s.closed || s.rooms[rm.Code] != rm || !rm.active() {
			go b.Close() // dropped: the sweep connects again while people are in the room
			return
		}
		self = b
		rm.bot, rm.reconnecting = b, false
		// Channels of this bot alone: the previous bot's goroutines, still finishing, can't take its signals.
		rm.wake, rm.notify = make(chan struct{}, 1), make(chan struct{}, 1)
		rm.gen++
		go s.player(rm, b, rm.wake)
		go s.sender(rm, b, rm.notify)
		s.changed(rm)
		slog.Info("music: bot joined", "code", rm.Code)
	}()
}

// player sends the room's current song while b is the room's bot.
func (s *Service) player(rm *room, b Bot, wake chan struct{}) {
	for {
		s.mu.Lock()
		if rm.bot != b {
			s.mu.Unlock()
			return
		}
		gen, a, start := rm.gen, rm.audio, rm.PosMs
		play := rm.Current != nil && !rm.Paused && a != nil
		s.mu.Unlock()
		if !play {
			sleep(wake, time.Second)
			continue
		}
		s.stream(rm, b, wake, gen, a, start)
	}
}

func sleep(wake chan struct{}, d time.Duration) {
	t := time.NewTimer(d)
	defer t.Stop()
	select {
	case <-t.C:
	case <-wake:
	}
}

// stream sends a's packets from start (ms) at real-time pace, until the song ends or
// gen changes (pause, seek, skip, leave). A song still uploading waits for its packets.
func (s *Service) stream(rm *room, b Bot, wake chan struct{}, gen int, a *audio, start int64) {
	i := a.index(start)
	var t0 time.Time
	base := int64(-1) // the packet time t0 stands for; -1: not flowing
	for {
		f, ok, end := a.frame(i)
		if !ok {
			if end {
				s.ended(rm, gen)
				return
			}
			if base >= 0 {
				base = -1
				if !s.anchor(rm, gen, 0, false) {
					return
				}
			}
			sleep(wake, 20*time.Millisecond)
			if !s.current(rm, gen) {
				return
			}
			continue
		}
		if f.at < start {
			i++ // an upload arriving again from the start (its uploader's retry): wait for the position
			continue
		}
		if base < 0 {
			t0, base = time.Now(), f.at
			if !s.anchor(rm, gen, f.at, true) {
				return
			}
		}
		if d := time.Until(t0.Add(time.Duration(f.at-base) * time.Millisecond)); d > 0 {
			sleep(wake, d)
		}
		if !s.current(rm, gen) {
			return
		}
		if err := b.WriteSample(f.data, f.dur); err != nil {
			slog.Debug("music: write sample", "code", rm.Code, "err", err)
		}
		i++
	}
}

func (s *Service) current(rm *room, gen int) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return rm.gen == gen
}

// anchor records that packets started flowing at position ms (live) or stopped.
func (s *Service) anchor(rm *room, gen int, ms int64, live bool) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if rm.gen != gen {
		return false
	}
	now := time.Now()
	if live {
		rm.PosMs, rm.at = ms, now
	} else {
		rm.PosMs = s.pos(rm, now)
	}
	rm.live = live
	s.changed(rm)
	return true
}

func (s *Service) ended(rm *room, gen int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if rm.gen == gen {
		s.next(rm, time.Now())
	}
}

// sender publishes the state on every change and every 5 s while b is the room's bot.
func (s *Service) sender(rm *room, b Bot, notify chan struct{}) {
	t := time.NewTicker(5 * time.Second)
	defer t.Stop()
	for {
		select {
		case <-notify:
		case <-t.C:
		}
		s.mu.Lock()
		if rm.bot != b {
			s.mu.Unlock()
			return
		}
		data, _ := json.Marshal(s.state(rm, time.Now()))
		s.mu.Unlock()
		if err := b.SendState(data); err != nil {
			slog.Debug("music: send state", "code", rm.Code, "err", err)
		}
	}
}

var noticeClient = &http.Client{Timeout: 5 * time.Second}

// postNotices hands the chat lines to the room-api, in order.
func (s *Service) postNotices(ctx context.Context) {
	for {
		var n notice
		select {
		case <-ctx.Done():
			return
		case n = <-s.notices:
		}
		if s.cfg.RoomAPIURL == "" {
			continue
		}
		body, _ := json.Marshal(map[string]string{"text": n.text})
		req, err := http.NewRequestWithContext(ctx, http.MethodPost, s.cfg.RoomAPIURL+"/internal/rooms/"+url.PathEscape(n.code)+"/notice", bytes.NewReader(body))
		if err != nil {
			slog.Error("music: notice request", "err", err)
			continue
		}
		req.Header.Set("Authorization", "Bearer "+s.cfg.MusicSecret)
		req.Header.Set("Content-Type", "application/json")
		res, err := noticeClient.Do(req)
		if err != nil {
			slog.Warn("music: notice", "code", n.code, "err", err)
			continue
		}
		res.Body.Close()
		if res.StatusCode != http.StatusCreated {
			slog.Warn("music: notice", "code", n.code, "status", res.StatusCode)
		}
	}
}

// LiveKitConnect joins rooms through the LiveKit server at url (http or ws).
func LiveKitConnect(lkURL, apiKey, apiSecret string) Connect {
	return func(code string, gone func(), reconnecting func(bool)) (Bot, error) {
		jwt, err := token.IssueMusic(apiKey, apiSecret, code)
		if err != nil {
			return nil, err
		}
		cb := lksdk.NewRoomCallback()
		cb.OnDisconnected = gone
		cb.OnReconnecting = func() { reconnecting(true) }
		cb.OnReconnected = func() { reconnecting(false) }
		lkRoom, err := lksdk.ConnectToRoomWithToken(lkURL, jwt, cb, lksdk.WithAutoSubscribe(false))
		if err != nil {
			return nil, err
		}
		track, err := lksdk.NewLocalSampleTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2})
		if err == nil {
			_, err = lkRoom.LocalParticipant.PublishTrack(track, &lksdk.TrackPublicationOptions{Name: "music", Source: livekit.TrackSource_MICROPHONE, Stereo: true, DisableDTX: true})
		}
		if err != nil {
			lkRoom.Disconnect()
			return nil, fmt.Errorf("publish: %w", err)
		}
		return &lkBot{room: lkRoom, track: track}, nil
	}
}

type lkBot struct {
	room  *lksdk.Room
	track *lksdk.LocalTrack
}

func (b *lkBot) WriteSample(data []byte, d time.Duration) error {
	return b.track.WriteSample(media.Sample{Data: data, Duration: d}, nil)
}

func (b *lkBot) SendState(data []byte) error {
	return b.room.LocalParticipant.PublishDataPacket(lksdk.UserData(data), lksdk.WithDataPublishTopic(Topic), lksdk.WithDataPublishReliable(true))
}

func (b *lkBot) Close() { b.room.Disconnect() }
