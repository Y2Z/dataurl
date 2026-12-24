FROM rust:alpine AS builder

RUN apk add --no-cache musl-dev

WORKDIR /usr/src/dataurl
COPY . .

RUN cargo build --release --locked

FROM alpine

COPY --from=builder /usr/src/dataurl/target/release/dataurl /usr/bin/dataurl

WORKDIR /tmp

ENTRYPOINT ["/usr/bin/dataurl"]
