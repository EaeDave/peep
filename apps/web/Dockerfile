FROM --platform=$BUILDPLATFORM oven/bun:1 AS build
WORKDIR /src
COPY package.json bun.lock ./
RUN bun install --frozen-lockfile
COPY . .
# Public, non-secret: the API base URL baked into the static build.
ARG PEEP_API_URL
ENV PEEP_API_URL=$PEEP_API_URL
RUN bun run build

FROM caddy:2-alpine
COPY Caddyfile /etc/caddy/Caddyfile
COPY --from=build /src/build /srv
USER nobody
EXPOSE 8080
