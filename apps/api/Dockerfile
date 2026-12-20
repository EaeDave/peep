FROM --platform=$BUILDPLATFORM golang:1.27-alpine AS build
ARG TARGETOS TARGETARCH
# CMD picks the binary: server (room-api, default) or music (Peep Music, infra/music).
ARG CMD=server
WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY . .
RUN CGO_ENABLED=0 GOOS=$TARGETOS GOARCH=$TARGETARCH go build -trimpath -ldflags="-s -w" -o /out/app ./cmd/$CMD && mkdir /out/data

FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=build /out/app /app
# DATA_DIR: a new named volume inherits this owner, so nonroot can write to it.
COPY --from=build --chown=nonroot:nonroot /out/data /data
USER nonroot:nonroot
EXPOSE 8080
ENTRYPOINT ["/app"]
