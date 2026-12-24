#!/bin/sh

DOCKER=docker
PROG_NAME=dataurl

if command -v podman >/dev/null 2>&1; then
    DOCKER=podman
fi

exec "$DOCKER" run --rm -i "y2z/$PROG_NAME" "$@"
