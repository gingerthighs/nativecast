# Built from the repository root, because the page shares code with the app:
#   docker build -f web/Dockerfile -t nativecast-web .
# The files are the same for every kind of processor, so they are built only once.
FROM --platform=$BUILDPLATFORM rust:1-alpine AS build
RUN apk add --no-cache bash clang musl-dev npm && rustup target add wasm32-unknown-unknown
WORKDIR /src
COPY web/client/Cargo.toml web/client/
RUN cargo install --locked wasm-bindgen-cli --version "$(sed -n 's/^wasm-bindgen = "=\(.*\)"/\1/p' web/client/Cargo.toml)"
COPY web/package.json web/package-lock.json web/
RUN cd web && npm ci --ignore-scripts --no-audit --no-fund
COPY src/proto.rs src/short.rs src/sync.rs src/
COPY web web
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/web/client/target web/build.sh

FROM caddy:2-alpine
COPY web/Caddyfile /etc/caddy/Caddyfile
COPY web/server /usr/local/bin/
COPY --from=build /src/web/dist /srv
ENTRYPOINT ["start.sh"]
# The same as in the image below, a new entry point clears it.
CMD ["caddy", "run", "--config", "/etc/caddy/Caddyfile", "--adapter", "caddyfile"]
