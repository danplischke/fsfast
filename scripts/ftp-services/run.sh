#!/usr/bin/env bash
# FTP test servers in Docker (Linux: they use the host's network): vsftpd on 127.0.0.1:2121 (LIST only,
# TLS session reuse required) and ProFTPD on 127.0.0.1:2122 (MLSD, mod_tls,
# session reuse required). User fsfast / fsfastpw; anonymous on vsftpd.
#
#   scripts/ftp-services/run.sh start|status|env|stop
#
# `start` only starts what is down. Each server gets its own CA and
# certificate in $STATE/ftp/<server>/; tests trust ca.crt.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
STATE="${FSFAST_TEST_STATE:-/tmp/fsfast-test}"
# Where Debian's package host cannot be reached: FSFAST_FTP_BASE_IMAGE names
# another base (see the Dockerfile), FSFAST_FTP_BUILD_NETWORK docker's network
# for the build (host, for a proxy on this machine).
BUILD_ARGS=(--network "${FSFAST_FTP_BUILD_NETWORK:-default}"
  --build-arg "BASE=${FSFAST_FTP_BASE_IMAGE:-debian:stable-slim}")

up() { [ "$(docker inspect -f '{{.State.Running}}' "fsfast-ftp-$1" 2>/dev/null)" = true ]; }

start_one() { # server
  up "$1" && return 0
  docker rm -f "fsfast-ftp-$1" >/dev/null 2>&1 || true
  docker build -q "${BUILD_ARGS[@]}" --build-arg "SERVER=$1" -t "fsfast-ftp-$1" "$HERE" >/dev/null
  mkdir -p "$STATE/ftp/$1"
  # --init: Debian's vsftpd 3.0.5 crashes as PID 1 when a TLS session ends.
  # The host's network, on 127.0.0.1 only (both .conf files): docker's port
  # proxy connects to the server late. A data connection that the server had
  # refused to use then reached the next transfer on the same passive port,
  # which sent its data there: an empty listing with a good reply.
  docker run -d --init --name "fsfast-ftp-$1" -v "$STATE/ftp/$1:/state" \
    --network host "fsfast-ftp-$1" >/dev/null
}

case "${1:-}" in
  start)
    start_one vsftpd
    start_one proftpd
    ;;
  status)
    for s in vsftpd proftpd; do
      if up "$s"; then echo "ftp ($s): up"; else echo "ftp ($s): down"; fi
    done
    ;;
  env)
    cat <<ENV
export FSFAST_TEST_FTP_HOST=127.0.0.1
export FSFAST_TEST_FTP_PORT=2121
export FSFAST_TEST_FTP_MLSD_PORT=2122
export FSFAST_TEST_FTP_USER=fsfast
export FSFAST_TEST_FTP_PASSWORD=fsfastpw
export FSFAST_TEST_FTP_TLS_CA=$STATE/ftp/vsftpd/ca.crt
export FSFAST_TEST_FTP_MLSD_TLS_CA=$STATE/ftp/proftpd/ca.crt
ENV
    ;;
  stop)
    docker rm -f fsfast-ftp-vsftpd fsfast-ftp-proftpd >/dev/null 2>&1 || true
    ;;
  *)
    echo "usage: $0 start|status|env|stop" >&2
    exit 2
    ;;
esac
