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
#   status prints which services are listening
#   diagnose prints status, container states (exit code, OOM kill) and the
#            tail of every service's log (read-only; for CI failure steps)
set -euo pipefail
STATE="${FSFAST_TEST_STATE:-/tmp/fsfast-test}"
cmd="${1:-start}"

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

case "$cmd" in
  start)
    mkdir -p "$STATE"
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
    docker rm -f fsfast-s3 fsfast-gcs fsfast-azure >/dev/null 2>&1 || true
    pkill -f "smbd.*$STATE/smb/smb.conf" || true
    [ -f "$STATE/sftp/sshd.pid" ] && kill "$(cat "$STATE/sftp/sshd.pid")" || true
    ;;
  env)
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
    for c in fsfast-s3 fsfast-gcs fsfast-azure; do
      docker inspect -f "$c: status={{.State.Status}} exit_code={{.State.ExitCode}} oom_killed={{.State.OOMKilled}} restarts={{.RestartCount}} started={{.State.StartedAt}} finished={{.State.FinishedAt}} error={{.State.Error}}" "$c" 2>&1
    done
    docker stats --no-stream --format '{{.Name}}\tcpu={{.CPUPerc}}\tmem={{.MemUsage}}\tpids={{.PIDs}}' 2>&1
    endgroup
    for c in fsfast-s3 fsfast-gcs fsfast-azure; do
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
    echo "usage: $0 start|stop|env|status|diagnose" >&2
    exit 2
    ;;
esac
