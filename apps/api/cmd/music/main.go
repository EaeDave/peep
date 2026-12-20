// Command music is the Peep Music service: a separate deploy from the room-api, so
// deploying the API never stops the songs.
package main

import (
	"context"
	"log/slog"
	"net/http"
	"os"
	"os/signal"
	"strconv"
	"strings"
	"syscall"
	"time"

	lksdk "github.com/livekit/server-sdk-go/v2"

	"peep/api/internal/music"
)

func mustEnv(k string) string {
	v := os.Getenv(k)
	if v == "" {
		slog.Error("missing env", "var", k)
		os.Exit(1)
	}
	return v
}

func main() {
	slog.SetDefault(slog.New(slog.NewJSONHandler(os.Stdout, nil)))

	gb := 10.0
	if v := os.Getenv("MUSIC_CACHE_GB"); v != "" {
		var err error
		// The negated range also refuses NaN and Inf.
		if gb, err = strconv.ParseFloat(v, 64); err != nil || !(gb > 0 && gb <= 1<<20) {
			slog.Error("MUSIC_CACHE_GB must be a number above 0 and at most 1048576", "value", v)
			os.Exit(1)
		}
	}
	dataDir := os.Getenv("DATA_DIR")
	if dataDir == "" {
		dataDir = "data"
	}
	port := os.Getenv("PORT")
	if port == "" {
		port = "8090"
	}
	lkURL, key, secret := mustEnv("LIVEKIT_URL"), mustEnv("LIVEKIT_API_KEY"), mustEnv("LIVEKIT_API_SECRET")
	svc, err := music.New(music.Config{
		DataDir:      dataDir,
		InviteSecret: mustEnv("INVITE_SECRET"),
		CacheBytes:   int64(gb * (1 << 30)),
		RoomAPIURL:   strings.TrimSuffix(mustEnv("ROOM_API_URL"), "/"),
		MusicSecret:  mustEnv("MUSIC_SECRET"),
		LiveKit:      lksdk.NewRoomServiceClient(lkURL, key, secret),
		Connect:      music.LiveKitConnect(lkURL, key, secret),
	})
	if err != nil {
		slog.Error("music data dir", "err", err)
		os.Exit(1)
	}

	sig, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()
	run, endRun := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		svc.Run(run)
		close(done)
	}()

	hs := &http.Server{Addr: ":" + port, Handler: svc.Handler(), ReadHeaderTimeout: 10 * time.Second}
	served := make(chan error, 1)
	go func() { served <- hs.ListenAndServe() }()
	slog.Info("listening", "port", port, "cacheGB", gb)
	code := 0
	select {
	case <-sig.Done():
		// Requests first: none may change a room after the final save.
		sctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		hs.Shutdown(sctx)
		cancel()
	case err := <-served:
		slog.Error("server", "err", err)
		code = 1
	}
	endRun()
	<-done // the state is saved and the bots are out
	os.Exit(code)
}
