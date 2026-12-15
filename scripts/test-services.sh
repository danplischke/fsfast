#!/usr/bin/env bash
# Start local test services for fsfast integration tests and benchmarks.
#   scripts/test-services.sh start|stop|env
# Services:
#   S3     RustFS container on 127.0.0.1:9000 (key=testkey secret=testsecret)
#   SMB    Samba smbd on 127.0.0.1:445, shares: data (signing), enc (encryption required)
#          user=fsfast password=fsfastpw
#   SFTP   OpenSSH sshd on 127.0.0.1:2222, user=fsfast password=fsfastpw
#   GCS    fake-gcs-server container on 127.0.0.1:4443 (http, no auth)
#   Azure  Azurite blob service container on 127.0.0.1:10000
#          (account devstoreaccount1 with Azurite's well-known key; no ADLS Gen2/DFS)
#   Proxy  (optional, not started by a bare `start`) toxiproxy container
#          (ghcr.io/shopify/toxiproxy, host network) with its control API on
#          127.0.0.1:8474 and one named proxy in front of every service:
#          fsfast-s3 :19000, fsfast-smb :10445, fsfast-sftp :12222,
#          fsfast-gcs :14443, fsfast-azure :20000 (fault-proxy tier,
#          docs/dst/fault-proxy.md; the services themselves are untouched).
#            start proxy   start it (idempotent)     env proxy   its settings
#   status prints which services are listening
#   diagnose prints status, container states (exit code, OOM kill) and the
#            tail of every service's log (read-only; for CI failure steps)
set -euo pipefail
STATE="${FSFAST_TEST_STATE:-/tmp/fsfast-test}"
cmd="${1:-start}"
TOXIPROXY_IMAGE="${FSFAST_TOXIPROXY_IMAGE:-ghcr.io/shopify/toxiproxy:2.12.0}"
TOXIPROXY_PORT=8474
# name:listen-port:upstream-port of the named proxies `start proxy` creates.
PROXIES="s3:19000:9000 smb:10445:445 sftp:12222:2222 gcs:14443:4443 azure:20000:10000"

start_s3() {
  ensure_docker
  docker rm -f fsfast-s3 >/dev/null 2>&1 || true
  docker run -d --name fsfast-s3 -p 9000:9000 \
    -e RUSTFS_ACCESS_KEY=testkey -e RUSTFS_SECRET_KEY=testsecret rustfs/rustfs:latest >/dev/null
}

is_up() { (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }

ensure_docker() {
  if ! docker info >/dev/null 2>&1; then
    (nohup dockerd >"$STATE/dockerd.log" 2>&1 &)
    for _ in $(seq 30); do docker info >/dev/null 2>&1 && break; sleep 1; done
  fi
}

start_gcs() {
  ensure_docker
  docker rm -f fsfast-gcs >/dev/null 2>&1 || true
  docker run -d --name fsfast-gcs -p 4443:4443 fsouza/fake-gcs-server:latest \
    -scheme http -port 4443 -external-url http://127.0.0.1:4443 -public-host 127.0.0.1:4443 >/dev/null
}

start_azure() {
  ensure_docker
  docker rm -f fsfast-azure >/dev/null 2>&1 || true
  docker run -d --name fsfast-azure -p 10000:10000 mcr.microsoft.com/azure-storage/azurite:latest \
    azurite-blob --blobHost 0.0.0.0 --blobPort 10000 --loose --skipApiVersionCheck >/dev/null
}

start_smb() {
  mkdir -p "$STATE/smb/data" "$STATE/smb/enc" "$STATE/smb/run" "$STATE/smb/log" "$STATE/smb/private" "$STATE/smb/lock" "$STATE/smb/cache" "$STATE/smb/state" "$STATE/smb/ncalrpc"
  id fsfast >/dev/null 2>&1 || useradd -M -s /usr/sbin/nologin fsfast
  echo "fsfast:fsfastpw" | chpasswd
  chown -R fsfast "$STATE/smb/data" "$STATE/smb/enc"
  cat >"$STATE/smb/smb.conf" <<CONF
[global]
  workgroup = WORKGROUP
  server role = standalone server
  map to guest = never
  server min protocol = SMB2_02
  server max protocol = SMB3_11
  server signing = mandatory
  smb ports = 445
  interfaces = lo
  bind interfaces only = yes
  pid directory = $STATE/smb/run
  lock directory = $STATE/smb/lock
  state directory = $STATE/smb/state
  cache directory = $STATE/smb/cache
  private dir = $STATE/smb/private
  log file = $STATE/smb/log/%m.log
  log level = 1
  passdb backend = tdbsam:$STATE/smb/private/passdb.tdb
  disable spoolss = yes
  ncalrpc dir = $STATE/smb/ncalrpc
  load printers = no
  smb2 leases = yes
[data]
  path = $STATE/smb/data
  read only = no
  valid users = fsfast
[enc]
  path = $STATE/smb/enc
  read only = no
  valid users = fsfast
  smb encrypt = required
CONF
  pkill -f "smbd.*$STATE/smb/smb.conf" >/dev/null 2>&1 || true
  printf 'fsfastpw\nfsfastpw\n' | smbpasswd -c "$STATE/smb/smb.conf" -s -a fsfast >/dev/null
  smbd -D -s "$STATE/smb/smb.conf"
}

start_sftp() {
  mkdir -p "$STATE/sftp/home"
  id fsfast >/dev/null 2>&1 || useradd -M -s /usr/sbin/nologin fsfast
  echo "fsfast:fsfastpw" | chpasswd
  usermod -d "$STATE/sftp/home" -s /bin/bash fsfast
  chown fsfast "$STATE/sftp/home"
  [ -f "$STATE/sftp/hostkey" ] || ssh-keygen -q -t ed25519 -N '' -f "$STATE/sftp/hostkey"
  mkdir -p /run/sshd
  cat >"$STATE/sftp/sshd_config" <<CONF
Port 2222
ListenAddress 127.0.0.1
HostKey $STATE/sftp/hostkey
PasswordAuthentication yes
KbdInteractiveAuthentication no
UsePAM yes
PidFile $STATE/sftp/sshd.pid
Subsystem sftp internal-sftp
# The default (10:30:100) drops unauthenticated connections at random once
# ten handshakes are pending. The live tests run in parallel and each opens
# several connections, so that limit made background pool growth fail now
# and then.
MaxStartups 200:30:400
CONF
  # OpenSSH >= 9.8 penalises source addresses (PerSourcePenalties, on by
  # default): every connection that disconnects without authenticating
  # (noauth, 1 s) or after a failed login (authfail, 5 s) adds to a penalty,
  # and past 15 s sshd refuses 127.0.0.1 outright. The host key tests
  # (host_key_policy=reject) and the auth tests do exactly that dozens of
  # times, so on a newer sshd (e.g. the ubuntu-26.04 runners) later tests got
  # a dropped connection instead of their expected error. Older sshd rejects
  # the keyword, hence the probe.
  if /usr/sbin/sshd -t -f "$STATE/sftp/sshd_config" -o PerSourcePenalties=no >/dev/null 2>&1; then
    echo "PerSourcePenalties no" >>"$STATE/sftp/sshd_config"
  fi
  [ -f "$STATE/sftp/sshd.pid" ] && kill "$(cat "$STATE/sftp/sshd.pid")" 2>/dev/null || true
  /usr/sbin/sshd -f "$STATE/sftp/sshd_config"
}

start_proxy() {
  ensure_docker
  if ! is_up "$TOXIPROXY_PORT"; then
    docker rm -f fsfast-toxiproxy >/dev/null 2>&1 || true
    # Host network: the proxy reaches Samba and sshd, which listen on the
    # host's loopback only, and its listeners are on the host's loopback.
    docker run -d --name fsfast-toxiproxy --network host "$TOXIPROXY_IMAGE" \
      -host 127.0.0.1 -port "$TOXIPROXY_PORT" >/dev/null
    for _ in $(seq 30); do is_up "$TOXIPROXY_PORT" && break; sleep 1; done
  fi
  # Named proxies for manual use (toxiproxy-cli, curl). The chaos driver
  # creates its own private proxies on ephemeral ports instead, so runs do
  # not disturb each other. Creating an existing proxy answers 409: fine.
  for p in $PROXIES; do
    IFS=: read -r name listen upstream <<<"$p"
    curl -s -o /dev/null --noproxy '*' -X POST "http://127.0.0.1:$TOXIPROXY_PORT/proxies" \
      -d "{\"name\":\"fsfast-$name\",\"listen\":\"127.0.0.1:$listen\",\"upstream\":\"127.0.0.1:$upstream\",\"enabled\":true}" || true
  done
}

case "$cmd" in
  start)
    mkdir -p "$STATE"
    if [ "${2:-}" = "proxy" ]; then
      start_proxy || { echo "WARN: proxy failed to start" >&2; exit 1; }
      "$0" env proxy
      exit 0
    fi
    # Idempotent: a service that is already listening is left alone, so
    # running `start` never disrupts other engineers' tests.
    for svc in s3:9000 smb:445 sftp:2222 gcs:4443 azure:10000; do
      name="${svc%%:*}"
      if is_up "${svc#*:}"; then echo "$name already up" >&2; continue; fi
      "start_$name" || echo "WARN: $name failed to start" >&2
    done
    "$0" env
    ;;
  stop)
    docker rm -f fsfast-s3 fsfast-gcs fsfast-azure fsfast-toxiproxy >/dev/null 2>&1 || true
    pkill -f "smbd.*$STATE/smb/smb.conf" || true
    [ -f "$STATE/sftp/sshd.pid" ] && kill "$(cat "$STATE/sftp/sshd.pid")" || true
    ;;
  env)
    if [ "${2:-}" = "proxy" ]; then
      # Only on request: the chaos tests are gated on FSFAST_TEST_TOXIPROXY
      # and take minutes, so a plain `env` must not switch them on.
      cat <<ENV
export NO_PROXY="127.0.0.1,localhost" no_proxy="127.0.0.1,localhost"
export FSFAST_TEST_TOXIPROXY=http://127.0.0.1:$TOXIPROXY_PORT
export FSFAST_TEST_PROXY_S3_ENDPOINT=http://127.0.0.1:19000 FSFAST_TEST_PROXY_SMB_PORT=10445 FSFAST_TEST_PROXY_SFTP_PORT=12222
export FSFAST_TEST_PROXY_GCS_ENDPOINT=http://127.0.0.1:14443 FSFAST_TEST_PROXY_AZURE_ENDPOINT=http://127.0.0.1:20000/devstoreaccount1
ENV
      exit 0
    fi
    cat <<ENV
export NO_PROXY="127.0.0.1,localhost" no_proxy="127.0.0.1,localhost"
export FSFAST_TEST_S3_ENDPOINT=http://127.0.0.1:9000 FSFAST_TEST_S3_KEY=testkey FSFAST_TEST_S3_SECRET=testsecret
export FSFAST_TEST_SMB_HOST=127.0.0.1 FSFAST_TEST_SMB_PORT=445 FSFAST_TEST_SMB_USER=fsfast FSFAST_TEST_SMB_PASSWORD=fsfastpw FSFAST_TEST_SMB_SHARE=data FSFAST_TEST_SMB_ENC_SHARE=enc
export FSFAST_TEST_SFTP_HOST=127.0.0.1 FSFAST_TEST_SFTP_PORT=2222 FSFAST_TEST_SFTP_USER=fsfast FSFAST_TEST_SFTP_PASSWORD=fsfastpw
export FSFAST_TEST_GCS_ENDPOINT=http://127.0.0.1:4443
export FSFAST_TEST_AZURE_ACCOUNT=devstoreaccount1 FSFAST_TEST_AZURE_ENDPOINT=http://127.0.0.1:10000/devstoreaccount1
export FSFAST_TEST_AZURE_KEY='Eby8vdM02xNOcqFlqUwJPLlmEtlCDXJ1OUzFT50uSRZ6IFsuFq2UVErCz4I6tq/K1SZFPTOtr/KBHBeksoGMGw=='
export FSFAST_TEST_AZURE_CONNECTION_STRING='DefaultEndpointsProtocol=http;AccountName=devstoreaccount1;AccountKey=Eby8vdM02xNOcqFlqUwJPLlmEtlCDXJ1OUzFT50uSRZ6IFsuFq2UVErCz4I6tq/K1SZFPTOtr/KBHBeksoGMGw==;BlobEndpoint=http://127.0.0.1:10000/devstoreaccount1;'
ENV
    ;;
  status)
    for svc in s3:9000 smb:445 sftp:2222 gcs:4443 azure:10000; do
      if is_up "${svc#*:}"; then echo "${svc%%:*} up"; else echo "${svc%%:*} DOWN"; fi
    done
    # Optional: not started by a bare `start`, so never reported as DOWN.
    if is_up "$TOXIPROXY_PORT"; then echo "proxy up"; else echo "proxy off (optional: start proxy)"; fi
    ;;
  diagnose)
    # Read-only. Every command may fail (no docker, no journal, not root):
    # print what is available.
    set +e
    "$0" status
    group() { if [ -n "${GITHUB_ACTIONS:-}" ]; then echo "::group::$1"; else echo "== $1"; fi; }
    endgroup() { if [ -n "${GITHUB_ACTIONS:-}" ]; then echo "::endgroup::"; fi; }
    group "containers"
    docker ps -a --filter name=fsfast- --format '{{.Names}}\t{{.Image}}\t{{.Status}}'
    for c in fsfast-s3 fsfast-gcs fsfast-azure fsfast-toxiproxy; do
      docker inspect -f "$c: status={{.State.Status}} exit_code={{.State.ExitCode}} oom_killed={{.State.OOMKilled}} restarts={{.RestartCount}} started={{.State.StartedAt}} finished={{.State.FinishedAt}} error={{.State.Error}}" "$c" 2>&1
    done
    docker stats --no-stream --format '{{.Name}}\tcpu={{.CPUPerc}}\tmem={{.MemUsage}}\tpids={{.PIDs}}' 2>&1
    endgroup
    for c in fsfast-s3 fsfast-gcs fsfast-azure fsfast-toxiproxy; do
      group "docker logs $c (tail)"
      docker logs --tail 200 "$c" 2>&1
      endgroup
    done
    group "kernel: OOM kills and resource errors"
    dmesg 2>/dev/null | grep -iE 'out of memory|oom|killed process|nf_conntrack|too many' | tail -50
    endgroup
    group "sshd log (tail)"
    journalctl --no-pager -n 200 -t sshd -t sshd-session 2>/dev/null || tail -n 200 /var/log/auth.log 2>/dev/null
    endgroup
    group "samba logs (tail)"
    tail -n 100 "$STATE"/smb/log/* 2>/dev/null
    endgroup
    group "sockets"
    (ss -s || netstat -s | head -40) 2>/dev/null
    endgroup
    exit 0
    ;;
  *)
    echo "usage: $0 start [proxy]|stop|env [proxy]|status|diagnose" >&2
    exit 2
    ;;
esac
