package main

import (
	"context"
	"errors"
	"log/slog"
	"net/http"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	lksdk "github.com/livekit/server-sdk-go/v2"

	"peep/api/internal/chat"
	apihttp "peep/api/internal/http"
	"peep/api/internal/rooms"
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

	cfg := apihttp.Config{
		APIKey:            mustEnv("LIVEKIT_API_KEY"),
		APISecret:         mustEnv("LIVEKIT_API_SECRET"),
		InviteSecret:      mustEnv("INVITE_SECRET"),
		PublicWSURL:       mustEnv("PUBLIC_LIVEKIT_WS_URL"),
		ServerName:        os.Getenv("SERVER_NAME"),
		AdminUser:         os.Getenv("ADMIN_USER"),
		AdminPassword:     os.Getenv("ADMIN_PASSWORD"),
		DiscordWebhookURL: os.Getenv("DISCORD_WEBHOOK_URL"),
		MusicURL:          os.Getenv("MUSIC_URL"),
		MusicSecret:       os.Getenv("MUSIC_SECRET"),
	}
	if (cfg.MusicURL == "") != (cfg.MusicSecret == "") {
		slog.Warn("MUSIC_URL and MUSIC_SECRET go together: set both for the Peep Music, or neither")
	}
	for _, o := range strings.Split(os.Getenv("CORS_ORIGINS"), ",") {
		if o = strings.TrimSpace(o); o != "" {
			cfg.AllowedOrigins = append(cfg.AllowedOrigins, o)
		}
	}
	port := os.Getenv("PORT")
	if port == "" {
		port = "8080"
	}

	lk := lksdk.NewRoomServiceClient(mustEnv("LIVEKIT_URL"), cfg.APIKey, cfg.APISecret)
	// shortcut: chat lives in memory + local disk, lost on an API restart; persist it if restarts mid-room matter.
	chats, err := chat.New(filepath.Join(os.TempDir(), "peep-chat"))
	if err != nil {
		slog.Error("chat dir", "err", err)
		os.Exit(1)
	}
	dataDir := os.Getenv("DATA_DIR")
	if dataDir == "" {
		dataDir = "data"
	}
	store, err := rooms.NewStore(dataDir)
	if err != nil {
		slog.Error("data dir", "err", err)
		os.Exit(1)
	}
	srv := apihttp.New(cfg, store, lk, chats)

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()
	go srv.SweepLoop(ctx, 60*time.Second)

	hs := &http.Server{Addr: ":" + port, Handler: srv.Handler(), ReadHeaderTimeout: 10 * time.Second}
	go func() {
		<-ctx.Done()
		sctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		hs.Shutdown(sctx)
	}()
	slog.Info("listening", "port", port, "origins", cfg.AllowedOrigins, "admin", cfg.AdminUser != "" && cfg.AdminPassword != "")
	if err := hs.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
		slog.Error("server", "err", err)
		os.Exit(1)
	}
}
